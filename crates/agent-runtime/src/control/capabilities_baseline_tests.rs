//! The twelve states in which the `querymt/capabilities` answer is recorded
//! (task 1.4, compared by the golden test of task 3.5), and the `#[ignore]`d
//! generator that writes `openspec/changes/split-runtime-into-kernel-and-extensions/baseline/capabilities/`.
//!
//! A case is a build (`a`: mesh feature, no mesh running; `b`: mesh feature, a
//! LAN mesh with an access store; `c`: no mesh feature) and a state (with and
//! without a workspace service, with and without profiles). One process holds
//! one mesh (kameo has one global swarm), so every case is its own test and
//! the generator is run with nextest, which starts a process for each test.

use crate::acp::protocol::ExtRequest;
use crate::agent::LocalAgentHandle;
use crate::agent::agent_config_builder::AgentConfigBuilder;
use crate::profile_host::{
    ProfileMetadata, ProfileRuntimeHost, ProfileRuntimeView, SessionProfileBinding,
};
use crate::send_agent::SendAgent;
use crate::session::backend::StorageBackend;
use crate::session::sqlite_storage::SqliteStorage;
use crate::test_utils::helpers::empty_plugin_registry;
use querymt::LLMParams;
use std::sync::Arc;

/// The state a case is built in.
#[derive(Clone, Copy, Debug)]
pub(crate) struct State {
    pub workspace: bool,
    pub profiles: bool,
}

impl State {
    pub(crate) const ALL: [(&'static str, State); 4] = [
        (
            "plain",
            State {
                workspace: false,
                profiles: false,
            },
        ),
        (
            "workspace",
            State {
                workspace: true,
                profiles: false,
            },
        ),
        (
            "profiles",
            State {
                workspace: false,
                profiles: true,
            },
        ),
        (
            "workspace-profiles",
            State {
                workspace: true,
                profiles: true,
            },
        ),
    ];
}

/// A profile host that only has to exist: the report reads whether there is one.
struct StubProfiles;

#[async_trait::async_trait]
impl ProfileRuntimeHost for StubProfiles {
    async fn list_profiles(&self) -> anyhow::Result<Vec<ProfileMetadata>> {
        Ok(Vec::new())
    }
    async fn active_profile_id(&self) -> String {
        "stub".into()
    }
    async fn set_active_profile(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn active_runtime(&self) -> anyhow::Result<Arc<ProfileRuntimeView>> {
        anyhow::bail!("stub profile host")
    }
    async fn runtime_for_profile(&self, _: &str) -> anyhow::Result<Arc<ProfileRuntimeView>> {
        anyhow::bail!("stub profile host")
    }
    async fn bind_session_to_runtime(
        &self,
        _: &str,
        _: &ProfileRuntimeView,
    ) -> anyhow::Result<SessionProfileBinding> {
        anyhow::bail!("stub profile host")
    }
    async fn set_session_binding(&self, _: &str, _: SessionProfileBinding) -> anyhow::Result<()> {
        Ok(())
    }
    async fn session_binding(&self, _: &str) -> Option<SessionProfileBinding> {
        None
    }
    async fn adopt_unbound_session(
        &self,
        _: &str,
    ) -> anyhow::Result<Option<SessionProfileBinding>> {
        Ok(None)
    }
    async fn materialized_runtimes(&self) -> Vec<Arc<ProfileRuntimeView>> {
        Vec::new()
    }
    async fn mcp_servers(&self) -> Vec<(String, crate::config::McpServerConfig)> {
        Vec::new()
    }
    async fn workspace_profiles(&self) -> Vec<(String, crate::config::WorkspaceSettings)> {
        Vec::new()
    }
    #[cfg(feature = "remote")]
    fn set_mesh_handle(&self, _: crate::agent::remote::MeshHandle) {}
    #[cfg(feature = "remote")]
    async fn set_mesh(&self, _: crate::agent::remote::MeshHandle) {}
    async fn forget_session_binding(&self, _: &str) -> Option<SessionProfileBinding> {
        None
    }
    async fn shutdown(&self) {}
}

/// A handle in `state`, with the fixtures it owns.
pub(crate) struct Case {
    pub handle: LocalAgentHandle,
    _dir: tempfile::TempDir,
    _workspace_root: Option<tempfile::TempDir>,
}

impl Case {
    pub(crate) async fn new(state: State) -> Self {
        let (registry, dir) = empty_plugin_registry().expect("empty plugin registry");
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("in-memory sqlite"),
        );
        let mut builder = AgentConfigBuilder::new(
            Arc::new(registry),
            storage.clone(),
            LLMParams::new().provider("mock").model("mock"),
        );
        let mut workspace_root = None;
        if state.workspace {
            let root = tempfile::TempDir::new().expect("workspace storage root");
            builder =
                builder.with_workspace_service(Arc::new(crate::worktree::WorkspaceService::new(
                    Arc::new(crate::worktree::GixRepoOps::new()),
                    storage
                        .workspace_repository()
                        .expect("sqlite storage exposes a workspace repository"),
                    root.path(),
                )));
            workspace_root = Some(root);
        }
        let handle = LocalAgentHandle::from_config(Arc::new(builder.build()));
        if state.profiles {
            handle.set_profiles(Arc::new(StubProfiles));
        }
        Self {
            handle,
            _dir: dir,
            _workspace_root: workspace_root,
        }
    }

