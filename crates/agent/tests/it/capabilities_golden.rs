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
use querymt_agent_runtime::control::capabilities_fixtures::WORKTREE_METHODS;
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
    for extracted in EXTRACTED.iter().filter(|extracted| !extracted.conditional) {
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

/// The `querymt/capabilities` report of a composed root, with a workspace
/// service when `workspace` is set.
async fn composed_report(workspace: bool) -> Value {
    let dir = tempfile::tempdir().expect("test directory");
    let providers = dir.path().join("providers.toml");
    std::fs::write(&providers, "providers = []\n").expect("empty provider config");
    let registry = Arc::new(PluginRegistry::from_path(&providers).expect("registry"));
    let storage = Arc::new(
        SqliteStorage::connect(":memory:".into())
            .await
            .expect("storage"),
    );
    let mut builder = Agent::builder().provider("mock", "mock").infra(AgentInfra {
        plugin_registry: registry,
        storage: Some(storage),
        session_mcp_attachment_source: None,
        event_fanout: None,
    });
    if workspace {
        builder = builder.workspace(querymt_agent::config::WorkspaceSettings {
            enabled: true,
            storage_root: Some(dir.path().join("worktrees")),
            ..Default::default()
        });
    }
    let agent = builder.build().await.expect("agent");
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
    serde_json::from_str(response.0.get()).unwrap()
}

/// The composed runtime, no mesh running: build "a" with the mesh feature,
/// build "c" without it.
#[tokio::test]
async fn extracted_items_of_the_composition_equal_the_baseline() {
    let report = composed_report(false).await;
    let build = if cfg!(feature = "remote") { "a" } else { "c" };
    assert_extracted_items_equal_baseline(&report, build);
}

fn worktree_methods_of(report: &Value) -> Vec<String> {
    report["methods"]
        .as_array()
        .expect("methods")
        .iter()
        .filter_map(|name| name.as_str())
        .filter(|name| name.starts_with("querymt/worktree/"))
        .map(str::to_owned)
        .collect()
}

/// Covers agent-extensions / Worktree methods are listed: a composed root
/// with a workspace service lists the ten worktree methods, and the baseline
/// of its state lists the two it listed before the split.
#[tokio::test]
async fn worktree_methods_are_listed() {
    let report = composed_report(true).await;
    let methods = worktree_methods_of(&report);
    for method in WORKTREE_METHODS {
        let name = format!("querymt/worktree/{method}");
        assert!(methods.contains(&name), "{name}");
    }
    assert_eq!(methods.len(), WORKTREE_METHODS.len(), "{methods:?}");
    let build = if cfg!(feature = "remote") { "a" } else { "c" };
    let was = worktree_methods_of(&baseline(build, "workspace"));
    for name in &was {
        assert!(methods.contains(name), "{name} was listed before the split");
    }
}

/// Covers agent-extensions / Runtime without worktree management.
#[tokio::test]
async fn runtime_without_worktree_management() {
    let report = composed_report(false).await;
    assert!(worktree_methods_of(&report).is_empty());
}

/// A runtime composed with the worktree extension only, in `state`: what
/// the kernel's `Case` was before the extension left it (task 8.1).
async fn worktree_case(
    state: querymt_agent_runtime::control::capabilities_fixtures::State,
) -> querymt_agent_runtime::control::capabilities_fixtures::Case {
    querymt_agent_runtime::control::capabilities_fixtures::Case::new_with(
        state,
        |config, service| {
            querymt_agent_runtime::AgentRuntime::from_config_with(
                config,
                vec![querymt_agent_worktree::WorktreeExtension::factory(service)],
            )
        },
    )
    .await
}

/// Every method of a state with a workspace service and profiles, the ten
/// worktree methods among them, is served by its handler: the check of the
/// kernel's `listed_method_is_served` for the methods that left with the
/// worktree package (task 8.1).
#[tokio::test]
async fn every_listed_method_is_served_with_the_worktree_extension() {
    use querymt_agent_runtime::control::capabilities_fixtures::{
        State, assert_every_listed_method_is_served,
    };
    let case = worktree_case(State {
        workspace: true,
        profiles: true,
    })
    .await;
    let listed = case.handle.listed_extension_methods();
    for method in WORKTREE_METHODS {
        let name = format!("querymt/worktree/{method}");
        assert!(listed.contains(&name.as_str()), "{name}");
    }
    assert_every_listed_method_is_served(&case).await;
}

/// Every method of a runtime composed with the ACP extension, the two
/// elicitation-recovery methods among them, is served by its handler: the
/// check of the kernel's `listed_method_is_served` for the methods that left
/// the kernel's own composition with task 9.2 (deviations.md DEV-185).
#[tokio::test]
async fn every_listed_method_is_served_with_the_acp_extension() {
    use querymt_agent_runtime::control::capabilities_fixtures::{
        Case, State, assert_every_listed_method_is_served,
    };
    for workspace in [false, true] {
        let case = Case::new_with(
            State {
                workspace,
                profiles: true,
            },
            |config, _service| {
                querymt_agent_runtime::AgentRuntime::from_config_with(
                    config,
                    vec![querymt_agent_runtime::acp::extension::factory()],
                )
            },
        )
        .await;
        let listed = case.handle.listed_extension_methods();
        for name in [
            "querymt/elicitation/listPendingSessions",
            "querymt/elicitation/attachSession",
        ] {
            assert!(listed.contains(&name), "{name}");
        }
        assert_every_listed_method_is_served(&case).await;
    }
}

/// The worktree methods are registered while they are not listed (a
/// runtime without a workspace service): the call reaches a handler, never
/// method-not-found. These are the samples the kernel's
/// `every_served_method_is_registered` had before the methods left with the
/// worktree package (task 8.1).
#[tokio::test]
async fn every_served_worktree_method_is_registered() {
    use querymt_agent_runtime::control::capabilities_fixtures::State;
    let case = worktree_case(State {
        workspace: false,
        profiles: false,
    })
    .await;
    for name in [
        "querymt/worktree/create",
        "querymt/worktree/list",
        "querymt/worktree/status",
        "querymt/worktree/result",
        "querymt/worktree/publish",
        "querymt/worktree/remove",
        "querymt/worktree/recover",
        "querymt/worktree/archive",
    ] {
        assert!(!case.handle.listed_extension_methods().contains(&name));
        let params = serde_json::value::RawValue::from_string("{}".into()).unwrap();
        if let Err(error) = case
            .handle
            .ext_method(ExtRequest::new(name, Arc::from(params)))
            .await
        {
            assert_ne!(i32::from(error.code), -32601, "{name}");
        }
    }
}
