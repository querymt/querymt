//! The worktree binding tests that run against the real placement provider:
//! moved verbatim from the kernel's `agent/session_materializer.rs` by task
//! 8.11 (deviations.md DEV-178, DEV-180). The module keeps its name, so the
//! tests are found by `test(/worktree_binding_tests::/)`. Only the paths and
//! the fixture's construction differ from the old module: the fixture installs
//! the worktree extension, which builds the provider with the constructor its
//! `install` uses.

use crate::WorktreeExtension;
use querymt::LLMParams;
use querymt_agent_kernel::acp::protocol::{
    ForkSessionRequest, LoadSessionRequest, McpServer, NewSessionRequest, ResumeSessionRequest,
    SessionId,
};
use querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder;
use querymt_agent_kernel::agent::core::ToolPolicy;
use querymt_agent_kernel::agent::session_materializer::{
    PreallocatedWorkspace, PreparedSession, PreparedSessionResult, SessionMaterializer,
};
use querymt_agent_kernel::agent::{AgentRuntime, KernelContext};
use querymt_agent_kernel::session::backend::StorageBackend;
use querymt_agent_kernel::session::provider::SessionProvider;
use querymt_agent_kernel::session::sqlite_storage::SqliteStorage;
use querymt_agent_kernel::session::store::SessionStore as _;
use querymt_agent_kernel::test_utils::{
    MockLlmProvider, SharedLlmProvider, TestProviderFactory, mock_plugin_registry,
};
use querymt_agent_services::tools::context::ToolContext as _;
use querymt_agent_services::worktree::test_support::{commit_files, init_repo, materialize};
use querymt_agent_services::worktree::{GixRepoOps, WorkspaceService};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

// The old module's `crate::` paths.
use querymt_agent_kernel as rt;

struct WorktreeFixture {
    materializer: SessionMaterializer,
    /// The configuration every materializer of the fixture runs over.
    config: Arc<KernelContext>,
    /// Installs the worktree extension, which provides the placement.
    _runtime: AgentRuntime,
    storage: Arc<SqliteStorage>,
    service: Arc<WorkspaceService>,
    repo: tempfile::TempDir,
    storage_root: tempfile::TempDir,
    /// Where the snapshot stores live, when the fixture has a backend.
    snapshot_base: tempfile::TempDir,
}

/// Registry wrapper failing the first N `attach_owner` calls to inject
/// an owner-binding failure after allocation has already succeeded.
/// Every other operation is forwarded verbatim.
struct FlakyOwnerBinding {
    inner: Arc<dyn querymt_agent_services::worktree::WorkspaceRepository>,
    remaining: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl querymt_agent_services::worktree::WorkspaceRepository for FlakyOwnerBinding {
    async fn insert_workspace(
        &self,
        record: querymt_agent_services::worktree::WorkspaceRecord,
    ) -> rt::session::error::SessionResult<querymt_agent_services::worktree::WorkspaceRecord> {
        self.inner.insert_workspace(record).await
    }

    async fn get_workspace(
        &self,
        id: &querymt_agent_services::worktree::WorkspaceId,
    ) -> rt::session::error::SessionResult<Option<querymt_agent_services::worktree::WorkspaceRecord>>
    {
        self.inner.get_workspace(id).await
    }

    async fn get_workspace_by_checkout(
        &self,
        checkout_path: &std::path::Path,
    ) -> rt::session::error::SessionResult<Option<querymt_agent_services::worktree::WorkspaceRecord>>
    {
        self.inner.get_workspace_by_checkout(checkout_path).await
    }

    async fn get_workspace_by_session(
        &self,
        session_id: &str,
    ) -> rt::session::error::SessionResult<Option<querymt_agent_services::worktree::WorkspaceRecord>>
    {
        self.inner.get_workspace_by_session(session_id).await
    }

    async fn list_workspaces(
        &self,
    ) -> rt::session::error::SessionResult<Vec<querymt_agent_services::worktree::WorkspaceRecord>>
    {
        self.inner.list_workspaces().await
    }

    async fn list_workspaces_by_repository(
        &self,
        common_dir: &std::path::Path,
    ) -> rt::session::error::SessionResult<Vec<querymt_agent_services::worktree::WorkspaceRecord>>
    {
        self.inner.list_workspaces_by_repository(common_dir).await
    }

    async fn list_workspaces_by_batch(
        &self,
        batch_id: &str,
    ) -> rt::session::error::SessionResult<Vec<querymt_agent_services::worktree::WorkspaceRecord>>
    {
        self.inner.list_workspaces_by_batch(batch_id).await
    }

    async fn update_workspace(
        &self,
        record: querymt_agent_services::worktree::WorkspaceRecord,
    ) -> rt::session::error::SessionResult<()> {
        self.inner.update_workspace(record).await
    }

    async fn transition_lifecycle(
        &self,
        id: &querymt_agent_services::worktree::WorkspaceId,
        from: querymt_agent_services::worktree::WorkspaceLifecycle,
        to: querymt_agent_services::worktree::WorkspaceLifecycle,
    ) -> rt::session::error::SessionResult<bool> {
        self.inner.transition_lifecycle(id, from, to).await
    }

    async fn attach_owner(
        &self,
        id: &querymt_agent_services::worktree::WorkspaceId,
        owner_session_id: &str,
    ) -> rt::session::error::SessionResult<querymt_agent_services::worktree::WorkspaceRecord> {
        let consumed = self
            .remaining
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |n| n.checked_sub(1),
            )
            .is_ok();
        if consumed {
            return Err(rt::session::error::SessionError::Other(
                "injected owner-binding failure".to_string(),
            ));
        }
        self.inner.attach_owner(id, owner_session_id).await
    }

    async fn detach_owner(
        &self,
        id: &querymt_agent_services::worktree::WorkspaceId,
    ) -> rt::session::error::SessionResult<querymt_agent_services::worktree::WorkspaceRecord> {
        self.inner.detach_owner(id).await
    }

    async fn transfer_owner(
        &self,
        id: &querymt_agent_services::worktree::WorkspaceId,
        from: &str,
        to: &str,
    ) -> rt::session::error::SessionResult<querymt_agent_services::worktree::WorkspaceRecord> {
        self.inner.transfer_owner(id, from, to).await
    }

    async fn revert_transfer(
        &self,
        id: &querymt_agent_services::worktree::WorkspaceId,
        previous: &str,
        successor: &str,
    ) -> rt::session::error::SessionResult<querymt_agent_services::worktree::WorkspaceRecord> {
        self.inner.revert_transfer(id, previous, successor).await
    }

    async fn transferred_to(
        &self,
        session_id: &str,
    ) -> rt::session::error::SessionResult<Option<String>> {
        self.inner.transferred_to(session_id).await
    }

    async fn bind_baseline(
        &self,
        id: &querymt_agent_services::worktree::WorkspaceId,
        baseline: &querymt_agent_services::worktree::Baseline,
    ) -> rt::session::error::SessionResult<()> {
        self.inner.bind_baseline(id, baseline).await
    }

    async fn record_provisioning_phase(
        &self,
        id: &querymt_agent_services::worktree::WorkspaceId,
        phase: querymt_agent_services::worktree::ProvisioningPhase,
    ) -> rt::session::error::SessionResult<bool> {
        self.inner.record_provisioning_phase(id, phase).await
    }

    async fn record_result(
        &self,
        id: &querymt_agent_services::worktree::WorkspaceId,
        provenance: &querymt_agent_services::worktree::ResultProvenance,
    ) -> rt::session::error::SessionResult<()> {
        self.inner.record_result(id, provenance).await
    }

    async fn list_results(
        &self,
        id: &querymt_agent_services::worktree::WorkspaceId,
    ) -> rt::session::error::SessionResult<Vec<querymt_agent_services::worktree::ResultProvenance>>
    {
        self.inner.list_results(id).await
    }
}

async fn worktree_fixture(configure_service: bool) -> WorktreeFixture {
    worktree_fixture_inner(configure_service, 0, false).await
}

/// Fixture whose agent has a git snapshot backend below `snapshot_base`.
async fn worktree_fixture_with_snapshots() -> WorktreeFixture {
    worktree_fixture_inner(true, 0, true).await
}

/// Fixture whose workspace service fails the first `owner_failures`
/// owner-binding attempts, injecting a crash/failure after allocation
/// but before the owner is published.
async fn worktree_fixture_with_flaky_owner(owner_failures: usize) -> WorktreeFixture {
    worktree_fixture_inner(true, owner_failures, false).await
}

async fn worktree_fixture_inner(
    configure_service: bool,
    owner_failures: usize,
    with_snapshots: bool,
) -> WorktreeFixture {
    let storage_root = tempfile::TempDir::new().unwrap();
    let storage = Arc::new(
        SqliteStorage::connect(":memory:".into())
            .await
            .expect("create sqlite storage")
            .with_run_lease_root(storage_root.path().join("run-leases")),
    );
    let provider_inner = Arc::new(Mutex::new(MockLlmProvider::new()));
    let shared = SharedLlmProvider {
        inner: provider_inner,
        tools: vec![].into_boxed_slice(),
    };
    let factory = Arc::new(TestProviderFactory::new(shared));
    let (plugin_registry, _plugin_dir) = mock_plugin_registry(factory).expect("registry");
    let provider = Arc::new(SessionProvider::new(
        Arc::new(plugin_registry),
        storage.clone(),
        LLMParams::new().provider("mock").model("mock-model"),
    ));

    let repo = init_repo();
    commit_files(repo.path(), "initial", &[("README.md", "hello\n")]);
    materialize(repo.path(), &[("README.md", "hello\n")]);

    let registry: Arc<dyn querymt_agent_services::worktree::WorkspaceRepository> =
        if owner_failures > 0 {
            Arc::new(FlakyOwnerBinding {
                inner: storage
                    .workspace_repository()
                    .expect("sqlite storage exposes a workspace repository"),
                remaining: std::sync::atomic::AtomicUsize::new(owner_failures),
            })
        } else {
            storage
                .workspace_repository()
                .expect("sqlite storage exposes a workspace repository")
        };
    let service = Arc::new(WorkspaceService::new(
        Arc::new(GixRepoOps::new()),
        registry,
        storage_root.path(),
    ));
    let mut builder =
        AgentConfigBuilder::from_provider(storage.clone(), provider, storage.event_journal())
            .with_tool_policy(ToolPolicy::ProviderOnly);
    let snapshot_base = tempfile::TempDir::new().unwrap();
    if with_snapshots {
        builder = builder.with_snapshot_backend(Arc::new(
            querymt_agent_services::snapshot::GitSnapshotBackend::new()
                .with_snapshot_base(snapshot_base.path()),
        ));
    }
    let config = Arc::new(builder.build());
    let runtime = AgentRuntime::from_config_with(
        config.clone(),
        vec![WorktreeExtension::factory(
            configure_service.then(|| service.clone()),
        )],
    );
    let materializer = SessionMaterializer::new(config.clone());
    WorktreeFixture {
        materializer,
        config,
        _runtime: runtime,
        storage,
        service,
        repo,
        storage_root,
        snapshot_base,
    }
}