    /// Joins a LAN mesh with an access store, as the fixture of
    /// `crates/agent/tests/it/lan_mesh_capabilities.rs` does.
    #[cfg(feature = "remote")]
    pub(crate) async fn with_lan_mesh(self) -> (Self, querymt_remote::MeshRuntimeHandle) {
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
                identity_file: Some(self._dir.path().join("identity.key")),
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
        self.handle.set_mesh(runtime.as_mesh_handle().clone());
        (self, runtime)
    }

    /// The `querymt/capabilities` answer as a client reads it.
    pub(crate) async fn report(&self) -> serde_json::Value {
        let response = self
            .handle
            .ext_method(ExtRequest::new(
                "querymt/capabilities",
                Arc::from(serde_json::value::RawValue::from_string("{}".into()).unwrap()),
            ))
            .await
            .expect("capabilities");
        serde_json::from_str(response.0.get()).expect("capabilities json")
    }
}

/// The baseline file of a case.
pub(crate) fn baseline_path(build: &str, state: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(
            "../../openspec/changes/split-runtime-into-kernel-and-extensions/baseline/capabilities",
        )
        .join(format!("{build}-{state}.json"))
}

/// Writes the answer of one case. Run it with
/// `cargo nextest run -p querymt-agent-runtime --lib --features <set>
/// --run-ignored only -E 'test(/capabilities_baseline_tests::generate_/)'`
/// (tasks.md 1.4); only `#[ignore]` keeps other runs from writing.
fn write(build: &str, state: &str, report: &serde_json::Value) {
    let path = baseline_path(build, state);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut text = serde_json::to_string_pretty(report).unwrap();
    text.push('\n');
    std::fs::write(&path, text).unwrap();
}

fn names(report: &serde_json::Value, list: &str) -> Vec<String> {
    report[list]
        .as_array()
        .expect("list")
        .iter()
        .map(|name| name.as_str().expect("name").to_owned())
        .collect()
}

const WORKTREE_METHODS: [&str; 10] = [
    "create", "list", "status", "result", "publish", "merge", "handoff", "remove", "recover",
    "archive",
];

const PROFILE_METHODS: [&str; 3] = [
    "querymt/profiles",
    "querymt/session/setDelegateModel",
    "querymt/session/delegateModels",
];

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

