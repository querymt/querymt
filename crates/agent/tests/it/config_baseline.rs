//! Generator of two baseline files of task 1.4 of
//! `openspec/changes/split-runtime-into-kernel-and-extensions`; the files now live
//! next to the tests that read them:
//!
//! - `crates/agent-config/tests/fixtures/config-all-sections.json`: the effective configuration and the
//!   unknown-key error of a file that uses every section;
//! - `tests/fixtures/mesh-section-nomesh.txt` (of this package): what loading and starting a
//!   configuration with a `[mesh]` section gives in a build without the mesh
//!   feature (only written by such a build).
//!
//! Both tests are `#[ignore]`d; they write only when asked:
//!
//! ```text
//! CONFIG_BASELINE_WRITE=1 cargo nextest run -p querymt-agent --test it \
//!     --features oauth,api --run-ignored only -E 'test(/config_baseline::/)'
//! ```

#[cfg(not(feature = "remote"))]
use querymt::plugin::host::PluginRegistry;
#[cfg(not(feature = "remote"))]
use querymt_agent::api::{Agent, AgentInfra};
#[cfg(not(feature = "remote"))]
use querymt_agent::config::SingleAgentConfig;
use querymt_agent::config::{Config, ConfigSource, load_config};
#[cfg(not(feature = "remote"))]
use querymt_agent::session::sqlite_storage::SqliteStorage;
#[cfg(not(feature = "remote"))]
use std::sync::Arc;

const ALL_SECTIONS: &str = r#"
[agent]
provider = "mock"
model = "mock"
tools = ["read_tool", "shell", "delegate"]
mode = "build"
system = ["You are a baseline agent."]

[[mcp]]
name = "docs"
transport = "stdio"
command = "docs-server"
args = ["--stdio"]

[[middleware]]
type = "limits"
max_steps = 50

[[middleware]]
type = "context"
warn_at_percent = 80
compact_at_percent = 90

[mesh]
enabled = true
listen = "/ip4/127.0.0.1/tcp/0"
discovery = "none"
node_name = "baseline-node"

[[mesh.peers]]
name = "studio"
addr = "/ip4/127.0.0.1/tcp/9000"

[[remote_agents]]
id = "gpu-box"
name = "GPU box"
description = "Runs the big models"
peer = "studio"
capabilities = ["gpu"]

[dotagents]
enabled = true
strictness = "compatibility"

[[delegates]]
id = "coder"
provider = "mock"
model = "mock"
description = "Writes code"
capabilities = ["rust"]
tools = ["read_tool", "shell"]
"#;

const UNKNOWN_KEY: &str = r#"
[agent]
provider = "mock"
model = "mock"
no_such_key = true
"#;

fn target(relative: &str) -> Option<std::path::PathBuf> {
    std::env::var_os("CONFIG_BASELINE_WRITE")?;
    Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(relative))
}

#[tokio::test]
#[ignore = "writes the agent-config fixture config-all-sections.json; see the module doc"]
async fn write_config_all_sections() {
    let config = load_config(ConfigSource::Toml(ALL_SECTIONS.into()))
        .await
        .expect("a file with every section loads");
    let Config::Single(single) = &config else {
        panic!("expected a single-agent configuration");
    };
    let effective: Vec<String> = format!("{single:#?}").lines().map(str::to_owned).collect();
    let error = load_config(ConfigSource::Toml(UNKNOWN_KEY.into()))
        .await
        .expect_err("an unknown key is rejected");
    let error = format!("{error:#}");
    let value = serde_json::json!({
        "source": ALL_SECTIONS,
        "effective": effective,
        "unknown_key_source": UNKNOWN_KEY,
        "unknown_key_error": error,
    });
    if let Some(path) = target("../agent-config/tests/fixtures/config-all-sections.json") {
        let mut text = serde_json::to_string_pretty(&value).unwrap();
        text.push('\n');
        std::fs::write(path, text).unwrap();
    }
}

