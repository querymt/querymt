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

/// Stop-gap until the golden test of task 3.5 (`report_is_otherwise_unchanged`):
/// since task 3.4 the report is built from the router and the extensions'
/// `report` contributions, so `router_lists_what_the_report_lists` compares
/// nothing any more. In the four states without a running mesh of this
/// build (`a` with the mesh feature, `c` without), every field but the two
/// lists equals the baseline of task 1.4, and the lists differ, as sets, only
/// by the differences 3.5 accepts: the eight worktree methods (with a
/// workspace service) and `querymt/updatePlugins` (with the plugin loaders).
/// Remove it when 3.5 lands.
#[tokio::test]
async fn report_differs_from_the_baseline_only_as_accepted() {
    use std::collections::BTreeSet;
    let build = if cfg!(feature = "remote") { "a" } else { "c" };
    for (state_name, state) in State::ALL {
        let case = Case::new(state).await;
        let mut report = case.report().await;
        let path = baseline_path(build, state_name);
        let mut baseline: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("baseline file"))
                .expect("baseline json");

        let mut accepted: BTreeSet<String> = BTreeSet::new();
        if state.workspace {
            accepted.extend(
                WORKTREE_METHODS
                    .iter()
                    .filter(|m| !matches!(**m, "handoff" | "merge"))
                    .map(|m| format!("querymt/worktree/{m}")),
            );
        }
        if cfg!(feature = "plugin-loaders") {
            accepted.insert("querymt/updatePlugins".to_owned());
        }

        for list in ["methods", "notifications"] {
            let now: BTreeSet<String> = names(&report, list).into_iter().collect();
            let before: BTreeSet<String> = names(&baseline, list).into_iter().collect();
            let removed: Vec<_> = before.difference(&now).collect();
            assert!(
                removed.is_empty(),
                "{build}-{state_name} {list} lost {removed:?}"
            );
            let added: Vec<_> = now
                .difference(&before)
                .filter(|name| list == "notifications" || !accepted.contains(*name))
                .collect();
            assert!(
                added.is_empty(),
                "{build}-{state_name} {list} gained {added:?}"
            );
        }

        for value in [&mut report, &mut baseline] {
            let object = value.as_object_mut().expect("report object");
            object.remove("methods");
            object.remove("notifications");
        }
        assert_eq!(report, baseline, "{build}-{state_name}");
    }
}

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