    #[cfg(feature = "remote")]
    {
        let case = Case::new(State {
            workspace: false,
            profiles: false,
        })
        .await;
        let (case, mesh) = case.with_lan_mesh().await;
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

/// Covers agent-extensions / Mesh access methods follow the access store.
#[cfg(feature = "remote")]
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
    let case = Case::new(State {
        workspace: false,
        profiles: false,
    })
    .await;
    let report = case.report().await;
    let methods = names(&report, "methods");
    assert!(ACCESS.iter().all(|a| !methods.iter().any(|m| m == a)));
    assert!(
        !names(&report, "notifications")
            .iter()
            .any(|n| n == "querymt/mesh/peerAccessChanged")
    );
    assert!(report.get("mesh_access_version").is_none());

    let (case, mesh) = case.with_lan_mesh().await;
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

/// The parameters `listed_method_is_served` calls a method with. They are
/// valid for the method (they parse into its parameter type) and cannot do
/// harm: ids that name nothing, empty provider names, no network. `None`
/// means the table has no entry, which fails the test for a listed method.
fn fixture_params(method: &str) -> Option<&'static str> {
    const SESSION: &str = r#"{"session_id":"no-such-session"}"#;
    Some(match method {
        "querymt/capabilities"
        | "querymt/models"
        | "querymt/refreshModels"
        | "querymt/updatePlugins"
        | "querymt/auth/status"
        | "querymt/auth/account"
        | "querymt/agents/list"
        | "querymt/profiles"
        | "querymt/mesh/status"
        | "querymt/mesh/nodes"
        | "querymt/mesh/listInvites"
        | "querymt/schedules/list"
        | "querymt/elicitation/listPendingSessions" => "{}",
        "querymt/modelInfo" => r#"{"models":[]}"#,
        "querymt/recipes/preview" => r#"{"reference":"no-such-recipe"}"#,
        "querymt/recipes/add" => r#"{"reference":"no-such-recipe","digest":"sha256:0"}"#,
        "querymt/recipes/trustProvider" => r#"{"artifact":"no-such-artifact"}"#,
        "querymt/recipes/get"
        | "querymt/recipes/remove"
        | "querymt/recipes/download"
        | "querymt/recipes/cancelDownload" => r#"{"id":"no-such-recipe"}"#,
        "querymt/auth/start" | "querymt/auth/logout" | "querymt/auth/clearApiToken" => {
            r#"{"provider":""}"#
        }
        "querymt/auth/complete" => r#"{"flow_id":"no-such-flow","response":""}"#,
        "querymt/auth/setApiToken" => r#"{"provider":"","api_key":""}"#,
        "querymt/auth/setMethod" => r#"{"provider":"","method":""}"#,
        "querymt/schedules/create" => {
            r#"{"session_id":"no-such-session","prompt":"p","trigger":{"type":"interval","seconds":60}}"#
        }
        "querymt/schedules/get"
        | "querymt/schedules/pause"
        | "querymt/schedules/resume"
        | "querymt/schedules/trigger"
        | "querymt/schedules/delete" => r#"{"schedule_public_id":"no-such-schedule"}"#,
        "querymt/elicitation/attachSession" => r#"{"session_id":"no-such-session"}"#,
        "querymt/agents/add" => {
            r#"{"agent":{"kind":"local","id":"no-such-agent","provider":"mock","model":"mock"}}"#
        }
        "querymt/agents/remove" => r#"{"id":"no-such-agent"}"#,
        "querymt/profile/agents" | "querymt/profile/setActive" => {
            r#"{"profile_id":"no-such-profile"}"#
        }
        "querymt/session/setDelegateModel" => {
            r#"{"session_id":"no-such-session","agent_id":"a","model_id":null}"#
        }
        "querymt/session/setLifecycle" => r#"{"session_id":"no-such-session","resolved":true}"#,
        "querymt/session/setPinned" => r#"{"session_id":"no-such-session","pinned":true}"#,
        "querymt/session/setTitle" => r#"{"sessionId":"no-such-session","title":"t"}"#,
        "querymt/session/steer" | "querymt/session/queue" => {
            r#"{"session_id":"no-such-session","prompt":[{"type":"text","text":"p"}]}"#
        }
        "querymt/session/discardQueuedInput" => {
            r#"{"session_id":"no-such-session","input_id":"no-such-input"}"#
        }
        "querymt/session/undo" => r#"{"session_id":"no-such-session","message_id":"m"}"#,
        "querymt/session/history" => r#"{"sessionId":"no-such-session","before":"0"}"#,
        "querymt/session/lookup" => r#"{"sessionIds":["no-such-session"]}"#,
        "querymt/session/toolContent" => {
            r#"{"sessionId":"no-such-session","toolCallId":"t","part":"result"}"#
        }
        "querymt/session/runtimeState"
        | "querymt/session/tools"
        | "querymt/session/redo"
        | "querymt/session/undoStack"
        | "querymt/session/getLifecycle"
        | "querymt/session/delegateModels" => SESSION,
        "querymt/remote/attachSession" | "querymt/remote/dismissSession" => {
            r#"{"node_id":"no-such-node","session_id":"no-such-session"}"#
        }
        "querymt/remote/sessions" => r#"{"node_id":"no-such-node"}"#,
        "querymt/remote/createSession" => r#"{"node_id":"no-such-node"}"#,
        "querymt/mesh/join" | "querymt/mesh/inspectInvite" => r#"{"invite":""}"#,
        "querymt/mesh/createInvite" => r#"{"label":"fixture"}"#,
        "querymt/mesh/revokeInvite" => r#"{"invite_id":"no-such-invite"}"#,
        "querymt/mesh/leave" => r#"{"mesh_id":"no-such-mesh"}"#,
        "querymt/mesh/providerAccountUsage" => {
            r#"{"node_id":"no-such-node","provider_id":"p","model_id":"m"}"#
        }
        "querymt/mesh/getPeerAccess" => {
            r#"{"version":1,"peer_id":"12D3KooWQDD3JakKFzkvAncKFoNPjkKD1DMsTiMYwwJDPui63p5h"}"#
        }
        "querymt/mesh/setPeerAccess" => {
            r#"{"version":1,"peer_id":"12D3KooWQDD3JakKFzkvAncKFoNPjkKD1DMsTiMYwwJDPui63p5h","expected_revision":"00000000-0000-0000-0000-000000000000","grant":{"mode":"none"}}"#
        }
        "querymt/mesh/clearPeerAccess" => {
            r#"{"version":1,"peer_id":"12D3KooWQDD3JakKFzkvAncKFoNPjkKD1DMsTiMYwwJDPui63p5h","expected_revision":"00000000-0000-0000-0000-000000000000"}"#
        }
        "querymt/mesh/setPeerQuota" => {
            r#"{"version":1,"peer_id":"12D3KooWQDD3JakKFzkvAncKFoNPjkKD1DMsTiMYwwJDPui63p5h","expected_revision":"00000000-0000-0000-0000-000000000000","scope":{"provider_id":"p"},"operation":"update","limit":{"kind":"unlimited"}}"#
        }
        "querymt/mesh/resetPeerQuota" => {
            r#"{"version":1,"peer_id":"12D3KooWQDD3JakKFzkvAncKFoNPjkKD1DMsTiMYwwJDPui63p5h","expected_revision":"00000000-0000-0000-0000-000000000000","scope":{"provider_id":"p"}}"#
        }
        "querymt/worktree/create" => r#"{"cwd":"/no/such/directory"}"#,
        "querymt/worktree/status" | "querymt/worktree/result" => {
            r#"{"workspace_id":"no-such-workspace"}"#
        }
        name if name.starts_with("querymt/worktree/") => SESSION,
        _ => return None,
    })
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
    #[cfg(feature = "remote")]
    let (case, mesh) = case.with_lan_mesh().await;

    let mut listed = case.handle.listed_extension_methods();
    // A floor against an empty router: 55 without the mesh feature since the
    // seven schedule methods left with the scheduler package (task 3.11).
    assert!(listed.len() > 50, "{} methods listed", listed.len());
    // Leaving the mesh goes last: the other methods are asked while it is up.
    listed.sort_by_key(|name| *name == "querymt/mesh/leave");
    let empty = querymt_agent_core::type_map::TypeMap::new();
    for name in listed {
        let params = fixture_params(name)
            .unwrap_or_else(|| panic!("listed method {name} has no entry in fixture_params"));
        let raw = serde_json::value::RawValue::from_string(params.to_owned())
            .unwrap_or_else(|e| panic!("{name}: fixture is not JSON: {e}"));
        let before = case.handle.extension_handler_calls(name);
        let answer = case.handle.call_extension_method(name, &raw, &empty).await;
        if let Err(error) = &answer {
            assert_ne!(
                error.code,
                crate::acp::protocol::Error::method_not_found().code,
                "{name} answered method-not-found"
            );
        }
        let after = case.handle.extension_handler_calls(name);
        assert_eq!(
            after,
            before + 1,
            "the handler of {name} was not reached (answer: {answer:?})"
        );
    }

    #[cfg(feature = "remote")]
    mesh.as_mesh_handle().shutdown().await;
}

/// Covers agent-extensions / Report is otherwise unchanged. The report of
/// `state_name` in build `build` ("a": mesh feature, no mesh running; "b":
/// mesh feature with a LAN mesh and an access store; "c": no mesh feature)
/// against `baseline/capabilities/<build>-<state_name>.json`.
///
/// Every field but the two lists is equal. The lists are compared as sets
/// (the report lists in registration order since task 3.4) and differ only
/// as the spec accepts: the eight worktree methods that were served and not
/// listed (with a workspace service), `querymt/updatePlugins` (with the
/// plugin loaders), and, in build "c", the `querymt/mesh/` notifications that
/// a build without the mesh feature does not list (task 3.6).
/// The scheduler is not part of the kernel's composition (task 3.11): what it
/// contributes, the `querymt/schedules/*` methods and notification and its two
/// flags, leaves the baseline this test compares the kernel's report with. The
/// scheduler package's extension is checked with the whole composition in
/// `crates/agent` (`capabilities_list_the_scheduler`).
fn drop_scheduler_items(baseline: &mut serde_json::Value) {
    for list in ["methods", "notifications"] {
        if let Some(items) = baseline.get_mut(list).and_then(|v| v.as_array_mut()) {
            items.retain(|item| {
                !item
                    .as_str()
                    .is_some_and(|name| name.starts_with("querymt/schedules/"))
            });
        }
    }
    if let Some(features) = baseline.get_mut("features").and_then(|v| v.as_object_mut()) {
        features.insert("schedules".into(), false.into());
        features.insert("remote_schedules".into(), false.into());
    }
}

async fn assert_report_is_otherwise_unchanged(build: &str, state_name: &str) {
    use std::collections::BTreeSet;
    let state = State::ALL
        .iter()
        .find(|(name, _)| *name == state_name)
        .expect("state")
        .1;
    let case = Case::new(state).await;
    #[cfg(feature = "remote")]
    let (case, mesh) = if build == "b" {
        let (case, mesh) = case.with_lan_mesh().await;
        (case, Some(mesh))
    } else {
        (case, None)
    };
    let mut report = case.report().await;
    #[cfg(feature = "remote")]
    if let Some(mesh) = mesh {
        mesh.as_mesh_handle().shutdown().await;
    }

    let path = baseline_path(build, state_name);
    let mut baseline: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("baseline file"))
            .expect("baseline json");
    let label = format!("{build}-{state_name}");
    drop_scheduler_items(&mut baseline);