fn worktree_meta(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    let mut meta = serde_json::Map::new();
    meta.insert(
        "querymt".to_string(),
        serde_json::Value::Object(serde_json::Map::from_iter([(
            querymt_agent_services::worktree::SESSION_WORKSPACE_META_KEY.to_string(),
            value,
        )])),
    );
    meta
}

fn isolation_meta() -> serde_json::Map<String, serde_json::Value> {
    worktree_meta(serde_json::json!({ "execution": "worktree" }))
}

#[tokio::test]
async fn isolated_new_session_binds_the_worktree_cwd_and_persists_the_association() {
    let fx = worktree_fixture(true).await;
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta());
    let prepared = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("isolated session prepares");

    // The bound execution cwd lives under durable storage, not the source.
    let bound = prepared.cwd.clone().expect("bound cwd");
    assert!(
        bound.starts_with(fx.storage_root.path()),
        "bound cwd {bound:?} must live under the durable storage root"
    );
    assert_eq!(prepared.runtime.cwd.as_deref(), Some(bound.as_path()));

    // The association is persisted with this session as its owner.
    let record = fx
        .storage
        .workspace_repository()
        .unwrap()
        .get_workspace_by_session(&prepared.session_id)
        .await
        .expect("registry readable")
        .expect("workspace association persisted");
    assert_eq!(record.session_cwd(), bound);
    assert_eq!(
        record.ownership.owner_session_id.as_deref(),
        Some(prepared.session_id.as_str())
    );

    // The checkout-scoped mutation gate is installed on the runtime.
    assert!(prepared.runtime.mutation_gate.get().is_some());
}

/// DEV-18: the placement of a new session carries the allocation lease, so a
/// collection cannot take the unowned checkout before the actor holds its own.
#[tokio::test]
async fn place_new_holds_the_allocation_lease() {
    use querymt_agent_kernel::extension::{NewSession, SessionPlacement as _};
    use querymt_agent_services::worktree::gate::CheckoutActivityLease;

    let fx = worktree_fixture(true).await;
    let placement = crate::placement::WorktreePlacement::new(fx.service.clone(), &fx.config);
    let meta = isolation_meta();
    let placed = placement
        .place_new(NewSession::new(Some(fx.repo.path()), Some(&meta)))
        .await
        .expect("placement succeeds")
        .expect("isolation places a workspace");
    let checkout = fx
        .service
        .registry()
        .list_workspaces()
        .await
        .expect("registry readable")
        .pop()
        .expect("one workspace allocated")
        .checkout_path;

    assert!(
        CheckoutActivityLease::acquire(fx.storage_root.path(), &checkout, true).is_err(),
        "the returned placement must hold the checkout"
    );
    drop(placed);
    assert!(CheckoutActivityLease::acquire(fx.storage_root.path(), &checkout, true).is_ok());
}

#[tokio::test]
async fn isolated_new_session_can_include_current_working_tree_changes() {
    let fx = worktree_fixture(true).await;
    // Dirty the source: a tracked edit plus a non-ignored untracked file.
    std::fs::write(fx.repo.path().join("README.md"), "dirty\n").unwrap();
    std::fs::write(fx.repo.path().join("notes.txt"), "untracked\n").unwrap();

    let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(worktree_meta(
        serde_json::json!({
            "execution": "worktree",
            "includeLocalChanges": true,
        }),
    ));
    let prepared = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("isolated session prepares");

    let bound = prepared.cwd.expect("bound cwd");
    assert_eq!(
        std::fs::read_to_string(bound.join("README.md")).unwrap(),
        "dirty\n",
        "tracked working contents must be included"
    );
    assert_eq!(
        std::fs::read_to_string(bound.join("notes.txt")).unwrap(),
        "untracked\n",
        "non-ignored untracked files must be included"
    );
    // The source checkout keeps its own dirty state untouched.
    assert_eq!(
        std::fs::read_to_string(fx.repo.path().join("README.md")).unwrap(),
        "dirty\n"
    );
}

#[tokio::test]
async fn load_uses_the_persisted_binding_and_rejects_conflicting_cwd() {
    let fx = worktree_fixture(true).await;
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta());
    let prepared = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("isolated session prepares");
    let session_id = prepared.session_id.clone();
    let bound = prepared.cwd.clone().expect("bound cwd");

    // Loading without a cwd resolves the persisted bound path. The
    // prepared session is dropped before the next request: load/resume
    // single-flight holds the per-session guard until the PreparedSession
    // is dropped, and this test never registers it.
    let reloaded_cwd = {
        let load = LoadSessionRequest::new(SessionId::from(session_id.clone()), PathBuf::new());
        match fx
            .materializer
            .prepare_load_session(load, None)
            .await
            .unwrap()
        {
            PreparedSessionResult::Prepared(p) => p,
            PreparedSessionResult::AlreadyRegistered(_) => {
                panic!("session was never registered")
            }
        }
        .cwd
        .expect("bound cwd")
    };
    assert_eq!(reloaded_cwd, bound);

    // A conflicting cwd request fails closed.
    let conflicting = LoadSessionRequest::new(
        SessionId::from(session_id.clone()),
        fx.repo.path().to_path_buf(),
    );
    let err = match fx
        .materializer
        .prepare_load_session(conflicting, None)
        .await
    {
        Err(err) => err,
        Ok(_) => panic!("conflicting cwd must fail closed"),
    };
    assert!(
        format!("{err:?}").contains("conflicting cwd"),
        "diagnostic: {err:?}"
    );
}

#[tokio::test]
async fn resume_uses_the_persisted_binding_and_rejects_conflicting_cwd() {
    let fx = worktree_fixture(true).await;
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta());
    let prepared = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("isolated session prepares");
    let session_id = prepared.session_id.clone();
    let bound = prepared.cwd.clone().expect("bound cwd");

    // Resume with the bound path succeeds and keeps the bound cwd. The
    // prepared session is dropped before the next request so the
    // single-flight guard does not block it.
    {
        let resume = ResumeSessionRequest::new(SessionId::from(session_id.clone()), bound.clone());
        let resumed = match fx
            .materializer
            .prepare_resume_session(resume, None)
            .await
            .unwrap()
        {
            PreparedSessionResult::Prepared(p) => p,
            PreparedSessionResult::AlreadyRegistered(_) => {
                panic!("session was never registered")
            }
        };
        assert_eq!(resumed.cwd.as_deref(), Some(bound.as_path()));
        assert!(resumed.runtime.mutation_gate.get().is_some());
    }

    // Resume with the original source cwd is rejected.
    let conflicting = ResumeSessionRequest::new(
        SessionId::from(session_id.clone()),
        fx.repo.path().to_path_buf(),
    );
    let err = match fx
        .materializer
        .prepare_resume_session(conflicting, None)
        .await
    {
        Err(err) => err,
        Ok(_) => panic!("conflicting cwd must fail closed"),
    };
    assert!(
        format!("{err:?}").contains("conflicting cwd"),
        "diagnostic: {err:?}"
    );
}

#[tokio::test]
async fn missing_checkout_fails_closed_on_load_and_resume() {
    let fx = worktree_fixture(true).await;
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta());
    let prepared = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("isolated session prepares");
    let session_id = prepared.session_id.clone();

    let record = fx
        .storage
        .workspace_repository()
        .unwrap()
        .get_workspace_by_session(&session_id)
        .await
        .unwrap()
        .expect("workspace persisted");
    // Simulate external deletion of the checkout.
    std::fs::remove_dir_all(&record.checkout_path).unwrap();

    let load = LoadSessionRequest::new(SessionId::from(session_id.clone()), PathBuf::new());
    let err = match fx.materializer.prepare_load_session(load, None).await {
        Err(err) => err,
        Ok(_) => panic!("missing checkout must fail closed"),
    };
    assert!(
        format!("{err:?}").contains("missing"),
        "diagnostic: {err:?}"
    );

    // The lifecycle now durably records the missing checkout, so resume
    // also refuses attachment instead of falling back.
    let resume = ResumeSessionRequest::new(SessionId::from(session_id.clone()), PathBuf::new());
    let err = match fx.materializer.prepare_resume_session(resume, None).await {
        Err(err) => err,
        Ok(_) => panic!("missing checkout must fail closed"),
    };
    assert!(
        format!("{err:?}").contains("cannot be attached"),
        "diagnostic: {err:?}"
    );
}

#[tokio::test]
async fn local_requests_preserve_existing_behavior() {
    let fx = worktree_fixture(true).await;

    // No workspace meta at all.
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf());
    let prepared = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("local session prepares");
    assert!(prepared.runtime.mutation_gate.get().is_some());
    assert_eq!(prepared.runtime.managed_checkout.get(), Some(&false));
    let association = fx
        .storage
        .workspace_repository()
        .unwrap()
        .get_workspace_by_session(&prepared.session_id)
        .await
        .unwrap();
    assert!(association.is_none(), "local sessions stay unassociated");

    // Explicit local execution meta.
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf())
        .meta(worktree_meta(serde_json::json!({ "execution": "local" })));
    let prepared = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("local session prepares");
    assert!(prepared.runtime.mutation_gate.get().is_some());
    assert_eq!(prepared.runtime.managed_checkout.get(), Some(&false));
}

#[tokio::test]
async fn local_creation_cannot_attach_to_owned_managed_checkout() {
    let fx = worktree_fixture(true).await;
    let owner = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta()),
        )
        .await
        .unwrap();
    let cwd = owner.cwd.clone().unwrap();
    assert!(
        fx.materializer
            .prepare_new_session(NewSessionRequest::new(cwd.clone()))
            .await
            .is_err()
    );
    std::fs::create_dir(cwd.join("sub")).unwrap();
    assert!(
        fx.materializer
            .prepare_new_session(NewSessionRequest::new(cwd.join("sub")))
            .await
            .is_err()
    );
}

