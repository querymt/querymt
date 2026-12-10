//! The items of the `querymt/capabilities` report that packages outside the
//! kernel own, checked against `baseline/capabilities/*.json` over the full
//! composition (task 3.15, design D4). The kernel's own golden test
//! (`querymt-agent-runtime`, `report_is_otherwise_unchanged_*`) compares the
//! rest of the report; both read the same table, `EXTRACTED`, so an extracted
//! package adds one row and no test.

use querymt::plugin::host::PluginRegistry;
use querymt_agent::acp::protocol::ExtRequest;
use querymt_agent::api::{Agent, AgentInfra};
use querymt_agent::send_agent::SendAgent;
use querymt_agent::session::sqlite_storage::SqliteStorage;
use querymt_agent_runtime::control::capabilities_ownership::EXTRACTED;
use serde_json::Value;
use std::sync::Arc;

const STATES: [&str; 4] = ["plain", "workspace", "profiles", "workspace-profiles"];

fn baseline(build: &str, state: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(
            "../../openspec/changes/split-runtime-into-kernel-and-extensions/baseline/capabilities",
        )
        .join(format!("{build}-{state}.json"));
    serde_json::from_str(&std::fs::read_to_string(&path).expect("baseline file")).expect("json")
}

/// The slice of `report` that every extracted package owns equals the slice of
/// the baseline of `build` ("a": mesh feature, no mesh running; "b": a LAN mesh;
/// "c": no mesh feature), in every state of that build: the items of an
/// extension do not depend on a workspace service or on profiles.
pub(crate) fn assert_extracted_items_equal_baseline(report: &Value, build: &str) {
    for extracted in EXTRACTED {
        let now = extracted.owned(report);
        for state in STATES {
            let was = extracted.owned(&baseline(build, state));
            assert_eq!(
                now, was,
                "{}: the report differs from baseline {build}-{state}",
                extracted.package
            );
        }
        // A package that owns nothing in the baseline has a wrong row.
        assert!(
            !now["methods"].as_array().expect("methods").is_empty(),
            "{} owns no method",
            extracted.package
        );
    }
}

/// The composed runtime, no mesh running: build "a" with the mesh feature,
/// build "c" without it.
#[tokio::test]
async fn extracted_items_of_the_composition_equal_the_baseline() {
    let dir = tempfile::tempdir().expect("test directory");
    let providers = dir.path().join("providers.toml");
    std::fs::write(&providers, "providers = []\n").expect("empty provider config");
    let registry = Arc::new(PluginRegistry::from_path(&providers).expect("registry"));
    let storage = Arc::new(
        SqliteStorage::connect(":memory:".into())
            .await
            .expect("storage"),
    );
    let agent = Agent::builder()
        .provider("mock", "mock")
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await
        .expect("agent");
    let response = agent
        .handle()
        .ext_method(ExtRequest::new(
            "querymt/capabilities",
            serde_json::value::to_raw_value(&serde_json::json!({}))
                .unwrap()
                .into(),
        ))
        .await
        .expect("capabilities response");
    let report: Value = serde_json::from_str(response.0.get()).unwrap();
    let build = if cfg!(feature = "remote") { "a" } else { "c" };
    assert_extracted_items_equal_baseline(&report, build);
}