    let mut accepted_methods: BTreeSet<String> = BTreeSet::new();
    if state.workspace {
        accepted_methods.extend(
            WORKTREE_METHODS
                .iter()
                .filter(|m| !matches!(**m, "handoff" | "merge"))
                .map(|m| format!("querymt/worktree/{m}")),
        );
    }
    if cfg!(feature = "plugin-loaders") {
        accepted_methods.insert("querymt/updatePlugins".to_owned());
    }

    for list in ["methods", "notifications"] {
        let listed = names(&report, list);
        let now: BTreeSet<String> = listed.iter().cloned().collect();
        assert_eq!(now.len(), listed.len(), "{label} {list} lists a name twice");
        let before: BTreeSet<String> = names(&baseline, list).into_iter().collect();
        let removed: Vec<_> = before
            .difference(&now)
            .filter(|name| {
                !(build == "c" && list == "notifications" && name.starts_with("querymt/mesh/"))
            })
            .collect();
        assert!(removed.is_empty(), "{label} {list} lost {removed:?}");
        let added: Vec<_> = now
            .difference(&before)
            .filter(|name| list == "methods" && accepted_methods.contains(*name))
            .collect();
        let unexpected: Vec<_> = now
            .difference(&before)
            .filter(|name| !added.contains(name))
            .collect();
        assert!(
            unexpected.is_empty(),
            "{label} {list} gained {unexpected:?}"
        );
        if list == "methods" {
            // Everything that is accepted is also listed: the differences
            // are the whole set, not a subset of it.
            let missing: Vec<_> = accepted_methods.difference(&now).collect();
            assert!(missing.is_empty(), "{label} does not list {missing:?}");
        }
    }

