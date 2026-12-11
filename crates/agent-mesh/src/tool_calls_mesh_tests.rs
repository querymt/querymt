//! Tool dispatch under a mesh peer's turn authority (task 6.6; the dispatch
//! is driven through `querymt_agent_runtime::agent::execution::harness`).

use std::sync::Arc;

use querymt_agent_runtime::AgentError;
use querymt_agent_runtime::agent::execution::harness::{Fixture, text};
use querymt_agent_runtime::extension::hook_stages::PreToolUseResult;
use querymt_agent_runtime::extension::scripted_stage_tests::Stages;
use querymt_agent_runtime::test_utils::mock_tool_call;
use querymt_agent_runtime::tools::ToolRegistry;
use querymt_remote::{
    NodeId,
    peer_access::{
        GrantStore, GrantStoreError, ModelSelection, PeerGrant, PeerGrantKey, PeerGrantState,
        ProviderGrant,
    },
};
use uuid::Uuid;

use crate::peer_turn::PeerTurn;

#[derive(Default)]
struct Store(parking_lot::Mutex<PeerGrantState>);

#[async_trait::async_trait]
impl GrantStore for Store {
    async fn grant(&self, _: &PeerGrantKey) -> Result<PeerGrantState, GrantStoreError> {
        Ok(self.0.lock().clone())
    }

    async fn replace_grant(
        &self,
        _: &PeerGrantKey,
        _: Uuid,
        _: PeerGrant,
    ) -> Result<PeerGrantState, GrantStoreError> {
        unreachable!("test changes the policy directly")
    }

    async fn managed_peers(&self, _: &NodeId) -> Result<Vec<NodeId>, GrantStoreError> {
        unreachable!("unused by tool dispatch")
    }
}

impl Store {
    fn set(&self, grant: PeerGrant) {
        *self.0.lock() = PeerGrantState {
            revision: Uuid::now_v7(),
            grant,
        };
    }
}

fn custom(shell: bool) -> PeerGrant {
    PeerGrant::Custom {
        sessions: true,
        filesystem: true,
        shell,
        providers: vec![ProviderGrant {
            provider_id: "mock".into(),
            models: ModelSelection::All,
        }],
    }
}

