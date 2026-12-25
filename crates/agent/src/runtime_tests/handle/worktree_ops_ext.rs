//! API consistency tests for the `querymt/worktree/*` extension surface:
//! list, status, result, and remove report workspace IDs, paths, baselines,
//! lifecycle state, retained recovery refs, and errors consistently, and
//! every operation fails closed when no workspace service is configured.

use super::*;

async fn native_command(
    handle: &AgentRuntime,
    session_id: &str,
    text: &str,
) -> Result<serde_json::Value, crate::acp::protocol::Error> {
    let response = SendAgent::prompt(
        handle,
        crate::acp::protocol::PromptRequest::new(
            session_id.to_owned(),
            vec![crate::acp::protocol::ContentBlock::Text(
                crate::acp::protocol::TextContent::new(text),
            )],
        ),
    )
    .await?;
    Ok(response.meta.unwrap()["querymt.worktree"].clone())
}

#[tokio::test]
async fn native_worktree_commands_are_session_scoped_and_never_invoke_the_model() {
    let f = worktree_fixture(true).await;
    assert!(
        native_command(&f.handle, "unknown", "/worktree list")
            .await
            .is_err()
    );
    let source = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap();
    let source_id = source.session_id.to_string();
    std::fs::write(f.repo.path().join("README.md"), "parent edits\n").unwrap();
    let created = native_command(
        &f.handle,
        &source_id,
        "/worktree create --include-local-changes child",
    )
    .await
    .unwrap();
    let child_id = created["session_id"].as_str().unwrap();
    let workspace_id = created["workspace_id"].as_str().unwrap();
    assert_ne!(source_id, child_id);
    assert_eq!(created["baseline_mode"], "current_working_tree");
    assert_eq!(
        std::fs::read_to_string(
            std::path::Path::new(created["checkout_path"].as_str().unwrap()).join("README.md")
        )
        .unwrap(),
        "parent edits\n"
    );
    let source_row = f
        .storage
        .session_store()
        .get_session(&source_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source_row.cwd.as_deref(), Some(f.repo.path()));
    assert!(
        f.service
            .registry()
            .get_workspace_by_session(&source_id)
            .await
            .unwrap()
            .is_none()
    );
    let status = native_command(&f.handle, child_id, "/worktree status")
        .await
        .unwrap();
    assert_eq!(status["workspace_id"], workspace_id);
    let result = native_command(&f.handle, child_id, "/worktree result")
        .await
        .unwrap();
    assert_eq!(result["workspace_id"], workspace_id);
    let listed = native_command(&f.handle, &source_id, "/worktree list")
        .await
        .unwrap();
    assert_eq!(listed["workspaces"].as_array().unwrap().len(), 1);
    // Refusals are visible replies (a successful turn with `error.code`), not
    // JSON-RPC errors; an actively owned workspace must be archived first.
    let refused = native_command(
        &f.handle,
        &source_id,
        &format!("/worktree remove {workspace_id}"),
    )
    .await
    .unwrap();
    assert_eq!(refused["error"]["code"], "workspace_not_archived");
    for invalid in [
        "/worktree",
        "/worktree list extra",
        "/worktree create --force",
        "/worktree create HEAD name extra",
        "/worktree create --include-local-changes HEAD name",
        "/worktree remove a b",
        "/worktree remove --force",
    ] {
        let reply = native_command(&f.handle, &source_id, invalid)
            .await
            .unwrap_or_else(|err| panic!("{invalid}: {err:?}"));
        assert_eq!(reply["error"]["code"], "invalid_options", "{invalid}");
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains("usage")
        );
    }
    f.handle.shutdown().await;
}

#[tokio::test]
async fn managed_session_views_group_repository_without_losing_execution_paths() {
    use crate::session::projection::{SessionScope, ViewStore};
    let f = worktree_fixture(true).await;
    let source = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap();
    let source_id = source.session_id.to_string();
    let first = native_command(&f.handle, &source_id, "/worktree create")
        .await
        .unwrap();
    let second = native_command(&f.handle, &source_id, "/worktree create")
        .await
        .unwrap();
    let view = f.storage.get_session_list_view(None).await.unwrap();
    // Managed sessions group under the cwd they were created from, i.e.
    // together with their source session, not in a repository group.
    let source_group = crate::worktree::normalize_cwd(f.repo.path());
    assert_eq!(view.groups.len(), 1);
    let group = &view.groups[0];
    assert_eq!(group.cwd.as_deref(), Some(source_group.as_str()));
    assert_eq!(group.sessions.len(), 3);
    let managed: Vec<_> = group
        .sessions
        .iter()
        .filter(|s| s.workspace.is_some())
        .collect();
    assert_eq!(managed.len(), 2);
    assert_ne!(
        managed[0].cwd, managed[1].cwd,
        "execution paths stay distinct"
    );
    let a = managed[0].workspace.as_ref().unwrap();
    let b = managed[1].workspace.as_ref().unwrap();
    assert_eq!(a.repository_id, b.repository_id);
    assert_eq!(a.source_cwd, source_group);
    assert_ne!(a.workspace_id, b.workspace_id);
    let (groups, _, total) = f
        .storage
        .browse_session_groups(None, 10, 10, SessionScope::All)
        .await
        .unwrap();
    assert_eq!(total, 3);
    assert_eq!(groups.len(), 1);
    let group_key = group.cwd.clone();
    let (page, count) = f
        .storage
        .list_group_sessions(group_key.clone(), None, 10, SessionScope::All)
        .await
        .unwrap();
    assert_eq!(count, 3);
    assert_eq!(page.sessions.len(), 3);
    let (items, _, count) = f
        .storage
        .list_session_items(group_key, None, 10, SessionScope::All)
        .await
        .unwrap();
    assert_eq!(count, 3);
    assert_eq!(items.iter().filter(|i| i.workspace.is_some()).count(), 2);
    for created in [first, second] {
        let id = created["session_id"].as_str().unwrap();
        let events = f
            .storage
            .event_journal()
            .load_session_stream(id, None, None)
            .await
            .unwrap();
        assert!(events.iter().any(|event| matches!(&event.kind, crate::events::AgentEventKind::SessionWorkspaceBound { workspace, .. } if workspace.workspace_id == created["workspace_id"].as_str().unwrap())));
    }
    f.handle.shutdown().await;
}

struct WorktreeExtFixture {
    handle: AgentRuntime,
    service: std::sync::Arc<crate::worktree::WorkspaceService>,
    storage: std::sync::Arc<crate::session::sqlite_storage::SqliteStorage>,
    repo: tempfile::TempDir,
    llm: Arc<Mutex<MockLlmProvider>>,
    _storage_root: tempfile::TempDir,
    _plugin_dir: tempfile::TempDir,
}

async fn worktree_fixture(configure_service: bool) -> WorktreeExtFixture {
    worktree_fixture_with(configure_service, crate::worktree::BaselineMode::Commit).await
}

async fn worktree_fixture_with(
    configure_service: bool,
    default_baseline: crate::worktree::BaselineMode,
) -> WorktreeExtFixture {
    worktree_fixture_inner(configure_service, default_baseline, false).await
}

/// Journal that delegates to the real one but rejects the handoff
/// announcement, to prove a committed handoff survives an emit failure.
struct AnnouncementRejectingJournal(Arc<dyn crate::session::projection::EventJournal>);

/// Storage whose journal rejects handoff announcements; everything else is the
/// real SQLite backend.
struct AnnouncementRejectingStorage(Arc<crate::session::sqlite_storage::SqliteStorage>);

impl StorageBackend for AnnouncementRejectingStorage {
    fn session_store(&self) -> Arc<dyn SessionStore> {
        self.0.session_store()
    }
    fn event_journal(&self) -> Arc<dyn crate::session::projection::EventJournal> {
        Arc::new(AnnouncementRejectingJournal(self.0.event_journal()))
    }
    fn view_store(&self) -> Option<Arc<dyn crate::session::projection::ViewStore>> {
        self.0.view_store()
    }
    fn workspace_repository(&self) -> Option<Arc<dyn crate::worktree::WorkspaceRepository>> {
        self.0.workspace_repository()
    }
}

#[async_trait::async_trait]
impl crate::session::projection::EventJournal for AnnouncementRejectingJournal {
    async fn append_durable(
        &self,
        event: &crate::session::projection::NewDurableEvent,
    ) -> crate::session::error::SessionResult<crate::events::DurableEvent> {
        if matches!(
            event.kind,
            crate::events::AgentEventKind::WorktreeOwnershipTransferred { .. }
                | crate::events::AgentEventKind::WorktreeArchived { .. }
        ) {
            return Err(crate::session::error::SessionError::Other(
                "simulated announcement failure".into(),
            ));
        }
        self.0.append_durable(event).await
    }
    async fn append_selection(
        &self,
        event: &crate::session::projection::NewDurableEvent,
        repeat: querymt_agent_core::session::projection::SelectionRepeat,
    ) -> crate::session::error::SessionResult<Option<crate::events::DurableEvent>> {
        self.0.append_selection(event, repeat).await
    }
    async fn max_session_seq(&self, session_id: &str) -> crate::session::error::SessionResult<i64> {
        self.0.max_session_seq(session_id).await
    }
    async fn load_session_stream(
        &self,
        session_id: &str,
        after_seq: Option<i64>,
        limit: Option<usize>,
    ) -> crate::session::error::SessionResult<Vec<crate::events::DurableEvent>> {
        self.0
            .load_session_stream(session_id, after_seq, limit)
            .await
    }
    async fn load_global_stream(
        &self,
        after_seq: Option<i64>,
        limit: Option<usize>,
    ) -> crate::session::error::SessionResult<Vec<crate::events::DurableEvent>> {
        self.0.load_global_stream(after_seq, limit).await
    }
    async fn delete_session_events_range(
        &self,
        session_id: &str,
        from_seq: i64,
        before_seq: Option<i64>,
    ) -> crate::session::error::SessionResult<usize> {
        self.0
            .delete_session_events_range(session_id, from_seq, before_seq)
            .await
    }
    async fn append_durable_from_source(
        &self,
        event: &crate::session::projection::NewDurableEvent,
    ) -> crate::session::error::SessionResult<Option<crate::events::DurableEvent>> {
        self.0.append_durable_from_source(event).await
    }
    async fn latest_source_seq(
        &self,
        session_id: &str,
        source_node_id: &str,
    ) -> crate::session::error::SessionResult<Option<i64>> {
        self.0.latest_source_seq(session_id, source_node_id).await
    }
    async fn remote_sync_cursor(
        &self,
        session_id: &str,
        source_node_id: &str,
    ) -> crate::session::error::SessionResult<Option<i64>> {
        self.0.remote_sync_cursor(session_id, source_node_id).await
    }
    async fn advance_remote_sync_cursor(
        &self,
        session_id: &str,
        source_node_id: &str,
        source_seq: i64,
        complete: bool,
    ) -> crate::session::error::SessionResult<()> {
        self.0
            .advance_remote_sync_cursor(session_id, source_node_id, source_seq, complete)
            .await
    }
    async fn load_remote_session_stream(
        &self,
        session_id: &str,
        source_node_id: &str,
    ) -> crate::session::error::SessionResult<Vec<crate::events::DurableEvent>> {
        self.0
            .load_remote_session_stream(session_id, source_node_id)
            .await
    }
    async fn max_stream_seq(&self, session_id: &str) -> crate::session::error::SessionResult<i64> {
        self.0.max_stream_seq(session_id).await
    }
}

async fn worktree_fixture_inner(
    configure_service: bool,
    default_baseline: crate::worktree::BaselineMode,
    reject_announcements: bool,
) -> WorktreeExtFixture {
    worktree_fixture_tweaked(
        configure_service,
        default_baseline,
        reject_announcements,
        |_| {},
    )
    .await
}

/// Like [`worktree_fixture`] with a service, after `tweak` edited the built
/// agent configuration (its execution policy, its middleware).
async fn worktree_fixture_with_config(
    tweak: impl FnOnce(&mut KernelContext),
) -> WorktreeExtFixture {
    worktree_fixture_tweaked(true, crate::worktree::BaselineMode::Commit, false, tweak).await
}

async fn worktree_fixture_tweaked(
    configure_service: bool,
    default_baseline: crate::worktree::BaselineMode,
    reject_announcements: bool,
    tweak: impl FnOnce(&mut KernelContext),
) -> WorktreeExtFixture {
    worktree_fixture_built(
        configure_service,
        default_baseline,
        reject_announcements,
        None,
        tweak,
    )
    .await
}

/// [`worktree_fixture_tweaked`] with `factory` serving the `mock` provider
/// instead of the scripted mock.
async fn worktree_fixture_built(
    configure_service: bool,
    default_baseline: crate::worktree::BaselineMode,
    reject_announcements: bool,
    factory_override: Option<Arc<dyn querymt::plugin::LLMProviderFactory>>,
    tweak: impl FnOnce(&mut KernelContext),
) -> WorktreeExtFixture {
    worktree_fixture_composed(
        configure_service,
        default_baseline,
        reject_announcements,
        factory_override,
        Vec::new(),
        tweak,
    )
    .await
}

/// A fixture whose handle has the production composition (what
/// `crate::local_handle` installs) with the hooks extension in front of it,
/// as the agent builder lists it: the way a real command hook reaches a
/// handle.
async fn worktree_fixture_with_hooks(hooks: crate::hooks::Hooks) -> WorktreeExtFixture {
    worktree_fixture_composed(
        true,
        crate::worktree::BaselineMode::Commit,
        false,
        None,
        vec![crate::hooks::extension::factory(hooks)],
        |_| {},
    )
    .await
}

/// [`worktree_fixture_built`] with `first` installed before the build's
/// extensions (`crate::local_handle_with_extensions`).
async fn worktree_fixture_composed(
    configure_service: bool,
    default_baseline: crate::worktree::BaselineMode,
    reject_announcements: bool,
    factory_override: Option<Arc<dyn querymt::plugin::LLMProviderFactory>>,
    first: Vec<querymt_agent_kernel::extension::ExtensionFactory>,
    tweak: impl FnOnce(&mut KernelContext),
) -> WorktreeExtFixture {
    let provider = Arc::new(Mutex::new(MockLlmProvider::new()));
    let llm = provider.clone();
    let shared = SharedLlmProvider {
        inner: provider,
        tools: vec![].into_boxed_slice(),
    };
    let (plugin_registry, plugin_dir) = match factory_override {
        Some(factory) => {
            let dir = tempfile::TempDir::new().unwrap();
            let registry = crate::test_utils::mock_plugin_registry_for(dir.path(), factory)
                .expect("plugin registry");
            (registry, dir)
        }
        None => mock_plugin_registry(Arc::new(TestProviderFactory::new(shared)))
            .expect("plugin registry"),
    };

    let storage = Arc::new(
        crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .expect("create sqlite storage"),
    );
    let builder_storage: Arc<dyn StorageBackend> = if reject_announcements {
        Arc::new(AnnouncementRejectingStorage(storage.clone()))
    } else {
        storage.clone()
    };
    let builder = AgentConfigBuilder::new(
        Arc::new(plugin_registry),
        builder_storage,
        LLMParams::new().provider("mock").model("mock-model"),
    )
    .with_tool_policy(ToolPolicy::ProviderOnly);

    let repo = crate::worktree::test_support::init_repo();
    crate::worktree::test_support::commit_files(
        repo.path(),
        "initial",
        &[("README.md", "hello\n")],
    );
    crate::worktree::test_support::materialize(repo.path(), &[("README.md", "hello\n")]);

    let storage_root = tempfile::TempDir::new().unwrap();
    let service = Arc::new(
        crate::worktree::WorkspaceService::new(
            Arc::new(crate::worktree::GixRepoOps::new()),
            storage
                .workspace_repository()
                .expect("sqlite storage exposes a workspace repository"),
            storage_root.path(),
        )
        .with_default_baseline(default_baseline),
    );
    let mut config = builder.build();
    tweak(&mut config);
    let (handle, _schedules) = crate::local_handle_with_workspace(
        Arc::new(config),
        first,
        configure_service.then(|| service.clone()),
    );
    WorktreeExtFixture {
        handle,
        service,
        storage,
        repo,
        llm,
        _storage_root: storage_root,
        _plugin_dir: plugin_dir,
    }
}

fn new_session_request(
    cwd: &std::path::Path,
    session_workspace: Option<serde_json::Value>,
) -> crate::acp::protocol::NewSessionRequest {
    let request = crate::acp::protocol::NewSessionRequest::new(cwd.to_path_buf());
    match session_workspace {
        Some(value) => request.meta(
            serde_json::json!({ "querymt": { "sessionWorkspace": value } })
                .as_object()
                .cloned(),
        ),
        None => request,
    }
}

/// 21.10: workspace support is advertised only when a service is configured.
#[tokio::test]
async fn initialize_advertises_workspace_support_only_with_a_service() {
    use crate::acp::protocol::{InitializeRequest, ProtocolVersion};

    let workspace_meta = |resp: crate::acp::protocol::InitializeResponse| {
        resp.agent_capabilities
            .meta
            .and_then(|meta| meta.get("querymt").cloned())
            .and_then(|querymt| querymt.get("workspace").cloned())
    };

    let without = worktree_fixture(false).await;
    let resp = without
        .handle
        .initialize(InitializeRequest::new(ProtocolVersion::LATEST))
        .await
        .unwrap();
    assert!(workspace_meta(resp).is_none(), "no service, no capability");

    let with = worktree_fixture_with(true, crate::worktree::BaselineMode::CurrentWorkingTree).await;
    let resp = with
        .handle
        .initialize(InitializeRequest::new(ProtocolVersion::LATEST))
        .await
        .unwrap();
    let advertised = workspace_meta(resp).expect("service configured");
    assert_eq!(advertised["supported"], true);
    assert_eq!(advertised["defaultBaseline"], "current_working_tree");
    assert_eq!(advertised["sourceSession"], true);
    assert_eq!(
        advertised["executionModes"],
        serde_json::json!(["local", "worktree"])
    );
}

/// 21.4 + 21.10: an option-less `session/new` stays local with the service
/// enabled (no worktree, no disclosure); an explicit request is isolated and
/// the response discloses the resolved binding.
#[tokio::test]
async fn option_less_session_new_stays_local_and_explicit_request_discloses_binding() {
    let f = worktree_fixture(true).await;

    let local = f
        .handle
        .new_session(new_session_request(f.repo.path(), None))
        .await
        .unwrap();
    assert!(
        local.meta.is_none(),
        "local response carries no workspace meta"
    );
    assert!(
        f.service
            .registry()
            .list_workspaces()
            .await
            .unwrap()
            .is_empty()
    );
    let row = f
        .storage
        .session_store()
        .get_session(&local.session_id.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.cwd.as_deref(), Some(f.repo.path()));

    let isolated = f
        .handle
        .new_session(new_session_request(
            f.repo.path(),
            Some(serde_json::json!({ "execution": "worktree" })),
        ))
        .await
        .unwrap();
    let disclosed = isolated.meta.as_ref().unwrap()["querymt"]["sessionWorkspace"].clone();
    let record = f
        .service
        .registry()
        .get_workspace_by_session(&isolated.session_id.to_string())
        .await
        .unwrap()
        .expect("explicit request is bound");
    assert_eq!(disclosed["workspaceId"], record.id.as_str());
    assert_eq!(disclosed["baseline"], "commit");
    assert_eq!(disclosed["localChangesExcluded"], true);
    assert_eq!(
        disclosed["sessionCwd"],
        record.session_cwd().display().to_string()
    );
    assert_eq!(
        f.service.registry().list_workspaces().await.unwrap().len(),
        1
    );
    f.handle.shutdown().await;
}