/// Shared (non-isolated) delegation nests: P -> C -> D all run in P's
/// managed checkout. D's direct parent C is not the workspace owner, but
/// C is a shared descendant of the owner, so D may attach. A session
/// with no parent chain to the owner is still rejected.
#[tokio::test]
async fn nested_shared_delegation_attaches_through_the_owner_chain() {
    let fx = worktree_fixture(true).await;
    let owner = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta()),
        )
        .await
        .unwrap();
    let cwd = owner.cwd.clone().unwrap();
    let parent_meta = |parent: &str| {
        let mut meta = serde_json::Map::new();
        meta.insert("parent_session_id".into(), parent.to_string().into());
        meta
    };

    let child = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(cwd.clone()).meta(parent_meta(&owner.session_id)),
        )
        .await
        .expect("direct shared child attaches");
    let grandchild = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(cwd.clone()).meta(parent_meta(&child.session_id)),
        )
        .await
        .expect("nested shared grandchild attaches through its parent chain");
    assert_eq!(grandchild.cwd.as_deref(), Some(cwd.as_path()));

    // A parent that is unrelated to the owner chain stays rejected.
    let stranger = fx
        .materializer
        .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
        .await
        .unwrap();
    assert!(
        fx.materializer
            .prepare_new_session(
                NewSessionRequest::new(cwd).meta(parent_meta(&stranger.session_id)),
            )
            .await
            .is_err(),
        "a non-descendant parent cannot attach to the managed checkout"
    );
}

/// An isolated session whose MCP server is pinned to the *original*
/// checkout would silently operate on the wrong files, so startup is
/// rejected. The workspace was already allocated and bound, so it must
/// not stay Ready and owned by a session that never started: it is
/// released as Failed (resources retained) with a diagnostic.
/// A shared child owns no workspace binding but executes inside the
/// owner's managed checkout. Its MCP integrations must be validated
/// against that checkout exactly like the owner's: a server pinned to
/// the original project must be rejected, at any nesting depth.
#[tokio::test]
async fn shared_children_validate_mcp_roots_inside_managed_checkouts() {
    let fx = worktree_fixture(true).await;
    let owner = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta()),
        )
        .await
        .unwrap();
    let cwd = owner.cwd.clone().unwrap();
    let parent_meta = |parent: &str| {
        let mut meta = serde_json::Map::new();
        meta.insert("parent_session_id".into(), parent.to_string().into());
        meta
    };
    let pinned = || {
        McpServer::Stdio(
            rt::acp::protocol::McpServerStdio::new("pinned", "/bin/false")
                .args(vec![fx.repo.path().display().to_string()]),
        )
    };

    // Direct shared child with a fixed-root integration: rejected.
    let err = match fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(cwd.clone())
                .meta(parent_meta(&owner.session_id))
                .mcp_servers(vec![pinned()]),
        )
        .await
    {
        Err(err) => err,
        Ok(_) => panic!("a shared child must not start a root pinned to the source checkout"),
    };
    assert!(
        format!("{err:?}").contains("different checkout"),
        "expected a root-mismatch diagnostic, got: {err:?}"
    );

    // Nested shared descendant: same rule through the ancestry chain.
    let child = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(cwd.clone()).meta(parent_meta(&owner.session_id)),
        )
        .await
        .expect("an unpinned shared child attaches");
    let nested_err = match fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(cwd.clone())
                .meta(parent_meta(&child.session_id))
                .mcp_servers(vec![pinned()]),
        )
        .await
    {
        Err(err) => err,
        Ok(_) => panic!("a nested shared child must be validated too"),
    };
    assert!(
        format!("{nested_err:?}").contains("different checkout"),
        "{nested_err:?}"
    );

    // The owner's workspace is untouched by a rejected shared child.
    let records = fx
        .storage
        .workspace_repository()
        .unwrap()
        .list_workspaces()
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].lifecycle,
        querymt_agent_services::worktree::WorkspaceLifecycle::Ready
    );
}

/// A `session/new` whose `mcpServers` is rejected up front: an invalid
/// params error naming `needle`, and no session row.
#[tokio::test]
async fn mcp_root_mismatch_rejects_startup_and_releases_the_workspace() {
    let fx = worktree_fixture(true).await;
    let pinned = McpServer::Stdio(
        rt::acp::protocol::McpServerStdio::new("pinned", "/bin/false")
            .args(vec![fx.repo.path().display().to_string()]),
    );
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf())
        .meta(isolation_meta())
        .mcp_servers(vec![pinned]);
    let sessions_before = fx.storage.list_sessions().await.unwrap().len();
    let err = match fx.materializer.prepare_new_session(req).await {
        Err(err) => err,
        Ok(_) => panic!("a root pinned to another checkout must be rejected"),
    };
    assert!(
        format!("{err:?}").contains("different checkout"),
        "expected a root-mismatch diagnostic, got: {err:?}"
    );
    assert_eq!(
        fx.storage.list_sessions().await.unwrap().len(),
        sessions_before,
        "a rejected MCP server list must not leave a session behind"
    );

    let records = fx
        .storage
        .workspace_repository()
        .unwrap()
        .list_workspaces()
        .await
        .unwrap();
    assert_eq!(records.len(), 1, "the allocated workspace is retained");
    let record = &records[0];
    assert_eq!(
        record.lifecycle,
        querymt_agent_services::worktree::WorkspaceLifecycle::Failed,
        "an unstarted workspace must not stay Ready"
    );
    assert!(
        record.ownership.owner_session_id.is_none(),
        "no dead session may keep owning the workspace"
    );
    assert!(
        record
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("session startup failed")),
        "diagnostic: {:?}",
        record.last_error
    );
    assert!(
        record.checkout_path.is_dir(),
        "the checkout is retained for explicit recovery or removal"
    );
}

#[tokio::test]
async fn preallocated_delegate_is_bound_before_runtime_startup() {
    let fx = worktree_fixture(true).await;
    let parent = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta()),
        )
        .await
        .unwrap();
    let parent_record = fx
        .service
        .registry()
        .get_workspace_by_session(&parent.session_id)
        .await
        .unwrap()
        .unwrap();
    let child = fx
        .service
        .allocate_for_delegation(
            &parent.session_id,
            Some(&parent_record),
            parent.cwd.as_deref().unwrap(),
            parent.runtime.mutation_gate.get().map(Arc::as_ref),
            "delegate",
            Some("batch".into()),
        )
        .await
        .unwrap();
    let mut meta = serde_json::Map::new();
    meta.insert("parent_session_id".into(), parent.session_id.clone().into());
    let prepared = fx
        .materializer
        .prepare_new_session_with_workspace_for_tests(
            NewSessionRequest::new(child.effective_cwd.clone()).meta(meta),
            Some(PreallocatedWorkspace::Fresh(child.clone())),
        )
        .await
        .unwrap();
    assert!(Arc::ptr_eq(
        prepared.runtime.mutation_gate.get().unwrap(),
        &child.mutation_gate
    ));
    let bound = fx
        .service
        .registry()
        .get_workspace_by_session(&prepared.session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bound.id, child.record.id);
    assert_eq!(
        prepared.runtime.cwd.as_deref(),
        Some(child.effective_cwd.as_path())
    );
}

/// The snapshot store the fixture's backend keeps for `cwd`, found by the
/// worktree path it records.
fn snapshot_store_of(fx: &WorktreeFixture, cwd: &std::path::Path) -> Option<PathBuf> {
    std::fs::read_dir(fx.snapshot_base.path())
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|store| {
            std::fs::read_to_string(store.join("WORKTREE_PATH"))
                .is_ok_and(|recorded| std::path::Path::new(&recorded) == cwd)
        })
}

/// Prepare an isolated delegate of an isolated parent, bound through
/// `PreallocatedWorkspace::Fresh`, and return it with its workspace record.
async fn prepared_delegate(
    fx: &WorktreeFixture,
) -> (
    PreparedSession,
    querymt_agent_services::worktree::WorkspaceRecord,
) {
    let parent = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta()),
        )
        .await
        .unwrap();
    let parent_record = fx
        .service
        .registry()
        .get_workspace_by_session(&parent.session_id)
        .await
        .unwrap()
        .unwrap();
    let child = fx
        .service
        .allocate_for_delegation(
            &parent.session_id,
            Some(&parent_record),
            parent.cwd.as_deref().unwrap(),
            parent.runtime.mutation_gate.get().map(Arc::as_ref),
            "delegate",
            Some("batch".into()),
        )
        .await
        .unwrap();
    let mut meta = serde_json::Map::new();
    meta.insert("parent_session_id".into(), parent.session_id.clone().into());
    let prepared = fx
        .materializer
        .prepare_new_session_with_workspace_for_tests(
            NewSessionRequest::new(child.effective_cwd.clone()).meta(meta),
            Some(PreallocatedWorkspace::Fresh(child.clone())),
        )
        .await
        .unwrap();
    (prepared, child.record)
}

fn assert_linked_to_source(
    store: &std::path::Path,
    record: &querymt_agent_services::worktree::WorkspaceRecord,
) {
    let objects = record.repository.common_dir.join("objects");
    let alternates = std::fs::read_to_string(store.join("objects/info/alternates"))
        .expect("the store lists the source objects");
    assert_eq!(
        alternates.lines().collect::<Vec<_>>(),
        [objects.to_string_lossy().into_owned()]
    );
    let baseline = record.baseline.as_ref().expect("baseline captured");
    assert_eq!(
        std::fs::read_to_string(store.join("qmt-baseline"))
            .unwrap()
            .trim(),
        baseline.baseline_commit
    );
}

#[tokio::test]
async fn isolated_delegate_store_links_to_source_objects() {
    let fx = worktree_fixture_with_snapshots().await;
    let (prepared, record) = prepared_delegate(&fx).await;

    let store = snapshot_store_of(&fx, prepared.cwd.as_deref().unwrap())
        .expect("the delegate's snapshot store exists before any snapshot");
    assert_linked_to_source(&store, &record);
}

#[tokio::test]
async fn resumed_delegate_session_links_its_store() {
    let fx = worktree_fixture_with_snapshots().await;
    let (prepared, record) = prepared_delegate(&fx).await;
    let session_id = prepared.session_id.clone();
    let cwd = prepared.cwd.clone().unwrap();
    drop(prepared);

    // A store from before linking existed has neither file.
    let store = snapshot_store_of(&fx, &cwd).expect("store exists");
    std::fs::remove_file(store.join("objects/info/alternates")).unwrap();
    std::fs::remove_file(store.join("qmt-baseline")).unwrap();

    let resume = ResumeSessionRequest::new(SessionId::from(session_id), cwd);
    match fx
        .materializer
        .prepare_resume_session(resume, None)
        .await
        .unwrap()
    {
        PreparedSessionResult::Prepared(_) => {}
        PreparedSessionResult::AlreadyRegistered(_) => panic!("never registered"),
    }
    assert_linked_to_source(&store, &record);
}

