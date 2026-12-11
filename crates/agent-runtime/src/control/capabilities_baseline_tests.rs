//! Tests over the capabilities fixtures: the twelve recorded states, the router and
//! the report (task 1.4, 3.5).

use super::capabilities_fixtures::*;
use crate::acp::protocol::ExtRequest;
use crate::send_agent::SendAgent;
use std::sync::Arc;

/// Covers agent-extensions / Worktree methods are listed.
#[tokio::test]
async fn worktree_methods_are_listed() {
    let case = Case::new(State {
        workspace: true,
        profiles: false,
    })
    .await;
    let methods = names(&case.report().await, "methods");
    for method in WORKTREE_METHODS {
        let name = format!("querymt/worktree/{method}");
        assert!(methods.contains(&name), "{name}");
    }
}

/// Covers agent-extensions / Runtime without worktree management.
#[tokio::test]
async fn runtime_without_worktree_management() {
    let case = Case::new(State {
        workspace: false,
        profiles: false,
    })
    .await;
    let methods = names(&case.report().await, "methods");
    assert!(methods.iter().all(|m| !m.starts_with("querymt/worktree/")));
}

/// Covers agent-extensions / Profile methods with profiles or a mesh.
#[tokio::test]
async fn profile_methods_with_profiles_or_a_mesh() {
    let case = Case::new(State {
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
    let case = Case::new(State {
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

/// Covers agent-extensions / Listed method is served: every method the report
/// lists is called with the parameters of `fixture_params`, and the handler
/// registered for it was reached. An error code other than `-32601` would not
/// show that, because the router answers invalid-params before any handler
/// runs (design D4). A listed method without an entry in the table fails.
///
/// The state has a workspace service, profiles and, with the mesh feature, a
/// LAN mesh with an access store, so the report lists every method.
#[tokio::test]
async fn listed_method_is_served() {
    let case = Case::new(State {
        workspace: true,
        profiles: true,
    })
    .await;
    assert_every_listed_method_is_served(&case).await;
}

/// Covers agent-extensions / Mesh method in a build without the mesh feature:
/// every `querymt/mesh/` and `querymt/remote/` method answers method-not-found,
/// with parameters that fit the method and with parameters that do not, and
/// none is listed.
#[tokio::test]
async fn mesh_method_in_a_build_without_the_mesh_feature() {
    const METHODS: [&str; 18] = [
        "querymt/mesh/status",
        "querymt/mesh/join",
        "querymt/mesh/inspectInvite",
        "querymt/mesh/leave",
        "querymt/mesh/nodes",
        "querymt/mesh/createInvite",
        "querymt/mesh/listInvites",
        "querymt/mesh/revokeInvite",
        "querymt/mesh/providerAccountUsage",
        "querymt/mesh/getPeerAccess",
        "querymt/mesh/setPeerAccess",
        "querymt/mesh/clearPeerAccess",
        "querymt/mesh/setPeerQuota",
        "querymt/mesh/resetPeerQuota",
        "querymt/remote/sessions",
        "querymt/remote/createSession",
        "querymt/remote/attachSession",
        "querymt/remote/dismissSession",
    ];
    let case = Case::new(State {
        workspace: true,
        profiles: true,
    })
    .await;
    let listed = names(&case.report().await, "methods");
    let empty = querymt_agent_core::type_map::TypeMap::new();
    for name in METHODS {
        assert!(!listed.iter().any(|m| m == name), "{name} is listed");
        let params = fixture_params(name).expect("fixture");
        for params in [params, "{}"] {
            let raw = serde_json::value::RawValue::from_string(params.to_owned()).unwrap();
            let error = case
                .handle
                .call_extension_method(name, &raw, &empty)
                .await
                .expect_err(name);
            assert_eq!(
                error.code,
                crate::acp::protocol::Error::method_not_found().code,
                "{name} with {params}"
            );
        }
        // Through the Rust API too.
        let error = case
            .handle
            .ext_method(ExtRequest::new(
                name,
                Arc::from(serde_json::value::RawValue::from_string("{}".into()).unwrap()),
            ))
            .await
            .expect_err(name);
        assert_eq!(
            error.code,
            crate::acp::protocol::Error::method_not_found().code,
            "{name} through ext_method"
        );
    }
}

/// Covers agent-extensions / Notifications of an absent feature are not
/// listed: a build without the mesh feature lists no `querymt/mesh/`
/// notification, whatever the state.
#[tokio::test]
async fn notifications_of_an_absent_feature_are_not_listed() {
    for (state_name, state) in State::ALL {
        let case = Case::new(state).await;
        let notifications = names(&case.report().await, "notifications");
        let mesh: Vec<_> = notifications
            .iter()
            .filter(|n| n.starts_with("querymt/mesh/"))
            .collect();
        assert!(mesh.is_empty(), "{state_name}: {mesh:?}");
    }
}

macro_rules! golden {
    ($build:literal, $cfg:meta, $( $name:ident => $state:literal ),+ $(,)?) => {
        $(
            #[cfg($cfg)]
            #[tokio::test]
            async fn $name() {
                assert_report_is_otherwise_unchanged($build, $state).await;
            }
        )+
    };
}
golden!("c", all(),
    report_is_otherwise_unchanged_c_plain => "plain",
    report_is_otherwise_unchanged_c_workspace => "workspace",
    report_is_otherwise_unchanged_c_profiles => "profiles",
    report_is_otherwise_unchanged_c_workspace_profiles => "workspace-profiles",
);

macro_rules! generators {
    ($build:literal, $cfg:meta, $( $name:ident => $state:literal ),+ $(,)?) => {
        $(
            #[cfg($cfg)]
            #[ignore = "writes the capabilities baseline; see the module doc"]
            #[tokio::test]
            async fn $name() {
                let state = State::ALL.iter().find(|(n, _)| *n == $state).unwrap().1;
                let case = Case::new(state).await;
                let report = case.report().await;
                write($build, $state, &report);
            }
        )+
    };
}
generators!("c", all(),
    generate_c_plain => "plain",
    generate_c_workspace => "workspace",
    generate_c_profiles => "profiles",
    generate_c_workspace_profiles => "workspace-profiles",
);