/// 21.3: the configured default baseline fills in only an unmade choice; an
/// explicit request value and an explicit ref win; delegates/forks unaffected.
#[tokio::test]
async fn configured_default_baseline_applies_only_to_unpinned_isolation() {
    let f = worktree_fixture_with(true, crate::worktree::BaselineMode::CurrentWorkingTree).await;
    std::fs::write(f.repo.path().join("README.md"), "dirty\n").unwrap();

    let session = |workspace: serde_json::Value| {
        let handle = &f.handle;
        let cwd = f.repo.path().to_path_buf();
        async move {
            handle
                .new_session(new_session_request(&cwd, Some(workspace)))
                .await
                .unwrap()
                .meta
                .unwrap()["querymt"]["sessionWorkspace"]
                .clone()
        }
    };

    // Unpinned: takes the default and discloses it.
    let unpinned = session(serde_json::json!({ "execution": "worktree" })).await;
    assert_eq!(unpinned["baseline"], "current_working_tree");
    assert_eq!(unpinned["localChangesExcluded"], false);
    // Explicit choices win, including an explicit `false`.
    let pinned =
        session(serde_json::json!({ "execution": "worktree", "baseline": "commit" })).await;
    assert_eq!(pinned["baseline"], "commit");
    let off =
        session(serde_json::json!({ "execution": "worktree", "includeLocalChanges": false })).await;
    assert_eq!(off["baseline"], "commit");
    // An explicit ref resolves to commit mode instead of failing validation.
    let by_ref = session(serde_json::json!({ "execution": "worktree", "baseRef": "HEAD" })).await;
    assert_eq!(by_ref["baseline"], "commit");

    // The typed `create` operation resolves the same way and discloses it.
    let source = f
        .handle
        .new_session(new_session_request(f.repo.path(), None))
        .await
        .unwrap()
        .session_id
        .to_string();
    let created = native_command(&f.handle, &source, "/worktree create")
        .await
        .unwrap();
    assert_eq!(created["baseline_mode"], "current_working_tree");
    assert_eq!(created["local_changes_excluded"], false);
    let by_ref = native_command(&f.handle, &source, "/worktree create HEAD")
        .await
        .unwrap();
    assert_eq!(by_ref["baseline_mode"], "commit");
    f.handle.shutdown().await;
}

/// 21.5: errors carry a stable machine-readable code on the ACP surface.
#[tokio::test]
async fn worktree_errors_carry_stable_codes() {
    let code_of = |err: crate::acp::protocol::Error| {
        err.data
            .and_then(|data| data.get("code").and_then(|c| c.as_str().map(str::to_owned)))
    };
    let without = worktree_fixture(false).await;
    let err = without
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/worktree/list",
            raw_params("{}"),
        ))
        .await
        .expect_err("no service");
    assert_eq!(
        code_of(err).as_deref(),
        Some("workspace_service_unavailable")
    );

    let with = worktree_fixture(true).await;
    let err = with
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/worktree/status",
            raw_params(r#"{"workspace_id":"ws-unknown"}"#),
        ))
        .await
        .expect_err("unknown workspace");
    assert_eq!(code_of(err).as_deref(), Some("workspace_not_found"));
}

/// Management creation must surface the same stable isolation code as plain
/// `session/new`, not a generic `session_start_failed`.
#[tokio::test]
async fn management_create_preserves_session_creation_error_codes() {
    let code_of = |err: crate::acp::protocol::Error| {
        err.data
            .and_then(|data| data.get("code").and_then(|c| c.as_str().map(str::to_owned)))
    };
    let f = worktree_fixture(true).await;
    let not_a_repo = tempfile::TempDir::new().unwrap();

    let via_session = f
        .handle
        .new_session(new_session_request(
            not_a_repo.path(),
            Some(serde_json::json!({ "execution": "worktree" })),
        ))
        .await
        .expect_err("unsupported layout");
    let session_code = code_of(via_session).expect("session creation carries a code");
    assert_eq!(session_code, "isolation_unsupported_layout");

    let params = serde_json::json!({ "cwd": not_a_repo.path() }).to_string();
    let via_management = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/worktree/create",
            raw_params(&params),
        ))
        .await
        .expect_err("unsupported layout");
    assert_eq!(
        code_of(via_management).as_deref(),
        Some(session_code.as_str())
    );
}

#[tokio::test]
async fn local_workspace_support_reflects_target_readiness() {
    // A target without its own workspace service must not claim support:
    // delegation preflight would otherwise provision a checkout that the
    // target then rejects, leaking an unowned Ready allocation.
    let without = worktree_fixture(false).await;
    assert!(!without.handle.supports_local_workspaces());
    let with = worktree_fixture(true).await;
    assert!(with.handle.supports_local_workspaces());
}

#[tokio::test]
async fn worktree_operations_fail_closed_without_a_workspace_service() {
    let f = worktree_fixture(false).await;

    let err = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/worktree/list",
            raw_params("{}"),
        ))
        .await
        .expect_err("no workspace service: list must fail closed");
    assert_eq!(
        err.code,
        agent_client_protocol::ErrorCode::INTERNAL_ERROR,
        "err: {err:?}"
    );

    let err = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/worktree/status",
            raw_params(r#"{"workspace_id":"ws-any"}"#),
        ))
        .await
        .expect_err("no workspace service: status must fail closed");
    assert_eq!(
        err.code,
        agent_client_protocol::ErrorCode::INTERNAL_ERROR,
        "err: {err:?}"
    );
}

/// Collection on an agent without a workspace service fails closed on the
/// native and the ACP surface, with the same code.
#[tokio::test]
async fn collection_without_a_workspace_service() {
    let code_of = |err: crate::acp::protocol::Error| {
        err.data
            .and_then(|data| data.get("code").and_then(|c| c.as_str().map(str::to_owned)))
    };
    let f = worktree_fixture(false).await;
    let session = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap();
    let session_id = session.session_id.to_string();

    // A native command reports its failure in the durable reply.
    let native = native_command(&f.handle, &session_id, "/worktree gc --dry-run")
        .await
        .expect("the native reply carries the error");
    let native_code = native["error"]["code"].as_str().map(str::to_owned);

    let params = format!(r#"{{"session_id":"{session_id}","dry_run":true}}"#);
    let err = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/worktree/gc",
            raw_params(&params),
        ))
        .await
        .expect_err("no workspace service: querymt/worktree/gc must fail closed");
    assert_eq!(
        code_of(err).as_deref(),
        Some("workspace_service_unavailable")
    );
    assert_eq!(
        native_code.as_deref(),
        Some("workspace_service_unavailable")
    );
}

/// Explicit top-level publication and immutable review: `/worktree publish`
/// and `querymt/worktree/result` expose baseline-relative changed paths and
/// change kinds, captured HEAD distinct from live state, and never republish
/// on inspection.
#[tokio::test]
async fn explicit_publication_exposes_immutable_baseline_relative_review() {
    let f = worktree_fixture(true).await;
    let session = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap();
    let session_id = session.session_id.to_string();
    let created = native_command(
        &f.handle,
        &session_id,
        "/worktree create --include-local-changes review-target",
    )
    .await
    .unwrap();
    let child_id = created["session_id"].as_str().unwrap().to_string();
    let workspace_id = created["workspace_id"].as_str().unwrap().to_string();
    let checkout = std::path::PathBuf::from(created["checkout_path"].as_str().unwrap());
    let baseline = created["baseline_commit"].as_str().unwrap().to_string();

    // Uncommitted top-level work inside the new workspace.
    std::fs::write(checkout.join("README.md"), "published edit\n").unwrap();
    std::fs::write(checkout.join("new.txt"), "new\n").unwrap();

    // Publishing through the session's own binding.
    let published = native_command(&f.handle, &child_id, "/worktree publish")
        .await
        .unwrap();
    let entry = &published["result"];
    let result_commit = entry["result_commit"].as_str().expect("result commit");
    let result_ref = entry["result_ref"].as_str().expect("result ref");
    assert!(result_ref.starts_with("refs/qmt/results/"), "{result_ref}");
    assert_eq!(entry["baseline_commit"].as_str().unwrap(), baseline);
    assert_eq!(entry["captured_head"].as_str().unwrap(), baseline);
    assert_eq!(entry["verification"], "skipped");
    let changed = entry["changed_paths"].as_array().expect("changed paths");
    let pairs: Vec<(String, String)> = changed
        .iter()
        .map(|c| {
            (
                c["path"].as_str().unwrap().to_string(),
                c["kind"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("README.md".to_string(), "modified".to_string()),
            ("new.txt".to_string(), "added".to_string()),
        ],
        "{published:?}"
    );
    assert_eq!(published["baseline_includes_uncommitted_edits"], true);
    assert!(published["integration_warning"].as_str().is_some());

    // Later edits and a moved HEAD never rewrite the retained review.
    std::fs::write(checkout.join("later.txt"), "later\n").unwrap();
    let reviewed = ext_method_json(
        &f.handle,
        "querymt/worktree/result",
        serde_json::json!({ "workspace_id": workspace_id }),
    )
    .await;
    let results = reviewed["results"].as_array().unwrap();
    assert_eq!(
        results.len(),
        1,
        "inspection never republishes: {reviewed:?}"
    );
    assert_eq!(results[0]["result_commit"].as_str().unwrap(), result_commit);
    assert_eq!(results[0]["changed_paths"], entry["changed_paths"]);
    assert!(
        results[0]["changed_paths"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["path"].as_str() != Some("later.txt"))
    );
    assert_eq!(reviewed["dirty"], true, "live state is reported separately");

    // A second explicit publication gets its own create-only ref.
    let second = native_command(&f.handle, &child_id, "/worktree publish")
        .await
        .unwrap();
    let second_ref = second["result"]["result_ref"].as_str().unwrap();
    assert_ne!(second_ref, result_ref);
    let reviewed = ext_method_json(
        &f.handle,
        "querymt/worktree/result",
        serde_json::json!({ "workspace_id": workspace_id }),
    )
    .await;
    let results = reviewed["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    let refs: Vec<&str> = results
        .iter()
        .filter_map(|r| r["result_ref"].as_str())
        .collect();
    assert!(
        refs.contains(&result_ref),
        "previous ref retained: {reviewed:?}"
    );
    assert!(refs.contains(&second_ref));
}

#[tokio::test]
async fn worktree_lifecycle_reports_ids_paths_baselines_and_errors_consistently() {
    use crate::worktree::SessionCreationOptions;

    let f = worktree_fixture(true).await;

    let session = f
        .storage
        .session_store()
        .create_session(None, None, None, None)
        .await
        .expect("session row");
    let binding = f
        .service
        .allocate_for_new_session(
            f.repo.path(),
            &SessionCreationOptions::isolated_worktree(crate::worktree::BaselineMode::Commit),
        )
        .await
        .unwrap()
        .expect("isolation allocates");
    f.service
        .bind_owner(&binding.record.id, &session.public_id)
        .await
        .unwrap();

    // list: the workspace ID, path, branch, baseline, and owner are all
    // reported consistently with the durable record.
    let list = ext_method_json(&f.handle, "querymt/worktree/list", serde_json::json!({})).await;
    let workspaces = list["workspaces"].as_array().expect("workspaces array");
    assert_eq!(workspaces.len(), 1);
    let entry = &workspaces[0];
    assert_eq!(
        entry["workspace_id"].as_str().unwrap(),
        binding.record.id.to_string()
    );
    assert_eq!(
        entry["checkout_path"].as_str().unwrap(),
        binding.record.checkout_path.display().to_string()
    );
    assert_eq!(
        entry["branch"].as_str().unwrap(),
        binding.record.branch.as_str()
    );
    assert_eq!(entry["lifecycle"].as_str().unwrap(), "ready");
    assert_eq!(entry["baseline_mode"].as_str().unwrap(), "commit");
    assert!(entry["baseline_commit"].as_str().is_some());
    assert_eq!(
        entry["owner_session_id"].as_str().unwrap(),
        session.public_id
    );

    // status: live Git state for the same workspace.
    let status = ext_method_json(
        &f.handle,
        "querymt/worktree/status",
        serde_json::json!({ "workspace_id": binding.record.id.to_string() }),
    )
    .await;
    assert_eq!(status["lifecycle"].as_str().unwrap(), "ready");
    assert_eq!(status["checkout_exists"], true);
    assert_eq!(status["registered"], true);
    assert_eq!(status["dirty"], false);
    assert_eq!(status["clean_for_removal"], true);

    // result: no captured results yet; absence never implies integration.
    let result = ext_method_json(
        &f.handle,
        "querymt/worktree/result",
        serde_json::json!({ "workspace_id": binding.record.id.to_string() }),
    )
    .await;
    assert_eq!(result["results"].as_array().map(Vec::len), Some(0));

    // remove is refused while the workspace has an active owner.
    let err = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/worktree/remove",
            raw_params(&format!(r#"{{"workspace_id":"{}"}}"#, binding.record.id)),
        ))
        .await
        .expect_err("active owner blocks removal");
    assert_eq!(
        err.code,
        agent_client_protocol::ErrorCode::INVALID_REQUEST,
        "err: {err:?}"
    );

    // Unknown workspace IDs are rejected consistently.
    let err = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/worktree/status",
            raw_params(r#"{"workspace_id":"ws-unknown"}"#),
        ))
        .await
        .expect_err("unknown workspace");
    assert_eq!(
        err.code,
        agent_client_protocol::ErrorCode::INVALID_REQUEST,
        "err: {err:?}"
    );

    // Archive inactive execution rather than deleting the session or binding.
    let archived = ext_method_json(
        &f.handle,
        "querymt/worktree/archive",
        serde_json::json!({ "workspace_id": binding.record.id.to_string() }),
    )
    .await;
    assert_eq!(archived["lifecycle"], "archived");
    assert_eq!(archived["owner_session_id"], session.public_id);
    assert!(
        f.storage
            .get_session(&session.public_id)
            .await
            .unwrap()
            .is_some()
    );
    let removed = ext_method_json(
        &f.handle,
        "querymt/worktree/remove",
        serde_json::json!({ "workspace_id": binding.record.id.to_string() }),
    )
    .await;
    assert_eq!(removed["checkout_removed"], true);
    let retained = removed["retained_refs"].as_array().expect("retained refs");
    assert!(
        retained
            .iter()
            .any(|r| r.as_str().unwrap_or_default().contains("baselines")),
        "removal retains the baseline ref: {removed:?}"
    );
}

/// Session-scoped recovery: a fork interrupted after the conversation copy
/// stays non-runnable (pending isolation barrier) until
/// `querymt/worktree/recover` is called with its session id; recovery
/// completes provisioning, releases the barrier, and discloses the fresh
/// working state without ever exposing the source checkout.
#[tokio::test]
async fn ext_recover_releases_a_pending_fork_barrier_by_session_id() {
    use crate::session::store::SessionStore as _;

    let f = worktree_fixture(true).await;
    let source = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap();
    let source_id = source.session_id.to_string();
    std::fs::write(f.repo.path().join("README.md"), "parent edits\n").unwrap();

    // Seed one message so the fork has a fork point, then simulate a crash
    // right after the conversation copy: intent persisted, no workspace.
    let seeded = crate::model::AgentMessage {
        id: "msg-1".to_string(),
        session_id: source_id.clone(),
        role: querymt::chat::ChatRole::User,
        parts: vec![crate::model::MessagePart::Text {
            content: "hello".to_string(),
        }],
        created_at: time::OffsetDateTime::now_utc().unix_timestamp(),
        parent_message_id: None,
        source_provider: None,
        source_model: None,
    };
    f.storage
        .session_store()
        .add_message(&source_id, seeded)
        .await
        .unwrap();
    let intent = crate::session::store::PendingForkIsolation {
        source_session_id: source_id.clone(),
        source_cwd: f.repo.path().to_path_buf(),
        options: crate::worktree::WorkspaceCreationOptions {
            execution: crate::worktree::ExecutionMode::Worktree,
            baseline: crate::worktree::BaselineMode::CurrentWorkingTree,
            base_ref: None,
        },
        handoff_workspace_id: None,
    };
    let fork_id = f
        .storage
        .fork_session_with_isolation_intent(
            &source_id,
            "msg-1",
            crate::session::domain::ForkOrigin::User,
            Some(intent),
        )
        .await
        .unwrap();
    assert!(
        f.storage
            .get_pending_fork_isolation(&fork_id)
            .await
            .unwrap()
            .is_some(),
        "the interrupted fork keeps its startup barrier"
    );
    assert!(
        f.storage
            .workspace_repository()
            .unwrap()
            .get_workspace_by_session(&fork_id)
            .await
            .unwrap()
            .is_none(),
        "no workspace was allocated before the crash"
    );

    // Ambiguous or empty requests are rejected.
    let err = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/worktree/recover",
            raw_params(r#"{"workspace_id":"ws-1","session_id":"sess-1"}"#),
        ))
        .await
        .expect_err("ambiguous recover request");
    assert_eq!(err.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);

    // Session-scoped recovery completes provisioning and releases the barrier.
    let recovered = ext_method_json(
        &f.handle,
        "querymt/worktree/recover",
        serde_json::json!({ "session_id": fork_id }),
    )
    .await;
    assert_eq!(recovered["session_id"], fork_id);
    let workspace = &recovered["sessionWorkspace"];
    assert_eq!(workspace["execution"], "worktree");
    assert_eq!(workspace["disclosure"], "fresh-working-state");
    let session_cwd = std::path::PathBuf::from(workspace["sessionCwd"].as_str().unwrap());
    assert_ne!(session_cwd, f.repo.path());
    assert_eq!(
        std::fs::read_to_string(session_cwd.join("README.md")).unwrap(),
        "parent edits\n",
        "the recovered checkout reflects the source's current contents"
    );
    assert!(
        f.storage
            .get_pending_fork_isolation(&fork_id)
            .await
            .unwrap()
            .is_none(),
        "the startup barrier is released"
    );
    let owned = f
        .service
        .registry()
        .get_workspace_by_session(&fork_id)
        .await
        .unwrap()
        .expect("recovery binds the fork as single owner");
    assert_eq!(owned.lifecycle, crate::worktree::WorkspaceLifecycle::Ready);
    // Source row was never moved.
    let source_row = f.storage.get_session(&source_id).await.unwrap().unwrap();
    assert_eq!(source_row.cwd.as_deref(), Some(f.repo.path()));
}

#[tokio::test]
async fn worktree_create_child_is_nested_under_its_source_in_the_same_group() {
    use crate::session::projection::{SessionScope, ViewStore};
    let f = worktree_fixture(true).await;
    let source = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap();
    let source_id = source.session_id.to_string();
    let created = native_command(&f.handle, &source_id, "/worktree create")
        .await
        .unwrap();
    let child_id = created["session_id"].as_str().unwrap().to_string();

    // Lineage is persisted with the session row; it is not delegation.
    let child = f
        .storage
        .session_store()
        .get_session(&child_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        child.fork_origin,
        Some(crate::session::domain::ForkOrigin::Worktree)
    );
    let record = f
        .service
        .registry()
        .get_workspace_by_session(&child_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        record.ownership.parent_session_id.as_deref(),
        Some(source_id.as_str())
    );
    assert_eq!(
        record.source_cwd,
        crate::worktree::normalize_cwd(f.repo.path())
    );

    // Same group as the source, nested and counted, with workspace metadata.
    let view = f.storage.get_session_list_view(None).await.unwrap();
    assert_eq!(view.groups.len(), 1);
    let listed = view.groups[0]
        .sessions
        .iter()
        .find(|s| s.session_id == child_id)
        .unwrap();
    assert_eq!(
        listed.parent_session_id.as_deref(),
        Some(source_id.as_str())
    );
    assert!(listed.workspace.is_some());
    let parent = view.groups[0]
        .sessions
        .iter()
        .find(|s| s.session_id == source_id)
        .unwrap();
    assert_eq!(parent.fork_count, 1);
    assert!(parent.has_children);

    // Scoped listings: forks include it, delegates do not, children page it.
    let (forks, _, _) = f
        .storage
        .list_session_items(None, None, 10, SessionScope::Forks)
        .await
        .unwrap();
    assert!(forks.iter().any(|s| s.session_id == child_id));
    let (delegates, _, _) = f
        .storage
        .list_session_items(None, None, 10, SessionScope::Delegates)
        .await
        .unwrap();
    assert!(delegates.is_empty());
    let (children, total) = f
        .storage
        .list_session_children(source_id.clone(), None, 10)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(children.sessions[0].session_id, child_id);

    // Shared-checkout permission is not granted by lineage.
    let shared = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            std::path::PathBuf::from(created["session_cwd"].as_str().unwrap()),
        ))
        .await;
    assert!(shared.is_err(), "lineage must not grant checkout sharing");
    f.handle.shutdown().await;
}

