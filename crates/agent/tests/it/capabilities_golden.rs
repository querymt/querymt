//! The items of the `querymt/capabilities` report that packages outside the
//! kernel own, checked against `crates/agent-kernel/tests/fixtures/capabilities/*.json` over the full
//! composition (task 3.15, design D4). The kernel's own golden test
//! (`querymt-agent-kernel`, `report_is_otherwise_unchanged_*`) compares the
//! rest of the report; both read the same table, `EXTRACTED`, so an extracted
//! package adds one row and no test.

use querymt::plugin::host::PluginRegistry;
use querymt_agent::acp::protocol::ExtRequest;
use querymt_agent::api::{Agent, AgentInfra};
use querymt_agent::send_agent::SendAgent;
use querymt_agent::session::sqlite_storage::SqliteStorage;
use querymt_agent_kernel::control::capabilities_fixtures::WORKTREE_METHODS;
use querymt_agent_kernel::control::capabilities_ownership::EXTRACTED;
use serde_json::Value;
use std::sync::Arc;

const STATES: [&str; 4] = ["plain", "workspace", "profiles", "workspace-profiles"];

#[tokio::test]
async fn existing_rust_consumers_compile_unchanged() {
    use querymt::mcp::adapter::McpToolAdapter;
    use querymt_agent::acp::shared::{
        RpcDispatchContext, RpcDispatchState, dispatch_rpc_message_with_context,
        handle_rpc_message, handle_rpc_message_with_context,
    };
    use querymt_agent::acp::websocket::EmbeddedAcpConnection;
    use querymt_agent::agent::core::{
        McpToolSnapshot, McpToolState, ServerPublication, ServerTools,
    };
    use querymt_agent_kernel::control::capabilities_fixtures::{Case, State};
    use std::collections::HashMap;

    let tools: HashMap<String, Arc<McpToolAdapter>> = HashMap::new();
    let adapters: Vec<Arc<McpToolAdapter>> = Vec::new();
    let snapshot = McpToolSnapshot {
        tools,
        servers: vec![ServerTools {
            name: "peer".into(),
            tools: adapters.clone(),
        }],
        server_order: vec!["peer".into()],
        skills: Vec::new(),
        skill_servers: HashMap::new(),
    };
    let borrowed: Option<&[Arc<McpToolAdapter>]> = snapshot.server_tools("peer");
    assert!(matches!(borrowed, Some([])));
    let state = McpToolState::empty();
    state.publish_server(
        ServerPublication {
            server: "peer".into(),
            tools: adapters,
            skills: None,
            skill_peer: None,
            oauth: false,
        },
        None,
    );
    let loaded = state.load();
    let _: &HashMap<String, Arc<McpToolAdapter>> = &loaded.tools;

    let case = Case::new_with(
        State {
            workspace: false,
            profiles: false,
        },
        |config, _| querymt_agent::local_handle(config),
    )
    .await;
    let agent = Arc::new(case.handle);
    let request = || {
        serde_json::from_str(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}"#,
        )
        .unwrap()
    };
    let context = || RpcDispatchContext {
        session_hooks: None,
        session_bridge: None,
        elicitation_recovery: None,
        translator: None,
        session_load: None,
        delivery: None,
    };
    let owners = Default::default();
    let pending = Default::default();
    assert!(
        handle_rpc_message(agent.as_ref(), &owners, &pending, "direct", request())
            .await
            .response
            .unwrap()
            .error
            .is_none()
    );
    assert!(
        handle_rpc_message_with_context(
            agent.as_ref(),
            &owners,
            &pending,
            "scoped",
            request(),
            context()
        )
        .await
        .response
        .unwrap()
        .error
        .is_none()
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    dispatch_rpc_message_with_context(
        RpcDispatchState {
            agent: agent.clone(),
            session_owners: owners,
            pending_elicitations: pending,
            conn_id: "dispatch".into(),
            tx,
        },
        request(),
        context(),
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&rx.recv().await.unwrap()).unwrap()["result"]["protocolVersion"],
        1
    );

    let (connection, mut rx) = EmbeddedAcpConnection::open(agent, None).await;
    connection
        .receive_json(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}"#,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&rx.recv().await.unwrap()).unwrap()["result"]["protocolVersion"],
        1
    );
}