#[tokio::test]
async fn duplicate_writable_owner_fails_closed() {
    let fx = worktree_fixture(true).await;
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta());
    let prepared = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("isolated session prepares");

    let record = fx
        .storage
        .workspace_repository()
        .unwrap()
        .get_workspace_by_session(&prepared.session_id)
        .await
        .unwrap()
        .expect("workspace persisted");

    // A second session cannot attach as a second writable owner; the
    // registry's atomic CAS keeps exactly one owner.
    let err = fx
        .service
        .bind_owner(&record.id, "other-session")
        .await
        .expect_err("second writable owner must be rejected");
    assert!(err.to_string().contains("already owned"), "error: {err}");
}

fn user_message(session_id: &str, id: &str) -> querymt_agent_core::model::AgentMessage {
    let mut message = querymt_agent_core::model::AgentMessage::new(
        session_id.to_string(),
        querymt::chat::ChatRole::User,
    );
    message.id = id.to_string();
    message
}

async fn seed_history(storage: &SqliteStorage, session_id: &str, ids: &[&str]) {
    for id in ids {
        storage
            .add_message(session_id, user_message(session_id, id))
            .await
            .expect("history seeded");
    }
}

fn workspace_meta_of(response: &rt::acp::protocol::ForkSessionResponse) -> serde_json::Value {
    let meta = response
        .meta
        .as_ref()
        .expect("isolated fork discloses workspace meta");
    meta[querymt_agent_core::meta::QUERYMT_META_NAMESPACE]
        [querymt_agent_services::worktree::SESSION_WORKSPACE_META_KEY]
        .clone()
}

#[tokio::test]
async fn isolated_fork_allocates_its_own_workspace_with_current_contents() {
    let fx = worktree_fixture(true).await;
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta());
    let source = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("isolated source prepares");
    let source_id = source.session_id.clone();
    let source_checkout = source.cwd.clone().expect("source bound cwd");
    drop(source);
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1", "msg-2"]).await;

    // The source workspace's CURRENT working state diverges from its
    // baseline after creation.
    std::fs::write(source_checkout.join("README.md"), "edited after creation\n").unwrap();
    std::fs::write(source_checkout.join("notes2.txt"), "untracked now\n").unwrap();

    // Fork at the HISTORICAL message point msg-1 while requesting
    // isolation: the message fork point and the workspace are recorded
    // separately, and the checkout reflects current contents.
    let mut meta = isolation_meta();
    meta.insert(
        "querymt".to_string(),
        serde_json::json!({
            "message_id": "msg-1",
            querymt_agent_services::worktree::SESSION_WORKSPACE_META_KEY: { "execution": "worktree" },
        }),
    );
    let response = fx
        .materializer
        .prepare_fork_session(
            ForkSessionRequest::new(SessionId::from(source_id.clone()), source_checkout.clone())
                .meta(meta),
        )
        .await
        .expect("isolated fork prepares");
    let fork_id = response.session_id.to_string();

    // Disclosure: fresh working state, not historical filesystem state.
    let workspace_meta = workspace_meta_of(&response);
    assert_eq!(workspace_meta["execution"], "worktree");
    assert_eq!(workspace_meta["disclosure"], "fresh-working-state");
    assert!(
        workspace_meta["message"]
            .as_str()
            .unwrap()
            .contains("current contents")
    );

    // The fork owns its own workspace; paths never overlap the source's.
    let registry = fx.storage.workspace_repository().unwrap();
    let source_record = registry
        .get_workspace_by_session(&source_id)
        .await
        .unwrap()
        .expect("source still bound");
    let fork_record = registry
        .get_workspace_by_session(&fork_id)
        .await
        .unwrap()
        .expect("fork bound to its own workspace");
    assert_ne!(source_record.id, fork_record.id);
    assert_ne!(source_record.checkout_path, fork_record.checkout_path);
    assert_eq!(
        fork_record.ownership.owner_session_id.as_deref(),
        Some(fork_id.as_str())
    );
    assert_eq!(
        source_record.ownership.owner_session_id.as_deref(),
        Some(source_id.as_str()),
        "the source keeps its own workspace"
    );

    // The fork's files reflect the source's CURRENT contents (tracked
    // edit plus non-ignored untracked file), not the historical state
    // at the msg-1 fork point.
    assert_eq!(
        std::fs::read_to_string(fork_record.checkout_path.join("README.md")).unwrap(),
        "edited after creation\n"
    );
    assert!(fork_record.checkout_path.join("notes2.txt").exists());

    // The historical message fork point is recorded on the fork row
    // (internal message reference + fork origin), separately from the
    // workspace association above.
    let fork_row = fx
        .storage
        .get_session(&fork_id)
        .await
        .unwrap()
        .expect("fork row exists");
    assert!(
        fork_row.fork_point_ref.is_some(),
        "the message fork point is recorded separately from the workspace"
    );
    assert_eq!(
        fork_row.fork_origin,
        Some(rt::session::domain::ForkOrigin::User)
    );
}

/// The single effective workspace/cwd resolution path supplies an
/// isolated fork's own files and cwd to every consumer: the durable
/// binding wins over the fork row's copied source cwd (restart included),
/// and nested delegation is provisioned from the fork's contents — never
/// the source's.
#[tokio::test]
async fn fork_workspace_supplies_its_own_cwd_and_files_to_consumers() {
    let fx = worktree_fixture(true).await;
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta());
    let source = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("isolated source prepares");
    let source_id = source.session_id.clone();
    let source_checkout = source.cwd.clone().expect("source bound cwd");
    drop(source);
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;

    // Diverge the source checkout before forking: the fork's fresh
    // working-state baseline includes this edit.
    std::fs::write(source_checkout.join("README.md"), "edited after creation\n").unwrap();

    // Isolated fork through the real fork path.
    let response = fx
        .materializer
        .prepare_fork_session(
            ForkSessionRequest::new(SessionId::from(source_id.clone()), source_checkout.clone())
                .meta(isolation_meta()),
        )
        .await
        .expect("isolated fork prepares");
    let fork_id = response.session_id.to_string();

    let registry = fx.storage.workspace_repository().unwrap();
    let fork_record = registry
        .get_workspace_by_session(&fork_id)
        .await
        .unwrap()
        .expect("fork bound to its own workspace");
    let fork_checkout = fork_record.checkout_path.clone();
    assert_ne!(fork_checkout, source_checkout);

    // The fork row's cwd is persisted consistently with its durable
    // binding by the fork path itself — no manual session-row rewrite.
    let fork_row = fx
        .storage
        .get_session(&fork_id)
        .await
        .unwrap()
        .expect("fork row exists");
    assert_eq!(
        fork_row.cwd.as_deref(),
        Some(fork_checkout.as_path()),
        "fork row cwd agrees with its workspace binding"
    );

    // Consumer: the single resolution path. The durable binding wins
    // over the stale row cwd.
    let resolved = fx
        .service
        .resolve_session_cwd(&fork_id, fork_row.cwd.clone())
        .await
        .expect("resolution succeeds for a ready binding");
    assert_eq!(resolved.as_deref(), Some(fork_checkout.as_path()));

    // The fork's contents now differ from its source.
    std::fs::write(fork_checkout.join("README.md"), "fork-only edit\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(source_checkout.join("README.md")).unwrap(),
        "edited after creation\n"
    );

    // Consumer: restart (load). The binding resolves the fork's own
    // checkout with its own files, and a request echoing the stale row
    // cwd is rejected instead of attaching the source checkout.
    {
        let load = LoadSessionRequest::new(SessionId::from(fork_id.clone()), PathBuf::new());
        let loaded = match fx
            .materializer
            .prepare_load_session(load, None)
            .await
            .unwrap()
        {
            PreparedSessionResult::Prepared(p) => p,
            PreparedSessionResult::AlreadyRegistered(_) => {
                panic!("fork was never registered")
            }
        };
        assert_eq!(loaded.cwd.as_deref(), Some(fork_checkout.as_path()));
        assert_eq!(
            std::fs::read_to_string(loaded.cwd.expect("bound cwd").join("README.md")).unwrap(),
            "fork-only edit\n",
            "the fork supplies its own files after restart"
        );
    }
    let conflicting =
        LoadSessionRequest::new(SessionId::from(fork_id.clone()), source_checkout.clone());
    let err = match fx
        .materializer
        .prepare_load_session(conflicting, None)
        .await
    {
        Err(err) => err,
        Ok(_) => panic!("stale fork row cwd must not attach the source checkout"),
    };
    assert!(
        format!("{err:?}").contains("conflicting cwd"),
        "diagnostic: {err:?}"
    );

    // Consumer: nested delegation. The fork delegates with the resolved
    // cwd; the child is provisioned from the FORK's contents, links to
    // the fork's workspace, and never reuses a parent checkout.
    let fork_gate = querymt_agent_services::worktree::CheckoutMutationGate::new(
        fx.service.storage_root(),
        &fork_record.checkout_path,
    )
    .expect("fork gate");
    let child = fx
        .service
        .allocate_for_delegation(
            &fork_id,
            Some(&fork_record),
            resolved.as_deref().expect("resolved cwd"),
            Some(&fork_gate),
            "nested-delegation",
            None,
        )
        .await
        .expect("nested delegate allocates");
    assert_ne!(child.record.checkout_path, fork_record.checkout_path);
    assert!(
        !child.record.checkout_path.starts_with(&source_checkout),
        "nested delegation never provisions from the source checkout"
    );
    assert_eq!(
        child
            .record
            .ownership
            .parent_workspace_id
            .as_ref()
            .map(|id| id.as_str()),
        Some(fork_record.id.as_str()),
        "nested delegation links to the fork's workspace"
    );
    assert_eq!(
        std::fs::read_to_string(child.effective_cwd.join("README.md")).unwrap(),
        "fork-only edit\n",
        "nested delegation inherits the fork's contents, not the source's"
    );
}