    for value in [&mut report, &mut baseline] {
        let object = value.as_object_mut().expect("report object");
        object.remove("methods");
        object.remove("notifications");
    }
    assert_eq!(report, baseline, "{label}");
}

/// Covers agent-extensions / Mesh method while no mesh is running: the answer
/// of `querymt/mesh/nodes` is the text the code before task 3.1 gave
/// (recorded on 2026-12-11 from `37cca0586`, the tree before group 3, with the
/// same fixture: no mesh, `RUNTIME_FEATURES`).
#[cfg(feature = "remote")]
#[tokio::test]
async fn mesh_method_while_no_mesh_is_running() {
    let case = Case::new(State {
        workspace: false,
        profiles: false,
    })
    .await;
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

/// Covers agent-extensions / Mesh method in a build without the mesh feature:
/// every `querymt/mesh/` and `querymt/remote/` method answers method-not-found,
/// with parameters that fit the method and with parameters that do not, and
/// none is listed.
#[cfg(not(feature = "remote"))]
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
#[cfg(not(feature = "remote"))]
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

golden!("a", feature = "remote",
    report_is_otherwise_unchanged_a_plain => "plain",
    report_is_otherwise_unchanged_a_workspace => "workspace",
    report_is_otherwise_unchanged_a_profiles => "profiles",
    report_is_otherwise_unchanged_a_workspace_profiles => "workspace-profiles",
);
golden!("b", feature = "remote",
    report_is_otherwise_unchanged_b_plain => "plain",
    report_is_otherwise_unchanged_b_workspace => "workspace",
    report_is_otherwise_unchanged_b_profiles => "profiles",
    report_is_otherwise_unchanged_b_workspace_profiles => "workspace-profiles",
);
golden!("c", not(feature = "remote"),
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
                #[cfg(feature = "remote")]
                let (case, mesh) = if $build == "b" {
                    let (case, mesh) = case.with_lan_mesh().await;
                    (case, Some(mesh))
                } else {
                    (case, None)
                };
                let report = case.report().await;
                write($build, $state, &report);
                #[cfg(feature = "remote")]
                if let Some(mesh) = mesh {
                    mesh.as_mesh_handle().shutdown().await;
                }
            }
        )+
    };
}

generators!("a", feature = "remote",
    generate_a_plain => "plain",
    generate_a_workspace => "workspace",
    generate_a_profiles => "profiles",
    generate_a_workspace_profiles => "workspace-profiles",
);
generators!("b", feature = "remote",
    generate_b_plain => "plain",
    generate_b_workspace => "workspace",
    generate_b_profiles => "profiles",
    generate_b_workspace_profiles => "workspace-profiles",
);
generators!("c", not(feature = "remote"),
    generate_c_plain => "plain",
    generate_c_workspace => "workspace",
    generate_c_profiles => "profiles",
    generate_c_workspace_profiles => "workspace-profiles",
);