#[tokio::test]
async fn worktree_create_rejects_unknown_source_before_allocating() {
    let f = worktree_fixture(true).await;
    let err = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/worktree/create",
            raw_params(&format!(
                r#"{{"cwd":"{}","source_session_id":"no-such-session"}}"#,
                f.repo.path().display()
            )),
        ))
        .await
        .expect_err("unknown source");
    let code = err
        .data
        .and_then(|d| d.get("code").and_then(|c| c.as_str().map(str::to_owned)));
    assert_eq!(code.as_deref(), Some("invalid_options"));
    assert!(
        f.service
            .registry()
            .list_workspaces()
            .await
            .unwrap()
            .is_empty()
    );
    f.handle.shutdown().await;
}

async fn isolated_session(f: &WorktreeExtFixture, cwd: &std::path::Path) -> String {
    let mut meta = serde_json::Map::new();
    meta.insert(
        "querymt".into(),
        serde_json::json!({ "sessionWorkspace": { "execution": "worktree" } }),
    );
    f.handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(cwd.to_path_buf()).meta(meta))
        .await
        .unwrap()
        .session_id
        .to_string()
}

/// Groups, children, disclosure and search agree across the lineage cases:
/// worktree child nested, isolated root in the source group, nested isolation
/// staying in the original group, archived/removed workspaces not moving,
/// delegates hidden, and local sessions carrying no workspace metadata.
#[tokio::test]
async fn source_cwd_grouping_lineage_and_disclosure_agree_across_views() {
    use crate::session::projection::{SessionScope, ViewStore};
    use crate::worktree::WorkspaceLifecycle as L;

    let f = worktree_fixture(true).await;
    let group = crate::worktree::normalize_cwd(f.repo.path());
    let source_id = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap()
        .session_id
        .to_string();

    // Isolated root without a source sits in the source cwd group.
    let root_id = isolated_session(&f, f.repo.path()).await;
    let registry = f.service.registry();
    let root = registry
        .get_workspace_by_session(&root_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(root.source_cwd, group);
    assert_eq!(root.ownership.parent_session_id, None);

    // Nested isolation (from inside the managed checkout) keeps the group.
    let nested_id = isolated_session(&f, &root.session_cwd()).await;
    let nested = registry
        .get_workspace_by_session(&nested_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(nested.source_cwd, group);

    // A worktree child of the source nests under it.
    let created = native_command(&f.handle, &source_id, "/worktree create")
        .await
        .unwrap();
    let child_id = created["session_id"].as_str().unwrap().to_string();

    // A delegate stays hidden from fork/children views.
    let delegate = f
        .storage
        .session_store()
        .create_session(
            None,
            Some(f.repo.path().to_path_buf()),
            Some(source_id.clone()),
            Some(crate::session::domain::ForkOrigin::Delegation),
        )
        .await
        .unwrap();

    let view = f.storage.get_session_list_view(None).await.unwrap();
    assert_eq!(view.groups.len(), 1, "one project group: {view:?}");
    assert_eq!(view.groups[0].cwd.as_deref(), Some(group.as_str()));
    let (children, total) = f
        .storage
        .list_session_children(source_id.clone(), None, 10)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(children.sessions[0].session_id, child_id);
    assert!(
        children
            .sessions
            .iter()
            .all(|s| s.session_id != delegate.public_id)
    );
    let (delegates, _, _) = f
        .storage
        .list_session_items(None, None, 20, SessionScope::Delegates)
        .await
        .unwrap();
    assert_eq!(delegates.len(), 1);

    // ACP list: `children` + parentSessionId pages one parent's children;
    // managed entries carry `querymt.workspace`, local ones do not.
    let view_store: std::sync::Arc<dyn ViewStore> = f.storage.clone();
    let mut meta = serde_json::Map::new();
    meta.insert("sessionScope".into(), "children".into());
    meta.insert(
        "querymt".into(),
        serde_json::json!({ "parentSessionId": source_id }),
    );
    let page = crate::api::AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        crate::acp::protocol::ListSessionsRequest::new().meta(meta),
    )
    .await
    .unwrap();
    assert_eq!(page.sessions.len(), 1);
    let ws = &page.sessions[0].meta.as_ref().unwrap()["querymt"]["workspace"];
    assert_eq!(ws["sourceCwd"], group.as_str());
    assert_eq!(ws["lifecycle"], "ready");
    assert_eq!(ws["ownerSessionId"], child_id.as_str());
    assert_eq!(ws["baselineMode"], "commit");
    assert!(ws["workspaceId"].is_string() && ws["branch"].is_string());
    let all = crate::api::AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        crate::acp::protocol::ListSessionsRequest::new(),
    )
    .await
    .unwrap();
    let local = all
        .sessions
        .iter()
        .find(|s| s.session_id.to_string() == source_id)
        .unwrap();
    assert!(
        local
            .meta
            .as_ref()
            .is_none_or(|m| m.get("querymt").is_none()),
        "local sessions carry no workspace metadata"
    );

    // Managed `session/load` discloses the binding; a local load does not.
    let loaded = f
        .handle
        .load_session(crate::acp::protocol::LoadSessionRequest::new(
            child_id.clone(),
            std::path::PathBuf::from(created["session_cwd"].as_str().unwrap()),
        ))
        .await
        .unwrap();
    let disclosed = &loaded.meta.as_ref().unwrap()["querymt"]["sessionWorkspace"];
    assert_eq!(disclosed["workspaceId"], created["workspace_id"]);
    assert_eq!(disclosed["checkoutPath"], created["checkout_path"]);
    let local_load = f
        .handle
        .load_session(crate::acp::protocol::LoadSessionRequest::new(
            source_id.clone(),
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap();
    assert!(
        local_load
            .meta
            .as_ref()
            .is_none_or(|m| m.get("querymt").is_none())
    );

    // Search groups match browse groups.
    for id in [&source_id, &root_id, &nested_id, &child_id] {
        f.storage
            .session_store()
            .set_session_name(id, Some("grpneedle".into()))
            .await
            .unwrap();
    }
    let (found, _, _) = f
        .storage
        .search_sessions("grpneedle".into(), None, 10, SessionScope::All)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].cwd.as_deref(), Some(group.as_str()));
    let (browsed, _, _) = f
        .storage
        .browse_session_groups(None, 10, 10, SessionScope::All)
        .await
        .unwrap();
    assert_eq!(browsed.len(), 1);
    assert_eq!(browsed[0].cwd, found[0].cwd);

    // Archived and removed workspaces keep their group.
    for (from, to) in [
        (L::Ready, L::Archived),
        (L::Archived, L::Removing),
        (L::Removing, L::Removed),
    ] {
        assert!(
            registry
                .transition_lifecycle(&root.id, from, to)
                .await
                .unwrap()
        );
        let (groups, _, _) = f
            .storage
            .browse_session_groups(None, 10, 10, SessionScope::All)
            .await
            .unwrap();
        assert_eq!(groups.len(), 1, "{to} must not move the session");
        let (_, count) = f
            .storage
            .list_group_sessions(Some(group.clone()), None, 20, SessionScope::All)
            .await
            .unwrap();
        assert_eq!(count, 5);
    }
    let kept = registry.get_workspace(&root.id).await.unwrap().unwrap();
    assert_eq!(kept.source_cwd, group);
    f.handle.shutdown().await;
}

/// 24.2: handoff moves ownership to a fresh session in the same checkout and
/// leaves files, branch and baseline untouched; refusals create nothing.
#[tokio::test]
async fn handoff_moves_ownership_without_touching_the_checkout() {
    use crate::session::store::SessionStore as _;
    use crate::worktree::{WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let previous = isolated_session(&f, f.repo.path()).await;
    let before = f
        .service
        .registry()
        .get_workspace_by_session(&previous)
        .await
        .unwrap()
        .unwrap();
    std::fs::write(before.session_cwd().join("README.md"), "owner edits\n").unwrap();

    let sessions_before = f.storage.list_sessions().await.unwrap().len();
    let response = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(previous.clone()),
            Default::default(),
        )
        .await
        .unwrap();

    assert_eq!(response.previous_session_id, previous);
    assert_eq!(response.workspace_id, before.id.to_string());
    assert_eq!(
        response.checkout_path,
        before.checkout_path.display().to_string()
    );
    assert_eq!(response.branch, before.branch.as_str());
    assert!(!response.summary_seeded);
    assert_eq!(
        std::fs::read_to_string(before.session_cwd().join("README.md")).unwrap(),
        "owner edits\n",
        "files are untouched"
    );

    let after = f
        .service
        .registry()
        .get_workspace_by_session(&response.session_id)
        .await
        .unwrap()
        .expect("successor owns the workspace");
    assert_eq!(after.id, before.id);
    assert_eq!(after.baseline, before.baseline);
    assert_eq!(after.branch, before.branch);
    assert!(
        f.service
            .registry()
            .get_workspace_by_session(&previous)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        f.service
            .registry()
            .transferred_to(&previous)
            .await
            .unwrap()
            .as_deref(),
        Some(response.session_id.as_str())
    );

    // Successor: parent = previous, origin worktree, no copied history, barrier released.
    let row = f
        .storage
        .get_session(&response.session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.fork_origin.map(|o| o.to_string()).as_deref(),
        Some("worktree")
    );
    assert_eq!(row.cwd.as_deref(), Some(before.session_cwd().as_path()));
    assert!(
        f.storage
            .get_pending_fork_isolation(&response.session_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.storage
            .get_history(&response.session_id)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        f.storage.list_sessions().await.unwrap().len(),
        sessions_before + 1
    );

    // The previous owner no longer owns anything: a second handoff is refused
    // with a stable code and creates nothing.
    let err = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(previous),
            Default::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "owner_transferred");
    assert_eq!(
        f.storage.list_sessions().await.unwrap().len(),
        sessions_before + 1
    );
}

/// Removing a workspace that must hold nothing checks it again once its
/// owner is stopped: a changed workspace stays `Ready`, unarchived, with its
/// files; an unchanged one is archived and removed as before.
#[tokio::test]
async fn remove_if_unchanged_keeps_a_changed_workspace_ready() {
    use crate::worktree::{WorkspaceLifecycle, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = f
        .service
        .registry()
        .get_workspace_by_session(&owner)
        .await
        .unwrap()
        .unwrap();
    let edited = record.session_cwd().join("README.md");
    std::fs::write(&edited, "owner edits\n").unwrap();
    let target = WorkspaceTarget::Workspace(record.id.to_string());
    let soon = || tokio::time::Instant::now() + std::time::Duration::from_secs(5);

    // Another session's workspace is not this attempt's to remove: refused
    // before its owner is stopped.
    let err = ops
        .remove_if_unchanged(&f.handle, &target, Some("some-other-session"), soon())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "not_owner", "{err}");
    let err = ops
        .remove_if_unchanged(&f.handle, &target, None, soon())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "not_owner", "{err}");

    let err = ops
        .remove_if_unchanged(&f.handle, &target, Some(&owner), soon())
        .await
        .unwrap_err();

    assert_eq!(err.code(), "workspace_changed", "{err}");
    let kept = ops.lookup(record.id.as_str()).await.unwrap();
    assert_eq!(kept.lifecycle, WorkspaceLifecycle::Ready);
    assert_eq!(std::fs::read_to_string(&edited).unwrap(), "owner edits\n");

    // Undo the edit: nothing is left, so the workspace goes.
    std::fs::write(&edited, "hello\n").unwrap();
    ops.remove_if_unchanged(&f.handle, &target, Some(&owner), soon())
        .await
        .unwrap();
    let removed = ops.lookup(record.id.as_str()).await.unwrap();
    assert_eq!(removed.lifecycle, WorkspaceLifecycle::Removed);
}