/// The fork path persists the fork's execution cwd consistently with its
/// durable workspace owner association: the session row, workspace
/// binding, disclosed/list metadata, load, and resume all agree on the
/// fork checkout — established by the real fork path, with no manual
/// `sessions.cwd` rewrite in test setup.
#[tokio::test]
async fn fork_persists_execution_cwd_consistently_with_its_workspace_binding() {
    let fx = worktree_fixture(true).await;
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta());
    let source = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("isolated source prepares");
    let source_id = source.session_id.clone();
    let source_checkout = source.cwd.clone().expect("source bound cwd");
    drop(source);
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;
    std::fs::write(source_checkout.join("README.md"), "edited after creation\n").unwrap();

    let response = fx
        .materializer
        .prepare_fork_session(
            ForkSessionRequest::new(SessionId::from(source_id.clone()), source_checkout.clone())
                .meta(isolation_meta()),
        )
        .await
        .expect("isolated fork prepares");
    let fork_id = response.session_id.to_string();

    let registry = fx.storage.workspace_repository().unwrap();
    let binding = registry
        .get_workspace_by_session(&fork_id)
        .await
        .unwrap()
        .expect("fork bound to its own workspace");
    let fork_checkout = binding.checkout_path.clone();
    assert_ne!(fork_checkout, source_checkout);
    let disclosed = workspace_meta_of(&response)["sessionCwd"]
        .as_str()
        .expect("disclosed session cwd")
        .to_string();

    // Row, binding, and disclosed metadata agree — persisted by the
    // real fork path.
    let stored = fx
        .storage
        .get_session(&fork_id)
        .await
        .unwrap()
        .expect("fork row exists");
    assert_eq!(stored.cwd.as_deref(), Some(fork_checkout.as_path()));
    assert!(
        fx.storage
            .get_pending_fork_isolation(&fork_id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(binding.session_cwd(), fork_checkout);
    assert_eq!(std::path::PathBuf::from(disclosed), fork_checkout);
    let listed = fx.storage.list_sessions().await.unwrap();
    let listed_fork = listed
        .iter()
        .find(|session| session.public_id == fork_id)
        .expect("fork appears in the session listing");
    assert_eq!(listed_fork.cwd.as_deref(), Some(fork_checkout.as_path()));

    // Load agrees with the persisted row/binding (restart).
    {
        let load = LoadSessionRequest::new(SessionId::from(fork_id.clone()), PathBuf::new());
        let loaded = match fx
            .materializer
            .prepare_load_session(load, None)
            .await
            .unwrap()
        {
            PreparedSessionResult::Prepared(p) => p,
            PreparedSessionResult::AlreadyRegistered(_) => {
                panic!("fork was never registered")
            }
        };
        assert_eq!(loaded.cwd.as_deref(), Some(fork_checkout.as_path()));
    }

    // Resume agrees with the persisted row/binding.
    {
        let resume =
            ResumeSessionRequest::new(SessionId::from(fork_id.clone()), fork_checkout.clone());
        let resumed = match fx
            .materializer
            .prepare_resume_session(resume, None)
            .await
            .unwrap()
        {
            PreparedSessionResult::Prepared(p) => p,
            PreparedSessionResult::AlreadyRegistered(_) => {
                panic!("fork was never registered")
            }
        };
        assert_eq!(resumed.cwd.as_deref(), Some(fork_checkout.as_path()));
    }

    // Resuming in the copied-source cwd is rejected: the fork owns its
    // own checkout.
    let conflicting = ResumeSessionRequest::new(SessionId::from(fork_id.clone()), source_checkout);
    let err = match fx
        .materializer
        .prepare_resume_session(conflicting, None)
        .await
    {
        Err(err) => err,
        Ok(_) => panic!("fork must not resume in the source checkout"),
    };
    assert!(
        format!("{err:?}").contains("conflicting cwd"),
        "diagnostic: {err:?}"
    );
}

#[tokio::test]
async fn isolated_fork_from_local_source_uses_the_source_checkout() {
    let fx = worktree_fixture(true).await;
    // Local source session in the fixture repository.
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf());
    let source = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("local source prepares");
    let source_id = source.session_id.clone();
    drop(source);
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;

    // The repository's current working contents.
    std::fs::write(fx.repo.path().join("scratch.txt"), "local edit\n").unwrap();

    let response = fx
        .materializer
        .prepare_fork_session(
            ForkSessionRequest::new(
                SessionId::from(source_id.clone()),
                fx.repo.path().to_path_buf(),
            )
            .meta(isolation_meta()),
        )
        .await
        .expect("isolated fork prepares");
    let fork_id = response.session_id.to_string();

    let registry = fx.storage.workspace_repository().unwrap();
    assert!(
        registry
            .get_workspace_by_session(&source_id)
            .await
            .unwrap()
            .is_none(),
        "the local source stays unassociated"
    );
    let fork_record = registry
        .get_workspace_by_session(&fork_id)
        .await
        .unwrap()
        .expect("fork bound");
    assert!(
        fork_record
            .checkout_path
            .starts_with(fx.storage_root.path()),
        "fork checkout lives under durable storage"
    );
    assert_eq!(
        std::fs::read_to_string(fork_record.checkout_path.join("scratch.txt")).unwrap(),
        "local edit\n",
        "fork discloses the source's current contents"
    );
}

#[tokio::test]
async fn isolated_fork_inherits_isolation_without_metadata() {
    let fx = worktree_fixture(true).await;
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta());
    let source = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("isolated source prepares");
    let source_id = source.session_id.clone();
    drop(source);
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;

    let response = fx
        .materializer
        .prepare_fork_session(ForkSessionRequest::new(
            SessionId::from(source_id.clone()),
            fx.repo.path().to_path_buf(),
        ))
        .await
        .expect("local fork prepares");
    let fork_id = response.session_id.to_string();

    assert!(response.meta.is_some(), "inherited isolation is disclosed");
    let registry = fx.storage.workspace_repository().unwrap();
    let fork_record = registry
        .get_workspace_by_session(&fork_id)
        .await
        .unwrap()
        .expect("fork receives its own workspace");
    let source_record = registry
        .get_workspace_by_session(&source_id)
        .await
        .unwrap()
        .expect("source unchanged");
    assert_eq!(
        source_record.ownership.owner_session_id.as_deref(),
        Some(source_id.as_str())
    );
    assert_ne!(fork_record.checkout_path, source_record.checkout_path);
    let fork_row = fx
        .storage
        .get_session(&fork_id)
        .await
        .unwrap()
        .expect("message copy exists");
    assert!(
        fork_row.fork_point_ref.is_some(),
        "a local fork still records its message fork point"
    );
}

#[tokio::test]
async fn invalid_fork_request_copies_no_conversation() {
    let fx = worktree_fixture(true).await;
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf());
    let source = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("local source prepares");
    let source_id = source.session_id.clone();
    drop(source);
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1", "msg-2"]).await;
    let sessions_before = fx.storage.list_sessions().await.unwrap().len();
    let source_messages = fx.storage.get_history(&source_id).await.unwrap().len();

    // Invalid option combination: current-working-tree baseline with an
    // explicit base ref.
    let mut meta = isolation_meta();
    meta.insert(
        "querymt".to_string(),
        serde_json::json!({
            querymt_agent_services::worktree::SESSION_WORKSPACE_META_KEY: {
                "execution": "worktree",
                "baseline": "current_working_tree",
                "baseRef": "main",
            },
        }),
    );
    let err = match fx
        .materializer
        .prepare_fork_session(
            ForkSessionRequest::new(
                SessionId::from(source_id.clone()),
                fx.repo.path().to_path_buf(),
            )
            .meta(meta),
        )
        .await
    {
        Err(err) => err,
        Ok(_) => panic!("invalid fork options must fail closed"),
    };
    assert!(
        format!("{err:?}").contains("base ref"),
        "diagnostic: {err:?}"
    );
    assert_eq!(
        fx.storage.list_sessions().await.unwrap().len(),
        sessions_before,
        "an invalid fork request must not create a session row"
    );
    assert_eq!(
        fx.storage.get_history(&source_id).await.unwrap().len(),
        source_messages,
        "an invalid fork request must not copy history"
    );
}

/// Forking a managed source with an explicit local request fails closed
/// before the copy: there is no legacy checkout to fall back to.
#[tokio::test]
async fn local_fork_of_managed_source_fails_before_copy() {
    let fx = worktree_fixture(true).await;
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta());
    let source = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("isolated source prepares");
    let source_id = source.session_id.clone();
    drop(source);
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;
    let sessions_before = fx.storage.list_sessions().await.unwrap().len();

    let mut meta = isolation_meta();
    meta.insert(
        "querymt".to_string(),
        serde_json::json!({
            querymt_agent_services::worktree::SESSION_WORKSPACE_META_KEY: { "execution": "local" },
        }),
    );
    let err = match fx
        .materializer
        .prepare_fork_session(
            ForkSessionRequest::new(
                SessionId::from(source_id.clone()),
                fx.repo.path().to_path_buf(),
            )
            .meta(meta),
        )
        .await
    {
        Err(err) => err,
        Ok(_) => panic!("a local fork of a managed source must fail closed"),
    };
    assert!(
        format!("{err:?}").contains("requires an independent worktree"),
        "diagnostic: {err:?}"
    );
    assert_eq!(
        fx.storage.list_sessions().await.unwrap().len(),
        sessions_before,
        "the rejected fork must not create a session row"
    );
}

/// A copied isolated fork remains blocked even before a workspace record exists.
#[tokio::test]
async fn failed_isolated_new_session_cannot_resume_in_the_source_checkout() {
    let fx = worktree_fixture_with_flaky_owner(1).await;
    let source_cwd = fx.repo.path().to_path_buf();

    // The owner binding fails after the session row was persisted.
    let err = match fx
        .materializer
        .prepare_new_session(NewSessionRequest::new(source_cwd.clone()).meta(isolation_meta()))
        .await
    {
        Err(err) => err,
        Ok(_) => panic!("injected owner-binding failure must fail creation"),
    };
    assert!(
        format!("{err:?}").contains("injected owner-binding failure"),
        "{err:?}"
    );

    // The leftover row carries the durable non-runnable barrier.
    let sessions = fx.storage.list_sessions().await.unwrap();
    assert_eq!(sessions.len(), 1, "the leftover session row exists");
    let session_id = sessions[0].public_id.clone();
    assert!(
        fx.storage
            .get_pending_fork_isolation(&session_id)
            .await
            .unwrap()
            .is_some(),
        "isolation intent must be persisted with the session row"
    );

    // Neither a resume supplying the original unmanaged source cwd nor a
    // load can run it: not in the source checkout, not anywhere.
    let restarted = SessionMaterializer::new(fx.config.clone());
    let resume = ResumeSessionRequest::new(SessionId::from(session_id.clone()), source_cwd.clone());
    let resume_err = match restarted.prepare_resume_session(resume, None).await {
        Err(err) => err,
        Ok(_) => panic!("a failed isolated session must not resume in the source checkout"),
    };
    assert!(
        format!("{resume_err:?}").contains("fork isolation is pending"),
        "{resume_err:?}"
    );
    let load = LoadSessionRequest::new(SessionId::from(session_id), source_cwd);
    assert!(restarted.prepare_load_session(load, None).await.is_err());
}