fn is_mesh_access_denied(result: &Result<impl Sized, anyhow::Error>) -> bool {
    matches!(result, Err(error) if matches!(error.downcast_ref::<AgentError>(), Some(AgentError::MeshAccessDenied)))
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn custom_read_uses_confined_path_and_never_reaches_general_tools() {
    let fx = Fixture::new().await;
    let mut config = fx.config(Stages::none());
    let mut registry = ToolRegistry::new();
    registry.add(Arc::new(
        querymt_agent_runtime::tools::builtins::ReadTool::new(),
    ));
    config.tool_registry = Arc::new(registry);
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(
        workspace.path().join("visible.txt"),
        "first line\nsafe fixture\nlast line",
    )
    .unwrap();
    std::fs::write(workspace.path().join(".secret"), "must not read").unwrap();
    let mut exec = fx.harness(config).await;
    let store = Arc::new(Store::default());
    store.set(custom(false));
    exec.set_authority(PeerTurn::test_authority(custom(false), store.clone()));
    exec.confine_to(workspace.path().canonicalize().unwrap());
    let call = mock_tool_call(
        "read",
        "read_tool",
        r#"{"path":"visible.txt","offset":1.0,"limit":1.0}"#,
    );
    let result = exec.execute(&call).await.unwrap();
    assert!(!result.is_error, "{}", text(&result));
    assert!(text(&result).contains("safe fixture"));
    assert!(!text(&result).contains("first line") && !text(&result).contains("last line"));
    for (tool, args) in [
        ("read_tool", r#"{"path":".secret"}"#),
        ("read_tool", r#"{"path":"../visible.txt"}"#),
        ("read_tool", r#"{"path":"visible.txt","root":"/tmp"}"#),
    ] {
        let call = mock_tool_call("bad", tool, args);
        let result = exec.execute(&call).await.unwrap();
        assert!(result.is_error, "unexpected success for {tool}: {args}");
    }
    // A grant without the filesystem confines nothing: no read is offered.
    let no_files = PeerGrant::Custom {
        sessions: true,
        filesystem: false,
        shell: false,
        providers: vec![ProviderGrant {
            provider_id: "mock".into(),
            models: ModelSelection::All,
        }],
    };
    exec.set_authority(PeerTurn::test_authority(no_files, store.clone()));
    let result = exec.execute(&call).await.unwrap();
    assert!(result.is_error);
    exec.set_authority(PeerTurn::test_authority(custom(false), store.clone()));
    exec.set_tool_policy(querymt_agent_runtime::agent::core::ToolPolicy::ProviderOnly);
    let result = exec.execute(&call).await.unwrap();
    assert!(result.is_error);
}

#[cfg(unix)]
#[tokio::test]
async fn custom_shell_offer_and_dispatch_follow_pinned_and_live_grants() {
    use querymt_agent_runtime::tools::Tool as _;
    use querymt_agent_runtime::tools::builtins::ShellTool;

    let fx = Fixture::new().await;
    let mut config = fx.config(Stages::none());
    let mut registry = ToolRegistry::new();
    let shell = ShellTool::new();
    let shell_definition = shell.definition();
    registry.add(Arc::new(shell));
    registry.add(Arc::new(
        querymt_agent_runtime::tools::builtins::WriteFileTool::new(),
    ));
    config.tool_registry = Arc::new(registry);
    let store = Arc::new(Store::default());
    let mut exec = fx
        .harness_in(config, fx.agent._tempdir.path().to_path_buf())
        .await;
    exec.set_authority(PeerTurn::test_authority(custom(false), store.clone()));
    let call = mock_tool_call(
        "shell",
        "shell",
        r#"{"command":"printf 'mesh shell fixture' > shell-marker"}"#,
    );
    let marker = fx.agent._tempdir.path().join("shell-marker");

    // A wider live grant cannot upgrade an already admitted restricted turn.
    for live_shell in [false, true] {
        store.set(custom(live_shell));
        assert!(exec.offered_tools().await.is_empty());
        let result = exec.execute(&call).await.unwrap();
        assert!(result.is_error);
        assert!(text(&result).contains("not available to mesh-hosted turns"));
        assert!(!marker.exists());
    }

    exec.set_authority(PeerTurn::test_authority(custom(true), store.clone()));

    // The grant permits the builtin, but cannot override the host's tool policy.
    exec.deny_tool("shell");
    assert!(exec.offered_tools().await.is_empty());
    let result = exec.execute(&call).await.unwrap();
    assert!(result.is_error);
    assert!(!marker.exists());
    exec.clear_denied_tools();

    assert_eq!(exec.offered_tools().await, vec![shell_definition]);
    let result = exec.execute(&call).await.unwrap();
    assert!(!result.is_error, "{}", text(&result));
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        "mesh shell fixture"
    );
    std::fs::remove_file(&marker).unwrap();

    let prepared = exec.prepare(&call).await.unwrap();
    assert!(prepared.is_ready());
    store.set(custom(false));
    let result = exec.execute_prepared(&call, prepared).await;
    assert!(is_mesh_access_denied(&result));
    assert!(!marker.exists());
}

#[tokio::test]
async fn downgraded_full_peer_cannot_dispatch_prepared_tool_or_run_a_new_hook() {
    let fx = Fixture::new().await;
    let config = fx.config(fx.hooks(PreToolUseResult::default()));
    let store = Arc::new(Store::default());
    store.set(PeerGrant::Full);
    let mut exec = fx.harness(config).await;
    exec.set_authority(PeerTurn::test_authority(PeerGrant::Full, store.clone()));
    for name in ["route_delegation_to_peer", "use_remote_provider"] {
        let workflow = mock_tool_call("workflow", name, "{}");
        let prepared = exec.prepare(&workflow).await.unwrap();
        assert!(prepared.is_rejected());
    }
    assert!(
        fx.hook_inputs().is_empty(),
        "blocked tools cannot trigger hooks"
    );
    let call = mock_tool_call(
        "call-1",
        "rec_edit",
        r#"{"file_path":"a.rs","new_string":"y"}"#,
    );
    let prepared = exec.prepare(&call).await.unwrap();
    assert!(prepared.is_ready());
    assert_eq!(fx.hook_inputs().len(), 1);

    store.set(custom(true));
    let result = exec.execute_prepared(&call, prepared).await;
    assert!(is_mesh_access_denied(&result));
    let result = exec.prepare(&call).await;
    assert!(is_mesh_access_denied(&result));
    assert_eq!(fx.hook_inputs().len(), 1);
    assert!(fx.invoked().is_empty());
}