/// A clean checkout at its baseline commit but off its managed branch (here a
/// detached HEAD) is one that removal refuses: it is kept `Ready` with its
/// owner, never archived first and left behind unusable.
#[tokio::test]
async fn remove_if_unchanged_keeps_a_checkout_off_its_branch_ready() {
    use crate::worktree::{WorkspaceLifecycle, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = f
        .service
        .registry()
        .get_workspace_by_session(&owner)
        .await
        .unwrap()
        .unwrap();
    git_cmd(&record.checkout_path, &["checkout", "--detach"]);
    let target = WorkspaceTarget::Workspace(record.id.to_string());

    let err = ops
        .remove_if_unchanged(
            &f.handle,
            &target,
            Some(&owner),
            tokio::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .await
        .unwrap_err();

    assert_eq!(err.code(), "workspace_changed", "{err}");
    let kept = ops.lookup(record.id.as_str()).await.unwrap();
    assert_eq!(kept.lifecycle, WorkspaceLifecycle::Ready);
    assert_eq!(
        kept.ownership.owner_session_id.as_deref(),
        Some(owner.as_str())
    );
    assert!(record.checkout_path.is_dir());
}

/// The wait for the owner and the lease ends at the caller's deadline, with
/// the workspace untouched.
#[tokio::test]
async fn remove_if_unchanged_gives_up_at_its_deadline() {
    use crate::worktree::{WorkspaceLifecycle, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = f
        .service
        .registry()
        .get_workspace_by_session(&owner)
        .await
        .unwrap()
        .unwrap();
    // Another executor in the checkout keeps the exclusive lease out.
    let _activity = crate::worktree::gate::CheckoutActivityLease::acquire(
        f.service.storage_root(),
        &record.checkout_path,
        false,
    )
    .expect("a shared activity lease");
    let target = WorkspaceTarget::Workspace(record.id.to_string());

    let started = tokio::time::Instant::now();
    let err = ops
        .remove_if_unchanged(
            &f.handle,
            &target,
            Some(&owner),
            started + std::time::Duration::from_millis(200),
        )
        .await
        .unwrap_err();

    assert_eq!(err.code(), "owner_active", "{err}");
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    let kept = ops.lookup(record.id.as_str()).await.unwrap();
    assert_eq!(kept.lifecycle, WorkspaceLifecycle::Ready);
}

/// 24.2: a checkout with other live execution refuses the handoff and
/// nothing is created or moved.
#[tokio::test]
async fn handoff_is_refused_while_the_checkout_has_other_activity() {
    use crate::session::store::SessionStore as _;
    use crate::worktree::{WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = f
        .service
        .registry()
        .get_workspace_by_session(&owner)
        .await
        .unwrap()
        .unwrap();

    // A shared delegate (or another process) holds a shared activity lease.
    let _delegate = crate::worktree::gate::CheckoutActivityLease::acquire(
        f.service.storage_root(),
        &record.checkout_path,
        false,
    )
    .unwrap();
    let sessions_before = f.storage.list_sessions().await.unwrap().len();

    let err = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(owner.clone()),
            Default::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "owner_active");
    assert_eq!(
        f.storage.list_sessions().await.unwrap().len(),
        sessions_before
    );
    let unchanged = f
        .service
        .registry()
        .get_workspace(&record.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        unchanged.ownership.owner_session_id.as_deref(),
        Some(owner.as_str())
    );
    assert_eq!(
        f.service.registry().transferred_to(&owner).await.unwrap(),
        None
    );
}

/// 24.3: crash after the successor row, before the transfer. The successor is
/// non-runnable; recovery completes the transfer, leaving exactly one owner.
#[tokio::test]
async fn handoff_crash_before_transfer_is_completed_by_recovery() {
    use crate::session::store::SessionStore as _;
    use crate::worktree::HandoffHost as _;

    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = f
        .service
        .registry()
        .get_workspace_by_session(&owner)
        .await
        .unwrap()
        .unwrap();

    // Interrupted right after the barrier session was written.
    let successor = f
        .handle
        .create_pending_successor(&owner, &record, None)
        .await
        .unwrap();
    assert!(
        f.storage
            .get_pending_fork_isolation(&successor)
            .await
            .unwrap()
            .is_some()
    );
    let registry = f.service.registry();
    assert_eq!(
        registry
            .get_workspace_by_session(&owner)
            .await
            .unwrap()
            .unwrap()
            .id,
        record.id,
        "the previous owner still owns the workspace"
    );
    assert!(
        registry
            .get_workspace_by_session(&successor)
            .await
            .unwrap()
            .is_none()
    );

    // The successor never runs unowned: load is refused while pending.
    let load = f
        .handle
        .load_session(crate::acp::protocol::LoadSessionRequest::new(
            successor.clone(),
            record.session_cwd(),
        ))
        .await;
    assert!(load.is_err(), "a pending successor must not load");

    // Explicit recovery completes the transfer.
    f.handle
        .session_materializer
        .recover_pending_fork(&successor)
        .await
        .unwrap();
    assert!(
        f.storage
            .get_pending_fork_isolation(&successor)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        registry
            .get_workspace_by_session(&successor)
            .await
            .unwrap()
            .unwrap()
            .id,
        record.id
    );
    assert!(
        registry
            .get_workspace_by_session(&owner)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        registry.transferred_to(&owner).await.unwrap().as_deref(),
        Some(successor.as_str())
    );
    // Recovery is idempotent: a retry changes nothing and creates no second owner.
    f.handle
        .session_materializer
        .recover_pending_fork(&successor)
        .await
        .unwrap_err();
    assert_eq!(registry.list_workspaces().await.unwrap().len(), 1);
}

/// 24.3: crash after the transfer, before the barrier release. The successor
/// already owns the workspace but stays non-runnable until recovery.
#[tokio::test]
async fn handoff_crash_after_transfer_leaves_a_recoverable_non_runnable_successor() {
    use crate::session::store::SessionStore as _;
    use crate::worktree::HandoffHost as _;

    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let registry = f.service.registry();
    let record = registry
        .get_workspace_by_session(&owner)
        .await
        .unwrap()
        .unwrap();

    let successor = f
        .handle
        .create_pending_successor(&owner, &record, None)
        .await
        .unwrap();
    registry
        .transfer_owner(&record.id, &owner, &successor)
        .await
        .unwrap();

    assert!(
        f.storage
            .get_pending_fork_isolation(&successor)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        f.handle
            .load_session(crate::acp::protocol::LoadSessionRequest::new(
                successor.clone(),
                record.session_cwd(),
            ))
            .await
            .is_err(),
        "an owning successor stays non-runnable until the barrier is released"
    );

    f.handle
        .session_materializer
        .recover_pending_fork(&successor)
        .await
        .unwrap();
    assert!(
        f.storage
            .get_pending_fork_isolation(&successor)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        registry
            .get_workspace_by_session(&successor)
            .await
            .unwrap()
            .unwrap()
            .id,
        record.id
    );
    assert_eq!(registry.list_workspaces().await.unwrap().len(), 1);
}

async fn seed_history(f: &WorktreeExtFixture, session_id: &str) {
    f.storage
        .session_store()
        .add_message(
            session_id,
            crate::model::AgentMessage {
                id: format!("seed-{session_id}"),
                session_id: session_id.to_string(),
                role: querymt::chat::ChatRole::User,
                parts: vec![crate::model::MessagePart::Text {
                    content: "please refactor the parser".to_string(),
                }],
                created_at: time::OffsetDateTime::now_utc().unix_timestamp(),
                parent_message_id: None,
                source_provider: None,
                source_model: None,
            },
        )
        .await
        .unwrap();
}

/// 24.4: the default handoff carries no history; `summary` seeds the
/// successor with a summary of the previous conversation.
#[tokio::test]
async fn handoff_summary_is_opt_in_and_seeds_the_successor() {
    use crate::session::store::SessionStore as _;
    use crate::worktree::{HandoffOptions, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    f.llm.lock().await.expect_chat().returning(|_| {
        Ok(crate::test_utils::MockChatResponse::text_only("parser refactor in progress").into())
    });
    let ops = WorktreeOps::new(f.service.clone());

    let first = isolated_session(&f, f.repo.path()).await;
    seed_history(&f, &first).await;
    let clean = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(first),
            HandoffOptions::default(),
        )
        .await
        .unwrap();
    assert!(!clean.summary_seeded);
    assert!(
        f.storage
            .get_history(&clean.session_id)
            .await
            .unwrap()
            .is_empty()
    );

    // Hand off again from the successor, this time with a summary of the
    // (seeded) conversation.
    seed_history(&f, &clean.session_id).await;
    let seeded = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(clean.session_id.clone()),
            HandoffOptions {
                name: Some("next".into()),
                summary: true,
            },
        )
        .await
        .unwrap();
    assert!(seeded.summary_seeded);
    let history = f.storage.get_history(&seeded.session_id).await.unwrap();
    assert!(
        history.iter().any(|m| m.parts.iter().any(|p| matches!(
            p,
            crate::model::MessagePart::Compaction { summary, .. }
                if summary == "parser refactor in progress"
        ))),
        "the summary is the successor's initial context: {history:?}"
    );
}

/// 24.4: a summarizer failure fails the handoff before the transfer.
#[tokio::test]
async fn handoff_summary_failure_creates_nothing_and_keeps_ownership() {
    use crate::session::store::SessionStore as _;
    use crate::worktree::{HandoffOptions, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    f.llm
        .lock()
        .await
        .expect_chat()
        .returning(|_| Err(querymt::error::LLMError::GenericError("boom".into())));
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    seed_history(&f, &owner).await;
    let sessions_before = f.storage.list_sessions().await.unwrap().len();

    let err = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(owner.clone()),
            HandoffOptions {
                name: None,
                summary: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "summary_failed");
    assert_eq!(
        f.storage.list_sessions().await.unwrap().len(),
        sessions_before
    );
    assert!(
        f.service
            .registry()
            .get_workspace_by_session(&owner)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        f.service.registry().transferred_to(&owner).await.unwrap(),
        None
    );
}

/// The handoff summary is sent where `[agent.execution.compaction]` says, as
/// any compaction is: a provider without a model is refused before a request.
#[tokio::test]
async fn handoff_summary_follows_the_compaction_policy_and_sends_nothing_when_refused() {
    use crate::worktree::{HandoffOptions, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture_with_config(|config| {
        config.execution_policy.compaction.provider = Some("other".into());
    })
    .await;
    f.llm.lock().await.expect_chat().times(0);
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    seed_history(&f, &owner).await;

    let err = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(owner),
            HandoffOptions {
                name: None,
                summary: true,
            },
        )
        .await
        .unwrap_err();

    assert_eq!(err.code(), "summary_failed");
    assert!(
        err.to_string().contains("needs a compaction model"),
        "{err}"
    );
}

/// A budget refusal of the handoff summary says so instead of blaming the
/// provider, and nothing is sent.
#[tokio::test]
async fn handoff_summary_reports_a_price_limit_refusal() {
    use crate::worktree::{HandoffOptions, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture_with_config(|config| {
        // A zero cap is already reached by a cycle with no spend.
        config
            .middleware_drivers
            .push(Arc::new(crate::middleware::LimitsMiddleware::new(
                crate::middleware::LimitsConfig::default().max_price_usd(0.0),
            )));
    })
    .await;
    f.llm.lock().await.expect_chat().times(0);
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    seed_history(&f, &owner).await;

    let err = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(owner),
            HandoffOptions {
                name: None,
                summary: true,
            },
        )
        .await
        .unwrap_err();

    assert_eq!(err.code(), "summary_failed");
    assert!(err.to_string().contains("price limit reached"), "{err}");
}

/// Compaction hooks that record their stdin under a temporary directory
/// (`pre.json`, `post.json`) and answer with the given JSON.
fn recording_compaction_hooks(
    pre_output: &str,
    post_output: &str,
) -> (tempfile::TempDir, crate::hooks::Hooks) {
    use crate::hooks::{HookCommandConfig, HookHandlerConfig, HooksConfig, MatcherGroupConfig};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().display();
    let group = |file: &str, output: &str| {
        vec![MatcherGroupConfig {
            matcher: None,
            hooks: vec![HookHandlerConfig::Command(HookCommandConfig {
                command: format!("cat > '{path}/{file}'; printf '%s' '{output}'"),
                timeout_sec: Some(5),
                ..HookCommandConfig::default()
            })],
        }]
    };
    let hooks = crate::hooks::Hooks::new(HooksConfig {
        enabled: true,
        pre_compaction: group("pre.json", pre_output),
        post_compaction: group("post.json", post_output),
        ..HooksConfig::default()
    })
    .unwrap();
    (dir, hooks)
}

/// What a recorded compaction hook was told, or `None` when it never ran.
fn hook_input(dir: &tempfile::TempDir, file: &str) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(dir.path().join(file)).ok()?;
    Some(serde_json::from_str(&text).unwrap())
}

/// A fixture whose agent runs `hooks`, and a handoff-ready owner with history.
async fn hooked_owner(hooks: crate::hooks::Hooks) -> (WorktreeExtFixture, String) {
    let f = worktree_fixture_with_hooks(hooks).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    seed_history(&f, &owner).await;
    (f, owner)
}

/// The text of the compaction summary the successor was seeded with.
async fn seeded_summary(f: &WorktreeExtFixture, successor: &str) -> String {
    use crate::session::store::SessionStore as _;
    f.storage
        .get_history(successor)
        .await
        .unwrap()
        .iter()
        .flat_map(|message| message.parts.iter())
        .find_map(|part| match part {
            crate::model::MessagePart::Compaction { summary, .. } => Some(summary.clone()),
            _ => None,
        })
        .expect("the successor starts with a compaction summary")
}

/// Stores `owner`'s history as a compaction pair followed by the given
/// messages (a compaction notice and a tool baseline, say), in order.
async fn store_compacted_history(
    f: &WorktreeExtFixture,
    owner: &str,
    summary: &str,
    after: Vec<Vec<crate::model::MessagePart>>,
) {
    use crate::session::store::SessionStore as _;
    let store = f.storage.session_store();
    let (request, answer) =
        crate::session::compaction::SessionCompaction::create_compaction_messages(
            owner, summary, 10,
        );
    store.add_message(owner, request).await.unwrap();
    store.add_message(owner, answer).await.unwrap();
    for parts in after {
        let mut message =
            crate::model::AgentMessage::new(owner.to_string(), querymt::chat::ChatRole::User);
        message.parts = parts;
        store.add_message(owner, message).await.unwrap();
    }
}

fn continuation_and_baseline() -> Vec<Vec<crate::model::MessagePart>> {
    vec![
        vec![crate::model::MessagePart::Notice {
            source: crate::model::NoticeSource::Compaction,
            content: "continue the task".to_string(),
        }],
        vec![crate::model::MessagePart::ToolBaseline {
            tools: Vec::new(),
            origin: "mock/mock-model".to_string(),
        }],
    ]
}

const BLOCK_OUTPUT: &str = r#"{"decision":"block","reason":"policy says no"}"#;

fn hook_summary_output(summary: &str) -> String {
    serde_json::json!({"hook_specific_output": {
        "hook_event_name": "pre_compaction", "compaction": {"summary": summary}
    }})
    .to_string()
}

/// A `pre_compaction` hook that blocks refuses the handoff summary, and both
/// hooks are told the handoff trigger, the owner and one turn id.
#[tokio::test]
async fn hook_blocks_a_handoff_summary() {
    use crate::worktree::{HandoffHost as _, HandoffSummary};

    let (hook_dir, hooks) = recording_compaction_hooks(BLOCK_OUTPUT, "{}");
    let (f, owner) = hooked_owner(hooks).await;
    f.llm.lock().await.expect_chat().times(0);

    let outcome = f.handle.summarize(&owner).await.unwrap();

    assert_eq!(outcome, HandoffSummary::Blocked("policy says no".into()));
    let pre = hook_input(&hook_dir, "pre.json").expect("pre_compaction ran");
    assert_eq!(pre["trigger"], "handoff");
    assert_eq!(pre["session_id"], owner.as_str());
    assert!(
        !pre["turn_id"].as_str().unwrap().is_empty(),
        "a handoff summary has a turn id: {pre}"
    );
    assert!(
        hook_input(&hook_dir, "post.json").is_none(),
        "a blocked summary reaches no post hook"
    );
}

/// A blocked handoff summary refuses the handoff before anything is created.
#[tokio::test]
async fn handoff_summary_blocked_by_a_hook() {
    use crate::session::store::SessionStore as _;
    use crate::worktree::{HandoffOptions, WorkspaceTarget, WorktreeOps};

    let (_hook_dir, hooks) = recording_compaction_hooks(BLOCK_OUTPUT, "{}");
    let (f, owner) = hooked_owner(hooks).await;
    f.llm.lock().await.expect_chat().times(0);
    let ops = WorktreeOps::new(f.service.clone());
    let sessions_before = f.storage.list_sessions().await.unwrap().len();

    let err = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(owner.clone()),
            HandoffOptions {
                name: None,
                summary: true,
            },
        )
        .await
        .unwrap_err();

    assert_eq!(err.code(), "summary_blocked");
    assert!(err.to_string().contains("policy says no"), "{err}");
    assert_eq!(
        f.storage.list_sessions().await.unwrap().len(),
        sessions_before,
        "no session row was created"
    );
    assert!(
        f.service
            .registry()
            .get_workspace_by_session(&owner)
            .await
            .unwrap()
            .is_some(),
        "the owner still owns the workspace"
    );
    assert_eq!(
        f.service.registry().transferred_to(&owner).await.unwrap(),
        None
    );
}

/// A summary a `pre_compaction` hook supplies is used as it is: no request.
#[tokio::test]
async fn hook_supplies_a_handoff_summary() {
    use crate::worktree::{HandoffOptions, WorkspaceTarget, WorktreeOps};

    let (hook_dir, hooks) =
        recording_compaction_hooks(&hook_summary_output("Valid summary from the hook"), "{}");
    let (f, owner) = hooked_owner(hooks).await;
    f.llm.lock().await.expect_chat().times(0);
    let ops = WorktreeOps::new(f.service.clone());

    let response = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(owner),
            HandoffOptions {
                name: None,
                summary: true,
            },
        )
        .await
        .unwrap();

    assert!(response.summary_seeded);
    assert_eq!(
        seeded_summary(&f, &response.session_id).await,
        "Valid summary from the hook"
    );
    let post = hook_input(&hook_dir, "post.json").expect("post_compaction ran");
    assert_eq!(post["summary_source"], "hook");
    assert_eq!(post["trigger"], "handoff");
}

/// A `post_compaction` hook can append to the handoff summary; both hooks
/// share one turn id.
#[tokio::test]
async fn post_compaction_hook_appends_to_a_handoff_summary() {
    use crate::worktree::{HandoffOptions, WorkspaceTarget, WorktreeOps};

    let post_output = r#"{"hook_specific_output":{"hook_event_name":"post_compaction","additional_context":"Keep the tests passing"}}"#;
    let (hook_dir, hooks) = recording_compaction_hooks("{}", post_output);
    let (f, owner) = hooked_owner(hooks).await;
    f.llm.lock().await.expect_chat().returning(|_| {
        Ok(crate::test_utils::MockChatResponse::text_only("parser refactor in progress").into())
    });
    let ops = WorktreeOps::new(f.service.clone());

    let response = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(owner.clone()),
            HandoffOptions {
                name: None,
                summary: true,
            },
        )
        .await
        .unwrap();

    let summary = seeded_summary(&f, &response.session_id).await;
    assert!(
        summary.starts_with("parser refactor in progress"),
        "{summary}"
    );
    assert!(summary.ends_with("Keep the tests passing"), "{summary}");
    let pre = hook_input(&hook_dir, "pre.json").expect("pre_compaction ran");
    let post = hook_input(&hook_dir, "post.json").expect("post_compaction ran");
    assert_eq!(post["trigger"], "handoff");
    assert_eq!(post["session_id"], owner.as_str());
    assert_eq!(post["summary_source"], "model");
    assert!(!post["turn_id"].as_str().unwrap().is_empty());
    assert_eq!(
        pre["turn_id"], post["turn_id"],
        "one turn id for both hooks"
    );
}

/// The previous owner's active finite task is carried into the summary.
#[tokio::test]
async fn active_task_in_a_handoff_summary() {
    use crate::session::domain::TaskKind;
    use crate::session::store::SessionStore as _;
    use crate::worktree::{HandoffOptions, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    f.llm.lock().await.expect_chat().returning(|_| {
        Ok(crate::test_utils::MockChatResponse::text_only("parser refactor in progress").into())
    });
    let owner = isolated_session(&f, f.repo.path()).await;
    seed_history(&f, &owner).await;
    f.storage
        .session_store()
        .create_and_bind_current_task(
            &owner,
            TaskKind::Finite,
            "deliver the parser fix".to_string(),
            Some("all parser tests pass".to_string()),
            "call-1",
        )
        .await
        .unwrap();
    let ops = WorktreeOps::new(f.service.clone());

    let response = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(owner),
            HandoffOptions {
                name: None,
                summary: true,
            },
        )
        .await
        .unwrap();

    let summary = seeded_summary(&f, &response.session_id).await;
    assert!(summary.contains("<active_task"), "{summary}");
    assert!(summary.contains("deliver the parser fix"), "{summary}");
    assert!(summary.contains("all parser tests pass"), "{summary}");
}

/// A summary followed only by a continuation notice and a tool baseline is
/// current: it is returned without a request and without the hooks.
#[tokio::test]
async fn handoff_right_after_a_compaction() {
    use crate::worktree::{HandoffHost as _, HandoffSummary};

    let (hook_dir, hooks) = recording_compaction_hooks("{}", "{}");
    let f = worktree_fixture_with_hooks(hooks).await;
    f.llm.lock().await.expect_chat().times(0);
    let owner = isolated_session(&f, f.repo.path()).await;
    store_compacted_history(
        &f,
        &owner,
        "Current summary of the parser refactor",
        continuation_and_baseline(),
    )
    .await;

    let outcome = f.handle.summarize(&owner).await.unwrap();

    assert_eq!(
        outcome,
        HandoffSummary::Summary("Current summary of the parser refactor".into())
    );
    assert!(hook_input(&hook_dir, "pre.json").is_none(), "no hook ran");
    assert!(hook_input(&hook_dir, "post.json").is_none(), "no hook ran");
}

/// The handoff seeds a current compaction summary and announces it.
#[tokio::test]
async fn handoff_summary_reuses_a_current_compaction() {
    use crate::worktree::{HandoffOptions, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    f.llm.lock().await.expect_chat().times(0);
    let owner = isolated_session(&f, f.repo.path()).await;
    store_compacted_history(
        &f,
        &owner,
        "Current summary of the parser refactor",
        continuation_and_baseline(),
    )
    .await;
    let ops = WorktreeOps::new(f.service.clone());

    let response = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(owner),
            HandoffOptions {
                name: None,
                summary: true,
            },
        )
        .await
        .unwrap();

    assert!(response.summary_seeded);
    assert_eq!(
        seeded_summary(&f, &response.session_id).await,
        "Current summary of the parser refactor"
    );
}

/// Work after the latest compaction makes its summary stale: a new one is
/// produced, through the compaction hooks.
#[tokio::test]
async fn work_after_the_compaction() {
    use crate::worktree::{HandoffOptions, WorkspaceTarget, WorktreeOps};

    let (hook_dir, hooks) = recording_compaction_hooks("{}", "{}");
    let f = worktree_fixture_with_hooks(hooks).await;
    f.llm.lock().await.expect_chat().returning(|_| {
        Ok(crate::test_utils::MockChatResponse::text_only("summary after more work").into())
    });
    let owner = isolated_session(&f, f.repo.path()).await;
    let mut after = continuation_and_baseline();
    after.push(vec![crate::model::MessagePart::Text {
        content: "now fix the lexer too".to_string(),
    }]);
    store_compacted_history(&f, &owner, "Summary from before the lexer work", after).await;
    let ops = WorktreeOps::new(f.service.clone());

    let response = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(owner),
            HandoffOptions {
                name: None,
                summary: true,
            },
        )
        .await
        .unwrap();

    let summary = seeded_summary(&f, &response.session_id).await;
    assert!(summary.starts_with("summary after more work"), "{summary}");
    assert!(hook_input(&hook_dir, "pre.json").is_some());
    assert!(hook_input(&hook_dir, "post.json").is_some());
}

/// A provider whose chat request never answers; it says when one arrives.
struct HangingProvider {
    started: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl querymt::chat::ChatProvider for HangingProvider {
    async fn chat(
        &self,
        _call: &querymt::chat::ChatCall<'_>,
    ) -> Result<querymt::chat::ChatOutput, querymt::error::LLMError> {
        self.started.notify_one();
        std::future::pending().await
    }
}

#[async_trait::async_trait]
impl querymt::completion::CompletionProvider for HangingProvider {
    async fn complete(
        &self,
        _req: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, querymt::error::LLMError> {
        Err(querymt::error::LLMError::NotImplemented(
            "completion".into(),
        ))
    }
}

#[async_trait::async_trait]
impl querymt::embedding::EmbeddingProvider for HangingProvider {
    async fn embed(&self, _input: Vec<String>) -> Result<Vec<Vec<f32>>, querymt::error::LLMError> {
        Err(querymt::error::LLMError::NotImplemented("embedding".into()))
    }
}

impl querymt::LLMProvider for HangingProvider {}

struct HangingFactory {
    started: Arc<tokio::sync::Notify>,
}

impl querymt::plugin::LLMProviderFactory for HangingFactory {
    fn name(&self) -> &str {
        "mock"
    }

    fn config_schema(&self) -> String {
        "{}".to_string()
    }

    fn from_config(
        &self,
        _cfg: &str,
    ) -> Result<Box<dyn querymt::LLMProvider>, querymt::error::LLMError> {
        Ok(Box::new(HangingProvider {
            started: self.started.clone(),
        }))
    }

    fn list_models<'a>(
        &'a self,
        _cfg: &str,
    ) -> querymt::plugin::Fut<'a, Result<Vec<String>, querymt::error::LLMError>> {
        Box::pin(async { Ok(vec!["mock-model".to_string()]) })
    }
}