#[tokio::test]
async fn lineage_source_nests_the_session_without_granting_checkout_sharing() {
    let fx = worktree_fixture(true).await;
    let source = fx
        .materializer
        .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
        .await
        .unwrap();
    let source_id = source.session_id.clone();
    let meta = worktree_meta(serde_json::json!({
        "execution": "worktree",
        "sourceSessionId": source_id,
    }));
    let child = fx
        .materializer
        .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(meta))
        .await
        .unwrap();
    let row = fx
        .storage
        .get_session(&child.session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.fork_origin,
        Some(rt::session::domain::ForkOrigin::Worktree)
    );
    let record = fx
        .storage
        .workspace_repository()
        .unwrap()
        .get_workspace_by_session(&child.session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        record.ownership.parent_session_id.as_deref(),
        Some(source_id.as_str())
    );

    // Lineage is not delegation: it cannot be combined with a parent.
    let both = worktree_meta(serde_json::json!({
        "execution": "worktree",
        "sourceSessionId": source_id,
    }));
    let mut both = both;
    both.insert("parent_session_id".into(), source_id.clone().into());
    assert!(
        fx.materializer
            .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(both))
            .await
            .is_err()
    );

    // An isolated fork stays in its parent's project group.
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;
    let fork = fx
        .materializer
        .prepare_fork_session(
            ForkSessionRequest::new(
                SessionId::from(source_id.clone()),
                fx.repo.path().to_path_buf(),
            )
            .meta(isolation_meta()),
        )
        .await
        .unwrap();
    let fork_record = fx
        .storage
        .workspace_repository()
        .unwrap()
        .get_workspace_by_session(&fork.session_id.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fork_record.source_cwd,
        querymt_agent_services::worktree::normalize_cwd(fx.repo.path())
    );
}

#[tokio::test]
async fn successful_isolated_new_session_releases_its_barrier() {
    let fx = worktree_fixture(true).await;
    let prepared = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta()),
        )
        .await
        .expect("isolated session prepares");
    assert!(
        fx.storage
            .get_pending_fork_isolation(&prepared.session_id)
            .await
            .unwrap()
            .is_none(),
        "a started isolated session is runnable: no pending barrier"
    );
}

#[tokio::test]
async fn injected_owner_binding_failure_compensates_and_stays_non_runnable() {
    let fx = worktree_fixture_with_flaky_owner(1).await;
    let source = fx
        .materializer
        .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
        .await
        .unwrap();
    let source_id = source.session_id.clone();
    let source_cwd = source.cwd.clone().unwrap();
    drop(source);
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;

    // The owner binding fails after the workspace was fully provisioned.
    let err = fx
        .materializer
        .prepare_fork_session(
            ForkSessionRequest::new(SessionId::from(source_id.clone()), source_cwd.clone())
                .meta(isolation_meta()),
        )
        .await
        .expect_err("injected owner-binding failure must fail the fork");
    assert!(
        format!("{err:?}").contains("injected owner-binding failure"),
        "{err:?}"
    );

    // The fork row and its history exist and the intent is retained.
    let sessions = fx.storage.list_sessions().await.unwrap();
    let fork = sessions.iter().find(|s| s.public_id != source_id).unwrap();
    let fork_id = fork.public_id.clone();
    assert_eq!(fx.storage.get_history(&fork_id).await.unwrap().len(), 1);
    assert!(
        fx.storage
            .get_pending_fork_isolation(&fork_id)
            .await
            .unwrap()
            .is_some()
    );

    // Compensation: the provisioned-but-unused workspace is marked
    // Failed with a diagnostic and never owned.
    let registry = fx.storage.workspace_repository().unwrap();
    let records = registry.list_workspaces().await.unwrap();
    assert_eq!(records.len(), 1, "exactly the compensated workspace exists");
    let record = &records[0];
    assert_eq!(
        record.lifecycle,
        querymt_agent_services::worktree::WorkspaceLifecycle::Failed
    );
    assert!(record.ownership.owner_session_id.is_none());
    let diagnostic = record.last_error.clone().expect("compensation diagnostic");
    assert!(
        diagnostic.contains("fork owner binding failed"),
        "unexpected diagnostic: {diagnostic}"
    );

    // A fresh materializer must not run the pending fork: neither in its
    // own (failed) workspace nor in the source checkout.
    let restarted = SessionMaterializer::new(fx.config.clone());
    let load = LoadSessionRequest::new(SessionId::from(fork_id.clone()), PathBuf::new());
    let load_err = match restarted.prepare_load_session(load, None).await {
        Err(err) => err,
        Ok(_) => panic!("a pending fork must not be loadable"),
    };
    assert!(
        format!("{load_err:?}").contains("fork isolation is pending"),
        "{load_err:?}"
    );
    let resume = ResumeSessionRequest::new(SessionId::from(fork_id.clone()), source_cwd);
    assert!(
        restarted
            .prepare_resume_session(resume, None)
            .await
            .is_err()
    );

    // The listing exposes the outstanding isolation state so consumers
    // never mistake the fork for a legacy local session.
    use rt::session::ViewStore as _;
    let view = fx.storage.get_session_list_view(None).await.unwrap();
    let item = view
        .groups
        .iter()
        .flat_map(|group| group.sessions.iter())
        .find(|item| item.session_id == fork_id)
        .expect("fork appears in the listing");
    assert!(
        item.pending_isolation,
        "fork listing must expose pending isolation"
    );
}

/// Simulated crash after owner binding but before the execution cwd and
/// barrier release: the fork stays non-runnable, and explicit recovery
/// reuses the existing binding — no duplicate owners — then publishes
/// the fork inside its own checkout (11.4).
#[tokio::test]
async fn crash_after_owner_binding_is_recovered_without_duplicate_owners() {
    let fx = worktree_fixture(true).await;
    let source = fx
        .materializer
        .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
        .await
        .unwrap();
    let source_id = source.session_id.clone();
    let source_cwd = source.cwd.clone().unwrap();
    drop(source);
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;

    let intent = rt::session::store::PendingForkIsolation {
        source_session_id: source_id.clone(),
        source_cwd: source_cwd.clone(),
        options: querymt_agent_services::worktree::SessionCreationOptions::isolated_worktree(
            querymt_agent_services::worktree::BaselineMode::CurrentWorkingTree,
        )
        .to_workspace_options(),
        handoff_workspace_id: None,
    };
    let fork_id = fx
        .storage
        .fork_session_with_isolation_intent(
            &source_id,
            "msg-1",
            rt::session::domain::ForkOrigin::User,
            Some(intent.clone()),
        )
        .await
        .unwrap();
    // "Crash" here: allocation + binding succeeded, cwd/barrier did not.
    let service = fx.service.clone();
    let binding = service
        .allocate_for_fork(
            &source_cwd,
            &querymt_agent_services::worktree::SessionCreationOptions::isolated_worktree(
                querymt_agent_services::worktree::BaselineMode::CurrentWorkingTree,
            ),
            None,
        )
        .await
        .unwrap();
    let bound_cwd = binding.effective_cwd.clone();
    let workspace_id = binding.record.id.as_str().to_string();
    service
        .bind_owner(&binding.record.id, &fork_id)
        .await
        .unwrap();
    assert_ne!(bound_cwd, source_cwd);

    // Not runnable before recovery: load/resume refuse (pending intent).
    let restarted = SessionMaterializer::new(fx.config.clone());
    assert!(
        restarted
            .prepare_load_session(
                LoadSessionRequest::new(SessionId::from(fork_id.clone()), PathBuf::new()),
                None,
            )
            .await
            .is_err()
    );
    assert!(
        restarted
            .prepare_resume_session(
                ResumeSessionRequest::new(SessionId::from(fork_id.clone()), source_cwd.clone(),),
                None
            )
            .await
            .is_err()
    );

    // Explicit recovery reuses the existing binding (no second workspace
    // is ever owned) and releases the barrier.
    let response = fx
        .materializer
        .recover_pending_fork(&fork_id)
        .await
        .expect("pending fork recovers");
    let meta = response
        .meta
        .as_ref()
        .and_then(|meta| meta.get("querymt"))
        .and_then(|querymt| {
            querymt.get(querymt_agent_services::worktree::SESSION_WORKSPACE_META_KEY)
        })
        .cloned()
        .expect("recovery discloses the workspace");
    assert_eq!(
        meta.get("workspaceId").and_then(|value| value.as_str()),
        Some(workspace_id.as_str()),
        "recovery must reuse the bound workspace, not allocate another"
    );
    assert_eq!(
        fx.storage
            .get_pending_fork_isolation(&fork_id)
            .await
            .unwrap(),
        None
    );

    // Exactly one workspace is owned by the fork, at the bound cwd.
    let registry = fx.storage.workspace_repository().unwrap();
    let owned = registry.get_workspace_by_session(&fork_id).await.unwrap();
    assert_eq!(
        owned.expect("fork owns a workspace").id.as_str(),
        workspace_id
    );
    let owned_count = registry
        .list_workspaces()
        .await
        .unwrap()
        .into_iter()
        .filter(|record| {
            record
                .ownership
                .owner_session_id
                .as_deref()
                .is_some_and(|owner| owner == fork_id)
        })
        .count();
    assert_eq!(owned_count, 1, "no duplicate owners across retries");

    // The barrier is gone and the fork loads inside its own checkout —
    // a retry of recovery is refused (nothing pending) and the loaded
    // session resolves the bound execution cwd.
    assert!(
        fx.materializer
            .recover_pending_fork(&fork_id)
            .await
            .is_err()
    );
    let reloaded = match restarted
        .prepare_load_session(
            LoadSessionRequest::new(SessionId::from(fork_id.clone()), PathBuf::new()),
            None,
        )
        .await
    {
        Ok(rt::agent::session_materializer::PreparedSessionResult::Prepared(prepared)) => prepared,
        Ok(_) => panic!("unexpected non-prepared load result"),
        Err(err) => panic!("recovered fork loads on a fresh materializer: {err:?}"),
    };
    assert_eq!(reloaded.cwd.as_deref(), Some(bound_cwd.as_path()));
}

/// A pending fork of a local source, as left by an attempt that ended before
/// publication: the store row and its intent. Returns the fork's id.
async fn pending_fork(fx: &WorktreeFixture) -> (String, rt::session::store::PendingForkIsolation) {
    let source = fx
        .materializer
        .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
        .await
        .unwrap();
    let source_id = source.session_id.clone();
    let source_cwd = source.cwd.clone().unwrap();
    drop(source);
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;
    let intent = rt::session::store::PendingForkIsolation {
        source_session_id: source_id.clone(),
        source_cwd,
        options: querymt_agent_services::worktree::SessionCreationOptions::isolated_worktree(
            querymt_agent_services::worktree::BaselineMode::CurrentWorkingTree,
        )
        .to_workspace_options(),
        handoff_workspace_id: None,
    };
    let fork_id = fx
        .storage
        .fork_session_with_isolation_intent(
            &source_id,
            "msg-1",
            rt::session::domain::ForkOrigin::User,
            Some(intent.clone()),
        )
        .await
        .unwrap();
    (fork_id, intent)
}

