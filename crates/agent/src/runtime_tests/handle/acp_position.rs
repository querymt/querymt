//! Where the ACP extension sits in the list the composition root builds (task
//! 9.2, deviations.md DEV-185): directly after the in-place `plugins`
//! extension, ahead of the hooks and skills extensions that the builder puts
//! at the head of the root's list.

use crate::api::{Agent, AgentInfra};
use crate::config::{HooksConfig, SlashCommandsConfig};
use crate::session::sqlite_storage::SqliteStorage;
use querymt::plugin::host::PluginRegistry;
use std::sync::Arc;

#[tokio::test]
async fn acp_starts_right_after_plugins_in_a_root_with_hooks_and_skills() {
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
        .hooks(HooksConfig::default())
        .slash_commands(SlashCommandsConfig {
            enabled: true,
            include_global: false,
            include_project: false,
            ..SlashCommandsConfig::default()
        })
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
    let position = |id: &str| {
        order
            .iter()
            .position(|name| name == id)
            .unwrap_or_else(|| panic!("`{id}` is not in the start order {order:?}"))
    };
    assert_eq!(
        position("acp"),
        position("plugins") + 1,
        "acp starts right after plugins: {order:?}"
    );
    // The delegation extension is listed behind `leading`, so it follows acp.
    assert!(position("delegation") > position("acp"), "{order:?}");
    // The root's hooks and skills come after it.
    assert!(position("hooks") > position("acp"), "{order:?}");
    assert!(position("skills") > position("acp"), "{order:?}");
}