/// The owner's actor is unloaded for a handoff, so `session/cancel` has no
/// actor to stop: it must still stop a summary that is waiting on a provider,
/// release the workspace and leave ownership as it was.
#[tokio::test]
async fn cancelling_the_owner_stops_a_handoff_summary_in_flight() {
    use crate::session::store::SessionStore as _;
    use crate::worktree::{HandoffOptions, WorkspaceTarget, WorktreeOps};

    let started = Arc::new(tokio::sync::Notify::new());
    let f = worktree_fixture_built(
        true,
        crate::worktree::BaselineMode::Commit,
        false,
        Some(Arc::new(HangingFactory {
            started: started.clone(),
        })),
        |_| {},
    )
    .await;
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    seed_history(&f, &owner).await;
    let sessions_before = f.storage.list_sessions().await.unwrap().len();

    let target = WorkspaceTarget::Session(owner.clone());
    let handoff = ops.handoff(
        &f.handle,
        &target,
        HandoffOptions {
            name: None,
            summary: true,
        },
    );
    let cancel = async {
        // The summary is in flight once the provider has its request.
        started.notified().await;
        let began = std::time::Instant::now();
        f.handle
            .cancel(CancelNotification::new(SessionId::from(owner.clone())))
            .await
            .unwrap();
        began
    };
    let (result, cancelled_at) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        tokio::join!(handoff, cancel)
    })
    .await
    .expect("a cancelled summary must not wait for the provider");

    let err = result.unwrap_err();
    assert_eq!(err.code(), "summary_cancelled", "{err}");
    assert!(
        cancelled_at.elapsed() < std::time::Duration::from_secs(5),
        "the handoff ended promptly after the cancel"
    );
    // Nothing was created and ownership did not move.
    assert_eq!(
        f.storage.list_sessions().await.unwrap().len(),
        sessions_before
    );
    assert_eq!(
        f.service.registry().transferred_to(&owner).await.unwrap(),
        None
    );
    // The exclusive checkout lease is gone: another exclusive activity can
    // take it at once.
    let record = f
        .service
        .registry()
        .get_workspace_by_session(&owner)
        .await
        .unwrap()
        .expect("the owner still has its workspace");
    ops.acquire_exclusive_activity(&record)
        .await
        .expect("the workspace is usable after a cancelled handoff");
}

/// A cancel for a session that has no administration step in progress and no
/// actor is still the no-op it was.
#[tokio::test]
async fn cancelling_a_session_without_a_step_or_actor_is_a_no_op() {
    let f = worktree_fixture(true).await;
    f.handle
        .cancel(CancelNotification::new(SessionId::from(
            "no-such-session".to_string(),
        )))
        .await
        .unwrap();
}

/// 24.5: native command, ext method and the typed core agree, with stable
/// error codes and capability advertisement.
#[tokio::test]
async fn handoff_surfaces_agree_and_advertise_capabilities() {
    let f = worktree_fixture(true).await;
    let methods = ext_method_json(&f.handle, "querymt/capabilities", serde_json::json!({})).await;
    assert!(
        methods["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "querymt/worktree/handoff")
    );
    let meta = f.service.capability_meta();
    assert_eq!(meta["handoff"], true);
    assert_eq!(meta["handoffSummary"], true);
    assert_eq!(meta["merge"], true);

    // Native command from the owner session.
    let owner = isolated_session(&f, f.repo.path()).await;
    let via_native = native_command(&f.handle, &owner, "/worktree handoff next")
        .await
        .unwrap();
    assert_eq!(via_native["previous_session_id"], owner.as_str());
    assert_eq!(via_native["summary_seeded"], false);
    let second = via_native["session_id"].as_str().unwrap().to_string();

    // Ext method from the new owner, addressed by workspace id.
    let ws = via_native["workspace_id"].as_str().unwrap();
    let via_ext = ext_method_json(
        &f.handle,
        "querymt/worktree/handoff",
        serde_json::json!({ "workspaceId": ws }),
    )
    .await;
    assert_eq!(via_ext["previous_session_id"], second.as_str());
    assert_eq!(via_ext["workspace_id"], ws);
    assert_eq!(via_ext["checkout_path"], via_native["checkout_path"]);

    // The first owner is no longer an owner: stable code on the ext surface.
    let err = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/worktree/handoff",
            raw_params(&serde_json::json!({ "session_id": owner }).to_string()),
        ))
        .await
        .expect_err("previous owner cannot hand off");
    assert_eq!(err.data.unwrap()["code"], "owner_transferred");

    // Malformed native usage is rejected.
    assert!(
        native_command(&f.handle, &second, "/worktree handoff a b")
            .await
            .is_err()
    );
}

/// 24.6: a previous owner replays its history read-only, never materializes
/// again, and every run/mutate entry point refuses with `owner_transferred`.
#[tokio::test]
async fn previous_owner_is_read_only_after_handoff() {
    use crate::worktree::{WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let previous = isolated_session(&f, f.repo.path()).await;
    seed_history(&f, &previous).await;
    let record = f
        .service
        .registry()
        .get_workspace_by_session(&previous)
        .await
        .unwrap()
        .unwrap();
    let handed = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(previous.clone()),
            Default::default(),
        )
        .await
        .unwrap();

    let code = |err: &crate::acp::protocol::Error| {
        err.data
            .as_ref()
            .and_then(|d| d["code"].as_str())
            .map(str::to_owned)
    };

    // Load replays and discloses read-only access with the current owner.
    let loaded = f
        .handle
        .load_session(crate::acp::protocol::LoadSessionRequest::new(
            previous.clone(),
            record.session_cwd(),
        ))
        .await
        .unwrap();
    let access = &loaded.meta.as_ref().unwrap()["querymt"]["sessionAccess"];
    assert_eq!(access["mode"], "read_only");
    assert_eq!(access["reason"], "owner_transferred");
    assert_eq!(access["ownerSessionId"], handed.session_id.as_str());
    assert!(
        loaded
            .meta
            .as_ref()
            .unwrap()
            .contains_key("querymt/sessionLoadSnapshot.v1")
            || f.storage.view_store().is_none(),
        "history is replayed through the load snapshot"
    );
    assert!(
        f.handle.registry.lock().await.get(&previous).is_none(),
        "the previous owner never materializes an actor"
    );

    // Prompt (including a native command), queue/steer, undo, redo, fork.
    let prompt = SendAgent::prompt(
        &f.handle,
        crate::acp::protocol::PromptRequest::new(
            previous.clone(),
            vec![crate::acp::protocol::ContentBlock::Text(
                crate::acp::protocol::TextContent::new("edit a file"),
            )],
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(code(&prompt).as_deref(), Some("owner_transferred"));
    assert_eq!(
        code(
            &native_command(&f.handle, &previous, "/worktree list")
                .await
                .unwrap_err()
        )
        .as_deref(),
        Some("owner_transferred")
    );
    for (method, params) in [
        (
            "querymt/session/queue",
            serde_json::json!({"session_id": previous, "prompt": []}),
        ),
        (
            "querymt/session/steer",
            serde_json::json!({"session_id": previous, "prompt": []}),
        ),
        (
            "querymt/session/undo",
            serde_json::json!({"session_id": previous, "message_id": "m"}),
        ),
        (
            "querymt/session/redo",
            serde_json::json!({"session_id": previous}),
        ),
    ] {
        let err = f
            .handle
            .ext_method(crate::acp::protocol::ExtRequest::new(
                method,
                raw_params(&params.to_string()),
            ))
            .await
            .expect_err(method);
        assert_eq!(code(&err).as_deref(), Some("owner_transferred"), "{method}");
    }
    let fork = f
        .handle
        .fork_session(crate::acp::protocol::ForkSessionRequest::new(
            previous.clone(),
            record.session_cwd(),
        ))
        .await
        .unwrap_err();
    assert_eq!(code(&fork).as_deref(), Some("owner_transferred"));

    // Nothing changed: still one workspace owned by the successor, no actor for the old session.
    assert_eq!(
        f.service.registry().list_workspaces().await.unwrap().len(),
        1
    );
    assert!(
        f.service
            .registry()
            .get_workspace_by_session(&previous)
            .await
            .unwrap()
            .is_none()
    );
    assert!(f.handle.registry.lock().await.get(&previous).is_none());

    // The successor remains fully usable (loads as the owner).
    f.handle
        .load_session(crate::acp::protocol::LoadSessionRequest::new(
            handed.session_id.clone(),
            record.session_cwd(),
        ))
        .await
        .unwrap();
}

/// 24.8: native command output is an ephemeral session update on the issuing
/// session's ordered stream, and the response carries its event tip. No
/// bridge route is involved.
#[tokio::test]
async fn native_command_output_is_a_session_update_covered_by_the_event_tip() {
    use crate::events::{AgentEventKind, EventEnvelope};

    let f = worktree_fixture(true).await;
    let session = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap()
        .session_id
        .to_string();
    assert!(
        f.handle.config.session_bridges.lock().unwrap().is_empty(),
        "no bridge route is registered"
    );
    let mut events = f.handle.config.subscribe_events();

    let response = SendAgent::prompt(
        &f.handle,
        crate::acp::protocol::PromptRequest::new(
            session.clone(),
            vec![crate::acp::protocol::ContentBlock::Text(
                crate::acp::protocol::TextContent::new("/worktree list"),
            )],
        ),
    )
    .await
    .unwrap();

    let meta = response.meta.as_ref().unwrap();
    assert!(meta.contains_key("querymt.worktree"));
    let tip = meta["querymt"]["eventTip"].as_i64().expect("event tip");

    let mut output_seq = None;
    while let Ok(envelope) = events.try_recv() {
        if let Some(event) = envelope.as_ephemeral()
            && event.session_id == session
            && matches!(event.kind, AgentEventKind::WorktreeCommandOutput { .. })
        {
            output_seq = Some(event.session_seq);
        }
    }
    assert_eq!(output_seq, Some(tip), "the tip is the output event itself");

    // Ephemeral: nothing about the command is journaled.
    let journaled = f
        .storage
        .event_journal()
        .load_session_stream(&session, None, None)
        .await
        .unwrap();
    assert!(
        !journaled
            .iter()
            .any(|event| matches!(event.kind, AgentEventKind::WorktreeCommandOutput { .. }))
    );
    f.handle.shutdown().await;
}

/// 24.9 + 24.10: the handoff is announced durably on the previous owner's
/// stream, and a load of that actor-less session replays its history followed
/// by the announcement, without a configuration update.
#[tokio::test]
async fn handoff_announcement_is_durable_and_replayed_without_an_actor() {
    use crate::acp::protocol::SessionUpdate;
    use crate::events::AgentEventKind;
    use crate::worktree::{WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let previous = isolated_session(&f, f.repo.path()).await;
    f.handle
        .config
        .emit_event_persisted(
            &previous,
            AgentEventKind::PromptReceived {
                slash_command: None,
                content: "earlier question".into(),
                message_id: Some("m-1".into()),
            },
        )
        .await
        .unwrap();

    let (handed, tip) = ops
        .handoff_announced(
            &f.handle,
            &WorkspaceTarget::Session(previous.clone()),
            Default::default(),
            None,
        )
        .await
        .unwrap();
    let tip = tip.expect("announcement recorded");

    let journaled = f
        .storage
        .event_journal()
        .load_session_stream(&previous, None, None)
        .await
        .unwrap();
    let announced = journaled
        .iter()
        .find(|event| {
            matches!(&event.kind, AgentEventKind::WorktreeOwnershipTransferred {
                workspace_id, successor_session_id, summary_seeded: false,
            .. } if *workspace_id == handed.workspace_id && *successor_session_id == handed.session_id)
        })
        .expect("durable announcement");
    assert_eq!(announced.session_seq, tip);
    assert!(f.handle.registry.lock().await.get(&previous).is_none());

    let (notifications, count) = crate::acp::stdio::replay_loaded_session(
        &f.handle,
        &previous,
        &crate::acp::shared::AcpSessionUpdateCapabilities::default(),
    )
    .await
    .expect("actor-less replay");
    assert!(count >= 2);
    assert!(
        !notifications
            .iter()
            .any(|n| matches!(n.update, SessionUpdate::ConfigOptionUpdate(_)))
    );
    let position =
        |pred: &dyn Fn(&SessionUpdate) -> bool| notifications.iter().position(|n| pred(&n.update));
    let history =
        position(&|u| matches!(u, SessionUpdate::UserMessageChunk(_))).expect("history replayed");
    let handoff = position(&|u| {
        serde_json::to_value(u).is_ok_and(|v| {
            v["_meta"]["querymt"]["worktreeHandoff"]["successorSessionId"]
                == handed.session_id.as_str()
        })
    })
    .expect("handoff update replayed");
    assert!(history < handoff, "history precedes the handoff update");
    f.handle.shutdown().await;
}

/// 24.8: through the real connection dispatcher (event forwarders plus the
/// delivery hold, no bridge route), `/worktree list` output reaches the wire
/// as a session update before the prompt response.
#[tokio::test]
async fn native_command_output_precedes_the_response_on_a_connection() {
    let f = worktree_fixture(true).await;
    let session = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap()
        .session_id
        .to_string();
    let handle = Arc::new(f.handle);
    assert!(handle.config.session_bridges.lock().unwrap().is_empty());
    crate::acp::websocket_tests::assert_prompt_text_updates_precede_response(
        handle.clone(),
        &session,
        "/worktree list",
    )
    .await;
    handle.shutdown().await;
}

/// 24.9: a native `/worktree handoff` is announced to every connection
/// attached to the previous owner, ahead of the issuing connection's response.
#[tokio::test]
async fn handoff_announcement_reaches_every_attached_connection_before_the_response() {
    use crate::acp::websocket::WsServerState;
    use crate::acp::websocket_tests::attach_test_connection;
    use tokio::time::{Duration, timeout};

    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let agent = Arc::new(f.handle);
    let state = WsServerState::new(agent.clone());

    let (tx_a, mut rx_a, delivery_a, cancel_a) =
        attach_test_connection(&state, "conn-a", &owner).await;
    let (_tx_b, mut rx_b, _delivery_b, cancel_b) =
        attach_test_connection(&state, "conn-b", &owner).await;

    crate::acp::shared::dispatch_rpc_message_with_context(
        crate::acp::shared::RpcDispatchState {
            agent: agent.clone(),
            session_owners: state.session_owners.clone(),
            pending_elicitations: state.pending_elicitations.clone(),
            conn_id: "conn-a".to_string(),
            tx: tx_a,
        },
        crate::acp::shared::RpcMessage {
            jsonrpc: "2.0".to_string(),
            method: "session/prompt".to_string(),
            params: serde_json::json!({
                "sessionId": owner,
                "prompt": [{"type": "text", "text": "/worktree handoff next"}]
            }),
            id: Some(serde_json::json!(7)),
        },
        crate::acp::shared::RpcDispatchContext {
            delivery: Some(delivery_a),
            ..Default::default()
        },
    )
    .await;

    let is_handoff = |message: &serde_json::Value| {
        message["method"] == "session/update"
            && message["params"]["update"]["_meta"]["querymt"]["worktreeHandoff"]["workspaceId"]
                .is_string()
    };

    let mut saw_update = false;
    loop {
        let raw = timeout(Duration::from_secs(5), rx_a.recv())
            .await
            .expect("response arrives")
            .expect("wire open");
        let message: serde_json::Value = serde_json::from_str(&raw).unwrap();
        if message["id"] == serde_json::json!(7) {
            assert!(message["error"].is_null(), "handoff failed: {message}");
            break;
        }
        saw_update |= is_handoff(&message);
    }
    assert!(saw_update, "handoff update precedes the response");

    let mut other = false;
    while let Ok(Some(raw)) = timeout(Duration::from_secs(2), rx_b.recv()).await {
        let message: serde_json::Value = serde_json::from_str(&raw).unwrap();
        if is_handoff(&message) {
            other = true;
            break;
        }
    }
    assert!(other, "second connection receives the announcement");
    cancel_a.cancel();
    cancel_b.cancel();
    agent.shutdown().await;
}

/// 24.9: an announcement that cannot be recorded never fails the committed
/// handoff; ownership has moved and no tip is reported.
#[tokio::test]
async fn handoff_succeeds_when_the_announcement_cannot_be_recorded() {
    use crate::worktree::{WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture_inner(true, crate::worktree::BaselineMode::Commit, true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let previous = isolated_session(&f, f.repo.path()).await;

    let (handed, tip) = ops
        .handoff_announced(
            &f.handle,
            &WorkspaceTarget::Session(previous.clone()),
            Default::default(),
            None,
        )
        .await
        .expect("handoff succeeds despite the emit failure");
    assert_eq!(tip, None, "no announcement was recorded");

    let record = f
        .service
        .registry()
        .get_workspace_by_session(&handed.session_id)
        .await
        .unwrap()
        .expect("successor owns the workspace");
    assert_eq!(record.id.as_str(), handed.workspace_id);
    assert_eq!(
        f.service
            .registry()
            .transferred_to(&previous)
            .await
            .unwrap()
            .as_deref(),
        Some(handed.session_id.as_str())
    );
    f.handle.shutdown().await;
}

/// 24.10: the public load-with-replay entry point works for a transferred
/// previous owner (no actor): history first, then the handoff update, and no
/// configuration update.
#[tokio::test]
async fn load_with_replay_serves_a_previous_owner_without_an_actor() {
    use crate::acp::protocol::SessionUpdate;
    use crate::worktree::{WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let previous = isolated_session(&f, f.repo.path()).await;
    f.handle
        .config
        .emit_event_persisted(
            &previous,
            crate::events::AgentEventKind::PromptReceived {
                slash_command: None,
                content: "earlier question".into(),
                message_id: Some("m-1".into()),
            },
        )
        .await
        .unwrap();
    let record = f
        .service
        .registry()
        .get_workspace_by_session(&previous)
        .await
        .unwrap()
        .unwrap();
    let handed = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(previous.clone()),
            Default::default(),
        )
        .await
        .unwrap();

    let cwd = record.session_cwd();
    let handle = Arc::new(f.handle);
    let outcome = crate::acp::load_session_with_replay(
        &handle,
        crate::acp::protocol::LoadSessionRequest::new(previous.clone(), cwd),
    )
    .await
    .expect("read-only load with replay");

    let updates: Vec<_> = outcome.notifications.iter().map(|n| &n.update).collect();
    assert!(
        !updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::ConfigOptionUpdate(_)))
    );
    let history = updates
        .iter()
        .position(|u| matches!(u, SessionUpdate::UserMessageChunk(_)))
        .expect("history replayed");
    let handoff = updates
        .iter()
        .position(|u| {
            serde_json::to_value(u).is_ok_and(|v| {
                v["_meta"]["querymt"]["worktreeHandoff"]["successorSessionId"]
                    == handed.session_id.as_str()
            })
        })
        .expect("handoff update replayed");
    assert!(history < handoff);
    assert!(handle.registry.lock().await.get(&previous).is_none());
    handle.shutdown().await;
}

/// Review F1 + F4: a previous owner stays in its project group with the
/// workspace view disclosing `handedOffTo`, and deleting the successor does
/// not erase the marker that keeps it read-only.
#[tokio::test]
async fn previous_owner_keeps_group_and_handoff_target_and_survives_successor_delete() {
    use crate::session::projection::{SessionScope, ViewStore};
    use crate::worktree::{WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let previous = isolated_session(&f, f.repo.path()).await;
    let handed = ops
        .handoff(
            &f.handle,
            &WorkspaceTarget::Session(previous.clone()),
            Default::default(),
        )
        .await
        .unwrap();

    let (groups, _, total) = f
        .storage
        .browse_session_groups(None, 10, 10, SessionScope::All)
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(groups.len(), 1, "both owners stay in the source group");
    let (items, _, count) = f
        .storage
        .list_session_items(groups[0].cwd.clone(), None, 10, SessionScope::All)
        .await
        .unwrap();
    assert_eq!(count, 2);
    let old = items.iter().find(|i| i.session_id == previous).unwrap();
    let old_view = old
        .workspace
        .as_ref()
        .expect("previous owner keeps its view");
    assert_eq!(
        old_view.handed_off_to.as_deref(),
        Some(handed.session_id.as_str())
    );
    let new = items
        .iter()
        .find(|i| i.session_id == handed.session_id)
        .unwrap();
    assert_eq!(
        new.workspace.as_ref().unwrap().owner_session_id.as_deref(),
        Some(handed.session_id.as_str())
    );

    // Deleting the successor keeps the previous owner read-only.
    f.storage
        .session_store()
        .delete_session(&handed.session_id)
        .await
        .unwrap();
    assert!(
        f.service
            .registry()
            .transferred_to(&previous)
            .await
            .unwrap()
            .is_some(),
        "the handoff marker outlives the successor"
    );
    f.handle
        .session_materializer
        .ensure_writable(&previous)
        .await
        .unwrap_err();
}

/// Review F3: recovering a handoff successor refuses while the previous
/// owner's checkout has other activity, leaves ownership untouched, and
/// announces the handoff once recovery completes the transfer.
#[tokio::test]
async fn recovery_of_a_pending_successor_respects_owner_activity_and_announces() {
    use crate::events::AgentEventKind;
    use crate::worktree::HandoffHost as _;

    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = f
        .service
        .registry()
        .get_workspace_by_session(&owner)
        .await
        .unwrap()
        .unwrap();
    let successor = f
        .handle
        .create_pending_successor(&owner, &record, None)
        .await
        .unwrap();

    // Another process is active in the checkout: recovery must refuse.
    let busy = crate::worktree::gate::CheckoutActivityLease::acquire(
        f.service.storage_root(),
        &record.checkout_path,
        false,
    )
    .unwrap();
    // Unload the owner so only the foreign lease can block.
    f.handle.unload_session_if_idle(&owner).await.unwrap();
    let err = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/worktree/recover",
            raw_params(&serde_json::json!({ "session_id": successor }).to_string()),
        ))
        .await
        .expect_err("recovery must not move ownership under activity");
    assert_eq!(err.data.as_ref().unwrap()["code"], "owner_active");
    let registry = f.service.registry();
    assert_eq!(
        registry
            .get_workspace_by_session(&owner)
            .await
            .unwrap()
            .unwrap()
            .id,
        record.id
    );
    drop(busy);

    // Without the foreign activity, recovery completes and announces.
    ext_method_json(
        &f.handle,
        "querymt/worktree/recover",
        serde_json::json!({ "session_id": successor }),
    )
    .await;
    assert!(
        registry
            .get_workspace_by_session(&successor)
            .await
            .unwrap()
            .is_some()
    );
    let announced = f
        .storage
        .event_journal()
        .load_session_stream(&owner, None, None)
        .await
        .unwrap()
        .iter()
        .any(|event| {
            matches!(&event.kind, AgentEventKind::WorktreeOwnershipTransferred {
                successor_session_id, ..
            } if *successor_session_id == successor)
        });
    assert!(announced, "recovery records the missing announcement");
    let bound = f
        .storage
        .event_journal()
        .load_session_stream(&successor, None, None)
        .await
        .unwrap()
        .iter()
        .any(|event| matches!(event.kind, AgentEventKind::SessionWorkspaceBound { .. }));
    assert!(bound, "the successor records its workspace binding");
}

/// Review F7: actor-less replay is reserved for transferred owners; any other
/// session without a runtime ref still fails loudly.
#[tokio::test]
async fn actorless_replay_is_refused_for_sessions_that_never_handed_off() {
    let f = worktree_fixture(true).await;
    let session = isolated_session(&f, f.repo.path()).await;
    f.handle.unload_session_if_idle(&session).await.unwrap();
    assert!(f.handle.registry.lock().await.get(&session).is_none());
    crate::acp::stdio::replay_loaded_session(
        &f.handle,
        &session,
        &crate::acp::shared::AcpSessionUpdateCapabilities::default(),
    )
    .await
    .expect_err("a non-transferred session must have a runtime ref");
}

// ── Durable native replies, removal after publish, cancel on read-only ───────

/// A native `/worktree` prompt, returning the whole prompt response.
async fn native_prompt(
    handle: &AgentRuntime,
    session_id: &str,
    text: &str,
) -> crate::acp::protocol::PromptResponse {
    SendAgent::prompt(
        handle,
        crate::acp::protocol::PromptRequest::new(
            session_id.to_owned(),
            vec![crate::acp::protocol::ContentBlock::Text(
                crate::acp::protocol::TextContent::new(text),
            )],
        ),
    )
    .await
    .unwrap()
}

fn event_tip(response: &crate::acp::protocol::PromptResponse) -> i64 {
    response.meta.as_ref().unwrap()["querymt"]["eventTip"]
        .as_i64()
        .expect("event tip")
}

/// The journaled events of `session_id`, decoded.
async fn journal_of(f: &WorktreeExtFixture, session_id: &str) -> Vec<crate::events::AgentEvent> {
    f.storage
        .event_journal()
        .load_session_stream(session_id, None, None)
        .await
        .unwrap()
        .into_iter()
        .map(crate::events::AgentEvent::from)
        .collect()
}

/// Updates of a load-with-replay of `session_id`, as JSON.
async fn replayed_updates(
    handle: &Arc<AgentRuntime>,
    session_id: &str,
    cwd: &std::path::Path,
) -> Vec<serde_json::Value> {
    let outcome = crate::acp::load_session_with_replay(
        handle,
        crate::acp::protocol::LoadSessionRequest::new(session_id.to_owned(), cwd.to_path_buf()),
    )
    .await
    .expect("load with replay");
    outcome
        .notifications
        .iter()
        .map(|n| serde_json::to_value(&n.update).unwrap())
        .collect()
}

fn command_update<'a>(
    updates: &'a [serde_json::Value],
    command: &str,
) -> Option<&'a serde_json::Value> {
    updates
        .iter()
        .find(|u| u["_meta"]["querymt"]["worktreeCommand"]["command"] == command)
}