/// The placement of a committed fork holds the checkout until the kernel has
/// published the fork, on the first attempt and on a recovery that reuses the
/// bound workspace.
#[tokio::test]
async fn commit_fork_holds_the_checkout_until_publication() {
    use querymt_agent_kernel::extension::{ForkPlan, SessionPlacement as _};
    use querymt_agent_services::worktree::gate::CheckoutActivityLease;

    let fx = worktree_fixture(true).await;
    let (fork_id, intent) = pending_fork(&fx).await;
    let placement = crate::placement::WorktreePlacement::new(fx.service.clone(), &fx.config);
    for attempt in ["allocated", "reused"] {
        let placed = placement
            .commit_fork(ForkPlan::new(intent.clone(), intent.clone()), &fork_id)
            .await
            .expect("the fork is placed");
        let checkout = fx
            .service
            .registry()
            .get_workspace_by_session(&fork_id)
            .await
            .unwrap()
            .expect("the fork owns a workspace")
            .checkout_path;
        let exclusive = || CheckoutActivityLease::acquire(fx.storage_root.path(), &checkout, true);
        assert!(exclusive().is_err(), "{attempt}: the placement holds it");
        drop(placed);
        assert!(exclusive().is_ok(), "{attempt}: released with it");
    }
}

/// A collection that removed the untouched workspace of an interrupted fork
/// does not strand the fork: recovery gives it a fresh one.
#[tokio::test]
async fn pending_fork_whose_workspace_was_removed_is_recovered() {
    use querymt_agent_services::worktree::WorkspaceLifecycle;

    let fx = worktree_fixture(true).await;
    let (fork_id, intent) = pending_fork(&fx).await;
    let (binding, lease) = fx
        .service
        .recover_fork_isolation(&fork_id, &intent)
        .await
        .unwrap();
    drop(lease);
    let first = binding.record;
    let manager = fx.service.manager();
    let archived = manager.archive(&first).await.unwrap();
    manager.remove(&archived).await.unwrap();

    fx.materializer
        .recover_pending_fork(&fork_id)
        .await
        .expect("the fork recovers with a fresh workspace");

    let registry = fx.service.registry();
    let owned = registry
        .get_workspace_by_session(&fork_id)
        .await
        .unwrap()
        .expect("the fork owns a workspace");
    assert_ne!(owned.id, first.id);
    assert_eq!(owned.lifecycle, WorkspaceLifecycle::Ready);
    let old = registry.get_workspace(&first.id).await.unwrap().unwrap();
    assert_eq!(old.lifecycle, WorkspaceLifecycle::Removed);
    assert_eq!(old.ownership.owner_session_id, None);
}

/// Full retry path after a compensated failure: the failed attempt's
/// workspace stays retained and unowned, recovery allocates a fresh
/// workspace for the same fork session (single owner), and the source
/// checkout is never used (11.5).
#[tokio::test]
async fn failed_fork_creation_recovers_through_the_retry_path() {
    let fx = worktree_fixture_with_flaky_owner(1).await;
    let source = fx
        .materializer
        .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
        .await
        .unwrap();
    let source_id = source.session_id.clone();
    let source_cwd = source.cwd.clone().unwrap();
    drop(source);
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;

    // First attempt fails at the owner binding and is compensated.
    assert!(
        fx.materializer
            .prepare_fork_session(
                ForkSessionRequest::new(SessionId::from(source_id.clone()), source_cwd.clone())
                    .meta(isolation_meta()),
            )
            .await
            .is_err()
    );
    let sessions = fx.storage.list_sessions().await.unwrap();
    let fork = sessions.iter().find(|s| s.public_id != source_id).unwrap();
    let fork_id = fork.public_id.clone();

    // Retry through the explicit recovery surface.
    let response = fx
        .materializer
        .recover_pending_fork(&fork_id)
        .await
        .expect("retry recovers the pending fork");

    // The fork owns exactly one ready workspace — a fresh one; the
    // failed attempt's workspace is retained but never owned.
    let registry = fx.storage.workspace_repository().unwrap();
    let records = registry.list_workspaces().await.unwrap();
    let owned: Vec<_> = records
        .iter()
        .filter(|record| {
            record
                .ownership
                .owner_session_id
                .as_deref()
                .is_some_and(|owner| owner == fork_id)
        })
        .collect();
    assert_eq!(owned.len(), 1, "retries create no duplicate owners");
    assert_eq!(
        owned[0].lifecycle,
        querymt_agent_services::worktree::WorkspaceLifecycle::Ready
    );
    assert_eq!(
        records.len(),
        2,
        "the failed attempt's workspace stays as an explicit failed record"
    );
    assert!(
        records.iter().any(|record| record.lifecycle
            == querymt_agent_services::worktree::WorkspaceLifecycle::Failed
            && record.ownership.owner_session_id.is_none()),
        "the compensated record remains retained and unowned"
    );

    // The disclosure names the new workspace and the fork is runnable in
    // its own checkout afterwards (fresh materializer, restart-safe).
    let meta = response
        .meta
        .as_ref()
        .and_then(|meta| meta.get("querymt"))
        .and_then(|querymt| {
            querymt.get(querymt_agent_services::worktree::SESSION_WORKSPACE_META_KEY)
        })
        .cloned()
        .expect("recovery discloses the workspace");
    assert_eq!(
        meta.get("workspaceId").and_then(|value| value.as_str()),
        Some(owned[0].id.as_str())
    );
    assert_eq!(
        fx.storage
            .get_session(&fork_id)
            .await
            .unwrap()
            .expect("fork row exists")
            .cwd
            .as_deref(),
        Some(owned[0].session_cwd().as_path()),
        "the session row cwd is the fork's own checkout"
    );
    let restarted = SessionMaterializer::new(fx.config.clone());
    let reloaded = match restarted
        .prepare_load_session(
            LoadSessionRequest::new(SessionId::from(fork_id.clone()), PathBuf::new()),
            None,
        )
        .await
    {
        Ok(rt::agent::session_materializer::PreparedSessionResult::Prepared(prepared)) => prepared,
        Ok(_) => panic!("unexpected non-prepared load result"),
        Err(err) => panic!("recovered fork loads after restart: {err:?}"),
    };
    assert_eq!(
        reloaded.cwd.as_deref(),
        Some(owned[0].session_cwd().as_path()),
        "the fork resolves its own checkout, never the source's"
    );
}

/// Record a pre-turn snapshot (TurnSnapshotStart) in `session_id`'s
/// history exactly as the runtime would, scoped to an explicit workspace.
async fn record_pre_snapshot(
    storage: &SqliteStorage,
    backend: &querymt_agent_services::snapshot::GitSnapshotBackend,
    session_id: &str,
    cwd: &std::path::Path,
) -> (
    querymt_agent_core::model::TurnId,
    querymt_agent_services::snapshot::SnapshotId,
) {
    use querymt_agent_core::model::MessagePart;
    use querymt_agent_services::snapshot::SnapshotBackend as _;
    let snapshot_id = backend.track(cwd).await.expect("track pre snapshot");
    let turn_id = querymt_agent_core::model::TurnId::new();
    let msg = querymt_agent_core::model::AgentMessage {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: session_id.to_string(),
        role: querymt::chat::ChatRole::Assistant,
        parts: vec![MessagePart::TurnSnapshotStart {
            turn_id,
            snapshot_id: snapshot_id.clone(),
            workspace_root: Some(cwd.to_path_buf()),
            inherited: false,
        }],
        created_at: time::OffsetDateTime::now_utc().unix_timestamp(),
        parent_message_id: None,
        source_provider: None,
        source_model: None,
    };
    storage
        .session_store()
        .add_message(session_id, msg)
        .await
        .expect("record pre snapshot");
    (turn_id, snapshot_id)
}

/// Record a post-turn snapshot (TurnSnapshotPatch) and return the changed
/// paths, scoped to an explicit workspace.
async fn record_post_snapshot(
    storage: &SqliteStorage,
    backend: &querymt_agent_services::snapshot::GitSnapshotBackend,
    session_id: &str,
    turn_id: &querymt_agent_core::model::TurnId,
    pre_snapshot: &querymt_agent_services::snapshot::SnapshotId,
    cwd: &std::path::Path,
) -> Vec<String> {
    use querymt_agent_core::model::MessagePart;
    use querymt_agent_services::snapshot::SnapshotBackend as _;
    let post_snapshot = backend.track(cwd).await.expect("track post snapshot");
    let changed = backend
        .diff(cwd, pre_snapshot, &post_snapshot)
        .await
        .expect("diff post snapshot");
    let changed_strs: Vec<String> = changed
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    let msg = querymt_agent_core::model::AgentMessage {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: session_id.to_string(),
        role: querymt::chat::ChatRole::Assistant,
        parts: vec![MessagePart::TurnSnapshotPatch {
            turn_id: *turn_id,
            snapshot_id: post_snapshot,
            base_snapshot_id: Some(pre_snapshot.clone()),
            changed_paths: changed_strs.clone(),
            workspace_root: Some(cwd.to_path_buf()),
            inherited: false,
        }],
        created_at: time::OffsetDateTime::now_utc().unix_timestamp(),
        parent_message_id: None,
        source_provider: None,
        source_model: None,
    };
    storage
        .session_store()
        .add_message(session_id, msg)
        .await
        .expect("record post snapshot");
    changed_strs
}

