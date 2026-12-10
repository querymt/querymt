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

/// The `when` predicates of the in-place registrations (task 3.1) list what
/// `get_capabilities` lists, in every state without a mesh. The two
/// elicitation-recovery methods are served by the transport until task 3.3.
#[tokio::test]
async fn router_lists_what_the_report_lists() {
    use crate::control::elicitation_recovery::{
        ELICITATION_RECOVERY_ATTACH_METHOD, ELICITATION_RECOVERY_LIST_PENDING_METHOD,
    };
    for (name, state) in State::ALL {
        let case = Case::new(state).await;
        let report = case.report().await;
        let mut reported: Vec<&str> = report["methods"]
            .as_array()
            .expect("methods")
            .iter()
            .map(|method| method.as_str().expect("method name"))
            .filter(|method| {
                ![
                    ELICITATION_RECOVERY_LIST_PENDING_METHOD,
                    ELICITATION_RECOVERY_ATTACH_METHOD,
                ]
                .contains(method)
            })
            .collect();
        let mut listed = case.handle.listed_extension_methods();
        reported.sort_unstable();
        listed.sort_unstable();
        assert_eq!(listed, reported, "{name}");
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