/// Removal accepts a dirty checkout whose working state a published result
/// preserves: the response names the result ref and the files are gone.
#[tokio::test]
async fn remove_after_publishing_through_the_native_command() {
    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = owned_workspace(&f, &owner).await;
    std::fs::write(record.checkout_path.join("scratch.txt"), "work\n").unwrap();

    let published = native_command(&f.handle, &owner, "/worktree publish")
        .await
        .unwrap();
    let result_ref = published["result"]["result_ref"]
        .as_str()
        .expect("published result ref")
        .to_owned();

    let removed = native_command(&f.handle, &owner, "/worktree remove --archive")
        .await
        .unwrap();
    assert_eq!(removed["checkout_removed"], true, "{removed}");
    assert_eq!(removed["preserved_by"], result_ref.as_str());
    assert!(
        removed["retained_refs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == result_ref.as_str())
    );
    assert!(!record.checkout_path.exists());
    f.handle.shutdown().await;
}

/// `/worktree remove --archive` from the dirty owner: the archive commits,
/// removal is refused, and the owner's archived update (the reply) is recorded
/// after the attempt and states the refusal.
#[tokio::test]
async fn archive_succeeds_removal_refused() {
    use crate::events::{AgentEventKind, ArchiveRemoval};
    use crate::worktree::WorkspaceLifecycle;

    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = owned_workspace(&f, &owner).await;
    std::fs::write(record.checkout_path.join("scratch.txt"), "work\n").unwrap();

    let response = native_prompt(&f.handle, &owner, "/worktree remove --archive").await;
    let payload = &response.meta.as_ref().unwrap()["querymt.worktree"];
    assert_eq!(payload["error"]["code"], "unpreserved_content");
    assert_eq!(payload["error"]["archived"], true);

    let journal = journal_of(&f, &owner).await;
    let archived: Vec<_> = journal
        .iter()
        .filter_map(|event| match &event.kind {
            AgentEventKind::WorktreeArchived { removal, .. } => {
                Some((event.session_seq, removal.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(archived.len(), 1, "exactly one archived update");
    let (seq, removal) = &archived[0];
    match removal {
        Some(ArchiveRemoval::Refused { code, message }) => {
            assert_eq!(code, "unpreserved_content");
            assert!(message.contains("scratch.txt"), "{message}");
        }
        other => panic!("expected a refused removal, got {other:?}"),
    }
    assert_eq!(
        event_tip(&response),
        *seq,
        "the archived update is the reply, delivered before the response"
    );
    assert!(
        !journal
            .iter()
            .any(|e| matches!(e.kind, AgentEventKind::WorktreeCommandCompleted { .. })),
        "the announcement replaces the reply"
    );
    assert_eq!(
        owned_workspace(&f, &owner).await.lifecycle,
        WorkspaceLifecycle::Archived
    );
    assert!(record.checkout_path.join("scratch.txt").exists());
    f.handle.shutdown().await;
}

/// `/worktree remove --archive` on a clean owner reports `Removed`.
#[tokio::test]
async fn one_step_cleanup() {
    use crate::events::{AgentEventKind, ArchiveRemoval};

    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = owned_workspace(&f, &owner).await;

    let response = native_prompt(&f.handle, &owner, "/worktree remove --archive").await;
    let payload = &response.meta.as_ref().unwrap()["querymt.worktree"];
    assert_eq!(payload["checkout_removed"], true, "{payload}");
    assert!(!record.checkout_path.exists());

    let archived: Vec<_> = journal_of(&f, &owner)
        .await
        .into_iter()
        .filter_map(|event| match event.kind {
            AgentEventKind::WorktreeArchived { removal, .. } => Some((event.session_seq, removal)),
            _ => None,
        })
        .collect();
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].1, Some(ArchiveRemoval::Removed));
    assert_eq!(event_tip(&response), archived[0].0);
    f.handle.shutdown().await;
}

/// A mutating command's reply is a durable update with a stable identity,
/// replayed on load with the same identity and `_meta`.
#[tokio::test]
async fn mutating_command_reply_is_replayed() {
    use crate::events::AgentEventKind;

    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = owned_workspace(&f, &owner).await;
    std::fs::write(record.checkout_path.join("scratch.txt"), "work\n").unwrap();

    let response = native_prompt(&f.handle, &owner, "/worktree publish").await;
    let journal = journal_of(&f, &owner).await;
    let replies: Vec<_> = journal
        .iter()
        .filter_map(|event| match &event.kind {
            AgentEventKind::WorktreeCommandCompleted {
                id, command, code, ..
            } => Some((event.session_seq, id.clone(), command.clone(), code.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(replies.len(), 1, "{journal:?}");
    let (seq, id, command, code) = &replies[0];
    assert_eq!(command, "publish");
    assert_eq!(*code, None);
    assert_eq!(event_tip(&response), *seq);

    // The archived owner loads without an actor and replays the reply.
    native_command(&f.handle, &owner, "/worktree archive")
        .await
        .unwrap();
    let handle = Arc::new(f.handle);
    let updates = replayed_updates(&handle, &owner, &record.session_cwd()).await;
    let reply = command_update(&updates, "publish").expect("publish reply replayed");
    assert_eq!(reply["messageId"], format!("worktree-cmd-{id}").as_str());
    assert!(
        reply["_meta"]["querymt"]["worktreeCommand"]
            .get("code")
            .is_none(),
        "a success carries no code"
    );
    handle.shutdown().await;
}

/// A refused `/worktree remove` issued from another session is recorded on
/// the issuing session's stream and survives a reload.
#[tokio::test]
async fn refused_removal_reply_survives_reload() {
    use crate::worktree::{WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = owned_workspace(&f, &owner).await;
    std::fs::write(record.checkout_path.join("scratch.txt"), "work\n").unwrap();
    ops.archive(&f.handle, &WorkspaceTarget::Session(owner.clone()))
        .await
        .unwrap();

    let other = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap()
        .session_id
        .to_string();
    let reply = native_command(
        &f.handle,
        &other,
        &format!("/worktree remove {}", record.id),
    )
    .await
    .unwrap();
    assert_eq!(reply["error"]["code"], "unpreserved_content");

    let handle = Arc::new(f.handle);
    let updates = replayed_updates(&handle, &other, f.repo.path()).await;
    let replayed = command_update(&updates, "remove").expect("refusal replayed");
    assert_eq!(
        replayed["_meta"]["querymt"]["worktreeCommand"]["code"],
        "unpreserved_content"
    );
    let text = replayed["content"]["text"].as_str().unwrap();
    assert!(text.contains("scratch.txt"), "{text}");
    assert!(text.contains("/worktree publish"), "{text}");
    handle.shutdown().await;
}

/// The owner's own `/worktree archive` is answered by the archived update
/// alone: no second reply is recorded.
#[tokio::test]
async fn announcement_replaces_the_reply() {
    use crate::events::AgentEventKind;

    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;

    let response = native_prompt(&f.handle, &owner, "/worktree archive").await;

    let journal = journal_of(&f, &owner).await;
    let worktree_events: Vec<_> = journal
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                AgentEventKind::WorktreeArchived { .. }
                    | AgentEventKind::WorktreeCommandCompleted { .. }
                    | AgentEventKind::WorktreeCommandOutput { .. }
            )
        })
        .collect();
    assert_eq!(worktree_events.len(), 1, "{worktree_events:?}");
    assert!(matches!(
        worktree_events[0].kind,
        AgentEventKind::WorktreeArchived { removal: None, .. }
    ));
    assert_eq!(event_tip(&response), worktree_events[0].session_seq);
    f.handle.shutdown().await;
}

/// `list`, `status`, `result` and usage errors stay transient: nothing about
/// them is journaled or replayed.
#[tokio::test]
async fn output_is_not_replayed() {
    use crate::events::AgentEventKind;

    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = owned_workspace(&f, &owner).await;
    for command in ["/worktree list", "/worktree status", "/worktree result"] {
        native_command(&f.handle, &owner, command).await.unwrap();
    }
    let usage = native_command(&f.handle, &owner, "/worktree list extra")
        .await
        .unwrap();
    assert_eq!(usage["error"]["code"], "invalid_options");

    let journal = journal_of(&f, &owner).await;
    assert!(
        !journal.iter().any(|e| matches!(
            e.kind,
            AgentEventKind::WorktreeCommandOutput { .. }
                | AgentEventKind::WorktreeCommandCompleted { .. }
        )),
        "inspection output is not journaled"
    );

    native_command(&f.handle, &owner, "/worktree archive")
        .await
        .unwrap();
    let handle = Arc::new(f.handle);
    let updates = replayed_updates(&handle, &owner, &record.session_cwd()).await;
    assert!(
        !updates.iter().any(|u| {
            u["content"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("\"workspaces\"") || t.contains("invalid_options"))
        }),
        "no inspection output is replayed"
    );
    handle.shutdown().await;
}

/// `session/cancel` on the owner of an archived workspace is a no-op success.
#[tokio::test]
async fn cancel_an_archived_owner() {
    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    native_command(&f.handle, &owner, "/worktree archive")
        .await
        .unwrap();
    assert!(f.handle.registry.lock().await.get(&owner).is_none());

    f.handle
        .cancel(CancelNotification::new(SessionId::from(owner.clone())))
        .await
        .expect("cancel of an archived owner succeeds");
    f.handle.shutdown().await;
}

/// `session/cancel` on a previous owner (workspace handed off) is a no-op
/// success.
#[tokio::test]
async fn cancel_a_previous_owner() {
    use crate::worktree::{WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let previous = isolated_session(&f, f.repo.path()).await;
    ops.handoff(
        &f.handle,
        &WorkspaceTarget::Session(previous.clone()),
        Default::default(),
    )
    .await
    .unwrap();
    assert!(f.handle.registry.lock().await.get(&previous).is_none());

    f.handle
        .cancel(CancelNotification::new(SessionId::from(previous.clone())))
        .await
        .expect("cancel of a previous owner succeeds");
    f.handle.shutdown().await;
}

// ── Section 25: archive from any session ─────────────────────────────────────

/// `(workspace_id, by_session_id)` of every `WorktreeArchived` event journaled
/// on `session_id`.
async fn archived_events(
    f: &WorktreeExtFixture,
    session_id: &str,
) -> Vec<(String, Option<String>)> {
    f.storage
        .event_journal()
        .load_session_stream(session_id, None, None)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|event| match crate::events::AgentEvent::from(event).kind {
            crate::events::AgentEventKind::WorktreeArchived {
                workspace_id,
                by_session_id,
                ..
            } => Some((workspace_id, by_session_id)),
            _ => None,
        })
        .collect()
}

async fn owned_workspace(
    f: &WorktreeExtFixture,
    session_id: &str,
) -> crate::worktree::WorkspaceRecord {
    f.service
        .registry()
        .get_workspace_by_session(session_id)
        .await
        .unwrap()
        .expect("session owns a workspace")
}

fn error_code(err: &crate::acp::protocol::Error) -> Option<String> {
    err.data
        .as_ref()
        .and_then(|d| d["code"].as_str())
        .map(str::to_owned)
}

/// 25.11: an owner archives its own workspace from its own session. The reply
/// is the durable announcement, the actor is unloaded, later runs are refused
/// with `workspace_archived`, load replays history plus the update without a
/// config update, and `/worktree remove` still works from the archived session.
#[tokio::test]
async fn owner_archives_itself_and_becomes_read_only() {
    use crate::acp::protocol::SessionUpdate;

    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    f.handle
        .config
        .emit_event_persisted(
            &owner,
            crate::events::AgentEventKind::PromptReceived {
                slash_command: None,
                content: "earlier question".into(),
                message_id: Some("m-1".into()),
            },
        )
        .await
        .unwrap();
    let record = owned_workspace(&f, &owner).await;
    assert!(f.handle.registry.lock().await.get(&owner).is_some());

    let archived = native_command(&f.handle, &owner, "/worktree archive")
        .await
        .unwrap();
    assert_eq!(archived["lifecycle"], "archived");
    assert!(
        f.handle.registry.lock().await.get(&owner).is_none(),
        "the owner actor is unloaded"
    );
    assert_eq!(
        archived_events(&f, &owner).await,
        vec![(record.id.to_string(), Some(owner.clone()))]
    );

    // Run and mutate entry points are refused with the archived reason.
    let prompt = SendAgent::prompt(
        &f.handle,
        crate::acp::protocol::PromptRequest::new(
            owner.clone(),
            vec![crate::acp::protocol::ContentBlock::Text(
                crate::acp::protocol::TextContent::new("edit a file"),
            )],
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(error_code(&prompt).as_deref(), Some("workspace_archived"));
    let fork = f
        .handle
        .fork_session(crate::acp::protocol::ForkSessionRequest::new(
            owner.clone(),
            record.session_cwd(),
        ))
        .await
        .unwrap_err();
    assert_eq!(error_code(&fork).as_deref(), Some("workspace_archived"));
    let undo = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/session/undo",
            raw_params(&serde_json::json!({"session_id": owner, "message_id": "m"}).to_string()),
        ))
        .await
        .unwrap_err();
    assert_eq!(error_code(&undo).as_deref(), Some("workspace_archived"));

    // Mutating native commands are refused visibly; inspection stays available.
    for mutating in ["/worktree create", "/worktree handoff"] {
        let reply = native_command(&f.handle, &owner, mutating).await.unwrap();
        assert_eq!(reply["error"]["code"], "workspace_archived", "{mutating}");
    }
    let status = native_command(&f.handle, &owner, "/worktree status")
        .await
        .unwrap();
    assert_eq!(status["lifecycle"], "archived");

    // Publication only pins a result ref, so the archived owner may publish
    // (the recovery step after a refused `remove --archive`).
    let published = native_command(&f.handle, &owner, "/worktree publish")
        .await
        .unwrap();
    assert!(
        published["result"]["result_ref"].as_str().is_some(),
        "an archived owner can publish: {published:?}"
    );

    // Load never materializes an actor; replay is history then the update.
    let handle = Arc::new(f.handle);
    let outcome = crate::acp::load_session_with_replay(
        &handle,
        crate::acp::protocol::LoadSessionRequest::new(owner.clone(), record.session_cwd()),
    )
    .await
    .expect("read-only load with replay");
    let access = &outcome.response.meta.as_ref().unwrap()["querymt"]["sessionAccess"];
    assert_eq!(access["mode"], "read_only");
    assert_eq!(access["reason"], "workspace_archived");
    assert_eq!(access["workspaceId"], record.id.as_str());
    assert!(handle.registry.lock().await.get(&owner).is_none());
    let updates: Vec<_> = outcome.notifications.iter().map(|n| &n.update).collect();
    assert!(
        !updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::ConfigOptionUpdate(_)))
    );
    let history = updates
        .iter()
        .position(|u| matches!(u, SessionUpdate::UserMessageChunk(_)))
        .expect("history replayed");
    let announcement = updates
        .iter()
        .position(|u| {
            serde_json::to_value(u).is_ok_and(|v| {
                v["_meta"]["querymt"]["worktreeArchived"]["workspaceId"] == record.id.as_str()
            })
        })
        .expect("archive update replayed");
    assert!(history < announcement);

    // The archived conversation can finish the cleanup.
    let removed = native_command(&handle, &owner, "/worktree remove")
        .await
        .unwrap();
    assert_eq!(removed["checkout_removed"], true);
    assert!(!record.checkout_path.exists());
    handle.shutdown().await;
}

/// 25.11: the archive update reaches every attached connection, before the
/// response on the issuing one.
#[tokio::test]
async fn archive_update_reaches_every_attached_connection_before_the_response() {
    use crate::acp::websocket::WsServerState;
    use crate::acp::websocket_tests::attach_test_connection;
    use tokio::time::{Duration, timeout};

    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let agent = Arc::new(f.handle);
    let state = WsServerState::new(agent.clone());
    let (tx_a, mut rx_a, delivery_a, cancel_a) =
        attach_test_connection(&state, "conn-a", &owner).await;
    let (_tx_b, mut rx_b, _delivery_b, cancel_b) =
        attach_test_connection(&state, "conn-b", &owner).await;

    crate::acp::shared::dispatch_rpc_message_with_context(
        crate::acp::shared::RpcDispatchState {
            agent: agent.clone(),
            session_owners: state.session_owners.clone(),
            pending_elicitations: state.pending_elicitations.clone(),
            conn_id: "conn-a".to_string(),
            tx: tx_a,
        },
        crate::acp::shared::RpcMessage {
            jsonrpc: "2.0".to_string(),
            method: "session/prompt".to_string(),
            params: serde_json::json!({
                "sessionId": owner,
                "prompt": [{"type": "text", "text": "/worktree archive"}]
            }),
            id: Some(serde_json::json!(9)),
        },
        crate::acp::shared::RpcDispatchContext {
            delivery: Some(delivery_a),
            ..Default::default()
        },
    )
    .await;

    let is_archive = |message: &serde_json::Value| {
        message["method"] == "session/update"
            && message["params"]["update"]["_meta"]["querymt"]["worktreeArchived"]["workspaceId"]
                .is_string()
    };
    let mut saw_update = false;
    loop {
        let raw = timeout(Duration::from_secs(5), rx_a.recv())
            .await
            .expect("response arrives")
            .expect("wire open");
        let message: serde_json::Value = serde_json::from_str(&raw).unwrap();
        if message["id"] == serde_json::json!(9) {
            assert!(message["error"].is_null(), "archive failed: {message}");
            break;
        }
        saw_update |= is_archive(&message);
    }
    assert!(saw_update, "archive update precedes the response");

    let mut other = false;
    while let Ok(Some(raw)) = timeout(Duration::from_secs(2), rx_b.recv()).await {
        let message: serde_json::Value = serde_json::from_str(&raw).unwrap();
        if is_archive(&message) {
            other = true;
            break;
        }
    }
    assert!(other, "second connection receives the announcement");
    cancel_a.cancel();
    cancel_b.cancel();
    agent.shutdown().await;
}

/// 25.11: another session archives a loaded idle owner; archiving twice is a
/// no-op that records no second event.
#[tokio::test]
async fn another_session_archives_a_loaded_idle_owner_once() {
    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let other = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap()
        .session_id
        .to_string();
    let record = owned_workspace(&f, &owner).await;
    assert!(f.handle.registry.lock().await.get(&owner).is_some());

    let command = format!("/worktree archive {}", record.id);
    let first = native_command(&f.handle, &other, &command).await.unwrap();
    assert_eq!(first["lifecycle"], "archived");
    assert!(f.handle.registry.lock().await.get(&owner).is_none());
    assert!(
        f.handle.registry.lock().await.get(&other).is_some(),
        "the issuing session is untouched"
    );
    assert_eq!(
        archived_events(&f, &owner).await,
        vec![(record.id.to_string(), Some(other.clone()))]
    );

    let again = native_command(&f.handle, &other, &command).await.unwrap();
    assert_eq!(again["lifecycle"], "archived");
    assert_eq!(archived_events(&f, &owner).await.len(), 1);
    f.handle.shutdown().await;
}

/// 25.11: shared delegates or another process holding the checkout refuse the
/// archive with `owner_active`; the workspace stays ready.
#[tokio::test]
async fn archive_is_refused_while_the_checkout_has_other_activity() {
    use crate::worktree::{WorkspaceLifecycle, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = owned_workspace(&f, &owner).await;
    let _other_process = crate::worktree::gate::CheckoutActivityLease::acquire(
        f.service.storage_root(),
        &record.checkout_path,
        false,
    )
    .unwrap();

    let err = ops
        .archive(&f.handle, &WorkspaceTarget::Session(owner.clone()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "owner_active");
    assert_eq!(
        owned_workspace(&f, &owner).await.lifecycle,
        WorkspaceLifecycle::Ready
    );
    assert!(archived_events(&f, &owner).await.is_empty());
    drop(_other_process);
    f.handle.shutdown().await;
}

/// 25.11: `remove --archive` archives and removes a clean workspace; a dirty
/// one is refused with the offending paths and stays archived, never rolled
/// back.
#[tokio::test]
async fn remove_with_archive_reports_unpreserved_content_and_keeps_the_archive() {
    use crate::worktree::{WorkspaceLifecycle, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());

    // Without --archive an owned workspace must be archived first.
    let guarded = isolated_session(&f, f.repo.path()).await;
    let err = ops
        .remove(&f.handle, &WorkspaceTarget::Session(guarded.clone()), false)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "workspace_not_archived");
    assert_eq!(
        owned_workspace(&f, &guarded).await.lifecycle,
        WorkspaceLifecycle::Ready
    );

    // Clean: archived then removed in one request.
    let clean = isolated_session(&f, f.repo.path()).await;
    let clean_record = owned_workspace(&f, &clean).await;
    let removed = ops
        .remove(&f.handle, &WorkspaceTarget::Session(clean.clone()), true)
        .await
        .unwrap();
    assert!(removed.checkout_removed);
    assert!(!clean_record.checkout_path.exists());
    assert_eq!(
        owned_workspace(&f, &clean).await.lifecycle,
        WorkspaceLifecycle::Removed
    );

    // Dirty: refused after the archive, which is reported and kept.
    let dirty = isolated_session(&f, f.repo.path()).await;
    let dirty_record = owned_workspace(&f, &dirty).await;
    std::fs::write(dirty_record.checkout_path.join("scratch.txt"), "work\n").unwrap();
    let err = ops
        .remove(&f.handle, &WorkspaceTarget::Session(dirty.clone()), true)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "unpreserved_content");
    let data = err.error_data();
    assert_eq!(data["archived"], true);
    assert!(data["message"].as_str().unwrap().contains("scratch.txt"));
    assert_eq!(
        owned_workspace(&f, &dirty).await.lifecycle,
        WorkspaceLifecycle::Archived
    );
    assert!(dirty_record.checkout_path.join("scratch.txt").exists());
    // The owner was told it is archived, and the native reply says so too.
    assert_eq!(archived_events(&f, &dirty).await.len(), 1);
    let reply = native_command(&f.handle, &dirty, "/worktree remove")
        .await
        .unwrap();
    assert_eq!(reply["error"]["code"], "unpreserved_content");
    f.handle.shutdown().await;
}

/// 25.11: archiving or resolving a session that owns a ready workspace
/// unloads its idle actor without archiving the workspace, so a later
/// worktree archive from elsewhere succeeds.
#[tokio::test]
async fn session_archive_unloads_the_owner_without_archiving_the_workspace() {
    use crate::worktree::{WorkspaceLifecycle, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    assert!(f.handle.registry.lock().await.get(&owner).is_some());

    ext_method_json(
        &f.handle,
        "querymt/session/setLifecycle",
        serde_json::json!({ "session_id": owner, "archived": true }),
    )
    .await;
    assert!(f.handle.registry.lock().await.get(&owner).is_none());
    assert_eq!(
        owned_workspace(&f, &owner).await.lifecycle,
        WorkspaceLifecycle::Ready
    );

    let summary = ops
        .archive(&f.handle, &WorkspaceTarget::Session(owner))
        .await
        .unwrap();
    assert_eq!(summary.lifecycle, "archived");
    f.handle.shutdown().await;
}

/// 25.11: an announcement that cannot be recorded never fails the committed
/// archive.
#[tokio::test]
async fn archive_succeeds_when_the_announcement_cannot_be_recorded() {
    use crate::worktree::{WorkspaceLifecycle, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture_inner(true, crate::worktree::BaselineMode::Commit, true).await;
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;

    let outcome = ops
        .archive_announced(&f.handle, &WorkspaceTarget::Session(owner.clone()), None)
        .await
        .expect("archive succeeds despite the emit failure");
    assert!(outcome.announcement.is_none());
    assert_eq!(
        owned_workspace(&f, &owner).await.lifecycle,
        WorkspaceLifecycle::Archived
    );
    f.handle.shutdown().await;
}

/// 25.11: the ACP extension methods accept a session id, `archive` on remove,
/// and report the stable refusal codes as JSON-RPC error data.
#[tokio::test]
async fn ext_methods_archive_and_remove_by_session() {
    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let call = |method: &'static str, params: serde_json::Value| {
        let handle = &f.handle;
        async move {
            handle
                .ext_method(crate::acp::protocol::ExtRequest::new(
                    method,
                    raw_params(&params.to_string()),
                ))
                .await
        }
    };

    let err = call(
        "querymt/worktree/remove",
        serde_json::json!({ "session_id": owner }),
    )
    .await
    .unwrap_err();
    assert_eq!(error_code(&err).as_deref(), Some("workspace_not_archived"));

    let both = call(
        "querymt/worktree/archive",
        serde_json::json!({ "session_id": owner, "workspace_id": "ws" }),
    )
    .await
    .unwrap_err();
    assert_eq!(error_code(&both).as_deref(), Some("invalid_options"));

    let archived = call(
        "querymt/worktree/archive",
        serde_json::json!({ "session_id": owner }),
    )
    .await
    .unwrap();
    let archived: serde_json::Value = serde_json::from_str(archived.0.get()).unwrap();
    assert_eq!(archived["lifecycle"], "archived");

    let removed = call(
        "querymt/worktree/remove",
        serde_json::json!({ "session_id": owner, "archive": true }),
    )
    .await
    .unwrap();
    let removed: serde_json::Value = serde_json::from_str(removed.0.get()).unwrap();
    assert_eq!(removed["checkout_removed"], true);
    f.handle.shutdown().await;
}

/// 25.11: an owner with a running turn refuses the archive with
/// `owner_active`; nothing changes and the turn is not interrupted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_is_refused_while_the_owner_has_a_running_turn() {
    use crate::worktree::{WorkspaceLifecycle, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    // The mocked model call signals that the turn is running, then holds it
    // open until the archive attempt has been made.
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let started = started.clone();
        let release = release.clone();
        f.llm.lock().await.expect_chat().returning(move |_| {
            started.notify_one();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !release.load(std::sync::atomic::Ordering::SeqCst)
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(crate::test_utils::MockChatResponse::text_only("done").into())
        });
    }
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    let journal = f.storage.event_journal();
    let registry = f.service.registry();
    let handle = Arc::new(f.handle);

    let running = {
        let handle = handle.clone();
        let owner = owner.clone();
        tokio::spawn(async move {
            SendAgent::prompt(
                handle.as_ref(),
                crate::acp::protocol::PromptRequest::new(
                    owner,
                    vec![crate::acp::protocol::ContentBlock::Text(
                        crate::acp::protocol::TextContent::new("work"),
                    )],
                ),
            )
            .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), started.notified())
        .await
        .expect("the turn starts");

    let err = ops
        .archive(handle.as_ref(), &WorkspaceTarget::Session(owner.clone()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "owner_active");
    let record = registry
        .get_workspace_by_session(&owner)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.lifecycle, WorkspaceLifecycle::Ready);
    assert!(
        handle.registry.lock().await.get(&owner).is_some(),
        "the busy actor is left loaded"
    );
    let archived = journal
        .load_session_stream(&owner, None, None)
        .await
        .unwrap()
        .into_iter()
        .any(|event| {
            matches!(
                crate::events::AgentEvent::from(event).kind,
                crate::events::AgentEventKind::WorktreeArchived { .. }
            )
        });
    assert!(!archived, "a refused archive records nothing");

    release.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = running.await;
    handle.shutdown().await;
}

/// 25.11: queued input on a running owner also refuses the archive, and the
/// queued input survives untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_is_refused_while_the_owner_has_queued_input() {
    use crate::worktree::{WorkspaceLifecycle, WorkspaceTarget, WorktreeOps};

    let f = worktree_fixture(true).await;
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let started = started.clone();
        let release = release.clone();
        f.llm.lock().await.expect_chat().returning(move |_| {
            started.notify_one();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !release.load(std::sync::atomic::Ordering::SeqCst)
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(crate::test_utils::MockChatResponse::text_only("done").into())
        });
    }
    let ops = WorktreeOps::new(f.service.clone());
    let owner = isolated_session(&f, f.repo.path()).await;
    let registry = f.service.registry();
    let handle = Arc::new(f.handle);
    let text = |t: &str| {
        vec![crate::acp::protocol::ContentBlock::Text(
            crate::acp::protocol::TextContent::new(t),
        )]
    };
    let running = {
        let handle = handle.clone();
        let owner = owner.clone();
        let prompt = text("work");
        tokio::spawn(async move {
            SendAgent::prompt(
                handle.as_ref(),
                crate::acp::protocol::PromptRequest::new(owner, prompt),
            )
            .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), started.notified())
        .await
        .expect("the turn starts");
    handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/session/queue",
            raw_params(
                &serde_json::json!({"session_id": owner, "prompt": text("next")}).to_string(),
            ),
        ))
        .await
        .expect("input is queued");

    let err = ops
        .archive(handle.as_ref(), &WorkspaceTarget::Session(owner.clone()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "owner_active");
    assert_eq!(
        registry
            .get_workspace_by_session(&owner)
            .await
            .unwrap()
            .unwrap()
            .lifecycle,
        WorkspaceLifecycle::Ready
    );
    release.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = running.await;
    handle.shutdown().await;
}

/// 25.11: a prompt racing an archive never leaves an actor running in an
/// archived checkout: either the archive is refused (workspace still ready)
/// or the workspace is archived and no actor is loaded for its owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prompt_racing_archive_never_leaves_an_actor_in_an_archived_checkout() {
    use crate::worktree::{WorkspaceLifecycle, WorkspaceTarget, WorktreeOps};

    for _ in 0..5 {
        let f = worktree_fixture(true).await;
        f.llm.lock().await.expect_chat().returning(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            Ok(crate::test_utils::MockChatResponse::text_only("done").into())
        });
        let ops = WorktreeOps::new(f.service.clone());
        let owner = isolated_session(&f, f.repo.path()).await;
        let registry = f.service.registry();
        let handle = Arc::new(f.handle);

        let prompt = {
            let handle = handle.clone();
            let owner = owner.clone();
            tokio::spawn(async move {
                SendAgent::prompt(
                    handle.as_ref(),
                    crate::acp::protocol::PromptRequest::new(
                        owner,
                        vec![crate::acp::protocol::ContentBlock::Text(
                            crate::acp::protocol::TextContent::new("work"),
                        )],
                    ),
                )
                .await
            })
        };
        let archive = ops
            .archive(handle.as_ref(), &WorkspaceTarget::Session(owner.clone()))
            .await;
        let _ = prompt.await;

        let record = registry
            .get_workspace_by_session(&owner)
            .await
            .unwrap()
            .unwrap();
        let loaded = handle.registry.lock().await.get(&owner).is_some();
        match archive {
            Ok(_) => {
                assert_eq!(record.lifecycle, WorkspaceLifecycle::Archived);
                assert!(!loaded, "no actor may remain in an archived checkout");
            }
            Err(err) => {
                assert_eq!(err.code(), "owner_active");
                assert_eq!(record.lifecycle, WorkspaceLifecycle::Ready);
            }
        }
        handle.shutdown().await;
    }
}

// ── Merge into the source checkout ───────────────────────────────────────────

/// Run `git` in `path` (the source repository's fixture has no index until
/// `git reset` builds it).
fn git_cmd(path: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(path)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A plain source session and a worktree created from it with `/worktree
/// create`, whose checkout holds one new file, `b.txt`.
struct MergeWorld {
    f: WorktreeExtFixture,
    source: String,
    child: String,
    record: crate::worktree::WorkspaceRecord,
}

async fn merge_world() -> MergeWorld {
    let f = worktree_fixture(true).await;
    git_cmd(f.repo.path(), &["reset", "-q"]);
    let source = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            f.repo.path().to_path_buf(),
        ))
        .await
        .unwrap()
        .session_id
        .to_string();
    let created = native_command(&f.handle, &source, "/worktree create HEAD w1")
        .await
        .unwrap();
    assert!(created.get("error").is_none(), "create failed: {created}");
    let child = created["session_id"].as_str().unwrap().to_owned();
    let record = owned_workspace(&f, &child).await;
    std::fs::write(record.checkout_path.join("b.txt"), "worktree work\n").unwrap();
    MergeWorld {
        f,
        source,
        child,
        record,
    }
}