pub(crate) fn baseline(build: &str, state: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../agent-kernel/tests/fixtures/capabilities")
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
/// with a workspace service lists the eleven worktree methods, and the baseline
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

/// A runtime composed as the root composes it (`local_handle`), in `state`.
async fn root_case(
    state: querymt_agent_kernel::control::capabilities_fixtures::State,
) -> querymt_agent_kernel::control::capabilities_fixtures::Case {
    querymt_agent_kernel::control::capabilities_fixtures::Case::new_with(state, |config, _| {
        querymt_agent::local_handle(config)
    })
    .await
}

/// The session scope of the two delegate-assignment methods, which the root's
/// profiles extension registers (the other methods of the ACP transport's
/// scope test, `session_ext_requests_register_session_ownership`
/// in `querymt-agent-acp`, are registered without the root).
#[tokio::test]
async fn delegate_assignment_methods_of_the_root_register_session_ownership() {
    use querymt_agent_kernel::control::capabilities_fixtures::State;
    let case = root_case(State {
        workspace: false,
        profiles: false,
    })
    .await;
    let scope = |method: &str, params: serde_json::Value| {
        let raw = serde_json::value::RawValue::from_string(params.to_string()).unwrap();
        case.handle.extension_method_scope(method, &raw)
    };
    for method in [
        "querymt/session/delegateModels",
        "querymt/session/setDelegateModel",
    ] {
        assert_eq!(
            scope(method, serde_json::json!({"sessionId": "parent"})).map(|scope| scope.session_id),
            Some("parent".into()),
            "{method}"
        );
        assert_eq!(
            scope(method, serde_json::json!({"session_id": "s"})).map(|scope| scope.attach_first),
            Some(false),
            "{method}"
        );
    }
}

/// Covers agent-extensions / Plugin update method is listed (moved from the
/// kernel's `ext_methods` tests, task 9.6: the plugins extension is the root's).
#[tokio::test]
async fn plugin_update_method_is_listed() {
    use querymt_agent_kernel::control::capabilities_fixtures::State;
    let agent = root_case(State {
        workspace: false,
        profiles: false,
    })
    .await;
    let listed = agent.handle.listed_extension_methods();
    let report = querymt_agent_kernel::control::capabilities::get_capabilities(&agent.handle);
    let expected = cfg!(feature = "plugin-loaders");
    assert_eq!(listed.contains(&"querymt/updatePlugins"), expected);
    assert_eq!(
        report.methods.iter().any(|m| m == "querymt/updatePlugins"),
        expected
    );
}

/// `querymt/updatePlugins` is listed and served by the root's plugins
/// extension with the plugin loaders; without them it is not listed and the
/// call answers method-not-found, the handler's own answer (task 9.6).
#[tokio::test]
async fn update_plugins_is_listed_and_served_only_with_plugin_loaders() {
    use querymt_agent_kernel::control::capabilities_fixtures::State;
    let case = root_case(State {
        workspace: false,
        profiles: false,
    })
    .await;
    let listed = case
        .handle
        .listed_extension_methods()
        .contains(&"querymt/updatePlugins");
    let params = serde_json::value::RawValue::from_string("{}".into()).unwrap();
    let answer = case
        .handle
        .ext_method(ExtRequest::new("querymt/updatePlugins", Arc::from(params)))
        .await;
    if cfg!(feature = "plugin-loaders") {
        assert!(listed);
        if let Err(error) = &answer {
            assert_ne!(i32::from(error.code), -32601, "{error:?}");
        }
    } else {
        assert!(!listed);
        assert_eq!(i32::from(answer.unwrap_err().code), -32601);
    }
}

/// Covers agent-extensions / Profile methods with profiles or a mesh (moved
/// from the kernel's `capabilities_baseline_tests`, task 9.6: the profile
/// methods are the root's).
#[tokio::test]
async fn profile_methods_with_profiles_or_a_mesh() {
    use querymt_agent_kernel::control::capabilities_fixtures::{PROFILE_METHODS, State, names};
    let case = root_case(State {
        workspace: false,
        profiles: true,
    })
    .await;
    let report = case.report().await;
    let methods = names(&report, "methods");
    for method in PROFILE_METHODS {
        assert!(methods.iter().any(|m| m == method), "{method}");
    }
    assert!(
        names(&report, "notifications")
            .iter()
            .any(|n| n == "querymt/session/delegateModelsChanged")
    );
}

/// Covers agent-extensions / Profile methods without profiles and without a mesh.
#[tokio::test]
async fn profile_methods_without_profiles_and_without_a_mesh() {
    use querymt_agent_kernel::control::capabilities_fixtures::{PROFILE_METHODS, State, names};
    let case = root_case(State {
        workspace: false,
        profiles: false,
    })
    .await;
    let report = case.report().await;
    let methods = names(&report, "methods");
    for method in PROFILE_METHODS {
        assert!(!methods.iter().any(|m| m == method), "{method}");
    }
    assert!(
        !names(&report, "notifications")
            .iter()
            .any(|n| n == "querymt/session/delegateModelsChanged")
    );
}

/// The WebSocket transport flag of a runtime the root composes follows the
/// root's `api` feature (task 9.7, deviations.md DEV-212, "9.7 api flag"
/// points 2 and 5): the kernel reports `false`, the root's report
/// contribution sets it. No `cfg` attribute: both arms run in the builds with
/// and without `api`.
#[tokio::test]
async fn websocket_transport_is_reported_only_with_the_api_feature() {
    use querymt_agent_kernel::control::capabilities_fixtures::State;
    for profiles in [false, true] {
        let case = root_case(State {
            workspace: false,
            profiles,
        })
        .await;
        let report = case.report().await;
        assert_eq!(
            report["transport"]["websocket"],
            serde_json::json!(cfg!(feature = "api")),
            "profiles: {profiles}"
        );
    }
}

/// A runtime composed with the worktree extension only, in `state`: what
/// the kernel's `Case` was before the extension left it (task 8.1).
async fn worktree_case(
    state: querymt_agent_kernel::control::capabilities_fixtures::State,
) -> querymt_agent_kernel::control::capabilities_fixtures::Case {
    querymt_agent_kernel::control::capabilities_fixtures::Case::new_with(
        state,
        |config, service| {
            querymt_agent_kernel::AgentRuntime::from_config_with(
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
    use querymt_agent_kernel::control::capabilities_fixtures::{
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
    use querymt_agent_kernel::control::capabilities_fixtures::{
        Case, State, assert_every_listed_method_is_served,
    };
    for workspace in [false, true] {
        let case = Case::new_with(
            State {
                workspace,
                profiles: true,
            },
            |config, _service| {
                querymt_agent_kernel::AgentRuntime::from_config_with(
                    config,
                    vec![querymt_agent_acp::extension::factory()],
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

/// The row of the root's profile items (`querymt-agent (profiles)`, conditional,
/// so the test above leaves it out).
pub(crate) fn profiles_row()
-> &'static querymt_agent_kernel::control::capabilities_ownership::Extracted {
    EXTRACTED
        .iter()
        .find(|extracted| extracted.package == "querymt-agent (profiles)")
        .expect("the profiles row")
}

/// The owned slice of the profiles row, over the root's composition, equals
/// the baseline: in the state with profiles and in the plain state of build
/// "a" (mesh feature, no mesh running) or of build "c" (no mesh feature). A
/// running mesh (build "b") is
/// `profiles_row_of_a_running_mesh_equals_the_baseline_of_build_b`. Runs in
/// both builds: the build is the package's `remote` feature.
#[tokio::test]
async fn profiles_row_of_the_composition_equals_the_baseline_in_the_profiles_and_plain_states_of_builds_a_and_c()
 {
    use querymt_agent_kernel::control::capabilities_fixtures::State;
    let build = if cfg!(feature = "remote") { "a" } else { "c" };
    for (name, profiles) in [("plain", false), ("profiles", true)] {
        let case = root_case(State {
            workspace: false,
            profiles,
        })
        .await;
        let report = case.report().await;
        assert_eq!(
            profiles_row().owned(&report),
            profiles_row().owned(&baseline(build, name)),
            "the profiles row differs from baseline {build}-{name}"
        );
    }
    // A row that owns nothing in the profiles state is a wrong row.
    let with_profiles = profiles_row().owned(&baseline(build, "profiles"));
    assert!(!with_profiles["methods"].as_array().unwrap().is_empty());
}

/// Every method of a root composed as `local_handle` composes it, with its
/// profiles and plugins extensions (the profile methods, and `querymt/updatePlugins`
/// under `plugin-loaders`), is served by its handler: the check of the
/// kernel's `listed_method_is_served` for the methods that left with task 9.6.
#[tokio::test]
async fn every_listed_method_is_served_over_the_profiles_and_plugins_extensions() {
    use querymt_agent_kernel::control::capabilities_fixtures::{
        PROFILE_METHODS, State, assert_every_listed_method_is_served,
    };
    for workspace in [false, true] {
        let case = root_case(State {
            workspace,
            profiles: true,
        })
        .await;
        let listed = case.handle.listed_extension_methods();
        for name in PROFILE_METHODS {
            assert!(listed.contains(&name), "{name}");
        }
        assert_eq!(
            listed.contains(&"querymt/updatePlugins"),
            cfg!(feature = "plugin-loaders")
        );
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
    use querymt_agent_kernel::control::capabilities_fixtures::State;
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