/// Parent/fork undo regression through the REAL fork creation path
/// (11.6): parent undo excludes the isolated fork's snapshots despite
/// source ancestry (the fork is a child session) while still aggregating
/// compatible shared-checkout children; fork-local undo/redo works after
/// a restart (fresh materializer over the same store plus a fresh
/// backend over the same snapshot base).
#[tokio::test]
async fn parent_undo_excludes_isolated_fork_and_fork_undo_redo_works_after_restart() {
    let fx = worktree_fixture(true).await;
    let snapshot_base = tempfile::TempDir::new().unwrap();
    let backend = querymt_agent_services::snapshot::GitSnapshotBackend::new()
        .with_snapshot_base(snapshot_base.path().to_path_buf());

    // Parent: a plain local session in the real repository.
    let source = fx
        .materializer
        .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
        .await
        .unwrap();
    let parent_id = source.session_id.clone();
    let parent_cwd = source.cwd.clone().unwrap();
    drop(source);
    seed_history(fx.storage.as_ref(), &parent_id, &["msg-1"]).await;

    // Real isolated fork through prepare_fork_session.
    let response = fx
        .materializer
        .prepare_fork_session(
            ForkSessionRequest::new(SessionId::from(parent_id.clone()), parent_cwd.clone())
                .meta(isolation_meta()),
        )
        .await
        .unwrap();
    let fork_id = response.session_id.to_string();
    let registry = fx.storage.workspace_repository().unwrap();
    let fork_record = registry
        .get_workspace_by_session(&fork_id)
        .await
        .unwrap()
        .expect("fork bound to its own workspace");
    let fork_cwd = fork_record.session_cwd();
    assert_ne!(fork_cwd, parent_cwd);

    // A legacy shared child still bound to the parent's checkout.
    let shared_child = fx
        .storage
        .session_store()
        .create_session(
            None,
            Some(parent_cwd.clone()),
            Some(parent_id.clone()),
            Some(rt::session::domain::ForkOrigin::Delegation),
        )
        .await
        .unwrap()
        .public_id;

    // Parent turn (its own checkout).
    let (parent_turn, parent_pre) =
        record_pre_snapshot(fx.storage.as_ref(), &backend, &parent_id, &parent_cwd).await;
    std::fs::write(parent_cwd.join("README.md"), "parent-edit\n").unwrap();
    record_post_snapshot(
        fx.storage.as_ref(),
        &backend,
        &parent_id,
        &parent_turn,
        &parent_pre,
        &parent_cwd,
    )
    .await;

    // Shared child turn (same checkout).
    let (shared_turn, shared_pre) =
        record_pre_snapshot(fx.storage.as_ref(), &backend, &shared_child, &parent_cwd).await;
    std::fs::write(parent_cwd.join("README.md"), "shared-edit\n").unwrap();
    record_post_snapshot(
        fx.storage.as_ref(),
        &backend,
        &shared_child,
        &shared_turn,
        &shared_pre,
        &parent_cwd,
    )
    .await;

    // Fork turn (its OWN checkout).
    let (fork_turn, fork_pre) =
        record_pre_snapshot(fx.storage.as_ref(), &backend, &fork_id, &fork_cwd).await;
    std::fs::write(fork_cwd.join("README.md"), "fork-edit\n").unwrap();
    record_post_snapshot(
        fx.storage.as_ref(),
        &backend,
        &fork_id,
        &fork_turn,
        &fork_pre,
        &fork_cwd,
    )
    .await;

    assert_eq!(
        std::fs::read_to_string(parent_cwd.join("README.md")).unwrap(),
        "shared-edit\n"
    );
    assert_eq!(
        std::fs::read_to_string(fork_cwd.join("README.md")).unwrap(),
        "fork-edit\n"
    );

    // Parent undo: succeeds despite the isolated fork existing and
    // aggregates only the parent's and the shared child's patches.
    let result = rt::agent::undo::undo_impl_for_tests(
        &backend,
        &fx.config.provider,
        &parent_id,
        "msg-1",
        &parent_cwd,
    )
    .await
    .expect("parent undo succeeds with an isolated fork present");
    assert!(
        !result.reverted_files.is_empty(),
        "parent undo reverts the shared-checkout edits"
    );
    assert_eq!(
        std::fs::read_to_string(parent_cwd.join("README.md")).unwrap(),
        "hello\n",
        "parent undo reverts the shared-checkout edits to the original"
    );
    assert_eq!(
        std::fs::read_to_string(fork_cwd.join("README.md")).unwrap(),
        "fork-edit\n",
        "parent undo must not touch the isolated fork's workspace"
    );

    // Restart: a fresh materializer over the same store and a fresh
    // backend over the same snapshot base. Fork-local undo rewinds the
    // fork's OWN workspace to its baseline contents; redo reapplies it.
    let restarted = SessionMaterializer::new(fx.config.clone());
    let restarted_backend = querymt_agent_services::snapshot::GitSnapshotBackend::new()
        .with_snapshot_base(snapshot_base.path().to_path_buf());
    // The fork's copied messages carry new public ids; target the
    // copied user message (first entry of the fork's history).
    let fork_target = fx
        .storage
        .get_history(&fork_id)
        .await
        .unwrap()
        .first()
        .expect("fork history has the copied message")
        .id
        .clone();
    let fork_undo = rt::agent::undo::undo_impl_for_tests(
        &restarted_backend,
        &restarted.config_for_tests().provider,
        &fork_id,
        &fork_target,
        &fork_cwd,
    )
    .await
    .expect("fork-local undo works after restart");
    assert!(!fork_undo.reverted_files.is_empty());
    assert_eq!(
        std::fs::read_to_string(fork_cwd.join("README.md")).unwrap(),
        "hello\n",
        "fork-local undo rewinds the fork's own workspace"
    );
    assert_eq!(
        std::fs::read_to_string(parent_cwd.join("README.md")).unwrap(),
        "hello\n",
        "fork-local undo does not touch the parent"
    );

    rt::agent::undo::redo_impl_for_tests(
        &restarted_backend,
        &restarted.config_for_tests().provider,
        &fork_id,
        &fork_cwd,
    )
    .await
    .expect("fork-local redo works after restart");
    assert_eq!(
        std::fs::read_to_string(fork_cwd.join("README.md")).unwrap(),
        "fork-edit\n",
        "fork-local redo reapplies the fork's own edit"
    );
}

/// A local fork of an unmanaged source retains its cwd and stays unmanaged.
#[tokio::test]
async fn legacy_local_fork_stays_local() {
    let fx = worktree_fixture(true).await;
    let req = NewSessionRequest::new(fx.repo.path().to_path_buf());
    let source = fx
        .materializer
        .prepare_new_session(req)
        .await
        .expect("local source prepares");
    let source_id = source.session_id.clone();
    let source_cwd = source.cwd.clone().expect("local source cwd");
    drop(source);
    seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;

    let response = fx
        .materializer
        .prepare_fork_session(ForkSessionRequest::new(
            SessionId::from(source_id.clone()),
            source_cwd.clone(),
        ))
        .await
        .expect("local fork prepares");
    let fork_id = response.session_id.to_string();

    let registry = fx.storage.workspace_repository().unwrap();
    assert!(
        registry
            .get_workspace_by_session(&fork_id)
            .await
            .unwrap()
            .is_none(),
        "a local fork creates no workspace record"
    );
    let fork_row = fx
        .storage
        .get_session(&fork_id)
        .await
        .unwrap()
        .expect("fork row exists");
    assert_eq!(
        fork_row.cwd.as_deref(),
        Some(source_cwd.as_path()),
        "a local fork keeps the copied row cwd"
    );

    // Loading keeps the original checkout without claiming managed isolation.
    let load = LoadSessionRequest::new(SessionId::from(fork_id.clone()), source_cwd.clone());
    let loaded = match fx
        .materializer
        .prepare_load_session(load, None)
        .await
        .unwrap()
    {
        PreparedSessionResult::Prepared(p) => p,
        PreparedSessionResult::AlreadyRegistered(_) => panic!("fork was never registered"),
    };
    assert_eq!(loaded.cwd.as_deref(), Some(source_cwd.as_path()));
    assert!(
        !loaded
            .runtime
            .managed_checkout
            .get()
            .copied()
            .unwrap_or(false)
    );
    assert!(
        fx.storage
            .get_pending_fork_isolation(&fork_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn two_sessions_resolve_identical_relative_paths_differently() {
    let fx = worktree_fixture(true).await;
    // Two independent isolated sessions over the same repository.
    let session_a = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta()),
        )
        .await
        .expect("session a prepares");
    let session_b = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta()),
        )
        .await
        .expect("session b prepares");

    let cwd_a = session_a.cwd.clone().expect("session a bound cwd");
    let cwd_b = session_b.cwd.clone().expect("session b bound cwd");
    assert_ne!(cwd_a, cwd_b, "workspaces never share an execution path");

    // Identical relative paths resolve inside each session's own
    // workspace and observe only its contents.
    std::fs::write(cwd_a.join("notes.txt"), "workspace a\n").unwrap();
    std::fs::write(cwd_b.join("notes.txt"), "workspace b\n").unwrap();

    let ctx_a = querymt_agent_services::tools::context_impl::AgentToolContext::basic(
        session_a.session_id.clone(),
        Some(cwd_a),
    );
    let ctx_b = querymt_agent_services::tools::context_impl::AgentToolContext::basic(
        session_b.session_id,
        Some(cwd_b),
    );
    let resolved_a = ctx_a.resolve_path("notes.txt").unwrap();
    let resolved_b = ctx_b.resolve_path("notes.txt").unwrap();
    assert_ne!(resolved_a, resolved_b);
    assert_eq!(
        std::fs::read_to_string(resolved_a).unwrap(),
        "workspace a\n"
    );
    assert_eq!(
        std::fs::read_to_string(resolved_b).unwrap(),
        "workspace b\n"
    );

    // Neither session's relative view touched the source checkout.
    assert!(!fx.repo.path().join("notes.txt").exists());
}

#[tokio::test]
async fn indexes_are_scoped_per_workspace_not_repository() {
    let fx = worktree_fixture(true).await;
    let session_a = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta()),
        )
        .await
        .expect("session a prepares");
    let session_b = fx
        .materializer
        .prepare_new_session(
            NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta()),
        )
        .await
        .expect("session b prepares");
    let cwd_a = session_a.cwd.clone().expect("session a bound cwd");
    let cwd_b = session_b.cwd.clone().expect("session b bound cwd");

    // A linked worktree's `.git` file marks the checkout itself as the
    // workspace root, so each session's index resolves to its own root
    // even though both checkouts share one repository identity.
    let root_a = querymt_agent_index::resolve_workspace_root(&cwd_a);
    let root_b = querymt_agent_index::resolve_workspace_root(&cwd_b);
    assert_ne!(
        root_a, root_b,
        "per-workspace indexes must not share a workspace root"
    );

    // The index manager keys actors by root: distinct roots get
    // distinct workspace indexes (never shared by common repository).
    let manager = querymt_agent_index::WorkspaceIndexManagerActor::new(
        querymt_agent_index::WorkspaceIndexManagerConfig::default(),
    );
    let handle_a =
        querymt_agent_index::get_or_create_workspace_with_timeout(&manager, root_a.clone())
            .await
            .expect("index a");
    let handle_b =
        querymt_agent_index::get_or_create_workspace_with_timeout(&manager, root_b.clone())
            .await
            .expect("index b");
    // The initial index snapshot carries its workspace root.
    let index_a = handle_a.file_index().expect("index a initialized");
    let index_b = handle_b.file_index().expect("index b initialized");
    assert_eq!(index_a.root, root_a);
    assert_eq!(index_b.root, root_b);
    assert_ne!(index_a.root, index_b.root);
}