/// The source session merges a worktree by id: the commit lands on the
/// source checkout's branch exactly as when the worktree session runs it.
#[tokio::test]
async fn merge_from_the_source_session_by_id() {
    let w = merge_world().await;

    let reply = native_command(
        &w.f.handle,
        &w.source,
        &format!("/worktree merge {}", w.record.id),
    )
    .await
    .unwrap();

    assert!(reply.get("error").is_none(), "merge failed: {reply}");
    assert_eq!(reply["outcome"], "merged", "{reply}");
    assert_eq!(reply["published"], true);
    let head = git_cmd(w.f.repo.path(), &["rev-parse", "HEAD"]);
    assert_eq!(reply["commit"], head.as_str());
    assert_eq!(reply["changed_paths"][0]["path"], "b.txt");
    assert_eq!(
        std::fs::read_to_string(w.f.repo.path().join("b.txt")).unwrap(),
        "worktree work\n"
    );
    assert_eq!(
        git_cmd(
            w.f.repo.path(),
            &["show", "--name-only", "--format=", "HEAD"]
        ),
        "b.txt"
    );
    // The worktree is untouched and still owned.
    assert!(w.record.checkout_path.join("b.txt").exists());
    assert_eq!(
        owned_workspace(&w.f, &w.child).await.lifecycle,
        crate::worktree::WorkspaceLifecycle::Ready
    );
    // The reply is the issuing (source) session's durable record.
    let journal = journal_of(&w.f, &w.source).await;
    assert!(
        journal.iter().any(|e| matches!(
            &e.kind,
            crate::events::AgentEventKind::WorktreeCommandCompleted { command, .. }
                if command == "merge"
        )),
        "{journal:?}"
    );
    w.f.handle.shutdown().await;
}