/// What loading and starting a configuration with a `[mesh]` section gives in
/// a build without the `remote` feature, as the text of
/// `tests/fixtures/mesh-section-nomesh.txt`. Shared by the ignored writer and by
/// `mesh_section_in_a_build_without_the_mesh_feature`.
#[cfg(not(feature = "remote"))]
async fn render_mesh_section_nomesh() -> String {
    use std::fmt::Write;
    let mut out = String::new();
    writeln!(out, "# Loading and starting a configuration with a [mesh] section, build without the `remote` feature").unwrap();
    writeln!(out, "source:\n{ALL_SECTIONS}").unwrap();

    let loaded = load_config(ConfigSource::Toml(ALL_SECTIONS.into())).await;
    match &loaded {
        Ok(Config::Single(single)) => {
            writeln!(
                out,
                "load: ok, mesh.enabled = {}, remote_agents = {}",
                single.mesh.enabled,
                single.remote_agents.len()
            )
            .unwrap();
        }
        Ok(Config::Multi(_)) => writeln!(out, "load: ok (quorum)").unwrap(),
        Err(error) => writeln!(out, "load: error: {error:#}").unwrap(),
    }

    let mut single: SingleAgentConfig = toml::from_str(ALL_SECTIONS).expect("section types parse");
    let dir = tempfile::tempdir().unwrap();
    // The one thing a start needs that the file does not say.
    single.agent.cwd = Some(dir.path().to_path_buf());
    writeln!(out, "start: with agent.cwd set to a temporary directory").unwrap();
    let providers = dir.path().join("providers.toml");
    std::fs::write(&providers, "providers = []\n").unwrap();
    let registry = Arc::new(PluginRegistry::from_path(&providers).unwrap());
    let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
    let started = Agent::from_config(
        single,
        AgentInfra {
            plugin_registry: registry,
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        },
    )
    .await;
    match started {
        Ok(agent) => {
            writeln!(out, "start: ok").unwrap();
            let response = querymt_agent::send_agent::SendAgent::ext_method(
                agent.handle().as_ref(),
                querymt_agent::acp::protocol::ExtRequest::new(
                    "querymt/capabilities",
                    Arc::from(serde_json::value::RawValue::from_string("{}".into()).unwrap()),
                ),
            )
            .await
            .expect("capabilities");
            let report: serde_json::Value = serde_json::from_str(response.0.get()).unwrap();
            writeln!(
                out,
                "capabilities: transport.mesh = {}, transport.mesh_transport = {}, features.mesh = {}, features.remote_sessions = {}, agent.kind = {}",
                report["transport"]["mesh"],
                report["transport"]["mesh_transport"],
                report["features"]["mesh"],
                report["features"]["remote_sessions"],
                report["agent"]["kind"],
            )
            .unwrap();
            let mesh_methods: Vec<_> = report["methods"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|m| m.as_str())
                .filter(|m| m.starts_with("querymt/mesh/") || m.starts_with("querymt/remote/"))
                .collect();
            writeln!(
                out,
                "capabilities: mesh and remote methods listed = {mesh_methods:?}"
            )
            .unwrap();
            agent.shutdown().await;
        }
        Err(error) => writeln!(out, "start: error: {error:#}").unwrap(),
    }
    out
}

/// Task 9.4: the load and start results of a `[mesh]` section in a build
/// without the mesh feature equal `tests/fixtures/mesh-section-nomesh.txt` (a
/// copy of the baseline of task 1.4). No alias and no CI job runs it, because
/// both enable `remote` (tasks.md 10.4 lists the command).
#[cfg(not(feature = "remote"))]
#[tokio::test]
async fn mesh_section_in_a_build_without_the_mesh_feature() {
    let expected = include_str!("../fixtures/mesh-section-nomesh.txt");
    assert_eq!(render_mesh_section_nomesh().await, expected);
}

#[cfg(not(feature = "remote"))]
#[tokio::test]
#[ignore = "writes tests/fixtures/mesh-section-nomesh.txt; see the module doc"]
async fn write_mesh_section_nomesh() {
    let out = render_mesh_section_nomesh().await;
    if let Some(path) = target("tests/fixtures/mesh-section-nomesh.txt") {
        std::fs::write(path, out).unwrap();
    } else {
        println!("{out}");
    }
}