/// A refused merge and a successful one are both recorded on the issuing
/// session's stream and replayed in order after a reload, the refusal with
/// its code and paths.
#[tokio::test]
async fn merge_reply_survives_reload() {
    let w = merge_world().await;
    std::fs::write(w.f.repo.path().join("b.txt"), "mine\n").unwrap();

    let refused = native_command(&w.f.handle, &w.child, "/worktree merge")
        .await
        .unwrap();
    assert_eq!(
        refused["error"]["code"], "touches_local_changes",
        "{refused}"
    );
    assert_eq!(refused["error"]["paths"], serde_json::json!(["b.txt"]));

    std::fs::remove_file(w.f.repo.path().join("b.txt")).unwrap();
    let merged = native_command(&w.f.handle, &w.child, "/worktree merge")
        .await
        .unwrap();
    assert_eq!(merged["outcome"], "merged", "{merged}");

    // The archived owner loads without an actor and replays both replies.
    native_command(&w.f.handle, &w.child, "/worktree archive")
        .await
        .unwrap();
    let cwd = w.record.session_cwd();
    let handle = Arc::new(w.f.handle);
    let updates = replayed_updates(&handle, &w.child, &cwd).await;
    let replies: Vec<_> = updates
        .iter()
        .filter(|u| u["_meta"]["querymt"]["worktreeCommand"]["command"] == "merge")
        .collect();
    assert_eq!(replies.len(), 2, "{updates:?}");
    assert_eq!(
        replies[0]["_meta"]["querymt"]["worktreeCommand"]["code"],
        "touches_local_changes"
    );
    let text = replies[0]["content"]["text"].as_str().unwrap();
    assert!(
        text.contains("b.txt"),
        "the refusal keeps its paths: {text}"
    );
    assert!(
        replies[1]["_meta"]["querymt"]["worktreeCommand"]
            .get("code")
            .is_none(),
        "the success carries no code"
    );
    assert!(
        replies[1]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("\"outcome\":\"merged\"")
    );
    handle.shutdown().await;
}

/// `/worktree merge --archive` in the worktree's own session: the archived
/// update names the merge commit and is the reply; the session is read-only.
#[tokio::test]
async fn self_archiving_merge_reply() {
    use crate::events::AgentEventKind;
    use crate::worktree::WorkspaceLifecycle;

    let w = merge_world().await;

    let response = native_prompt(&w.f.handle, &w.child, "/worktree merge --archive").await;

    let payload = &response.meta.as_ref().unwrap()["querymt.worktree"];
    assert_eq!(payload["outcome"], "merged", "{payload}");
    assert_eq!(payload["follow_up"]["archived"], true);
    let head = git_cmd(w.f.repo.path(), &["rev-parse", "HEAD"]);
    assert_eq!(payload["commit"], head.as_str());
    assert_eq!(
        owned_workspace(&w.f, &w.child).await.lifecycle,
        WorkspaceLifecycle::Archived
    );

    let journal = journal_of(&w.f, &w.child).await;
    let archived: Vec<_> = journal
        .iter()
        .filter_map(|event| match &event.kind {
            AgentEventKind::WorktreeArchived { merged, .. } => {
                Some((event.session_seq, merged.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(archived.len(), 1, "{journal:?}");
    let merged = archived[0].1.as_ref().expect("the merge is stated");
    assert_eq!(merged.outcome, "merged");
    assert_eq!(merged.commit.as_deref(), Some(head.as_str()));
    assert_eq!(event_tip(&response), archived[0].0);
    assert!(
        !journal
            .iter()
            .any(|e| matches!(e.kind, AgentEventKind::WorktreeCommandCompleted { .. })),
        "the archived update replaces the reply"
    );

    // Replayed on load, read-only.
    let cwd = w.record.session_cwd();
    let handle = Arc::new(w.f.handle);
    let updates = replayed_updates(&handle, &w.child, &cwd).await;
    let archived_update = updates
        .iter()
        .find(|u| u["_meta"]["querymt"]["worktreeArchived"].is_object())
        .expect("archived update replayed");
    let text = archived_update["content"]["text"].as_str().unwrap();
    assert!(text.contains(&head), "names the merge commit: {text}");
    assert!(text.contains("read-only"), "{text}");
    handle.shutdown().await;
}

// ── Records on native command replies (slash-commands) ──────────────────────

/// Send a native prompt, optionally with a client prompt id, and return its
/// response with every event published meanwhile as `(session, kind)`.
async fn command_events(
    handle: &AgentRuntime,
    session_id: &str,
    text: &str,
    client_prompt_id: Option<&str>,
) -> (
    crate::acp::protocol::PromptResponse,
    Vec<(String, AgentEventKind)>,
) {
    let mut events = handle.config.subscribe_events();
    let mut request = crate::acp::protocol::PromptRequest::new(
        session_id.to_owned(),
        vec![crate::acp::protocol::ContentBlock::Text(
            crate::acp::protocol::TextContent::new(text),
        )],
    );
    if let Some(id) = client_prompt_id {
        request = request.meta(serde_json::Map::from_iter([(
            "querymt".to_string(),
            serde_json::json!({ "client_prompt_id": id }),
        )]));
    }
    let response = SendAgent::prompt(handle, request).await.unwrap();
    let mut seen = Vec::new();
    while let Ok(envelope) = events.try_recv() {
        seen.push((envelope.session_id().to_owned(), envelope.kind().clone()));
    }
    (response, seen)
}

fn builtin_worktree_record(
    arguments: &str,
    client_prompt_id: Option<&str>,
) -> crate::events::SlashCommandRecord {
    crate::events::SlashCommandRecord {
        name: "worktree".into(),
        arguments: arguments.into(),
        source: crate::events::SlashCommandSource::Builtin,
        effect: crate::events::SlashCommandEffect::Action,
        client_prompt_id: client_prompt_id.map(str::to_owned),
    }
}

/// The `_meta.querymt` of the agent message update an event is delivered as.
fn delivered_meta(kind: &AgentEventKind) -> serde_json::Value {
    let updates = querymt_agent_core::replay::replayable_updates(kind);
    assert_eq!(updates.len(), 1, "one agent message update: {kind:?}");
    let value = serde_json::to_value(&updates[0]).unwrap();
    assert_eq!(value["sessionUpdate"], "agent_message_chunk", "{value}");
    value["_meta"]["querymt"].clone()
}

/// The events of `session_id` that deliver an agent message.
fn reply_events<'a>(
    events: &'a [(String, AgentEventKind)],
    session_id: &str,
) -> Vec<&'a AgentEventKind> {
    events
        .iter()
        .filter(|(session, kind)| {
            session == session_id
                && matches!(
                    kind,
                    AgentEventKind::WorktreeCommandOutput { .. }
                        | AgentEventKind::WorktreeCommandCompleted { .. }
                        | AgentEventKind::WorktreeOwnershipTransferred { .. }
                        | AgentEventKind::WorktreeArchived { .. }
                )
        })
        .map(|(_, kind)| kind)
        .collect()
}

/// Every event of `session_id` that is delivered as an agent message update,
/// whatever its kind: "no other agent message update is sent".
fn agent_message_events<'a>(
    events: &'a [(String, AgentEventKind)],
    session_id: &str,
) -> Vec<&'a AgentEventKind> {
    events
        .iter()
        .filter(|(session, kind)| {
            session == session_id
                && querymt_agent_core::replay::replayable_updates(kind)
                    .iter()
                    .any(|update| {
                        serde_json::to_value(update).unwrap()["sessionUpdate"]
                            == "agent_message_chunk"
                    })
        })
        .map(|(_, kind)| kind)
        .collect()
}

#[tokio::test]
async fn worktree_list_reply_carries_the_record() {
    let f = worktree_fixture(true).await;
    let session = isolated_session(&f, f.repo.path()).await;

    let (_, events) = command_events(&f.handle, &session, "/worktree list", None).await;

    let replies = reply_events(&events, &session);
    assert_eq!(replies.len(), 1, "{events:?}");
    let AgentEventKind::WorktreeCommandOutput {
        slash_command,
        code,
        ..
    } = replies[0]
    else {
        panic!("expected the transient output: {:?}", replies[0]);
    };
    assert_eq!(*slash_command, Some(builtin_worktree_record("list", None)));
    assert_eq!(*code, None);
    let meta = delivered_meta(replies[0]);
    assert_eq!(meta["slashCommand"]["name"], "worktree");
    assert_eq!(meta["slashCommand"]["arguments"], "list");
    assert_eq!(meta["slashCommand"]["effect"], "action");
    assert!(meta.get("slashCommandError").is_none(), "{meta}");
    f.handle.shutdown().await;
}

#[tokio::test]
async fn worktree_reply_carries_the_client_prompt_id() {
    let f = worktree_fixture(true).await;
    let session = isolated_session(&f, f.repo.path()).await;

    let (_, events) = command_events(&f.handle, &session, "/worktree list", Some("c1")).await;

    let replies = reply_events(&events, &session);
    assert_eq!(replies.len(), 1, "{events:?}");
    let meta = delivered_meta(replies[0]);
    assert_eq!(meta["slashCommand"]["clientPromptId"], "c1");
    f.handle.shutdown().await;
}

/// `/worktree archive` while the owner's own turn is running is refused
/// with `owner_active`; the reply says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_worktree_command_carries_its_error_code() {
    let f = worktree_fixture(true).await;
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let started = started.clone();
        let release = release.clone();
        f.llm.lock().await.expect_chat().returning(move |_| {
            started.notify_one();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !release.load(std::sync::atomic::Ordering::SeqCst)
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(crate::test_utils::MockChatResponse::text_only("done").into())
        });
    }
    let owner = isolated_session(&f, f.repo.path()).await;
    let handle = Arc::new(f.handle);
    let running = {
        let handle = handle.clone();
        let owner = owner.clone();
        tokio::spawn(async move {
            SendAgent::prompt(
                handle.as_ref(),
                crate::acp::protocol::PromptRequest::new(
                    owner,
                    vec![crate::acp::protocol::ContentBlock::Text(
                        crate::acp::protocol::TextContent::new("work"),
                    )],
                ),
            )
            .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), started.notified())
        .await
        .expect("the turn starts");

    let (_, events) =
        command_events(handle.as_ref(), &owner, "/worktree archive", Some("c2")).await;

    let replies = reply_events(&events, &owner);
    assert_eq!(replies.len(), 1, "{events:?}");
    let AgentEventKind::WorktreeCommandCompleted {
        slash_command,
        code,
        ..
    } = replies[0]
    else {
        panic!("expected the durable reply: {:?}", replies[0]);
    };
    assert_eq!(
        *slash_command,
        Some(builtin_worktree_record("archive", Some("c2")))
    );
    assert_eq!(code.as_deref(), Some("owner_active"));
    let meta = delivered_meta(replies[0]);
    assert_eq!(meta["slashCommand"]["arguments"], "archive");
    assert_eq!(meta["slashCommandError"], "owner_active");

    release.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = running.await;
    handle.shutdown().await;
}

#[tokio::test]
async fn handoff_announcement_carries_the_record() {
    let f = worktree_fixture(true).await;
    let previous = isolated_session(&f, f.repo.path()).await;

    let (response, events) =
        command_events(&f.handle, &previous, "/worktree handoff review", Some("c3")).await;

    let replies = agent_message_events(&events, &previous);
    assert_eq!(replies.len(), 1, "no other reply: {events:?}");
    let AgentEventKind::WorktreeOwnershipTransferred { slash_command, .. } = replies[0] else {
        panic!("expected the announcement: {:?}", replies[0]);
    };
    assert_eq!(
        *slash_command,
        Some(builtin_worktree_record("handoff review", Some("c3")))
    );
    let meta = delivered_meta(replies[0]);
    assert_eq!(meta["slashCommand"]["arguments"], "handoff review");
    assert!(meta.get("slashCommandError").is_none(), "{meta}");
    // The announcement is the reply the response waits for.
    let journal = journal_of(&f, &previous).await;
    assert!(
        !journal
            .iter()
            .any(|e| matches!(e.kind, AgentEventKind::WorktreeCommandCompleted { .. })),
        "{journal:?}"
    );
    let announced = journal
        .iter()
        .find(|e| matches!(e.kind, AgentEventKind::WorktreeOwnershipTransferred { .. }))
        .expect("the announcement is journaled");
    assert_eq!(event_tip(&response), announced.session_seq);
    f.handle.shutdown().await;
}

#[tokio::test]
async fn self_archiving_merge_announcement_carries_the_record() {
    let w = merge_world().await;

    let (_, events) =
        command_events(&w.f.handle, &w.child, "/worktree merge --archive", None).await;

    let replies = agent_message_events(&events, &w.child);
    assert_eq!(replies.len(), 1, "no other reply: {events:?}");
    let AgentEventKind::WorktreeArchived {
        slash_command,
        merged,
        ..
    } = replies[0]
    else {
        panic!("expected the archived announcement: {:?}", replies[0]);
    };
    assert!(merged.is_some());
    assert_eq!(
        *slash_command,
        Some(builtin_worktree_record("merge --archive", None))
    );
    let meta = delivered_meta(replies[0]);
    assert_eq!(meta["slashCommand"]["arguments"], "merge --archive");
    w.f.handle.shutdown().await;
}

#[tokio::test]
async fn archive_issued_from_another_session() {
    let w = merge_world().await;
    let command = format!("/worktree archive {}", w.record.id);

    let (_, events) = command_events(&w.f.handle, &w.source, &command, Some("c4")).await;

    // The issuer is answered with a reply that carries the record.
    let issuer = reply_events(&events, &w.source);
    assert_eq!(issuer.len(), 1, "{events:?}");
    let AgentEventKind::WorktreeCommandCompleted { slash_command, .. } = issuer[0] else {
        panic!("expected the issuer's reply: {:?}", issuer[0]);
    };
    assert_eq!(
        *slash_command,
        Some(builtin_worktree_record(
            &format!("archive {}", w.record.id),
            Some("c4")
        ))
    );
    // The owner's announcement states the archive without it.
    let owner = reply_events(&events, &w.child);
    assert_eq!(owner.len(), 1, "{events:?}");
    let AgentEventKind::WorktreeArchived { slash_command, .. } = owner[0] else {
        panic!("expected the archived announcement: {:?}", owner[0]);
    };
    assert_eq!(*slash_command, None);
    let meta = delivered_meta(owner[0]);
    assert!(meta.get("slashCommand").is_none(), "{meta}");
    w.f.handle.shutdown().await;
}

#[tokio::test]
async fn refused_removal_after_an_archive_carries_its_error_code() {
    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = owned_workspace(&f, &owner).await;
    std::fs::write(record.checkout_path.join("scratch.txt"), "work\n").unwrap();

    let (_, events) = command_events(&f.handle, &owner, "/worktree remove --archive", None).await;

    let replies = reply_events(&events, &owner);
    assert_eq!(replies.len(), 1, "{events:?}");
    assert!(matches!(
        replies[0],
        AgentEventKind::WorktreeArchived {
            slash_command: Some(_),
            ..
        }
    ));
    let meta = delivered_meta(replies[0]);
    assert_eq!(meta["slashCommand"]["arguments"], "remove --archive");
    assert_eq!(meta["slashCommandError"], "unpreserved_content");
    f.handle.shutdown().await;
}

#[tokio::test]
async fn refused_removal_after_a_merge_carries_no_error_code() {
    let w = merge_world().await;
    // An older result is merged while later edits stay unpublished: the
    // merge and the archive succeed and the removal is refused.
    let published = native_command(&w.f.handle, &w.child, "/worktree publish")
        .await
        .unwrap();
    let older = published["result"]["result_commit"]
        .as_str()
        .or_else(|| published["result"]["result_ref"].as_str())
        .expect("published result")
        .to_owned();
    std::fs::write(
        w.record.checkout_path.join("later.txt"),
        "never published\n",
    )
    .unwrap();

    let (_, events) = command_events(
        &w.f.handle,
        &w.child,
        &format!("/worktree merge --commit {older} --remove"),
        None,
    )
    .await;

    let replies = reply_events(&events, &w.child);
    assert_eq!(replies.len(), 1, "{events:?}");
    let AgentEventKind::WorktreeArchived {
        slash_command,
        removal,
        merged,
        ..
    } = replies[0]
    else {
        panic!("expected the archived announcement: {:?}", replies[0]);
    };
    assert!(slash_command.is_some());
    assert!(merged.is_some(), "{replies:?}");
    assert!(
        matches!(removal, Some(crate::events::ArchiveRemoval::Refused { .. })),
        "{removal:?}"
    );
    let meta = delivered_meta(replies[0]);
    assert!(meta["slashCommand"].is_object(), "{meta}");
    assert!(meta.get("slashCommandError").is_none(), "{meta}");
    w.f.handle.shutdown().await;
}

#[tokio::test]
async fn replayed_worktree_publish_reply_keeps_its_record() {
    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = owned_workspace(&f, &owner).await;
    std::fs::write(record.checkout_path.join("scratch.txt"), "work\n").unwrap();
    command_events(&f.handle, &owner, "/worktree publish", Some("c5")).await;
    native_command(&f.handle, &owner, "/worktree archive")
        .await
        .unwrap();

    let handle = Arc::new(f.handle);
    let updates = replayed_updates(&handle, &owner, &record.session_cwd()).await;

    let reply = command_update(&updates, "publish").expect("publish reply replayed");
    let slash = &reply["_meta"]["querymt"]["slashCommand"];
    assert_eq!(slash["arguments"], "publish", "{reply}");
    assert_eq!(slash["clientPromptId"], "c5", "{reply}");
    handle.shutdown().await;
}

#[tokio::test]
async fn transient_reply_is_not_replayed() {
    let f = worktree_fixture(true).await;
    let owner = isolated_session(&f, f.repo.path()).await;
    let record = owned_workspace(&f, &owner).await;
    command_events(&f.handle, &owner, "/worktree list", None).await;
    native_command(&f.handle, &owner, "/worktree archive")
        .await
        .unwrap();

    let handle = Arc::new(f.handle);
    let updates = replayed_updates(&handle, &owner, &record.session_cwd()).await;

    // Records survive replay (the self-archive's announcement keeps its
    // own), so the absence of the list reply below is not vacuous.
    assert!(
        updates
            .iter()
            .any(|u| u["_meta"]["querymt"]["slashCommand"]["arguments"] == "archive"),
        "the archive reply is replayed with its record: {updates:?}"
    );
    assert!(
        !updates
            .iter()
            .any(|u| u["_meta"]["querymt"]["slashCommand"]["arguments"] == "list"),
        "no update for the list command is replayed: {updates:?}"
    );
    handle.shutdown().await;
}
