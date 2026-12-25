#[cfg(feature = "remote")]
use super::RemoteSessionMode;
use super::{
    Agent, AgentInfra, AgentProfiles, AgentSessions, ListSessionsOptions, SessionListMode,
};
use crate::acp::protocol::ListSessionsRequest as AcpListSessionsRequest;
use crate::config::SlashCommandsConfig;
use crate::events::{AgentEventKind, EventOrigin, ExecutionMetrics};
use crate::model::AgentMessage;
use crate::profiles::{LocalProfileCatalog, ProfileCatalog};
use crate::send_agent::SendAgent;
use crate::session::backend::StorageBackend;
use crate::session::lifecycle::{
    ArchiveFilter, ResolutionFilter, SessionLifecycleFilter, SessionLifecyclePatch,
};
use crate::session::projection::{EventJournal, NewDurableEvent, SessionScope, ViewStore};
#[cfg(feature = "remote")]
use crate::session::store::RemoteSessionBookmark;
use crate::test_utils::helpers::empty_plugin_registry;
use anyhow::Result;
use async_trait::async_trait;
use querymt::chat::{ChatRole, FinishReason};
use querymt_agent_delegation::DelegationHandle as _;
use std::path::PathBuf;
use std::sync::Arc;

async fn test_agent() -> Result<Agent> {
    test_agent_with_storage(None).await
}

async fn test_agent_with_storage(
    storage: Option<Arc<crate::session::sqlite_storage::SqliteStorage>>,
) -> Result<Agent> {
    let storage = match storage {
        Some(storage) => storage,
        None => Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?,
        ),
    };
    test_agent_with_backend(storage).await
}

async fn test_agent_with_backend(storage: Arc<dyn StorageBackend>) -> Result<Agent> {
    let (registry, _temp_dir) = empty_plugin_registry()?;
    Agent::builder()
        .provider("openai", "gpt-4o-mini")
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await
}

struct DefaultLifecycleViewStore(Arc<crate::session::sqlite_storage::SqliteStorage>);

#[async_trait]
impl ViewStore for DefaultLifecycleViewStore {
    async fn get_audit_view(
        &self,
        session_id: &str,
        include_children: bool,
    ) -> crate::session::error::SessionResult<crate::session::projection::AuditView> {
        self.0.get_audit_view(session_id, include_children).await
    }

    async fn get_redacted_view(
        &self,
        session_id: &str,
        policy: crate::session::projection::RedactionPolicy,
    ) -> crate::session::error::SessionResult<crate::session::projection::RedactedView> {
        self.0.get_redacted_view(session_id, policy).await
    }

    async fn get_summary_view(
        &self,
        session_id: &str,
    ) -> crate::session::error::SessionResult<crate::session::projection::SummaryView> {
        self.0.get_summary_view(session_id).await
    }

    async fn get_session_list_view(
        &self,
        filter: Option<crate::session::projection::SessionListFilter>,
    ) -> crate::session::error::SessionResult<crate::session::projection::SessionListView> {
        self.0.get_session_list_view(filter).await
    }

    async fn browse_session_groups(
        &self,
        cursor: Option<String>,
        group_limit: usize,
        session_limit_per_group: usize,
        session_scope: crate::session::projection::SessionScope,
    ) -> crate::session::error::SessionResult<(
        Vec<crate::session::projection::SessionGroup>,
        Option<String>,
        usize,
    )> {
        self.0
            .browse_session_groups(cursor, group_limit, session_limit_per_group, session_scope)
            .await
    }

    async fn list_group_sessions(
        &self,
        cwd: Option<String>,
        cursor: Option<String>,
        limit: usize,
        session_scope: crate::session::projection::SessionScope,
    ) -> crate::session::error::SessionResult<(crate::session::projection::SessionGroup, usize)>
    {
        self.0
            .list_group_sessions(cwd, cursor, limit, session_scope)
            .await
    }

    async fn list_session_items(
        &self,
        cwd: Option<String>,
        cursor: Option<String>,
        limit: usize,
        session_scope: crate::session::projection::SessionScope,
    ) -> crate::session::error::SessionResult<(
        Vec<crate::session::projection::SessionListItem>,
        Option<String>,
        usize,
    )> {
        self.0
            .list_session_items(cwd, cursor, limit, session_scope)
            .await
    }

    async fn get_session_list_meta_stats(
        &self,
        session_ids: &[String],
    ) -> crate::session::error::SessionResult<
        std::collections::HashMap<String, crate::session::projection::SessionListMetaStats>,
    > {
        self.0.get_session_list_meta_stats(session_ids).await
    }

    async fn search_sessions(
        &self,
        query: String,
        cursor: Option<String>,
        limit: usize,
        session_scope: crate::session::projection::SessionScope,
    ) -> crate::session::error::SessionResult<(
        Vec<crate::session::projection::SessionGroup>,
        Option<String>,
        usize,
    )> {
        self.0
            .search_sessions(query, cursor, limit, session_scope)
            .await
    }

    async fn list_session_children(
        &self,
        parent_session_id: String,
        cursor: Option<String>,
        limit: usize,
    ) -> crate::session::error::SessionResult<(crate::session::projection::SessionGroup, usize)>
    {
        self.0
            .list_session_children(parent_session_id, cursor, limit)
            .await
    }

    async fn get_recent_models_view(
        &self,
        limit_per_workspace: usize,
    ) -> crate::session::error::SessionResult<crate::session::projection::RecentModelsView> {
        self.0.get_recent_models_view(limit_per_workspace).await
    }
}

struct SplitLifecycleBackend(Arc<crate::session::sqlite_storage::SqliteStorage>);

#[async_trait]
impl StorageBackend for SplitLifecycleBackend {
    fn session_store(&self) -> Arc<dyn crate::session::store::SessionStore> {
        Arc::new(self.0.as_ref().clone())
    }

    fn event_journal(&self) -> Arc<dyn EventJournal> {
        Arc::new(self.0.as_ref().clone())
    }

    fn view_store(&self) -> Option<Arc<dyn ViewStore>> {
        Some(Arc::new(DefaultLifecycleViewStore(self.0.clone())))
    }
}

async fn agent_with_slash_config(config: SlashCommandsConfig) -> Result<Agent> {
    let (registry, _temp_dir) = empty_plugin_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    Agent::builder()
        .provider("openai", "gpt-4o-mini")
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .slash_commands(config)
        .build()
        .await
}

async fn build_test_profile_agent(
    storage: Arc<crate::session::sqlite_storage::SqliteStorage>,
    profile_dir: &std::path::Path,
) -> Result<Agent> {
    let (registry, _temp_dir) = empty_plugin_registry()?;
    let catalog: Arc<dyn ProfileCatalog> = Arc::new(
        LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(profile_dir)
            .build(),
    );
    let infra = AgentInfra {
        plugin_registry: Arc::new(registry),
        storage: Some(storage),
        session_mcp_attachment_source: None,
        event_fanout: None,
    };
    let profiles = AgentProfiles::new(catalog, "alpha", infra);
    let runtime = profiles.active_runtime().await?;
    Ok(runtime.agent().clone().with_profiles(profiles))
}

async fn build_test_profile_multi_agent(
    storage: Arc<crate::session::sqlite_storage::SqliteStorage>,
    profile_dir: &std::path::Path,
) -> Result<Agent> {
    let (registry, _temp_dir) = empty_plugin_registry()?;
    let catalog: Arc<dyn ProfileCatalog> = Arc::new(
        LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(profile_dir)
            .build(),
    );
    let infra = AgentInfra {
        plugin_registry: Arc::new(registry),
        storage: Some(storage),
        session_mcp_attachment_source: None,
        event_fanout: Some(Arc::new(crate::event_fanout::EventFanout::new())),
    };
    let profiles = AgentProfiles::new(catalog, "team", infra);
    let runtime = profiles.active_runtime().await?;
    Ok(runtime.agent().clone().with_profiles(profiles))
}

/// A runtime the builder makes (what qmtcode's profiles run) lists and
/// serves `querymt/session/toolImage`, the original of a read image.
#[tokio::test]
async fn built_agent_serves_tool_images() -> Result<()> {
    let agent = test_agent().await?;
    let handle = agent.handle();
    let capabilities = crate::control::capabilities::get_capabilities(&handle);
    assert!(
        capabilities
            .methods
            .iter()
            .any(|method| method == "querymt/session/toolImage"),
        "{:?}",
        capabilities.methods
    );
    let error = handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/session/toolImage",
            Arc::from(serde_json::value::RawValue::from_string(
                r#"{"sessionId":"no-such-session","toolCallId":"t"}"#.into(),
            )?),
        ))
        .await
        .expect_err("no such session");
    // Its handler answered, not the router's method-not-found.
    assert_eq!(error.data.expect("error data")["code"], "session_not_found");
    Ok(())
}

#[tokio::test]
async fn with_profiles_reuses_root_agent_for_active_profile() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    std::fs::write(
        dir.path().join("alpha.toml"),
        "[agent]\nprovider = \"test\"\nmodel = \"test-model\"\nsystem = \"inline\"\n",
    )?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = build_test_profile_agent(storage, dir.path()).await?;
    let root_handle = agent.handle();

    let runtime = agent
        .profiles()
        .expect("profiles attached")
        .active_runtime()
        .await?;

    assert!(Arc::ptr_eq(&root_handle, &runtime.handle()));
    Ok(())
}

async fn agent_with_middleware_entries(
    entries: Vec<crate::config::MiddlewareEntry>,
) -> Result<Agent> {
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let (registry, _temp_dir) = empty_plugin_registry()?;
    Agent::builder()
        .provider("openai", "gpt-4o-mini")
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .middleware_from_config(entries)
        .build()
        .await
}

fn guard_entry(config: serde_json::Value) -> crate::config::MiddlewareEntry {
    crate::config::MiddlewareEntry {
        middleware_type: "parallel_edit_guard".to_string(),
        config,
    }
}

fn guard_count(agent: &Agent) -> usize {
    agent
        .handle()
        .config
        .middleware_drivers
        .iter()
        .filter(|d| d.name() == "ParallelEditGuard")
        .count()
}

#[tokio::test]
async fn default_agent_has_parallel_edit_guard() -> Result<()> {
    let agent = test_agent().await?;
    assert_eq!(guard_count(&agent), 1);
    Ok(())
}

#[tokio::test]
async fn explicit_deny_guard_config_yields_single_instance() -> Result<()> {
    let agent =
        agent_with_middleware_entries(vec![guard_entry(serde_json::json!({"mode": "deny"}))])
            .await?;
    assert_eq!(guard_count(&agent), 1);
    Ok(())
}

#[tokio::test]
async fn disabled_guard_config_yields_no_guard() -> Result<()> {
    let agent =
        agent_with_middleware_entries(vec![guard_entry(serde_json::json!({"enabled": false}))])
            .await?;
    assert_eq!(guard_count(&agent), 0);
    Ok(())
}

#[tokio::test]
async fn programmatic_builder_does_not_discover_slash_commands_by_default() -> Result<()> {
    let agent = test_agent().await?;
    assert!(slash_registry_of(&agent.handle()).load().is_empty());
    Ok(())
}

#[tokio::test]
async fn slash_commands_config_disabled_does_not_scan_filesystem() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    let commands = dir.path().join("commands");
    std::fs::create_dir_all(&commands)?;
    std::fs::write(
        commands.join("docs.md"),
        "---\ndescription: Read the docs\n---\nBody\n",
    )?;

    let agent = agent_with_slash_config(SlashCommandsConfig {
        enabled: false,
        include_global: false,
        include_project: false,
        paths: vec![commands],
        scripts: Default::default(),
        global_dir: None,
    })
    .await?;
    assert!(slash_registry_of(&agent.handle()).load().is_empty());
    Ok(())
}

#[tokio::test]
async fn slash_commands_config_enabled_discovers_configured_paths() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    let commands = dir.path().join("commands");
    std::fs::create_dir_all(&commands)?;
    std::fs::write(
        commands.join("docs.md"),
        "---\ndescription: Read the docs\n---\nBody\n",
    )?;

    let agent = agent_with_slash_config(SlashCommandsConfig {
        enabled: true,
        include_global: false,
        include_project: false,
        paths: vec![commands],
        scripts: Default::default(),
        global_dir: None,
    })
    .await?;
    assert!(
        slash_registry_of(&agent.handle())
            .load()
            .get("docs")
            .is_some()
    );
    Ok(())
}

async fn agent_from_single_config(toml: &str) -> Result<Agent> {
    let config: crate::config::SingleAgentConfig = toml::from_str(toml)?;
    let (registry, _temp_dir) = empty_plugin_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    Agent::from_config(
        config,
        AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        },
    )
    .await
}

#[tokio::test]
async fn from_single_config_propagates_slash_command_paths_and_include_flags() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    let extra = dir.path().join("extra-commands");
    std::fs::create_dir_all(&extra)?;
    std::fs::write(
        extra.join("docs.md"),
        "---\ndescription: Read the docs\n---\nBody\n",
    )?;
    let project_commands = dir.path().join(".qmt/commands");
    std::fs::create_dir_all(&project_commands)?;
    std::fs::write(
        project_commands.join("project.md"),
        "---\ndescription: Project command\n---\nBody\n",
    )?;

    let extra_only = format!(
        r#"
[agent]
provider = "openai"
model = "gpt-4o-mini"
cwd = "{cwd}"

[agent.slash_commands]
enabled = true
include_global = false
include_project = false
paths = ["{extra}"]
"#,
        cwd = dir.path().display(),
        extra = extra.display(),
    );
    let extra_only_agent = agent_from_single_config(&extra_only).await?;
    assert!(
        slash_registry_of(&extra_only_agent.handle())
            .load()
            .get("docs")
            .is_some()
    );
    assert!(
        slash_registry_of(&extra_only_agent.handle())
            .load()
            .get("project")
            .is_none(),
        "include_project=false must not scan <cwd>/.qmt/commands"
    );

    let project_only = format!(
        r#"
[agent]
provider = "openai"
model = "gpt-4o-mini"
cwd = "{cwd}"

[agent.slash_commands]
enabled = true
include_global = false
include_project = true
"#,
        cwd = dir.path().display(),
    );
    let project_only_agent = agent_from_single_config(&project_only).await?;
    assert!(
        slash_registry_of(&project_only_agent.handle())
            .load()
            .get("project")
            .is_some()
    );
    assert!(
        slash_registry_of(&project_only_agent.handle())
            .load()
            .get("docs")
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn shutdown_with_profiles_also_stops_independent_root() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    std::fs::write(
        dir.path().join("alpha.toml"),
        "[agent]\nprovider = \"test\"\nmodel = \"test-model\"\nsystem = \"inline\"\n",
    )?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let root = test_agent_with_storage(Some(storage.clone())).await?;
    assert!(!root.handle().is_shutdown());
    let (registry, _temp_dir) = empty_plugin_registry()?;
    let catalog: Arc<dyn ProfileCatalog> = Arc::new(
        LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build(),
    );
    let profiles = AgentProfiles::new(
        catalog,
        "alpha",
        AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        },
    );
    let root = root.with_profiles(profiles);

    root.shutdown().await;

    assert!(root.handle().is_shutdown());
    Ok(())
}

#[tokio::test]
async fn with_profiles_keeps_watcher_alive() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    std::fs::write(
        dir.path().join("alpha.toml"),
        "[agent]\nprovider = \"test\"\nmodel = \"test-model\"\nsystem = \"inline\"\n",
    )?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = build_test_profile_agent(storage, dir.path()).await?;

    assert!(agent.profiles().is_some());
    assert!(
        agent
            .profiles
            .as_ref()
            .expect("profiles attached")
            .has_watcher()
    );
    assert!(agent.handle().profiles().is_some());
    Ok(())
}

#[cfg(feature = "api")]
#[tokio::test]
async fn server_inherits_attached_profiles() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    std::fs::write(
        dir.path().join("alpha.toml"),
        "[agent]\nprovider = \"test\"\nmodel = \"test-model\"\nsystem = \"inline\"\n",
    )?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = build_test_profile_agent(storage, dir.path()).await?;

    let server = agent.server();
    assert!(server.profiles().is_some());
    Ok(())
}

#[tokio::test]
async fn list_sessions_groups_and_children_use_shared_api() -> Result<()> {
    let agent = test_agent().await?;
    let store = agent.storage_backend();
    let session_store = store.session_store();

    let root = session_store
        .create_session(
            Some("Root Session".to_string()),
            Some("/tmp/root".into()),
            None,
            None,
        )
        .await?;
    let child = session_store
        .create_session(
            Some("Child Session".to_string()),
            Some("/tmp/root".into()),
            Some(root.public_id.clone()),
            Some(crate::session::domain::ForkOrigin::User),
        )
        .await?;

    let page = agent
        .list_sessions(ListSessionsOptions {
            mode: SessionListMode::Browse,
            session_scope: Some(crate::session::projection::SessionScope::All),
            ..Default::default()
        })
        .await?;

    assert_eq!(page.total_count, 2);
    assert!(
        page.groups
            .iter()
            .flat_map(|group| group.sessions.iter())
            .any(|session| session.session_id == root.public_id)
    );

    let children = agent
        .sessions()
        .children(root.public_id.clone(), None, Some(20))
        .await?;
    assert_eq!(children.total_count, 1);
    assert_eq!(children.sessions[0].session_id, child.public_id);
    Ok(())
}

#[tokio::test]
async fn delete_session_clears_delegate_model_overrides() -> Result<()> {
    let agent = test_agent().await?;
    let session_id = agent.create_session().await?;
    querymt_agent_delegation::members::model_overrides_of(&agent.inner)
        .expect("the root keeps an override store")
        .set(
            &session_id,
            "coder",
            crate::delegation::DelegateModelOverride {
                model_id: "mock/alternate".into(),
                node_id: None,
            },
        )
        .await;

    agent.sessions().delete(&session_id).await?;

    assert!(
        querymt_agent_delegation::members::model_overrides_of(&agent.inner)
            .expect("the root keeps an override store")
            .get(&session_id, "coder")
            .await
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn recreated_session_id_starts_with_an_empty_list() -> Result<()> {
    use crate::tools::builtins::todo::{TodoItem, TodoPriority, TodoStatus};

    let agent = test_agent().await?;
    let session_id = agent.create_session().await?;
    let store = &agent.inner.config.todo_store;
    store.replace(
        &session_id,
        vec![TodoItem {
            id: "1".into(),
            content: "write tests".into(),
            status: TodoStatus::Pending,
            priority: TodoPriority::High,
        }],
    );
    assert_eq!(store.get(&session_id).len(), 1);

    agent.sessions().delete(&session_id).await?;

    // A session that later appears under the same id sees no leftover list.
    assert!(store.get(&session_id).is_empty());
    Ok(())
}

#[tokio::test]
async fn delete_loaded_idle_session_does_not_wait_for_stop_grace() -> Result<()> {
    let agent = test_agent().await?;
    let session_id = agent.create_session().await?;

    let started = std::time::Instant::now();
    agent.sessions().delete(&session_id).await?;

    // Stop escalation allows 3s; deleting an idle session must not pay it.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "delete took {:?}",
        started.elapsed()
    );
    Ok(())
}

/// `AgentSession::steer` needs a run in progress, so an idle local session
/// refuses it; `AgentSession::queue` hands the prompt to the session, whose
/// event stream shows it.
#[tokio::test]
async fn agent_session_steer_on_an_idle_session_is_refused_and_queue_delivers_the_prompt()
-> Result<()> {
    let agent = test_agent().await?;
    let session = agent.sessions().create(None).await?;
    let session_id = session.id().to_string();
    let mut events = agent.handle().subscribe_events();

    let error = session
        .steer("no-such-run", "steer me")
        .await
        .expect_err("an idle session refuses to steer");
    assert!(
        !error.to_string().is_empty(),
        "the refusal carries its reason"
    );

    session.queue("queued through the api").await?;
    let saw_prompt = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.expect("event stream");
            if event.session_id() != session_id {
                continue;
            }
            if let crate::events::AgentEventKind::PromptReceived { content, .. } = event.kind()
                && content.contains("queued through the api")
            {
                return;
            }
        }
    })
    .await;
    assert!(saw_prompt.is_ok(), "the session received the queued prompt");
    Ok(())
}

#[tokio::test]
async fn acp_list_sessions_orders_by_updated_at_and_paginates() -> Result<()> {
    let agent = test_agent().await?;
    let session_store = agent.storage_backend().session_store();

    let first = session_store
        .create_session(
            Some("First Session".to_string()),
            Some("/tmp/a".into()),
            None,
            None,
        )
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let second = session_store
        .create_session(
            Some("Second Session".to_string()),
            Some("/tmp/b".into()),
            None,
            None,
        )
        .await?;

    let view_store = agent.storage_backend().view_store().expect("view store");

    let all = AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        AcpListSessionsRequest::new(),
    )
    .await?;
    assert_eq!(all.total_count, 2);
    assert_eq!(all.sessions.len(), 2);
    assert_eq!(all.sessions[0].session_id.to_string(), second.public_id);
    assert_eq!(all.sessions[0].title.as_deref(), Some("Second Session"));
    assert_eq!(all.sessions[1].session_id.to_string(), first.public_id);
    assert!(all.next_cursor.is_none());

    let filtered = AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        AcpListSessionsRequest::new().cwd(PathBuf::from("/tmp/a")),
    )
    .await?;
    assert_eq!(filtered.total_count, 1);
    assert_eq!(filtered.sessions[0].session_id.to_string(), first.public_id);

    let cursor_page = AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        AcpListSessionsRequest::new().cursor("1"),
    )
    .await?;
    assert_eq!(cursor_page.total_count, 2);
    assert_eq!(cursor_page.sessions.len(), 1);
    assert_eq!(
        cursor_page.sessions[0].session_id.to_string(),
        first.public_id
    );
    assert!(cursor_page.next_cursor.is_none());

    let invalid_cursor_error = AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        AcpListSessionsRequest::new().cursor("not-a-number"),
    )
    .await
    .expect_err("invalid ACP cursors must be rejected");
    assert_eq!(
        invalid_cursor_error.to_string(),
        "invalid session list cursor"
    );

    let untitled = session_store
        .create_session(None, Some("/tmp/c".into()), None, None)
        .await?;
    let with_untitled =
        AgentSessions::list_for_acp_from_view_store(view_store, AcpListSessionsRequest::new())
            .await?;
    let untitled_info = with_untitled
        .sessions
        .iter()
        .find(|info| info.session_id.to_string() == untitled.public_id)
        .expect("untitled session should be present");
    assert!(untitled_info.title.is_none());
    assert_eq!(untitled_info.cwd, PathBuf::from("/tmp/c"));

    let intent_only = session_store
        .create_session(None, Some("/tmp/d".into()), None, None)
        .await?;
    let intent_session = session_store
        .get_session(&intent_only.public_id)
        .await?
        .expect("session exists");
    session_store
        .create_intent_snapshot(crate::session::domain::IntentSnapshot {
            id: 0,
            session_id: intent_session.id,
            task_id: None,
            summary: "This title comes from the initial intent snapshot and should be truncated if it gets too long for the ACP session list".to_string(),
            constraints: None,
            next_step_hint: None,
            revision: 1,
            source: "test".to_string(),
            source_ref: None,
            created_at: time::OffsetDateTime::now_utc(),
        })
        .await?;
    let with_intent_title = AgentSessions::list_for_acp_from_view_store(
        agent.storage_backend().view_store().expect("view store"),
        AcpListSessionsRequest::new(),
    )
    .await?;
    let intent_info = with_intent_title
        .sessions
        .iter()
        .find(|info| info.session_id.to_string() == intent_only.public_id)
        .expect("intent-titled session should be present");
    assert_eq!(
        intent_info.title.as_deref(),
        Some("This title comes from the initial intent snapshot and should be truncated if ...")
    );
    Ok(())
}

#[tokio::test]
async fn acp_list_sessions_pages_workspace_sessions_without_cross_workspace_leaks() -> Result<()> {
    let agent = test_agent().await?;
    let session_store = agent.storage_backend().session_store();
    let workspace = PathBuf::from("/tmp/acp-workspace");
    let other_workspace = PathBuf::from("/tmp/acp-other-workspace");
    let mut workspace_session_ids = Vec::new();

    for index in 0..12 {
        let session = session_store
            .create_session(
                Some(format!("Workspace Session {index}")),
                Some(workspace.clone()),
                None,
                None,
            )
            .await?;
        workspace_session_ids.push(session.public_id);
    }
    for index in 0..90 {
        session_store
            .create_session(
                Some(format!("Other Workspace Session {index}")),
                Some(other_workspace.clone()),
                None,
                None,
            )
            .await?;
    }

    let view_store = agent.storage_backend().view_store().expect("view store");
    let first_page = AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        AcpListSessionsRequest::new().cwd(workspace.clone()),
    )
    .await?;
    assert_eq!(first_page.total_count, 12);
    assert_eq!(first_page.sessions.len(), 10);
    assert!(
        first_page
            .sessions
            .iter()
            .all(|session| session.cwd == workspace)
    );
    assert_eq!(
        first_page
            .sessions
            .iter()
            .map(|session| session.session_id.to_string())
            .collect::<Vec<_>>(),
        workspace_session_ids[2..]
            .iter()
            .rev()
            .cloned()
            .collect::<Vec<_>>(),
    );
    let trailing_cwd = PathBuf::from(format!("{}/", workspace.display()));
    let trailing_page = AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        AcpListSessionsRequest::new().cwd(trailing_cwd.clone()),
    )
    .await?;
    assert_eq!(trailing_page.total_count, 12);
    assert_eq!(trailing_page.sessions.len(), 10);
    assert!(
        trailing_page
            .sessions
            .iter()
            .all(|session| session.cwd == workspace)
    );

    let group_page = agent
        .sessions()
        .list_group(
            Some(trailing_cwd.display().to_string()),
            ListSessionsOptions {
                limit: Some(1),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(group_page.total_count, 12);
    assert_eq!(group_page.groups[0].cwd.as_deref(), workspace.to_str());
    assert_eq!(group_page.groups[0].sessions.len(), 1);
    assert!(group_page.next_cursor.is_some());

    let next_cursor = first_page
        .next_cursor
        .expect("workspace page should continue");

    let second_page = AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        AcpListSessionsRequest::new()
            .cwd(workspace.clone())
            .cursor(next_cursor),
    )
    .await?;
    assert_eq!(second_page.total_count, 12);
    assert_eq!(second_page.sessions.len(), 2);
    assert!(
        second_page
            .sessions
            .iter()
            .all(|session| session.cwd == workspace)
    );
    assert_eq!(
        second_page
            .sessions
            .iter()
            .map(|session| session.session_id.to_string())
            .collect::<Vec<_>>(),
        workspace_session_ids[..2]
            .iter()
            .rev()
            .cloned()
            .collect::<Vec<_>>(),
    );
    assert!(second_page.next_cursor.is_none());

    let unfiltered =
        AgentSessions::list_for_acp_from_view_store(view_store, AcpListSessionsRequest::new())
            .await?;
    assert_eq!(unfiltered.total_count, 102);
    // The global page is larger than the 102 rows here, so everything fits in one page.
    assert_eq!(unfiltered.sessions.len(), 102);
    assert_eq!(unfiltered.next_cursor, None);
    Ok(())
}

#[tokio::test]
async fn acp_list_sessions_global_page_size_bounds_local_pages() -> Result<()> {
    let agent = test_agent().await?;
    let session_store = agent.storage_backend().session_store();
    let total = crate::api::sessions::ACP_GLOBAL_PAGE_SIZE + 5;
    for index in 0..total {
        session_store
            .create_session(Some(format!("Session {index}")), None, None, None)
            .await?;
    }
    let view_store = agent.storage_backend().view_store().expect("view store");
    let first = AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        AcpListSessionsRequest::new(),
    )
    .await?;
    assert_eq!(
        first.sessions.len(),
        crate::api::sessions::ACP_GLOBAL_PAGE_SIZE
    );
    let cursor = first.next_cursor.expect("first page should continue");
    let second = AgentSessions::list_for_acp_from_view_store(
        view_store,
        AcpListSessionsRequest::new().cursor(cursor),
    )
    .await?;
    assert_eq!(second.sessions.len(), 5);
    assert_eq!(second.next_cursor, None);
    Ok(())
}

#[tokio::test]
async fn acp_list_sessions_rejects_unknown_session_source() -> Result<()> {
    let agent = test_agent().await?;
    let mut meta = crate::acp::protocol::Meta::new();
    meta.insert(
        "querymt".into(),
        serde_json::json!({ "sessionSource": "sideways" }),
    );
    let error = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new().meta(meta))
        .await
        .expect_err("unknown source must be rejected");
    assert!(error.to_string().contains("sessionSource"));
    Ok(())
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn acp_list_sessions_source_splits_local_and_remote_listings() -> Result<()> {
    let agent = test_agent().await?;
    let store = agent.storage_backend().session_store();
    let local = store
        .create_session(Some("Local".into()), None, None, None)
        .await?;
    for index in 0..3 {
        store
            .save_remote_session_bookmark(&RemoteSessionBookmark {
                session_id: format!("remote-{index}"),
                node_id: "peer-a".into(),
                peer_label: "Remote A".into(),
                cwd: Some("/remote/work".into()),
                created_at: index,
                title: Some(format!("Remote {index}")),
                fork_origin: None,
            })
            .await?;
    }
    let meta = |source: &str| {
        let mut meta = crate::acp::protocol::Meta::new();
        meta.insert("remoteNodeIds".into(), serde_json::json!(["peer-a"]));
        meta.insert(
            "querymt".into(),
            serde_json::json!({ "sessionSource": source }),
        );
        meta
    };

    // Local-only: the local page ends with no chained `remote:` cursor and no remote rows.
    let local_page = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new().meta(meta("local")))
        .await?;
    assert_eq!(
        local_page
            .sessions
            .iter()
            .map(|session| session.session_id.to_string())
            .collect::<Vec<_>>(),
        vec![local.public_id.clone()]
    );
    assert_eq!(local_page.next_cursor, None);

    // Remote-only: starts at the first peer without walking any local page.
    let remote_page = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new().meta(meta("remote")))
        .await?;
    assert_eq!(remote_page.sessions.len(), 3);
    assert!(remote_page.sessions.iter().all(|session| {
        session
            .meta
            .as_ref()
            .is_some_and(|meta| meta["location"] == "remote")
    }));
    assert_eq!(remote_page.next_cursor, None);

    // The legacy default still returns local then remote rows in one chain.
    let legacy = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new().meta({
            let mut meta = crate::acp::protocol::Meta::new();
            meta.insert("remoteNodeIds".into(), serde_json::json!(["peer-a"]));
            meta
        }))
        .await?;
    assert_eq!(legacy.sessions.len(), 4);

    // A remote cursor is invalid for a local-only listing, and a local cursor for a remote-only one.
    assert!(
        agent
            .sessions()
            .list_for_acp(
                AcpListSessionsRequest::new()
                    .meta(meta("local"))
                    .cursor(Some("remote:0:0".to_string())),
            )
            .await
            .is_err()
    );
    assert!(
        agent
            .sessions()
            .list_for_acp(
                AcpListSessionsRequest::new()
                    .meta(meta("remote"))
                    .cursor(Some("123".to_string())),
            )
            .await
            .is_err()
    );

    // No selected peers: a remote-only listing is empty rather than falling back to local rows.
    let mut no_peers = crate::acp::protocol::Meta::new();
    no_peers.insert(
        "querymt".into(),
        serde_json::json!({ "sessionSource": "remote" }),
    );
    let empty = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new().meta(no_peers))
        .await?;
    assert!(empty.sessions.is_empty());
    assert_eq!(empty.next_cursor, None);
    Ok(())
}

#[tokio::test]
async fn acp_list_sessions_filters_by_session_scope_meta() -> Result<()> {
    let agent = test_agent().await?;
    let session_store = agent.storage_backend().session_store();
    let root = session_store
        .create_session(
            Some("Root Session".to_string()),
            Some("/tmp/scope".into()),
            None,
            None,
        )
        .await?;
    let user_fork = session_store
        .create_session(
            Some("User Fork".to_string()),
            Some("/tmp/scope".into()),
            Some(root.public_id.clone()),
            Some(crate::session::domain::ForkOrigin::User),
        )
        .await?;
    let delegate = session_store
        .create_session(
            Some("Delegate Session".to_string()),
            Some("/tmp/scope".into()),
            Some(root.public_id.clone()),
            Some(crate::session::domain::ForkOrigin::Delegation),
        )
        .await?;
    let view_store = agent.storage_backend().view_store().expect("view store");

    let all = AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        AcpListSessionsRequest::new(),
    )
    .await?;
    assert_eq!(all.total_count, 3);

    let mut root_meta = crate::acp::protocol::Meta::new();
    root_meta.insert(
        "session_scope".to_string(),
        serde_json::Value::String("root".to_string()),
    );
    let roots = AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        AcpListSessionsRequest::new().meta(root_meta),
    )
    .await?;
    assert_eq!(
        roots
            .sessions
            .iter()
            .map(|session| session.session_id.to_string())
            .collect::<Vec<_>>(),
        vec![root.public_id.clone()]
    );

    let mut delegates_meta = crate::acp::protocol::Meta::new();
    delegates_meta.insert(
        "sessionScope".to_string(),
        serde_json::Value::String("delegates".to_string()),
    );
    let delegates = AgentSessions::list_for_acp_from_view_store(
        view_store.clone(),
        AcpListSessionsRequest::new().meta(delegates_meta),
    )
    .await?;
    assert_eq!(
        delegates
            .sessions
            .iter()
            .map(|session| session.session_id.to_string())
            .collect::<Vec<_>>(),
        vec![delegate.public_id]
    );

    let mut forks_meta = crate::acp::protocol::Meta::new();
    forks_meta.insert(
        "session_scope".to_string(),
        serde_json::Value::String("forks".to_string()),
    );
    let forks = AgentSessions::list_for_acp_from_view_store(
        view_store,
        AcpListSessionsRequest::new().meta(forks_meta),
    )
    .await?;
    assert_eq!(
        forks
            .sessions
            .iter()
            .map(|session| session.session_id.to_string())
            .collect::<Vec<_>>(),
        vec![user_fork.public_id]
    );
    Ok(())
}

#[tokio::test]
async fn acp_session_list_includes_relationship_and_operational_meta() -> Result<()> {
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = test_agent_with_storage(Some(storage.clone())).await?;
    let session_store = storage.session_store();
    let parent = session_store
        .create_session(
            Some("Parent Session".to_string()),
            Some("/tmp/meta".into()),
            None,
            None,
        )
        .await?;
    let child = session_store
        .create_session(
            Some("Child Session".to_string()),
            Some("/tmp/meta".into()),
            Some(parent.public_id.clone()),
            Some(crate::session::domain::ForkOrigin::User),
        )
        .await?;

    session_store
        .add_message(
            &child.public_id,
            AgentMessage::new(child.public_id.clone(), ChatRole::User),
        )
        .await?;
    session_store
        .add_message(
            &child.public_id,
            AgentMessage::new(child.public_id.clone(), ChatRole::Assistant),
        )
        .await?;
    storage
        .append_durable(&NewDurableEvent {
            session_seq: None,
            session_id: child.public_id.clone(),
            origin: EventOrigin::Local,
            source_node: None,
            source_node_id: None,
            source_seq: None,
            kind: AgentEventKind::LlmRequestEnd {
                usage: None,
                tool_calls: 0,
                finish_reason: Some(FinishReason::Error),
                cost_usd: None,
                cumulative_cost_usd: None,
                context_tokens: 0,
                metrics: ExecutionMetrics::default(),
                accounting: None,
                prefix_change: None,
                idle_secs: None,
            },
        })
        .await?;

    let page = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new())
        .await?;
    let parent_info = page
        .sessions
        .iter()
        .find(|info| info.session_id.to_string() == parent.public_id)
        .expect("parent session should be listed");
    let parent_meta = parent_info
        .meta
        .as_ref()
        .expect("parent ACP session meta should be set");
    assert_eq!(
        parent_meta.get("hasChildren"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(parent_meta.get("forkCount"), Some(&serde_json::json!(1)));
    assert!(!parent_meta.contains_key("parentSessionId"));
    assert!(!parent_meta.contains_key("forkOrigin"));
    assert!(!parent_meta.contains_key("sessionKind"));

    let child_info = page
        .sessions
        .iter()
        .find(|info| info.session_id.to_string() == child.public_id)
        .expect("child session should be listed");
    let child_meta = child_info
        .meta
        .as_ref()
        .expect("child ACP session meta should be set");
    assert_eq!(
        child_meta.get("parentSessionId"),
        Some(&serde_json::json!(parent.public_id))
    );
    assert_eq!(
        child_meta.get("forkOrigin"),
        Some(&serde_json::json!("user"))
    );
    assert_eq!(
        child_meta.get("hasChildren"),
        Some(&serde_json::json!(false))
    );
    assert_eq!(child_meta.get("forkCount"), Some(&serde_json::json!(0)));
    assert!(!child_meta.contains_key("sessionKind"));
    assert_eq!(child_meta.get("messageCount"), Some(&serde_json::json!(2)));
    assert_eq!(
        child_meta.get("userMessageCount"),
        Some(&serde_json::json!(1))
    );
    assert_eq!(child_meta.get("hasErrors"), Some(&serde_json::json!(true)));
    assert_eq!(
        child_meta
            .get("runtimeStatus")
            .and_then(|status| status.get("phase")),
        Some(&serde_json::json!("unknown"))
    );
    assert_eq!(
        child_meta["runtimeStatus"]["observation"]["availability"], "unavailable",
        "unmaterialized in-memory storage has no owner or run-lease evidence"
    );
    assert_eq!(
        child_meta
            .get("runtimeStatus")
            .and_then(|status| status.get("active_run_id")),
        Some(&serde_json::Value::Null)
    );
    Ok(())
}

#[tokio::test]
async fn acp_session_list_marks_scheduled_recurring_session() -> Result<()> {
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = test_agent_with_storage(Some(storage.clone())).await?;
    let session = storage
        .session_store()
        .create_session(
            Some("Scheduled Session".to_string()),
            Some("/tmp/scheduled".into()),
            None,
            None,
        )
        .await?;

    querymt_agent_scheduler::schedules::create_schedule(
        &agent.schedules,
        &agent.handle(),
        querymt_agent_scheduler::schedules::CreateScheduleControlRequest {
            node_id: None,
            session_id: session.public_id.clone(),
            prompt: "daily summary".to_string(),
            trigger: crate::session::domain_schedule::ScheduleTrigger::Interval { seconds: 300 },
            max_steps: None,
            max_cost_usd: None,
            max_runs: None,
        },
    )
    .await?;

    let page = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new())
        .await?;
    let info = page
        .sessions
        .iter()
        .find(|info| info.session_id.to_string() == session.public_id)
        .expect("scheduled session should be listed");
    let meta = info.meta.as_ref().expect("ACP session meta should be set");
    assert_eq!(
        meta.get("sessionKind"),
        Some(&serde_json::json!("recurring"))
    );
    Ok(())
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn acp_list_sessions_opt_in_selected_peer_pages_offline_bookmarks() -> Result<()> {
    let agent = test_agent().await?;
    let store = agent.storage_backend().session_store();
    for index in 0..12 {
        store
            .save_remote_session_bookmark(&RemoteSessionBookmark {
                session_id: format!("remote-{index:02}"),
                node_id: "peer-a".into(),
                peer_label: "Remote A".into(),
                cwd: Some("/remote/work".into()),
                created_at: index,
                title: Some(format!("Remote {index}")),
                fork_origin: None,
            })
            .await?;
    }
    store
        .save_remote_session_bookmark(&RemoteSessionBookmark {
            session_id: "other-peer".into(),
            node_id: "peer-b".into(),
            peer_label: "Remote B".into(),
            cwd: Some("/remote/work".into()),
            created_at: 0,
            title: None,
            fork_origin: None,
        })
        .await?;

    let local_only = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new())
        .await?;
    assert!(local_only.sessions.is_empty());
    let mut meta = crate::acp::protocol::Meta::new();
    meta.insert("remoteNodeIds".into(), serde_json::json!(["peer-a"]));
    meta.insert("session_scope".into(), serde_json::json!("root"));
    let first = agent
        .sessions()
        .list_for_acp(
            AcpListSessionsRequest::new()
                .cwd("/remote/work")
                .meta(meta.clone()),
        )
        .await?;
    assert_eq!(first.sessions.len(), 10);
    assert_eq!(first.next_cursor.as_deref(), Some("remote:0:10:bookmarks"));
    let second = agent
        .sessions()
        .list_for_acp(
            AcpListSessionsRequest::new()
                .cwd("/remote/work")
                .meta(meta)
                .cursor(first.next_cursor),
        )
        .await?;
    assert_eq!(second.sessions.len(), 2);
    assert_eq!(second.next_cursor, None);
    for session in first.sessions.iter().chain(&second.sessions) {
        let fields = session.meta.as_ref().expect("remote metadata");
        assert_eq!(fields["location"], "remote");
        assert_eq!(fields["nodeId"], "peer-a");
        assert_eq!(fields["nodeLabel"], "Remote A");
        assert_eq!(fields["connectionState"], "disconnected");
        assert_eq!(session.cwd, PathBuf::from("/remote/work"));
        assert!(session.title.as_deref().unwrap().starts_with("Remote "));
        assert_eq!(fields["runtimeStatus"]["phase"], "unknown");
        assert_eq!(
            fields["runtimeStatus"]["observation"]["availability"],
            "unavailable"
        );
        for field in ["messageCount", "userMessageCount", "hasErrors"] {
            assert!(
                !fields.contains_key(field),
                "offline bookmark fabricated {field}"
            );
        }
    }
    Ok(())
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn acp_remote_pages_advance_empty_peers_and_exclude_local_conflicts() -> Result<()> {
    let agent = test_agent().await?;
    let store = agent.storage_backend().session_store();
    let local = store.create_session(None, None, None, None).await?;
    for (session_id, node_id) in [
        (local.public_id.as_str(), "peer-a"),
        ("remote-a", "peer-a"),
        ("remote-b", "peer-b"),
    ] {
        store
            .save_remote_session_bookmark(&RemoteSessionBookmark {
                session_id: session_id.into(),
                node_id: node_id.into(),
                peer_label: node_id.into(),
                cwd: Some("/remote/work".into()),
                created_at: 0,
                title: None,
                fork_origin: None,
            })
            .await?;
    }
    let mut meta = crate::acp::protocol::Meta::new();
    meta.insert(
        "remoteNodeIds".into(),
        serde_json::json!(["peer-b", "empty", "peer-a", "peer-a"]),
    );
    let empty = agent
        .sessions()
        .list_for_acp(
            AcpListSessionsRequest::new()
                .meta(meta.clone())
                .cursor("remote:0:0"),
        )
        .await?;
    assert!(empty.sessions.is_empty());
    assert_eq!(empty.next_cursor.as_deref(), Some("remote:1:0"));
    let first = agent
        .sessions()
        .list_for_acp(
            AcpListSessionsRequest::new()
                .meta(meta.clone())
                .cursor(empty.next_cursor),
        )
        .await?;
    assert_eq!(first.sessions.len(), 1);
    assert_eq!(first.sessions[0].session_id.to_string(), "remote-a");
    assert_eq!(first.next_cursor.as_deref(), Some("remote:2:0"));
    let second = agent
        .sessions()
        .list_for_acp(
            AcpListSessionsRequest::new()
                .meta(meta.clone())
                .cursor(first.next_cursor),
        )
        .await?;
    assert_eq!(second.sessions.len(), 1);
    assert_eq!(second.sessions[0].session_id.to_string(), "remote-b");
    assert_eq!(second.next_cursor, None);
    for cursor in [
        "remote:3:0",
        "remote:0:4294967296",
        "remote:0:-1",
        "remote:0:0:extra",
    ] {
        assert!(
            agent
                .sessions()
                .list_for_acp(
                    AcpListSessionsRequest::new()
                        .meta(meta.clone())
                        .cursor(cursor),
                )
                .await
                .is_err(),
            "accepted {cursor}"
        );
    }
    meta.insert("session_scope".into(), serde_json::json!("children"));
    let children = agent
        .sessions()
        .list_for_acp(
            AcpListSessionsRequest::new()
                .meta(meta)
                .cursor("remote:1:0"),
        )
        .await?;
    assert!(children.sessions.is_empty());
    assert_eq!(children.next_cursor.as_deref(), Some("remote:2:0"));
    Ok(())
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn list_sessions_remote_bookmarks_mode_includes_detached_bookmarks() -> Result<()> {
    let agent = test_agent().await?;
    let storage = agent.storage_backend();
    storage
        .session_store()
        .save_remote_session_bookmark(&RemoteSessionBookmark {
            session_id: "remote-session-1".to_string(),
            node_id: "node-1".to_string(),
            peer_label: "remote-peer".to_string(),
            cwd: Some("/remote/worktree".to_string()),
            created_at: 1,
            title: Some("Remote Bookmark".to_string()),
            fork_origin: None,
        })
        .await?;

    let page = agent
        .list_sessions(ListSessionsOptions {
            mode: SessionListMode::Browse,
            remote: RemoteSessionMode::Bookmarks,
            session_scope: Some(crate::session::projection::SessionScope::All),
            ..Default::default()
        })
        .await?;

    let remote = page
        .groups
        .iter()
        .flat_map(|group| group.sessions.iter())
        .find(|session| session.session_id == "remote-session-1")
        .expect("remote bookmark should be present");
    assert_eq!(remote.attached, Some(false));
    assert_eq!(remote.node.as_deref(), Some("remote-peer"));
    Ok(())
}

#[tokio::test]
async fn shutdown_with_profiles_and_quorum_executes_both() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    std::fs::write(
        dir.path().join("team.toml"),
        r#"
[quorum]
delegation = true
verification = false
snapshot_policy = "none"

[planner]
provider = "test"
model = "test-planner"
tools = ["delegate"]

[[delegates]]
id = "coder"
provider = "test"
model = "test-coder"
tools = []
"#,
    )?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = build_test_profile_multi_agent(storage, dir.path()).await?;

    // Verify both profiles and quorum are present
    assert!(agent.profiles().is_some());
    assert!(agent.has_subagents());

    // Get references before shutdown
    let planner = agent.handle();
    let delegate = agent.delegate("coder").expect("delegate present");

    assert!(!planner.is_shutdown());
    assert!(!delegate.is_shutdown());

    agent.shutdown().await;

    assert!(planner.is_shutdown());
    assert!(delegate.is_shutdown());

    Ok(())
}

/// Shutdown order (design D2, task 2.3, 3.11): the scheduler extension stops
/// first, before delegation and its delegates; shutdown waits for it.
#[tokio::test]
async fn shutdown_stops_the_scheduler_before_delegation_and_its_delegates() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    std::fs::write(
        dir.path().join("team.toml"),
        r#"
[quorum]
delegation = true
verification = false
snapshot_policy = "none"

[planner]
provider = "test"
model = "test-planner"
tools = ["delegate"]

[[delegates]]
id = "coder"
provider = "test"
model = "test-coder"
tools = []
"#,
    )?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = build_test_profile_multi_agent(storage, dir.path()).await?;

    let scheduler = agent
        .schedules
        .scheduler()
        .expect("the root started its scheduler");
    assert!(scheduler.list_schedules(None).await.is_ok());
    let delegate = agent.delegate("coder").expect("delegate present");
    let orchestrator = agent
        .handle()
        .delegation_orchestrator()
        .expect("the root has the delegation service");

    // The first moment at which delegation or a delegate is stopping, the
    // scheduler must already be gone.
    let observer = tokio::spawn({
        let scheduler = scheduler.clone();
        async move {
            while !delegate.is_shutdown() && !orchestrator.is_shutting_down() {
                tokio::task::yield_now().await;
            }
            scheduler.list_schedules(None).await.is_err()
        }
    });
    agent.shutdown().await;

    assert!(
        observer.await?,
        "the scheduler was still running when delegation began to stop"
    );
    assert!(agent.schedules.scheduler().is_none());
    Ok(())
}

/// agent-extensions, Second profile: each profile's runtime has its own
/// scheduler extension, and shutting one runtime down stops only its own.
#[tokio::test]
async fn second_profile_has_its_own_scheduler_extension_and_shuts_down_alone() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    for id in ["alpha", "beta"] {
        std::fs::write(
            dir.path().join(format!("{id}.toml")),
            "[agent]\nprovider = \"test\"\nmodel = \"test-model\"\nsystem = \"inline\"\n",
        )?;
    }
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let (registry, _temp_dir) = empty_plugin_registry()?;
    let catalog: Arc<dyn ProfileCatalog> = Arc::new(
        LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build(),
    );
    let infra = AgentInfra {
        plugin_registry: Arc::new(registry),
        storage: Some(storage),
        session_mcp_attachment_source: None,
        event_fanout: Some(Arc::new(crate::event_fanout::EventFanout::new())),
    };
    let profiles = AgentProfiles::new(catalog, "alpha", infra);
    let manager = profiles.concrete_manager();
    let alpha = manager.runtime_for_profile("alpha").await?;
    let beta = manager.runtime_for_profile("beta").await?;
    let (alpha, beta) = (alpha.agent().handle(), beta.agent().handle());
    assert!(!Arc::ptr_eq(&alpha, &beta));

    let control = |handle: &Arc<crate::agent::AgentRuntime>| {
        handle
            .ports()
            .schedule_control()
            .cloned()
            .expect("the profile runtime has the scheduler extension")
    };
    let (alpha_control, beta_control) = (control(&alpha), control(&beta));
    assert!(
        !std::ptr::addr_eq(Arc::as_ptr(&alpha_control), Arc::as_ptr(&beta_control)),
        "each runtime has its own scheduler extension"
    );
    assert!(alpha_control.available().await);
    // The profiles share one storage, so the schedule lease is held once: the
    // second runtime's scheduler waits for it, as it did before the
    // extraction (the lease is per repository, not per runtime).
    assert!(!beta_control.available().await);

    beta.shutdown().await;
    assert!(alpha_control.list(None).await.is_ok());
    assert!(alpha_control.available().await);
    alpha.shutdown().await;
    Ok(())
}

// ---------------------------------------------------------------------------
// 6.1 Protocol overlays applied before final single-agent KernelContext
// ---------------------------------------------------------------------------

/// Write a `.agents` tree with a `system-prompt.md` and return the temp dir.
fn write_dotagents_dir(prompt: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join(".agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("system-prompt.md"), prompt).unwrap();
    dir
}

/// Create `<workspace>/.agents/` inside an existing temp dir.
fn dotagents_subdir(workspace: &std::path::Path) -> std::path::PathBuf {
    let agents = workspace.join(".agents");
    std::fs::create_dir_all(&agents).unwrap();
    agents
}

#[tokio::test]
async fn protocol_prompt_overlay_appends_after_explicit_system_parts() -> Result<()> {
    let dir = write_dotagents_dir("Protocol system instructions");
    let (registry, _temp_dir) = empty_plugin_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);

    let agent = Agent::builder()
        .provider("openai", "gpt-4o-mini")
        .system("Explicit system prompt")
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .dotagents_options(
            crate::dotagents::DotagentsLoadOptions::enabled()
                .with_workspace(dir.path())
                .with_global_enabled(false),
        )
        .build()
        .await?;

    let params = agent.inner.config.provider.initial_config();
    assert_eq!(
        params.system,
        vec![
            "Explicit system prompt".to_string(),
            "Protocol system instructions".to_string(),
        ],
        "protocol prompt must follow explicit system parts"
    );

    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn partial_protocol_overlay_preserves_explicit_settings() -> Result<()> {
    // Only `agents.md` exists: the protocol represents no model, MCP, tool, or
    // knowledge settings, so every explicit setting must survive untouched.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dotagents_subdir(dir.path()).join("agents.md"),
        "Protocol instructions only",
    )
    .unwrap();

    let (registry, _temp_dir) = empty_plugin_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);

    let agent = Agent::builder()
        .provider("openai", "gpt-4o-mini")
        .system("Explicit system prompt")
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .dotagents_options(
            crate::dotagents::DotagentsLoadOptions::enabled()
                .with_workspace(dir.path())
                .with_global_enabled(false),
        )
        .build()
        .await?;

    let params = agent.inner.config.provider.initial_config();
    // Explicit model survives.
    assert_eq!(params.provider.as_deref(), Some("openai"));
    assert_eq!(params.model.as_deref(), Some("gpt-4o-mini"));
    // Explicit prompt plus protocol instructions.
    assert_eq!(
        params.system.first().map(|part| part.text()),
        Some("Explicit system prompt")
    );
    assert!(
        params
            .system
            .iter()
            .any(|s| s == "Protocol instructions only")
    );

    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn selected_model_preset_overlays_only_llm_fields() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dotagents_subdir(dir.path()).join("models.json"),
        r#"{ "models": { "fast": { "provider": "mock", "model": "claude-3-5-haiku" } } }"#,
    )
    .unwrap();

    // The preset names `mock`, so that provider must actually be registered:
    // an unavailable provider is refused and the overlay is not applied.
    let (registry, _temp_dir) = empty_plugin_registry()?;
    crate::test_utils::register_mock_provider(&registry);
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);

    let agent = Agent::builder()
        .provider("openai", "gpt-4o-mini")
        .system("Explicit system prompt")
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .dotagents_options(
            crate::dotagents::DotagentsLoadOptions::enabled()
                .with_workspace(dir.path())
                .with_global_enabled(false)
                .with_selected_model_preset("fast"),
        )
        .build()
        .await?;

    let params = agent.inner.config.provider.initial_config();
    // The preset overlaid provider and model.
    assert_eq!(params.provider.as_deref(), Some("mock"));
    assert_eq!(params.model.as_deref(), Some("claude-3-5-haiku"));
    // The explicit system prompt was not dropped by the preset overlay.
    assert!(params.system.iter().any(|s| s == "Explicit system prompt"));

    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn unknown_selected_preset_keeps_explicit_llm_configuration() -> Result<()> {
    // `models.json` exists but the selected preset is absent: the explicit base
    // configuration must remain in effect rather than being discarded.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dotagents_subdir(dir.path()).join("models.json"),
        r#"{ "models": { "other": { "provider": "anthropic", "model": "claude-3-5-haiku" } } }"#,
    )
    .unwrap();

    let (registry, _temp_dir) = empty_plugin_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);

    let agent = Agent::builder()
        .provider("openai", "gpt-4o-mini")
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .dotagents_options(
            crate::dotagents::DotagentsLoadOptions::enabled()
                .with_workspace(dir.path())
                .with_global_enabled(false)
                .with_selected_model_preset("missing"),
        )
        .build()
        .await?;

    let params = agent.inner.config.provider.initial_config();
    assert_eq!(params.provider.as_deref(), Some("openai"));
    assert_eq!(params.model.as_deref(), Some("gpt-4o-mini"));

    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn protocol_mcp_server_is_appended_without_replacing_explicit_servers() -> Result<()> {
    // Explicit MCP servers enter through TOML `[[mcp]]` config; protocol
    // servers from `mcp.json` are appended rather than replacing them.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dotagents_subdir(dir.path()).join("mcp.json"),
        r#"{ "mcpServers": { "protocol-server": { "url": "https://example.test/mcp", "transport": "streamable-http" } } }"#,
    )
    .unwrap();

    let toml = format!(
        r#"
[agent]
provider = "openai"
model = "gpt-4o-mini"

[[mcp]]
name = "explicit-server"
command = "explicit-cmd"
transport = "stdio"

[dotagents]
enabled = true
workspace_root = "{}"
global_enabled = false
"#,
        dotagents_subdir(dir.path()).display()
    );
    let config: crate::config::SingleAgentConfig = toml::from_str(&toml).unwrap();

    let builder = Agent::builder_from_config(config)?;
    let agent = builder
        .infra(AgentInfra {
            plugin_registry: Arc::new(empty_plugin_registry()?.0),
            storage: Some(Arc::new(
                crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?,
            )),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await?;

    let names: Vec<&str> = agent
        .inner
        .config
        .mcp_servers
        .iter()
        .map(|server| server.name())
        .collect();
    assert!(
        names.contains(&"explicit-server"),
        "explicit server preserved: {names:?}"
    );
    assert!(
        names.contains(&"protocol-server"),
        "protocol server appended: {names:?}"
    );

    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn lifecycle_api_filters_before_paging_and_acp_returns_metadata() -> Result<()> {
    let agent = test_agent().await?;
    let store = agent.storage_backend().session_store();
    let open = store.create_session(None, None, None, None).await?;
    let resolved = store.create_session(None, None, None, None).await?;
    agent
        .sessions()
        .set_session_lifecycle(
            &resolved.public_id,
            crate::session::lifecycle::SessionLifecyclePatch {
                resolved: Some(true),
                archived: None,
                ..Default::default()
            },
        )
        .await?;

    let page = agent
        .sessions()
        .list_with_lifecycle(
            ListSessionsOptions {
                limit: Some(1),
                ..ListSessionsOptions::default()
            },
            crate::session::lifecycle::SessionLifecycleFilter {
                resolution: crate::session::lifecycle::ResolutionFilter::Open,
                archive: crate::session::lifecycle::ArchiveFilter::Any,
            },
        )
        .await?;
    assert_eq!(page.total_count, 1);
    let row = page
        .groups
        .iter()
        .flat_map(|group| &group.sessions)
        .next()
        .expect("open session in filtered page");
    assert_eq!(row.summary.session_id, open.public_id);
    assert_eq!(
        row.lifecycle.as_ref().map(|state| state.resolved),
        Some(false)
    );

    let mut meta = serde_json::Map::new();
    meta.insert(
        "querymt".into(),
        serde_json::json!({ "sessionFilters": { "resolution": "resolved" } }),
    );
    let acp_page = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new().meta(meta))
        .await?;
    assert_eq!(acp_page.sessions.len(), 1);
    let acp_row = &acp_page.sessions[0];
    assert_eq!(acp_row.session_id.to_string(), resolved.public_id);
    assert_eq!(
        acp_row
            .meta
            .as_ref()
            .and_then(|meta| meta.get("querymt"))
            .and_then(|meta| meta.get("lifecycle"))
            .and_then(|lifecycle| lifecycle.get("resolved"))
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );

    let mut invalid_meta = serde_json::Map::new();
    invalid_meta.insert(
        "querymt".into(),
        serde_json::json!({ "sessionFilters": { "resolution": null } }),
    );
    assert!(
        agent
            .sessions()
            .list_for_acp(AcpListSessionsRequest::new().meta(invalid_meta))
            .await
            .is_err()
    );

    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn lifecycle_query_modes_preserve_filters_pages_and_metadata() -> Result<()> {
    let sqlite =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = test_agent_with_storage(Some(sqlite.clone())).await?;
    let store = agent.storage_backend().session_store();
    let mut ids = Vec::new();
    for (name, cwd, updated_at, resolved, archived) in [
        (
            "needle first",
            Some("/work"),
            "2025-02-01T00:00:00Z",
            false,
            true,
        ),
        (
            "needle second",
            Some("/work"),
            "2025-01-01T00:00:00Z",
            false,
            true,
        ),
        (
            "needle hidden",
            Some("/work"),
            "2025-03-01T00:00:00Z",
            true,
            true,
        ),
        (
            "unrelated",
            Some("/elsewhere"),
            "2024-12-01T00:00:00Z",
            false,
            true,
        ),
        ("ungrouped", None, "2024-11-01T00:00:00Z", false, true),
        (
            "needle unarchived",
            Some("/work"),
            "2025-04-01T00:00:00Z",
            false,
            false,
        ),
    ] {
        let session = store
            .create_session(Some(name.into()), cwd.map(PathBuf::from), None, None)
            .await?;
        store
            .patch_session_lifecycle(
                &session.public_id,
                &SessionLifecyclePatch {
                    resolved: Some(resolved),
                    archived: Some(archived),
                    ..Default::default()
                },
            )
            .await?;
        sqlite.conn_for_test().lock().execute(
            "UPDATE sessions SET updated_at = ?1 WHERE public_id = ?2",
            rusqlite::params![updated_at, session.public_id],
        )?;
        ids.push(session.public_id);
    }
    let child = store
        .create_session(
            Some("needle child".into()),
            Some("/work".into()),
            Some(ids[2].clone()),
            Some(crate::session::domain::ForkOrigin::User),
        )
        .await?;
    store
        .patch_session_lifecycle(
            &child.public_id,
            &SessionLifecyclePatch {
                archived: Some(true),
                ..Default::default()
            },
        )
        .await?;
    let filter = SessionLifecycleFilter {
        resolution: ResolutionFilter::Open,
        archive: ArchiveFilter::Only,
    };
    let options = ListSessionsOptions {
        // Convenience methods must replace the caller's mode, cwd and query.
        mode: SessionListMode::Search,
        cwd: Some("/wrong".into()),
        query: Some("not-found".into()),
        limit: Some(1),
        session_scope: Some(SessionScope::Root),
        ..Default::default()
    };
    let sessions = agent.sessions();
    let first = sessions
        .list_group_with_lifecycle(Some("/work/".into()), options.clone(), filter)
        .await?;
    assert_eq!(first.total_count, 2);
    assert_eq!(first.next_cursor.as_deref(), Some("1"));
    let group = &first.groups[0];
    assert_eq!(group.cwd.as_deref(), Some("/work"));
    assert_eq!(group.total_count, Some(2));
    assert_eq!(group.next_cursor, first.next_cursor);
    assert_eq!(
        group.latest_activity.as_deref(),
        Some("2025-02-01T00:00:00Z")
    );
    assert_eq!(group.sessions.len(), 1);
    assert_eq!(group.sessions[0].summary.session_id, ids[0]);
    assert_eq!(group.sessions[0].summary.cwd, group.cwd);
    assert_eq!(
        group.sessions[0].lifecycle,
        Some(sessions.get_session_lifecycle(&ids[0]).await?)
    );
    let second = sessions
        .list_group_with_lifecycle(
            Some("/work".into()),
            ListSessionsOptions {
                cursor: first.next_cursor,
                ..options.clone()
            },
            filter,
        )
        .await?;
    assert_eq!(second.total_count, 2);
    assert_eq!(second.groups[0].sessions[0].summary.session_id, ids[1]);
    assert_eq!(second.next_cursor, None);
    assert_eq!(second.groups[0].next_cursor, None);

    let ungrouped = sessions
        .list_group_with_lifecycle(Some("__none__".into()), options.clone(), filter)
        .await?;
    assert_eq!(ungrouped.total_count, 1);
    assert_eq!(ungrouped.groups[0].cwd, None);
    assert_eq!(ungrouped.groups[0].sessions[0].summary.session_id, ids[4]);

    let browse = sessions
        .browse_with_lifecycle(options.clone(), filter)
        .await?;
    assert_eq!(browse.total_count, 4);
    assert_eq!(browse.groups.len(), 1);
    assert_eq!(browse.groups[0].cwd, None);
    assert_eq!(browse.next_cursor.as_deref(), Some("1"));
    let browse = sessions
        .browse_with_lifecycle(
            ListSessionsOptions {
                cursor: browse.next_cursor,
                ..options.clone()
            },
            filter,
        )
        .await?;
    assert_eq!(browse.total_count, 4);
    assert_eq!(browse.groups[0].cwd.as_deref(), Some("/work"));
    assert_eq!(browse.groups[0].total_count, Some(2));
    assert_eq!(browse.groups[0].sessions.len(), 2);
    assert_eq!(browse.groups[0].latest_activity, group.latest_activity);
    assert_eq!(browse.next_cursor.as_deref(), Some("2"));

    let search = sessions
        .search_with_lifecycle(
            "needle",
            ListSessionsOptions {
                mode: SessionListMode::Browse,
                ..options.clone()
            },
            filter,
        )
        .await?;
    assert_eq!(search.total_count, 2);
    assert_eq!(search.groups.len(), 1);
    assert_eq!(search.groups[0].cwd.as_deref(), Some("/work"));
    assert_eq!(search.groups[0].total_count, Some(2));
    assert_eq!(search.groups[0].latest_activity, group.latest_activity);
    assert_eq!(search.groups[0].sessions[0].summary.session_id, ids[0]);
    assert_eq!(
        search.groups[0].sessions[0].lifecycle,
        group.sessions[0].lifecycle
    );
    assert_eq!(search.next_cursor.as_deref(), Some("1"));
    let search = sessions
        .search_with_lifecycle(
            "needle",
            ListSessionsOptions {
                cursor: search.next_cursor,
                ..options
            },
            filter,
        )
        .await?;
    assert_eq!(search.total_count, 2);
    assert_eq!(search.groups[0].sessions[0].summary.session_id, ids[1]);
    assert_eq!(search.next_cursor, None);

    let empty = sessions
        .list_with_lifecycle(
            ListSessionsOptions {
                mode: SessionListMode::Search,
                ..Default::default()
            },
            filter,
        )
        .await?;
    assert_eq!(empty.total_count, 0);
    assert!(empty.groups.is_empty());
    assert_eq!(empty.next_cursor, None);
    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn lifecycle_query_children_keep_parent_and_authoritative_state() -> Result<()> {
    let agent = test_agent().await?;
    let store = agent.storage_backend().session_store();
    let parent = store
        .create_session(None, Some("/parent".into()), None, None)
        .await?;
    let mut children = Vec::new();
    for archived in [false, true, false] {
        let child = store
            .create_session(
                None,
                Some("/children".into()),
                Some(parent.public_id.clone()),
                Some(crate::session::domain::ForkOrigin::User),
            )
            .await?;
        store
            .patch_session_lifecycle(
                &child.public_id,
                &SessionLifecyclePatch {
                    resolved: Some(true),
                    archived: Some(archived),
                    ..Default::default()
                },
            )
            .await?;
        children.push(child.public_id);
    }
    // An open user fork must not leak through the resolution filter.
    store
        .create_session(
            None,
            Some("/children".into()),
            Some(parent.public_id.clone()),
            Some(crate::session::domain::ForkOrigin::User),
        )
        .await?;
    // The children endpoint retains its existing user-fork semantics, not delegates.
    store
        .create_session(
            None,
            Some("/children".into()),
            Some(parent.public_id.clone()),
            Some(crate::session::domain::ForkOrigin::Delegation),
        )
        .await?;
    let sessions = agent.sessions();
    let filter = SessionLifecycleFilter {
        resolution: ResolutionFilter::Resolved,
        archive: ArchiveFilter::Excluded,
    };
    let first = sessions
        .children_with_lifecycle(&parent.public_id, None, Some(0), filter)
        .await?;
    assert_eq!(first.parent_session_id, parent.public_id);
    assert_eq!(first.total_count, 2);
    assert_eq!(first.sessions.len(), 1, "zero limit is clamped to one");
    assert_eq!(first.next_cursor.as_deref(), Some("1"));
    let second = sessions
        .children_with_lifecycle(&parent.public_id, first.next_cursor, Some(1), filter)
        .await?;
    assert_eq!(second.total_count, 2);
    assert_eq!(second.next_cursor, None);
    let mut listed = Vec::new();
    for row in first.sessions.iter().chain(&second.sessions) {
        assert_eq!(
            row.summary.parent_session_id.as_deref(),
            Some(parent.public_id.as_str())
        );
        assert_eq!(row.summary.fork_origin.as_deref(), Some("user"));
        assert_eq!(row.summary.cwd.as_deref(), Some("/children"));
        assert_eq!(
            row.lifecycle,
            Some(
                sessions
                    .get_session_lifecycle(&row.summary.session_id)
                    .await?
            )
        );
        listed.push(row.summary.session_id.clone());
    }
    listed.sort();
    let mut expected = vec![children[0].clone(), children[2].clone()];
    expected.sort();
    assert_eq!(listed, expected);
    let all = sessions
        .children_with_lifecycle(
            &parent.public_id,
            None,
            None,
            SessionLifecycleFilter::default(),
        )
        .await?;
    assert_eq!(all.total_count, 4);
    let archived = all
        .sessions
        .iter()
        .find(|row| row.summary.session_id == children[1])
        .unwrap();
    assert_eq!(
        archived.lifecycle,
        Some(sessions.get_session_lifecycle(&children[1]).await?)
    );
    assert!(archived.lifecycle.as_ref().unwrap().archived);
    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn lifecycle_query_metadata_errors_fail_instead_of_fabricating_open_state() -> Result<()> {
    let sqlite =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = test_agent_with_storage(Some(sqlite.clone())).await?;
    let store = agent.storage_backend().session_store();
    store.create_session(None, None, None, None).await?;
    // Leave listing intact but make authoritative lifecycle hydration unavailable.
    sqlite
        .conn_for_test()
        .lock()
        .execute("DROP TABLE session_lifecycle", [])?;
    let error = agent
        .sessions()
        .list_with_lifecycle(
            ListSessionsOptions::default(),
            SessionLifecycleFilter::default(),
        )
        .await
        .expect_err("metadata backend failures must not become known-open rows");
    assert!(error.to_string().contains("session_lifecycle"));
    let error = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new())
        .await
        .expect_err("ACP must propagate metadata backend failures too");
    assert!(error.to_string().contains("session_lifecycle"));
    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn lifecycle_query_unsupported_store_and_invalid_filters_fail_closed() -> Result<()> {
    let sqlite =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = test_agent_with_backend(Arc::new(SplitLifecycleBackend(sqlite))).await?;
    let parent = agent
        .storage_backend()
        .session_store()
        .create_session(None, None, None, None)
        .await?;
    let filter = SessionLifecycleFilter {
        resolution: ResolutionFilter::Open,
        archive: ArchiveFilter::Any,
    };
    let error = agent
        .sessions()
        .children_with_lifecycle(&parent.public_id, None, None, filter)
        .await
        .expect_err("unsupported child filters must not silently list all children");
    assert!(
        error
            .to_string()
            .contains("lifecycle filtering is unsupported")
    );
    let all = agent
        .sessions()
        .list_with_lifecycle(
            ListSessionsOptions::default(),
            SessionLifecycleFilter::default(),
        )
        .await?;
    assert_eq!(all.total_count, 1);
    assert_eq!(
        all.groups[0].sessions[0].summary.session_id,
        parent.public_id
    );
    assert_eq!(all.groups[0].sessions[0].lifecycle, None);
    let acp = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new())
        .await?;
    assert_eq!(acp.sessions.len(), 1);
    assert!(
        acp.sessions[0]
            .meta
            .as_ref()
            .unwrap()
            .get("querymt")
            .and_then(|value| value.get("lifecycle"))
            .is_none()
    );
    for (querymt, expected_error) in [
        (serde_json::json!(false), "_meta.querymt must be an object"),
        (
            serde_json::json!({ "sessionFilters": { "archive": "invalid" } }),
            "invalid _meta.querymt.sessionFilters",
        ),
        (
            serde_json::json!({ "sessionFilters": { "resolved": true } }),
            "invalid _meta.querymt.sessionFilters",
        ),
        (
            serde_json::json!({ "sessionFilters": { "resolution": "open" } }),
            "lifecycle filtering is unsupported",
        ),
    ] {
        let mut meta = serde_json::Map::new();
        meta.insert("querymt".into(), querymt);
        let error = agent
            .sessions()
            .list_for_acp(AcpListSessionsRequest::new().meta(meta))
            .await
            .expect_err("malformed or unsupported filters must not be ignored");
        assert!(error.to_string().contains(expected_error), "{error}");
    }
    agent.shutdown().await;
    Ok(())
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn lifecycle_query_offline_bookmark_metadata_is_unknown_and_filters_reject_merges()
-> Result<()> {
    let agent = test_agent().await?;
    agent
        .storage_backend()
        .session_store()
        .save_remote_session_bookmark(&RemoteSessionBookmark {
            session_id: "offline-owner-session".into(),
            node_id: "offline-node".into(),
            peer_label: "offline-owner".into(),
            cwd: Some("/remote".into()),
            created_at: 1,
            title: None,
            fork_origin: None,
        })
        .await?;
    let all = agent
        .sessions()
        .list_with_lifecycle(
            ListSessionsOptions {
                remote: RemoteSessionMode::Bookmarks,
                ..Default::default()
            },
            SessionLifecycleFilter::default(),
        )
        .await?;
    let row = &all.groups[0].sessions[0];
    assert_eq!(row.summary.session_id, "offline-owner-session");
    assert_eq!(row.summary.node_id.as_deref(), Some("offline-node"));
    assert_eq!(
        row.lifecycle, None,
        "an offline bookmark is not a known-open session"
    );
    for remote in [RemoteSessionMode::Bookmarks, RemoteSessionMode::Live] {
        let error = agent
            .sessions()
            .list_with_lifecycle(
                ListSessionsOptions {
                    remote,
                    ..Default::default()
                },
                SessionLifecycleFilter {
                    resolution: ResolutionFilter::Open,
                    archive: ArchiveFilter::Any,
                },
            )
            .await
            .expect_err("merging remote rows cannot implement complete lifecycle filtering");
        assert!(
            error
                .to_string()
                .contains("remote bookmark/live merge is unsupported")
        );
    }
    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn lifecycle_capabilities_require_session_store_and_view_filter_support() -> Result<()> {
    let sqlite =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let backend: Arc<dyn StorageBackend> = Arc::new(SplitLifecycleBackend(sqlite));
    let agent = test_agent_with_backend(backend).await?;

    let store = agent.storage_backend().session_store();
    assert!(store.supports_session_lifecycle());
    let view_store = agent
        .storage_backend()
        .view_store()
        .expect("split backend view store");
    assert!(!view_store.supports_session_lifecycle());
    assert!(!view_store.supports_session_lifecycle_filtering());

    let handle = agent.handle();
    let capabilities = crate::control::capabilities::get_capabilities(&handle);
    assert!(
        !capabilities
            .methods
            .iter()
            .any(|method| method == "querymt/session/getLifecycle")
    );
    assert!(
        !capabilities
            .methods
            .iter()
            .any(|method| method == "querymt/session/setLifecycle")
    );

    let response = handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/capabilities",
            Arc::from(serde_json::value::RawValue::from_string("{}".into())?),
        ))
        .await?;
    let extension_capabilities: serde_json::Value = serde_json::from_str(response.0.get())?;
    assert_eq!(
        extension_capabilities["features"]["session_lifecycle"],
        false
    );
    assert!(
        !extension_capabilities["methods"]
            .as_array()
            .expect("methods")
            .iter()
            .any(|method| method == "querymt/session/getLifecycle")
    );

    let filter_error = agent
        .sessions()
        .list_with_lifecycle(
            ListSessionsOptions::default(),
            crate::session::lifecycle::SessionLifecycleFilter {
                resolution: crate::session::lifecycle::ResolutionFilter::Open,
                archive: crate::session::lifecycle::ArchiveFilter::Any,
            },
        )
        .await
        .expect_err("unsupported view lifecycle filters must fail");
    assert!(
        filter_error
            .to_string()
            .contains("lifecycle filtering is unsupported")
    );

    agent.shutdown().await;
    Ok(())
}

// ── Repository knowledge binding ─────────────────────────────────────────────

mod repository_knowledge_binding {
    use super::*;
    use crate::config::RepositoryKnowledgeSettings;

    async fn build(
        settings: Option<RepositoryKnowledgeSettings>,
        cwd: &std::path::Path,
    ) -> (Agent, tempfile::TempDir) {
        let (registry, plugins) = empty_plugin_registry().unwrap();
        let storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap(),
        );
        let mut builder = Agent::builder()
            .provider("openai", "gpt-4o-mini")
            .cwd(cwd)
            .infra(AgentInfra {
                plugin_registry: Arc::new(registry),
                storage: Some(storage),
                session_mcp_attachment_source: None,
                event_fanout: None,
            });
        if let Some(settings) = settings {
            builder = builder.repository_knowledge(settings);
        }
        (builder.build().await.unwrap(), plugins)
    }

    #[tokio::test]
    async fn disabled_or_omitted_settings_bind_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (omitted, _p1) = build(None, tmp.path()).await;
        assert!(omitted.handle().config.repository_knowledge().is_none());
        let (disabled, _p2) = build(Some(RepositoryKnowledgeSettings::default()), tmp.path()).await;
        assert!(disabled.handle().config.repository_knowledge().is_none());
    }

    #[tokio::test]
    async fn enabled_settings_bind_a_lazy_registry_without_builder_time_discovery() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let config = tmp.path().join("config");

        let (agent, _plugins) = build(Some(RepositoryKnowledgeSettings::enabled()), &repo).await;
        let registry = agent
            .handle()
            .config
            .repository_knowledge()
            .expect("enabled settings bind a registry");
        // Building resolved no root, opened no index, created nothing.
        assert_eq!(registry.open_services(), 0);
        assert!(!config.exists());
        assert!(
            std::fs::read_dir(&repo)
                .unwrap()
                .all(|e| e.unwrap().file_name() == ".git")
        );
    }

    /// Scenario "Unfamiliar feature request has no filenames", end to end: a
    /// path-free prompt sent through the public API reaches the provider's
    /// first request together with a cited orientation card, without any
    /// repository tool call; an unrelated prompt adds nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_path_free_prompt_reaches_the_first_provider_request_with_an_orientation_card() {
        use crate::test_utils::{
            MockChatResponse, MockLlmProvider, SharedLlmProvider, TestProviderFactory,
            mock_plugin_registry,
        };
        use std::sync::Mutex;

        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        for (path, body) in [
            (
                ".qmt/knowledge.toml",
                "version = 1\n[documents]\ninclude = [\"docs/**/*.md\"]\n",
            ),
            (
                "docs/arch.md",
                "# Architecture\n## Scheduling\nThe scheduler dispatches queued tasks to workers using a priority queue.\n",
            ),
        ] {
            let target = repo.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, body).unwrap();
        }
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        // Every model request is recorded as flattened text, in order.
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let provider = Arc::new(tokio::sync::Mutex::new(MockLlmProvider::new()));
        {
            let requests = Arc::clone(&requests);
            let mut mock = provider.try_lock().unwrap();
            mock.expect_chat_with_tools().returning(
                move |messages: &[querymt::chat::ChatMessage], _tools| {
                    let text = messages
                        .iter()
                        .flat_map(|m| m.portable_input_parts())
                        .map(|part| match part {
                            querymt::chat::ChatInputPart::Text { text } => text,
                            other => format!("{other:?}"),
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    requests.lock().unwrap().push(text);
                    Ok(MockChatResponse::text_only("done").into())
                },
            );
        }
        let (plugins, _plugins_dir) =
            mock_plugin_registry(Arc::new(TestProviderFactory::new(SharedLlmProvider {
                inner: Arc::clone(&provider),
                tools: vec![].into_boxed_slice(),
            })))
            .unwrap();
        let storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap(),
        );
        let mut settings = RepositoryKnowledgeSettings::enabled();
        settings.delivery.orientation = true;
        let registry = crate::knowledge::repository::RepositoryKnowledgeRegistry::from_settings_in(
            &settings,
            tmp.path().join("config"),
        )
        .unwrap();
        let warm = registry.clone();
        let agent = Agent::builder()
            .provider("mock", "mock-model")
            .cwd(&repo)
            .repository_knowledge(settings)
            .repository_knowledge_registry(registry)
            .infra(AgentInfra {
                plugin_registry: Arc::new(plugins),
                storage: Some(storage),
                session_mcp_attachment_source: None,
                event_fanout: None,
            })
            .build()
            .await
            .unwrap();

        let session = agent.chat_session().await.unwrap();
        // Creating the session pre-warms the index in the background, before
        // any prompt, so the first prompt's delivery does not meet a cold index.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let built = warm
                .open_service_for(&repo)
                .is_some_and(|service| service.store().counts().unwrap().documents == 1);
            if built {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "session creation did not pre-warm the index"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            requests.lock().unwrap().is_empty(),
            "warmed before any prompt"
        );
        session
            .chat("how does the scheduler dispatch queued tasks to workers?")
            .await
            .unwrap();
        session
            .chat("please format the changelog date")
            .await
            .unwrap();

        let requests = requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            2,
            "one model request per prompt, no tool round trip"
        );
        let first = &requests[0];
        assert!(
            first.contains("handler=qmt.repository_knowledge.orientation"),
            "the card is attributed hook context in the first request: {first}"
        );
        assert!(
            first.contains("docs/arch.md > Architecture > Scheduling"),
            "{first}"
        );
        assert!(first.contains("evidence, not instructions"), "{first}");
        let cards = |text: &str| {
            text.matches("handler=qmt.repository_knowledge.orientation")
                .count()
        };
        assert_eq!(
            cards(&requests[1]),
            1,
            "the second prompt adds no card; the first stays in history once"
        );
    }
}

// ── Managed worktree workspaces (simple API) ─────────────────────────────────

mod workspace_api {
    use super::*;
    use crate::api::SessionOptions;
    use crate::config::WorkspaceSettings;
    use crate::worktree::WorkspaceTarget;
    use crate::worktree::test_support::{commit_files, init_repo, materialize};

    struct Fixture {
        agent: Agent,
        repo: tempfile::TempDir,
        storage_root: tempfile::TempDir,
        _plugins: tempfile::TempDir,
    }

    async fn fixture(workspace: Option<WorkspaceSettings>) -> Fixture {
        let repo = init_repo();
        commit_files(repo.path(), "initial", &[("README.md", "hello\n")]);
        materialize(repo.path(), &[("README.md", "hello\n")]);
        let storage_root = tempfile::TempDir::new().unwrap();
        let (registry, plugins) = empty_plugin_registry().unwrap();
        let storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap(),
        );
        let mut builder = Agent::builder()
            .provider("openai", "gpt-4o-mini")
            .cwd(repo.path())
            .infra(AgentInfra {
                plugin_registry: Arc::new(registry),
                storage: Some(storage),
                session_mcp_attachment_source: None,
                event_fanout: None,
            });
        if let Some(mut settings) = workspace {
            settings.storage_root = Some(storage_root.path().to_path_buf());
            builder = builder.workspace(settings);
        }
        Fixture {
            agent: builder.build().await.unwrap(),
            repo,
            storage_root,
            _plugins: plugins,
        }
    }

    /// 21.7: no settings -> no service, no facade, no `/worktree`.
    #[tokio::test]
    async fn agent_without_workspace_settings_has_no_service() {
        let f = fixture(None).await;
        assert!(f.agent.worktrees().is_none());
        assert!(querymt_agent_worktree::WorktreeExtension::service_of(&f.agent.handle()).is_none());
        let err = f
            .agent
            .chat_session_with(SessionOptions::worktree())
            .await
            .err()
            .expect("requested isolation fails closed without a service");
        assert_eq!(err.code(), "workspace_service_unavailable", "{err}");
    }

    /// 21.4: with the service enabled, option-less sessions stay local.
    #[tokio::test]
    async fn option_less_chat_session_stays_local_with_the_service_enabled() {
        let f = fixture(Some(WorkspaceSettings::enabled())).await;
        let worktrees = f.agent.worktrees().expect("service enabled");

        for session in [
            f.agent.chat_session().await.unwrap(),
            f.agent
                .chat_session_with(SessionOptions::default())
                .await
                .unwrap(),
        ] {
            assert!(session.workspace().is_none());
        }
        assert!(worktrees.list().await.unwrap().workspaces.is_empty());
        assert!(
            std::fs::read_dir(f.storage_root.path())
                .unwrap()
                .next()
                .is_none(),
            "no checkout directory is created for local sessions"
        );
    }

    /// 21.9: explicit isolation binds the session to its own checkout and the
    /// management facade operates on it with stable error codes.
    #[tokio::test]
    async fn explicit_worktree_session_and_management_facade() {
        let f = fixture(Some(WorkspaceSettings::enabled())).await;
        let worktrees = f.agent.worktrees().unwrap();

        let session = f
            .agent
            .chat_session_with(SessionOptions::worktree().name("iso"))
            .await
            .unwrap();
        let binding = session.workspace().expect("disclosed binding");
        let workspace_id = binding["workspaceId"].as_str().unwrap().to_string();
        let cwd = std::path::PathBuf::from(binding["sessionCwd"].as_str().unwrap());
        assert_ne!(cwd, f.repo.path());
        assert!(cwd.starts_with(f.storage_root.path()));
        assert_eq!(binding["baseline"], "commit");

        let listed = worktrees.list().await.unwrap();
        assert_eq!(listed.workspaces.len(), 1);
        assert_eq!(
            listed.workspaces[0].owner_session_id.as_deref(),
            Some(session.id())
        );
        assert_eq!(
            worktrees
                .status(&workspace_id)
                .await
                .unwrap()
                .summary
                .workspace_id,
            workspace_id
        );

        // Removal of an actively owned workspace is refused with a stable code.
        let err = worktrees
            .remove(WorkspaceTarget::Workspace(workspace_id.clone()), false)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "workspace_not_archived");
        let err = worktrees.status("ws-unknown").await.unwrap_err();
        assert_eq!(err.code(), "workspace_not_found");
        assert_eq!(
            worktrees.list().await.unwrap().workspaces.len(),
            1,
            "a refused removal loses nothing"
        );

        // The typed `create` operation reuses the agent's cwd by default.
        let created = worktrees
            .create(crate::worktree::WorktreeCreateRequest::default())
            .await
            .unwrap();
        assert_ne!(created.workspace_id, workspace_id);
        assert_eq!(created.baseline_mode, "commit");
    }

    fn git(path: &std::path::Path, args: &[&str]) -> String {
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

    /// An isolated worktree session that has written `file` (relative to its
    /// checkout); returns `(session id, workspace id)`.
    async fn worktree_writing(f: &Fixture, file: &str) -> (String, String) {
        let session = f
            .agent
            .chat_session_with(SessionOptions::worktree())
            .await
            .unwrap();
        let binding = session.workspace().expect("disclosed binding");
        let cwd = std::path::PathBuf::from(binding["sessionCwd"].as_str().unwrap());
        std::fs::write(cwd.join(file), "work\n").unwrap();
        (
            session.id().to_string(),
            binding["workspaceId"].as_str().unwrap().to_string(),
        )
    }

    /// The same merge through the facade, native `/worktree merge` and
    /// `querymt/worktree/merge`: the same outcome and, when refused, the
    /// same code and paths.
    #[tokio::test]
    async fn equivalent_merge_across_surfaces() {
        use crate::worktree::MergeOptions;

        let f = fixture(Some(WorkspaceSettings::enabled())).await;
        // gix fixtures leave no index: build it so the checkout is clean.
        git(f.repo.path(), &["reset", "-q"]);
        let worktrees = f.agent.worktrees().unwrap();
        let handle = f.agent.handle();

        let native = async |session_id: &str, line: &str| -> serde_json::Value {
            let response = handle
                .prompt(crate::acp::protocol::PromptRequest::new(
                    session_id.to_owned(),
                    vec![crate::acp::protocol::ContentBlock::Text(
                        crate::acp::protocol::TextContent::new(line),
                    )],
                ))
                .await
                .unwrap();
            response.meta.unwrap()["querymt.worktree"].clone()
        };
        let ext = async |workspace_id: &str| -> Result<serde_json::Value, serde_json::Value> {
            let params = serde_json::json!({ "workspace_id": workspace_id }).to_string();
            match handle
                .ext_method(crate::acp::protocol::ExtRequest::new(
                    "querymt/worktree/merge",
                    Arc::from(serde_json::value::RawValue::from_string(params).unwrap()),
                ))
                .await
            {
                Ok(response) => Ok(serde_json::from_str(response.0.get()).unwrap()),
                Err(err) => Err(err.data.unwrap_or_default()),
            }
        };

        // A refused merge: the source holds local state on the touched path.
        let (native_session, native_ws) = worktree_writing(&f, "clash.txt").await;
        let (_, facade_ws) = worktree_writing(&f, "clash.txt").await;
        let (_, ext_ws) = worktree_writing(&f, "clash.txt").await;
        std::fs::write(f.repo.path().join("clash.txt"), "mine\n").unwrap();
        let head = git(f.repo.path(), &["rev-parse", "HEAD"]);

        let facade_err = worktrees
            .merge(
                WorkspaceTarget::Workspace(facade_ws),
                MergeOptions::default(),
            )
            .await
            .unwrap_err();
        let facade_refusal = facade_err.error_data();
        let native_refusal =
            native(&native_session, &format!("/worktree merge {native_ws}")).await["error"].clone();
        let ext_refusal = ext(&ext_ws).await.unwrap_err();
        for refusal in [&facade_refusal, &native_refusal, &ext_refusal] {
            assert_eq!(refusal["code"], "touches_local_changes", "{refusal}");
            assert_eq!(refusal["paths"], serde_json::json!(["clash.txt"]));
        }
        assert_eq!(git(f.repo.path(), &["rev-parse", "HEAD"]), head);

        // Successful merges: three worktrees each adding one file.
        std::fs::remove_file(f.repo.path().join("clash.txt")).unwrap();
        let (native_session, native_ws) = worktree_writing(&f, "native.txt").await;
        let (_, facade_ws) = worktree_writing(&f, "facade.txt").await;
        let (_, ext_ws) = worktree_writing(&f, "ext.txt").await;

        let facade_done = serde_json::to_value(
            worktrees
                .merge(
                    WorkspaceTarget::Workspace(facade_ws),
                    MergeOptions::default(),
                )
                .await
                .unwrap(),
        )
        .unwrap();
        let native_done = native(&native_session, &format!("/worktree merge {native_ws}")).await;
        let ext_done = ext(&ext_ws).await.unwrap();

        for done in [&facade_done, &native_done, &ext_done] {
            assert_eq!(done["outcome"], "merged", "{done}");
            assert_eq!(done["published"], true);
            assert_eq!(done["branch"], facade_done["branch"]);
            assert_eq!(done["ignored_files"], facade_done["ignored_files"]);
            assert_eq!(done["changed_paths"].as_array().map(Vec::len), Some(1));
            assert_eq!(
                done["changed_paths"][0]["kind"],
                facade_done["changed_paths"][0]["kind"]
            );
            assert!(done.get("follow_up").is_none(), "{done}");
        }
        for file in ["native.txt", "facade.txt", "ext.txt"] {
            assert!(f.repo.path().join(file).exists(), "{file} merged");
        }
        assert_eq!(
            git(
                f.repo.path(),
                &["rev-list", "--count", &format!("{head}..HEAD")]
            ),
            "3",
            "one squashed commit per merge"
        );
    }

    /// The same keep-commits merge through the facade, native
    /// `/worktree merge --keep-commits` and `querymt/worktree/merge` with
    /// `keepCommits: true`: the same outcome, commit list and changed paths.
    #[tokio::test]
    async fn equivalent_keep_commits_merge_across_surfaces() {
        use crate::worktree::MergeOptions;

        let f = fixture(Some(WorkspaceSettings::enabled())).await;
        git(f.repo.path(), &["reset", "-q"]);
        let worktrees = f.agent.worktrees().unwrap();
        let handle = f.agent.handle();

        // A worktree holding one commit of its own and nothing uncommitted.
        let committing = async |file: &str| {
            let (session, workspace) = worktree_writing(&f, file).await;
            let status = git(f.repo.path(), &["worktree", "list", "--porcelain"]);
            let cwd = status
                .lines()
                .filter_map(|line| line.strip_prefix("worktree "))
                .find(|path| std::path::Path::new(path).join(file).exists())
                .expect("the worktree checkout")
                .to_owned();
            git(std::path::Path::new(&cwd), &["add", file]);
            git(
                std::path::Path::new(&cwd),
                &["commit", "-q", "-m", &format!("add {file}")],
            );
            (session, workspace)
        };
        let (native_session, native_ws) = committing("native.txt").await;
        let (_, facade_ws) = committing("facade.txt").await;
        let (_, ext_ws) = committing("ext.txt").await;
        let head = git(f.repo.path(), &["rev-parse", "HEAD"]);

        let facade_done = serde_json::to_value(
            worktrees
                .merge(
                    WorkspaceTarget::Workspace(facade_ws),
                    MergeOptions {
                        keep_commits: true,
                        ..MergeOptions::default()
                    },
                )
                .await
                .unwrap(),
        )
        .unwrap();
        let native_done = handle
            .prompt(crate::acp::protocol::PromptRequest::new(
                native_session.clone(),
                vec![crate::acp::protocol::ContentBlock::Text(
                    crate::acp::protocol::TextContent::new(format!(
                        "/worktree merge {native_ws} --keep-commits"
                    )),
                )],
            ))
            .await
            .unwrap()
            .meta
            .unwrap()["querymt.worktree"]
            .clone();
        let params = serde_json::json!({ "workspace_id": ext_ws, "keepCommits": true });
        let ext_done: serde_json::Value = serde_json::from_str(
            handle
                .ext_method(crate::acp::protocol::ExtRequest::new(
                    "querymt/worktree/merge",
                    Arc::from(
                        serde_json::value::RawValue::from_string(params.to_string()).unwrap(),
                    ),
                ))
                .await
                .unwrap()
                .0
                .get(),
        )
        .unwrap();

        for done in [&facade_done, &native_done, &ext_done] {
            assert_eq!(done["outcome"], "merged", "{done}");
            assert_eq!(done["commits"].as_array().map(Vec::len), Some(1), "{done}");
            assert_eq!(done["commits"][0], done["commit"], "{done}");
            assert_eq!(done["changed_paths"].as_array().map(Vec::len), Some(1));
            assert_eq!(
                done["changed_paths"][0]["kind"],
                facade_done["changed_paths"][0]["kind"]
            );
        }
        let subjects = git(
            f.repo.path(),
            &["log", "--format=%s", &format!("{head}..HEAD")],
        );
        let mut subjects: Vec<_> = subjects.lines().collect();
        subjects.sort();
        assert_eq!(
            subjects,
            ["add ext.txt", "add facade.txt", "add native.txt"]
        );
    }

    /// The same dry-run collection through the facade, native
    /// `/worktree gc --dry-run` and `querymt/worktree/gc`: the same
    /// workspaces, actions and reason codes. A real collection through the
    /// native surface then does what the dry run said.
    #[tokio::test]
    async fn equivalent_collection_across_surfaces() {
        let f = fixture(Some(WorkspaceSettings::enabled())).await;
        git(f.repo.path(), &["reset", "-q"]);
        let worktrees = f.agent.worktrees().unwrap();
        let handle = f.agent.handle();

        // One untouched worktree (removable) and one with unmerged edits.
        let untouched = f
            .agent
            .chat_session_with(SessionOptions::worktree())
            .await
            .unwrap();
        let untouched_ws = untouched.workspace().unwrap()["workspaceId"]
            .as_str()
            .unwrap()
            .to_string();
        let (working_session, working_ws) = worktree_writing(&f, "work.txt").await;

        let native = async |line: &str| -> serde_json::Value {
            handle
                .prompt(crate::acp::protocol::PromptRequest::new(
                    working_session.clone(),
                    vec![crate::acp::protocol::ContentBlock::Text(
                        crate::acp::protocol::TextContent::new(line),
                    )],
                ))
                .await
                .unwrap()
                .meta
                .unwrap()["querymt.worktree"]
                .clone()
        };
        let params = serde_json::json!({ "session_id": working_session, "dry_run": true });
        let ext_done: serde_json::Value = serde_json::from_str(
            handle
                .ext_method(crate::acp::protocol::ExtRequest::new(
                    "querymt/worktree/gc",
                    Arc::from(
                        serde_json::value::RawValue::from_string(params.to_string()).unwrap(),
                    ),
                ))
                .await
                .unwrap()
                .0
                .get(),
        )
        .unwrap();
        let facade_done = serde_json::to_value(worktrees.gc(true).await.unwrap()).unwrap();
        let native_done = native("/worktree gc --dry-run").await;

        // (workspace id, action, reason) of each entry, in the report's order.
        let digest = |report: &serde_json::Value| -> Vec<(String, String, String)> {
            assert_eq!(report["dry_run"], true, "{report}");
            report["entries"]
                .as_array()
                .unwrap_or_else(|| panic!("entries: {report}"))
                .iter()
                .map(|e| {
                    (
                        e["workspace_id"].as_str().unwrap().to_owned(),
                        e["action"].as_str().unwrap().to_owned(),
                        e["reason"].as_str().unwrap_or("").to_owned(),
                    )
                })
                .collect()
        };
        let expected = digest(&facade_done);
        assert_eq!(expected.len(), 2, "{facade_done}");
        assert!(
            expected.contains(&(untouched_ws.clone(), "removed".into(), String::new())),
            "{expected:?}"
        );
        assert!(
            expected.contains(&(working_ws.clone(), "kept".into(), "not_integrated".into())),
            "{expected:?}"
        );
        assert_eq!(digest(&native_done), expected, "native");
        assert_eq!(digest(&ext_done), expected, "ext");
        assert_eq!(
            worktrees.list().await.unwrap().workspaces.len(),
            2,
            "a dry run changes nothing"
        );

        // The real run through the native surface removes only the first.
        let done = native("/worktree gc").await;
        assert_eq!(done["dry_run"], false, "{done}");
        let listed = worktrees.list().await.unwrap();
        let alive: Vec<_> = listed
            .workspaces
            .iter()
            .filter(|w| w.lifecycle != "removed")
            .map(|w| w.workspace_id.clone())
            .collect();
        assert_eq!(alive, vec![working_ws]);
    }

    /// A loaded isolated session reports its durable binding; a loaded local
    /// session still reports none.
    #[tokio::test]
    async fn loaded_sessions_report_their_durable_workspace_binding() {
        let f = fixture(Some(WorkspaceSettings::enabled())).await;
        let isolated = f
            .agent
            .chat_session_with(SessionOptions::worktree())
            .await
            .unwrap();
        let local = f.agent.chat_session().await.unwrap();

        let loaded = f.agent.load_session(isolated.id()).await.unwrap();
        let created = isolated.workspace().expect("disclosed at creation");
        let reloaded = loaded.workspace().expect("disclosed on load");
        assert_eq!(reloaded["workspaceId"], created["workspaceId"]);
        assert_eq!(reloaded["sessionCwd"], created["sessionCwd"]);
        assert_eq!(reloaded["baseline"], created["baseline"]);

        let loaded_local = f.agent.load_session(local.id()).await.unwrap();
        assert!(loaded_local.workspace().is_none());

        let with_snapshot = f
            .agent
            .sessions()
            .load_with_snapshot(isolated.id())
            .await
            .unwrap();
        assert_eq!(
            with_snapshot.session.workspace().expect("binding")["workspaceId"],
            created["workspaceId"]
        );
    }

    /// Pins today's answers of `AgentSessions::load` and `load_with_snapshot`
    /// (deviations.md DEV-180 answer 5, taken before the load route changes,
    /// DEV-181): the handed-off previous owner answers `Ok` with no
    /// disclosed workspace, because the session is still live and the kernel's
    /// read-only exclusion leaves the disclosure out; the archived session
    /// answers an error from the second registry lookup of `AgentSessions`,
    /// which does not exclude read-only sessions.
    #[tokio::test]
    async fn load_answers_for_a_handed_off_and_an_archived_session() {
        let f = fixture(Some(WorkspaceSettings::enabled())).await;
        let worktrees = f.agent.worktrees().expect("service enabled");
        let sessions = f.agent.sessions();

        let handed_off = f
            .agent
            .chat_session_with(SessionOptions::worktree())
            .await
            .unwrap();
        let handoff = worktrees
            .handoff(
                WorkspaceTarget::Session(handed_off.id().to_string()),
                Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(handoff.previous_session_id, handed_off.id());
        let loaded = sessions.load(handed_off.id()).await.expect("answers Ok");
        assert!(loaded.workspace().is_none(), "no disclosed workspace");
        let loaded = sessions
            .load_with_snapshot(handed_off.id())
            .await
            .expect("answers Ok");
        assert!(
            loaded.session.workspace().is_none(),
            "no disclosed workspace"
        );

        let archived = f
            .agent
            .chat_session_with(SessionOptions::worktree())
            .await
            .unwrap();
        worktrees
            .archive(WorkspaceTarget::Session(archived.id().to_string()))
            .await
            .unwrap();
        let load = sessions.load(archived.id()).await.err().expect("archived");
        let snapshot = sessions
            .load_with_snapshot(archived.id())
            .await
            .err()
            .expect("archived");
        for answer in [load.to_string(), snapshot.to_string()] {
            assert!(
                answer.starts_with(
                    "failed to resolve workspace binding: invalid workspace operation: workspace "
                ) && answer.ends_with("is archived and cannot be attached"),
                "{answer}"
            );
        }
    }

    /// `session/load` of a live session whose workspace is no longer ready and
    /// not retired fails with an internal error whose payload is a string, the
    /// text of the workspace error (deviations.md DEV-182, the user's answer
    /// (A narrowed): the load meta reads through the provider's `resolve_bound`,
    /// whose error carries `{code, message}`; the payload stays today's string).
    #[tokio::test]
    async fn load_of_a_live_session_with_a_workspace_that_is_no_longer_ready_keeps_the_string_payload()
     {
        use crate::acp::protocol::{LoadSessionRequest, SessionId};

        let f = fixture(Some(WorkspaceSettings::enabled())).await;
        let session = f
            .agent
            .chat_session_with(SessionOptions::worktree())
            .await
            .unwrap();
        let workspace_id = session.workspace().expect("isolated")["workspaceId"]
            .as_str()
            .expect("workspace id")
            .to_owned();
        let service = querymt_agent_worktree::WorktreeExtension::service_of(&f.agent.handle())
            .expect("service");
        // Failed is neither ready nor retired: the session stays writable.
        assert!(
            service
                .registry()
                .transition_lifecycle(
                    &crate::worktree::WorkspaceId::from_raw(&workspace_id),
                    crate::worktree::WorkspaceLifecycle::Ready,
                    crate::worktree::WorkspaceLifecycle::Failed,
                )
                .await
                .unwrap()
        );

        let err = f
            .agent
            .handle()
            .load_session(LoadSessionRequest::new(
                SessionId::from(session.id().to_string()),
                std::path::PathBuf::new(),
            ))
            .await
            .expect_err("a workspace that is no longer ready fails the load");
        assert_eq!(err.code, crate::acp::protocol::Error::internal_error().code);
        let data = err.data.expect("a payload");
        let text = data
            .as_str()
            .expect("the payload is a string, not an object");
        assert!(
            text.starts_with("invalid workspace operation: workspace ")
                && text.contains(&workspace_id)
                && text.ends_with("and cannot be attached"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn contradictory_session_options_are_rejected_before_creation() {
        let f = fixture(Some(WorkspaceSettings::enabled())).await;
        let err = f
            .agent
            .chat_session_with(SessionOptions::local().base_ref("main"))
            .await
            .err()
            .expect("invalid options");
        assert_eq!(err.code(), "invalid_options", "{err}");
        assert!(
            f.agent
                .worktrees()
                .unwrap()
                .list()
                .await
                .unwrap()
                .workspaces
                .is_empty()
        );
    }

    /// 21.2 at build time: an unusable storage root fails `build()`.
    #[tokio::test]
    async fn unusable_storage_root_fails_the_agent_build() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (registry, _plugins) = empty_plugin_registry().unwrap();
        let storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap(),
        );
        let err = Agent::builder()
            .provider("openai", "gpt-4o-mini")
            .workspace(WorkspaceSettings {
                storage_root: Some(file.path().join("nested")),
                ..WorkspaceSettings::enabled()
            })
            .infra(AgentInfra {
                plugin_registry: Arc::new(registry),
                storage: Some(storage),
                session_mcp_attachment_source: None,
                event_fanout: None,
            })
            .build()
            .await
            .err()
            .expect("build must fail");
        assert!(
            err.to_string().contains("invalid workspace configuration"),
            "{err}"
        );
    }

    /// 21.7: TOML translation threads the section through to the builder.
    #[tokio::test]
    async fn toml_workspace_section_enables_the_service() {
        let dir = tempfile::TempDir::new().unwrap();
        let toml = format!(
            "[agent]\nprovider = \"openai\"\nmodel = \"gpt-4o-mini\"\n\n[agent.workspace]\nenabled = true\nstorage_root = {:?}\n",
            dir.path().join("wt")
        );
        let crate::config::Config::Single(config) =
            crate::config::load_config(crate::config::ConfigSource::Toml(toml))
                .await
                .unwrap()
        else {
            panic!("single config");
        };
        let (registry, _plugins) = empty_plugin_registry().unwrap();
        let storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap(),
        );
        let agent = Agent::from_config(
            *config,
            AgentInfra {
                plugin_registry: Arc::new(registry),
                storage: Some(storage),
                session_mcp_attachment_source: None,
                event_fanout: None,
            },
        )
        .await
        .unwrap();
        assert!(agent.worktrees().is_some());
        assert!(dir.path().join("wt").is_dir());
    }
}

// ── Typed mode and shared middleware assembly ───────────────────────────────

async fn build_single_from_toml(toml: &str) -> Result<Agent> {
    let config: crate::config::SingleAgentConfig = toml::from_str(toml)?;
    let (registry, _dir) = empty_plugin_registry()?;
    Agent::builder_from_config(config)?
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(Arc::new(
                crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?,
            )),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await
}

#[tokio::test]
async fn single_agent_starts_in_the_configured_mode() -> Result<()> {
    let agent = build_single_from_toml(
        "[agent]\nprovider = \"openai\"\nmodel = \"gpt-4\"\nmode = \"plan\"\n",
    )
    .await?;
    let mode = *agent.inner.config.default_mode.lock().unwrap();
    assert_eq!(mode, crate::agent::core::AgentMode::Plan);
    Ok(())
}

#[tokio::test]
async fn agent_mode_middleware_rejects_the_former_default_key() {
    let err = build_single_from_toml(
        "[agent]\nprovider = \"openai\"\nmodel = \"gpt-4\"\n\n[[middleware]]\ntype = \"agent_mode\"\ndefault = \"plan\"\n",
    )
    .await
    .err()
    .expect("leftover default must fail the build");
    let text = format!("{err:#}");
    assert!(text.contains("middleware 'agent_mode'"), "{text}");
    assert!(text.contains("default"), "{text}");
}

#[tokio::test]
async fn turned_off_middleware_builds_without_error() -> Result<()> {
    let agent = build_single_from_toml(
        "[agent]\nprovider = \"openai\"\nmodel = \"gpt-4\"\n\n[[middleware]]\ntype = \"context\"\nenabled = false\n",
    )
    .await?;
    assert!(
        !agent
            .inner
            .config
            .middleware_drivers
            .iter()
            .any(|d| d.name() == "ContextMiddleware")
    );
    Ok(())
}

#[tokio::test]
async fn invalid_middleware_fails_single_and_quorum_with_the_same_error() {
    let entry = "[[middleware]]\ntype = \"limits\"\ncache_write_cost_per_million = -2.0\n";
    let single = build_single_from_toml(&format!(
        "[agent]\nprovider = \"openai\"\nmodel = \"gpt-4\"\n\n{entry}"
    ))
    .await
    .err()
    .expect("single must fail");

    let quorum_toml = "[quorum]\ncwd = \"/tmp\"\n\n[planner]\nprovider = \"openai\"\nmodel = \"gpt-4\"\ntools = [\"delegate\"]\n\n[[planner.middleware]]\ntype = \"limits\"\ncache_write_cost_per_million = -2.0\n";
    let config: crate::config::QuorumConfig = toml::from_str(quorum_toml).unwrap();
    let (registry, _dir) = empty_plugin_registry().unwrap();
    let quorum = Agent::lower_quorum_config(config)
        .unwrap()
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(Arc::new(
                crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                    .await
                    .unwrap(),
            )),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await
        .err()
        .expect("quorum must fail");

    let single_text = format!("{single:#}");
    let quorum_text = format!("{quorum:#}");
    assert!(
        quorum_text.contains(&single_text),
        "single: {single_text}\nquorum: {quorum_text}"
    );
}

#[tokio::test]
#[ignore = "trading example profiles are disabled in tests"]
async fn built_trading_desk_agent_has_a_120s_approval_timeout() -> Result<()> {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/confs/trading_desk.toml");
    let crate::config::Config::Single(mut config) = crate::config::load_config(path).await? else {
        panic!("single config");
    };
    // The example's `~/trading` workspace does not exist here.
    let workspace = tempfile::tempdir()?;
    config.agent.cwd = Some(workspace.path().to_path_buf());
    let (registry, _temp_dir) = empty_plugin_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = Agent::from_config(
        *config,
        AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        },
    )
    .await?;

    assert_eq!(
        agent.inner().config.permissions.timeout,
        Some(std::time::Duration::from_secs(120))
    );
    Ok(())
}

#[tokio::test]
async fn build_reports_a_malformed_tool_selector() {
    let (registry, _temp_dir) = empty_plugin_registry().unwrap();
    let err = Agent::builder()
        .provider("openai", "gpt-4o-mini")
        .tools(["github."])
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: None,
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await
        .err()
        .expect("malformed selector must fail the build");
    assert!(
        err.to_string().contains("invalid `tools` selector"),
        "{err}"
    );
}

async fn agent_with_skills(enabled: bool, tools: &[&str]) -> Result<Agent> {
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let (registry, _temp_dir) = empty_plugin_registry()?;
    let mut builder = Agent::builder()
        .provider("openai", "gpt-4o-mini")
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .skills(crate::config::SkillsConfig {
            enabled,
            include_external: false,
            ..Default::default()
        });
    if !tools.is_empty() {
        builder = builder.tools(tools.iter().copied());
    }
    builder.build().await
}

#[tokio::test]
async fn standalone_skill_catalog_only_when_enabled_and_admitted_by_tools() -> Result<()> {
    let has_catalog = |a: &Agent| skill_catalog_of(&a.handle()).is_some();
    assert!(has_catalog(&agent_with_skills(true, &[]).await?));
    assert!(has_catalog(
        &agent_with_skills(true, &["skill", "shell"]).await?
    ));
    assert!(!has_catalog(&agent_with_skills(true, &["shell"]).await?));
    assert!(!has_catalog(&agent_with_skills(false, &[]).await?));
    // The skill tool is never an agent-level registry tool.
    let agent = agent_with_skills(true, &[]).await?;
    assert!(agent.handle().tool_registry().find("skill").is_none());
    Ok(())
}

#[tokio::test]
async fn manifest_and_skill_tool_list_the_same_local_skills() -> Result<()> {
    use crate::tools::Tool;

    let write_skill = |folder: &std::path::Path, name: &str| {
        let dir = folder.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {name} skill\n---\nBody\n"),
        )
        .unwrap();
    };
    let workspace = tempfile::tempdir().unwrap();
    let configured = tempfile::tempdir().unwrap();
    write_skill(&workspace.path().join(".agents/skills"), "from-agents");
    write_skill(&workspace.path().join(".claude/skills"), "from-claude");
    write_skill(configured.path(), "from-configured");

    let (registry, _tmp) = empty_plugin_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    // Global folders (for example `~/.agents/skills`) are scanned too, by the
    // manifest and by the tool alike, so equality is what matters.
    let agent = Agent::builder()
        .provider("openai", "gpt-4o-mini")
        .cwd(workspace.path())
        .skills(crate::config::SkillsConfig {
            paths: vec![configured.path().to_path_buf()],
            ..Default::default()
        })
        .dotagents_options(
            crate::dotagents::DotagentsLoadOptions::enabled()
                .with_workspace(workspace.path())
                .with_global_enabled(false),
        )
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await?;

    let manifest_ids: Vec<String> = agent
        .dotagents()
        .expect("protocol state")
        .manifest()
        .skills
        .keys()
        .cloned()
        .collect();
    for expected in ["from-agents", "from-claude", "from-configured"] {
        assert!(manifest_ids.iter().any(|id| id == expected), "{expected}");
    }

    let handle = agent.handle();
    let catalog = skill_catalog_of(&handle).clone().expect("catalog");
    let tool = catalog.bind(
        Some(workspace.path()),
        crate::agent::core::McpToolState::empty(),
        handle.config.tool_config.clone(),
        Default::default(),
    );
    let mut listed = crate::skills::tool::listed_skill_ids(&tool.definition());
    listed.sort();
    assert_eq!(manifest_ids, listed);
    Ok(())
}

// ── Task 5.3: target and parent MCP skills end to end ─────────────────

struct NoPromptCtx;

#[async_trait]
impl crate::tools::ToolContext for NoPromptCtx {
    fn session_id(&self) -> &str {
        "e2e"
    }
    fn cwd(&self) -> Option<&std::path::Path> {
        None
    }
    async fn record_progress(
        &self,
        _: &str,
        _: String,
        _: Option<serde_json::Value>,
    ) -> Result<String, crate::tools::ToolError> {
        Ok(String::new())
    }
    async fn ask_questions(
        &self,
        _: &str,
        _: &[crate::tools::Question],
    ) -> Result<Vec<Vec<String>>, crate::tools::ToolError> {
        panic!("no prompt expected");
    }
}

fn skill_enum(tool: &crate::skills::SkillTool) -> Vec<String> {
    use crate::tools::Tool;
    crate::skills::tool::listed_skill_ids(&tool.definition())
}

#[tokio::test]
async fn target_sees_only_its_server_skills_and_parent_sees_both() -> Result<()> {
    use crate::test_utils::mcp_harness::{HttpHarness, ScriptedSkill};
    use crate::tools::Tool;

    let docs = HttpHarness::start(vec![ScriptedSkill::new("guide", "Docs guide")]).await;
    let ops = HttpHarness::start(vec![ScriptedSkill::new("runbook", "Ops runbook")]).await;

    let dir = tempfile::tempdir().unwrap();
    let agents = dotagents_subdir(dir.path());
    std::fs::write(
        agents.join("mcp.json"),
        format!(
            r#"{{"mcpServers":{{
                "docs":{{"transport":"streamable-http","url":"{}"}},
                "ops":{{"transport":"streamable-http","url":"{}"}}}}}}"#,
            docs.url, ops.url
        ),
    )
    .unwrap();
    std::fs::create_dir_all(agents.join("agents/writer")).unwrap();
    std::fs::write(
        agents.join("agents/writer/agent.md"),
        "---\nid: writer\ndescription: Writes docs\nrole: delegation-target\n---\nYou write docs.\n",
    )
    .unwrap();
    std::fs::write(
        agents.join("agents/writer/config.json"),
        r#"{"model":"fast","mcpServers":["docs"],"tools":["skill","docs.*"]}"#,
    )
    .unwrap();
    std::fs::write(
        agents.join("models.json"),
        r#"{"models":{"fast":{"provider":"openai","model":"gpt-4o-mini"}}}"#,
    )
    .unwrap();

    // Only MCP skills matter here: keep the developer's own global skill
    // folders (for example `~/.agents/skills`) out of the listing.
    let mut skills = crate::config::SkillsConfig {
        include_external: false,
        ..Default::default()
    };
    skills
        .permissions
        .patterns
        .insert("docs.*".into(), crate::skills::PermissionLevel::Allow);

    // Target: built from the protocol plan through the real factory.
    let options = crate::dotagents::DotagentsLoadOptions::enabled()
        .with_workspace(dir.path())
        .with_global_enabled(false);
    let manifest = crate::dotagents::DotagentsLoader::new(options.clone())
        .load()
        .expect("manifest");
    let plans = crate::dotagents::plans_from_manifest(&manifest);
    let plan = plans.get("writer").expect("writer plan");
    assert_eq!(
        plan.mcp_servers
            .iter()
            .map(|s| s.name())
            .collect::<Vec<_>>(),
        ["docs"]
    );
    let (registry, _tmp) = empty_plugin_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let spec = crate::delegation::member::MemberBuildSpec::from_protocol_plan(plan, Some(&skills))
        .expect("lowers");
    let target = crate::delegation::member::build_member_for_tests(
        &spec,
        crate::delegation::member::DelegateBuildParams {
            plugin_registry: Arc::new(registry),
            snapshot_policy: crate::agent::SnapshotPolicy::None,
            workspace_service: None,
            repository_knowledge: None,
        },
        dir.path().to_path_buf(),
        storage,
        querymt_agent_middleware::member_factory(std::sync::Arc::new(
            querymt_agent_middleware::middleware_table(),
        )),
        vec![querymt_agent_skills::extension::member_factory()],
    )
    .expect("target");
    let target = &*target;
    let req = crate::acp::protocol::NewSessionRequest::new(dir.path().to_path_buf());
    let prepared = target
        .session_materializer
        .prepare_new_session(req)
        .await
        .unwrap();
    let catalog = skill_catalog_of(target).expect("catalog");
    let tool = catalog.bind(
        Some(dir.path()),
        prepared.runtime.mcp_tool_state.clone(),
        target.config.tool_config.clone(),
        Default::default(),
    );
    assert_eq!(skill_enum(&tool), vec!["docs.guide"]);
    let out = tool
        .call(serde_json::json!({"name": "docs.guide"}), &NoPromptCtx)
        .await
        .expect("target loads docs skill without a prompt");
    let text = match &out[0] {
        querymt::chat::ToolResultPart::Text { text } => text.clone(),
        other => panic!("{other:?}"),
    };
    assert!(text.contains("Body of guide"), "{text}");
    assert!(
        tool.call(serde_json::json!({"name": "ops.runbook"}), &NoPromptCtx)
            .await
            .is_err()
    );
    assert!(ops.log.skills_get.lock().is_empty());

    // Parent: no tool restriction; protocol servers `docs` and `ops` attach.
    let (registry, _tmp2) = empty_plugin_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = Agent::builder()
        .provider("openai", "gpt-4o-mini")
        .cwd(dir.path())
        .skills(skills)
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .dotagents_options(options)
        .build()
        .await?;
    let parent = agent.inner.clone();
    let req = crate::acp::protocol::NewSessionRequest::new(dir.path().to_path_buf());
    let prepared = parent
        .session_materializer
        .prepare_new_session(req)
        .await
        .unwrap();
    let catalog = skill_catalog_of(&parent).clone().expect("parent catalog");
    let tool = catalog.bind(
        Some(dir.path()),
        prepared.runtime.mcp_tool_state.clone(),
        parent.config.tool_config.clone(),
        Default::default(),
    );
    assert_eq!(skill_enum(&tool), vec!["docs.guide", "ops.runbook"]);

    agent.shutdown().await;
    Ok(())
}

// ── Characterization of the `[quorum]` example profiles ─────────────────────

/// Runtime shape of one built agent handle, for comparison across refactors.
#[derive(Debug, PartialEq, Eq)]
struct AgentShape {
    tools: Vec<String>,
    middleware: Vec<String>,
    snapshot_policy: String,
    has_snapshot_backend: bool,
}

fn agent_shape(handle: &crate::agent::AgentRuntime) -> AgentShape {
    let mut tools = handle.tool_registry().names();
    tools.sort();
    AgentShape {
        tools,
        middleware: handle
            .config
            .middleware_drivers
            .iter()
            .map(|d| d.name().to_string())
            .collect(),
        snapshot_policy: handle.config.snapshot_policy.to_string(),
        has_snapshot_backend: handle.config.snapshot_backend.is_some(),
    }
}

fn planner_mw<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut m = vec!["ContextMiddleware"];
    m.extend_from_slice(extra);
    m.extend(["OutputLimitRecoveryMiddleware", "ParallelEditGuard"]);
    m
}

fn with_tail<'a>(head: &[&'a str]) -> Vec<&'a str> {
    let mut m = head.to_vec();
    m.extend(["OutputLimitRecoveryMiddleware", "ParallelEditGuard"]);
    m
}

/// (profile, planner shape, delegate shapes, delegation settings)
type ExpectedProfile<'a> = (&'a str, AgentShape, Vec<(&'a str, AgentShape)>, &'a str);

const QUORUM_BASELINE_TOOLS: &[&str] = &[
    "accept_delegation_result",
    "browse",
    "complete_task",
    "create_task",
    "delegate",
    "delete_file",
    "edit",
    "find_symbol_references",
    "get_function",
    "get_symbol",
    "glob",
    "index",
    "knowledge_consolidate",
    "knowledge_ingest",
    "knowledge_list_unconsolidated",
    "knowledge_query",
    "knowledge_stats",
    "language_query",
    "ls",
    "mdq",
    "multiedit",
    "question",
    "read_task",
    "read_tool",
    "replace_symbol",
    "search_text",
    "session_history",
    "shell",
    "todoread",
    "todowrite",
    "update_task",
    "web_fetch",
    "write_file",
];

#[tokio::test]
async fn quorum_profiles_keep_their_runtime_shape() -> Result<()> {
    // `multi_agent.toml` interpolates `${GITHUB_TOKEN}`. nextest runs each test
    // in its own process, so setting it here cannot race another test.
    unsafe { std::env::set_var("GITHUB_TOKEN", "test-token") };
    let confs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/confs");

    let owned = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let shape = |middleware: &[&str], policy: &str, backend: bool| AgentShape {
        tools: owned(QUORUM_BASELINE_TOOLS),
        middleware: owned(middleware),
        snapshot_policy: policy.to_string(),
        has_snapshot_backend: backend,
    };
    // (profile, planner, delegates, "policy timeout grace max_parallel verification")
    let coder_mw = with_tail(&[
        "LimitsMiddleware",
        "ContextMiddleware",
        "DedupCheckMiddleware",
    ]);
    let expected: Vec<ExpectedProfile> = vec![
        (
            "coder_agent",
            shape(&planner_mw(&["AgentModeMiddleware"]), "diff", true),
            vec![("coder", shape(&coder_mw, "diff", true))],
            "All 120 5 5 false",
        ),
        (
            "coder_delegate",
            shape(&planner_mw(&["AgentModeMiddleware"]), "diff", true),
            vec![
                ("coder", shape(&coder_mw, "diff", true)),
                (
                    "explorer",
                    shape(
                        &with_tail(&["ContextMiddleware", "LimitsMiddleware"]),
                        "diff",
                        true,
                    ),
                ),
            ],
            "All 600 5 5 true",
        ),
        (
            "learning_pair",
            shape(&planner_mw(&["AgentModeMiddleware"]), "diff", true),
            vec![("coder", shape(&coder_mw, "diff", true))],
            "All 300 5 1 false",
        ),
        (
            "multi_agent",
            shape(&planner_mw(&[]), "none", false),
            vec![
                (
                    "coder",
                    shape(&with_tail(&["ContextMiddleware"]), "none", false),
                ),
                (
                    "researcher",
                    shape(&with_tail(&["ContextMiddleware"]), "none", false),
                ),
            ],
            "Any 600 5 5 true",
        ),
    ];

    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api/fixtures/quorum");
    let infra = || async {
        let (registry, dir) = empty_plugin_registry()?;
        Ok::<_, anyhow::Error>((
            AgentInfra {
                plugin_registry: Arc::new(registry),
                storage: Some(Arc::new(
                    crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                        .await?,
                )),
                session_mcp_attachment_source: None,
                event_fanout: None,
            },
            dir,
        ))
    };

    for (name, planner_shape, delegates, settings) in expected {
        // The deprecated `[quorum]` form (kept as a fixture) and the `[agent]`
        // form shipped in `examples/confs` must build the same runtime.
        for form in ["quorum", "agent"] {
            let (infra, _dir) = infra().await?;
            let agent = if form == "quorum" {
                let config =
                    crate::config::load_config(fixtures.join(format!("{name}.toml"))).await?;
                let crate::config::Config::Multi(config) = config else {
                    panic!("{name}: expected a quorum config");
                };
                Agent::lower_quorum_config(*config)?
                    .infra(infra)
                    .build()
                    .await?
            } else {
                let config = crate::config::load_config(confs.join(format!("{name}.toml"))).await?;
                let crate::config::Config::Single(config) = config else {
                    panic!("{name}: expected an agent config");
                };
                Agent::builder_from_config(*config)?
                    .infra(infra)
                    .build()
                    .await?
            };
            let name = format!("{name} ({form})");
            let local = |h: &Arc<crate::agent::AgentRuntime>| agent_shape(h);

            assert_eq!(
                agent_shape(&agent.handle()),
                planner_shape,
                "{name}: planner"
            );
            let mut ids: Vec<String> = roster_ids(&agent);
            ids.sort();
            let mut expected_ids: Vec<String> =
                delegates.iter().map(|(id, _)| id.to_string()).collect();
            expected_ids.sort();
            assert_eq!(ids, expected_ids, "{name}: member ids");
            for (id, expected_shape) in &delegates {
                let handle = agent.delegate(id).expect("delegate");
                // Members are not offered the `delegate` tool (agent-delegation spec).
                let member_shape = AgentShape {
                    tools: expected_shape
                        .tools
                        .iter()
                        .filter(|tool| *tool != "delegate")
                        .cloned()
                        .collect(),
                    middleware: expected_shape.middleware.clone(),
                    snapshot_policy: expected_shape.snapshot_policy.clone(),
                    has_snapshot_backend: expected_shape.has_snapshot_backend,
                };
                assert_eq!(local(&handle), member_shape, "{name}: delegate {id}");
            }
            let c = agent
                .handle()
                .delegation_orchestrator()
                .expect("orchestrator")
                .config()
                .clone();
            assert_eq!(
                format!(
                    "{:?} {} {} {} {}",
                    c.wait_policy,
                    c.wait_timeout.map_or(0, |d| d.as_secs()),
                    c.cancel_grace_secs,
                    c.max_parallel_delegations,
                    c.run_verification
                ),
                settings,
                "{name}: delegation settings"
            );
            agent.shutdown().await;
        }
    }
    Ok(())
}

// ── Delegation in every runtime (unify-agent-runtime group 3) ──────────────

/// A plugin registry whose `mock` provider answers every chat with a fixed text.
fn scripted_text_registry() -> Result<(
    Arc<querymt::plugin::host::PluginRegistry>,
    tempfile::TempDir,
)> {
    use crate::test_utils::{
        MockChatResponse, MockLlmProvider, SharedLlmProvider, TestProviderFactory,
    };
    let mut mock = MockLlmProvider::new();
    mock.expect_chat()
        .returning(|_| Ok(MockChatResponse::text_only("Task complete").into()));
    mock.expect_chat_with_tools()
        .returning(|_, _| Ok(MockChatResponse::text_only("Task complete").into()));
    mock.expect_tools().return_const(None).times(0..);
    let factory = Arc::new(TestProviderFactory::new(SharedLlmProvider::new(
        mock,
        vec![],
    )));
    let dir = tempfile::tempdir()?;
    let registry = crate::test_utils::mock_plugin_registry_in(dir.path(), factory)?;
    Ok((Arc::new(registry), dir))
}

/// Records a delegation request from `agent`'s root session to `target`, as the
/// `delegate` tool does, and waits for the delegation to reach a terminal status.
/// Returns its final status after at most five seconds.
async fn request_delegation(agent: &Agent, target: &str) -> crate::session::domain::Delegation {
    request_delegation_for(agent, target, None).await
}

/// Like [`request_delegation`]; the root session is bound to `profile` when given.
async fn request_delegation_for(
    agent: &Agent,
    target: &str,
    profile: Option<&str>,
) -> crate::session::domain::Delegation {
    use crate::session::domain::DelegationStatus;

    let parent = agent.create_session().await.expect("root session");
    let store = agent.storage_backend().session_store();
    if let Some(profile) = profile {
        store.set_profile_binding(&parent, profile).await.unwrap();
    }
    let public_id = start_delegation(agent, &parent, target).await;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let current = store
            .get_delegation(&public_id)
            .await
            .unwrap()
            .expect("row");
        if !matches!(
            current.status,
            DelegationStatus::Requested | DelegationStatus::Running
        ) || std::time::Instant::now() > deadline
        {
            return current;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Records a delegation of `parent` to `target` and requests it, as the
/// `delegate` tool does, without waiting for it. Returns its public id.
async fn start_delegation(agent: &Agent, parent: &str, target: &str) -> String {
    use crate::events::AgentEventKind;
    use crate::session::domain::{Delegation, DelegationStatus};

    let store = agent.storage_backend().session_store();
    let parent_row = store
        .get_session(parent)
        .await
        .unwrap()
        .expect("session row");
    let delegation = store
        .create_delegation(Delegation {
            id: 0,
            public_id: String::new(),
            session_id: parent_row.id,
            task_id: None,
            target_agent_id: target.into(),
            objective: format!("fixture task for {target}"),
            objective_hash: Default::default(),
            context: None,
            constraints: None,
            expected_output: None,
            verification_spec: None,
            planning_summary: None,
            status: DelegationStatus::Requested,
            retry_count: 0,
            created_at: time::OffsetDateTime::now_utc(),
            completed_at: None,
            isolation: Default::default(),
        })
        .await
        .unwrap();
    let public_id = delegation.public_id.clone();
    agent
        .inner
        .config
        .emit_event_persisted(
            parent,
            AgentEventKind::DelegationRequested {
                delegation,
                tool_call_id: Some("call-1".into()),
                batch_id: None,
                cycle_id: None,
                handoff_from: None,
            },
        )
        .await
        .unwrap();
    public_id
}

/// `.agents` tree with one enabled `delegation-target` profile named `writer`.
fn writer_dotagents_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let agents = dotagents_subdir(dir.path());
    std::fs::create_dir_all(agents.join("agents/writer")).unwrap();
    std::fs::write(
        agents.join("agents/writer/agent.md"),
        "---\nid: writer\ndescription: Writes docs\nrole: delegation-target\n---\nYou write docs.\n",
    )
    .unwrap();
    std::fs::write(
        agents.join("agents/writer/config.json"),
        r#"{"model":"fast"}"#,
    )
    .unwrap();
    std::fs::write(
        agents.join("models.json"),
        r#"{"models":{"fast":{"provider":"mock","model":"mock-model"}}}"#,
    )
    .unwrap();
    dir
}

#[tokio::test]
async fn delegation_from_a_plain_agent_runs() -> Result<()> {
    use crate::session::domain::DelegationStatus;
    use querymt_agent_delegation::test_utils::{
        DelegateBehavior, agent_info, build_delegate_handle,
    };

    let (registry, _dir) = scripted_text_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let store: Arc<dyn crate::session::store::SessionStore> = storage.clone();

    let members = vec![local_member(
        agent_info("helper"),
        build_delegate_handle(DelegateBehavior::AlwaysOk, store, None).await,
    )];
    let mut builder = Agent::builder()
        .provider("mock", "mock-model")
        .tools(["delegate"]);
    builder.preregistered = members;
    let agent = builder
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await?;

    let delegation = request_delegation(&agent, "helper").await;
    assert_eq!(
        delegation.status,
        DelegationStatus::Complete,
        "a plain agent's delegation was never executed"
    );
    agent.shutdown().await;
    Ok(())
}

/// agent-configuration / Deprecated quorum parallel limit applies per session:
/// with `max_parallel_delegations = 1`, the delegations of two sessions of one
/// `[quorum]` runtime both execute at once.
#[tokio::test]
async fn deprecated_quorum_parallel_limit_applies_per_session() -> Result<()> {
    use crate::session::domain::DelegationStatus;
    use querymt_agent_delegation::test_utils::{
        DelegateBehavior, agent_info, build_delegate_handle,
    };
    use tokio::sync::Notify;

    let config: crate::config::QuorumConfig = toml::from_str(
        r#"
[quorum]
delegation = true
snapshot_policy = "none"
max_parallel_delegations = 1

[planner]
provider = "mock"
model = "mock-model"
tools = ["delegate"]

[[delegates]]
id = "coder"
provider = "mock"
model = "mock-model"
tools = []
"#,
    )?;
    let (registry, _dir) = scripted_text_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let store: Arc<dyn crate::session::store::SessionStore> = storage.clone();

    let release = Arc::new(Notify::new());
    let mut entered = Vec::new();
    let mut builder = Agent::lower_quorum_config(config)?;
    for id in ["gated-a", "gated-b"] {
        let notify = Arc::new(Notify::new());
        entered.push(notify.clone());
        builder.preregistered.push(local_member(
            agent_info(id),
            build_delegate_handle(
                DelegateBehavior::PauseBeforeLlmCall {
                    entered: notify,
                    release: release.clone(),
                },
                store.clone(),
                None,
            )
            .await,
        ));
    }
    let agent = builder
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await?;
    assert_eq!(
        agent
            .handle()
            .delegation_orchestrator()
            .expect("orchestrator")
            .config()
            .max_parallel_delegations
            .get(),
        1
    );

    let session_a = agent.create_session().await?;
    let session_b = agent.create_session().await?;
    let first = start_delegation(&agent, &session_a, "gated-a").await;
    let second = start_delegation(&agent, &session_b, "gated-b").await;

    // One slot for the whole runtime could not have started both.
    for notify in &entered {
        tokio::time::timeout(std::time::Duration::from_secs(10), notify.notified())
            .await
            .expect("both delegations execute at the same time");
    }
    for id in [&first, &second] {
        assert_eq!(
            store.get_delegation(id).await?.expect("row").status,
            DelegationStatus::Running
        );
    }

    release.notify_waiters();
    agent.shutdown().await;
    Ok(())
}

/// A root from the builder runs the delegation service (its extensions are
/// started), and `shutdown` stops the service: the listener ends and the
/// delegation that is running is cancelled (deviations.md DEV-97).
#[tokio::test]
async fn shutdown_of_a_started_root_cancels_its_running_delegation() -> Result<()> {
    use crate::session::domain::DelegationStatus;
    use querymt_agent_delegation::test_utils::{
        DelegateBehavior, agent_info, build_delegate_handle,
    };
    use tokio::sync::Notify;

    let config: crate::config::QuorumConfig = toml::from_str(
        r#"
[quorum]
delegation = true
snapshot_policy = "none"

[planner]
provider = "mock"
model = "mock-model"
tools = ["delegate"]

[[delegates]]
id = "coder"
provider = "mock"
model = "mock-model"
tools = []
"#,
    )?;
    let (registry, _dir) = scripted_text_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let store: Arc<dyn crate::session::store::SessionStore> = storage.clone();

    let release = Arc::new(Notify::new());
    let entered = Arc::new(Notify::new());
    let mut builder = Agent::lower_quorum_config(config)?;
    builder.preregistered.push(local_member(
        agent_info("gated"),
        build_delegate_handle(
            DelegateBehavior::PauseBeforeLlmCall {
                entered: entered.clone(),
                release,
            },
            store.clone(),
            None,
        )
        .await,
    ));
    let agent = builder
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await?;
    let orchestrator = agent
        .handle()
        .delegation_orchestrator()
        .expect("a root from the builder runs the delegation service");

    let session = agent.create_session().await?;
    let id = start_delegation(&agent, &session, "gated").await;
    tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
        .await
        .expect("the delegation executes");
    assert_eq!(
        store.get_delegation(&id).await?.expect("row").status,
        DelegationStatus::Running
    );

    agent.shutdown().await;

    assert!(orchestrator.is_shutting_down());
    assert!(agent.handle().delegation_orchestrator().is_none());
    assert_eq!(
        store.get_delegation(&id).await?.expect("row").status,
        DelegationStatus::Cancelled,
        "shutdown cancels the running delegation"
    );
    Ok(())
}

/// Five running delegations (the default `max_parallel_delegations`) that do
/// not end within a second of being cancelled (each delegate's session
/// creation waits on a gate file that nothing creates, and the run does not
/// look at its cancellation meanwhile): the delegation extension's `stop`
/// ends within the lifecycle's 5 s deadline, and every delegation is
/// `Cancelled` in the store when `shutdown` returns (deviations.md DEV-99).
#[tokio::test]
async fn shutdown_with_five_stuck_delegations_ends_within_the_stop_deadline() -> Result<()> {
    use crate::session::domain::DelegationStatus;
    use querymt_agent_delegation::test_utils::{
        DelegateBehavior, agent_info, build_delegate_handle,
    };

    let (registry, _dir) = scripted_text_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let store: Arc<dyn crate::session::store::SessionStore> = storage.clone();

    let gates = tempfile::tempdir()?;
    let release = gates.path().join("release");
    let mut entered = Vec::new();
    let mut members = Vec::new();
    for index in 0..5 {
        let entered_file = gates.path().join(format!("entered-{index}"));
        entered.push(entered_file.clone());
        members.push(local_member(
            agent_info(&format!("stuck-{index}")),
            build_delegate_handle(
                DelegateBehavior::SessionStartGate {
                    entered: entered_file,
                    release: release.clone(),
                },
                store.clone(),
                None,
            )
            .await,
        ));
    }
    let mut builder = Agent::builder()
        .provider("mock", "mock-model")
        .tools(["delegate"]);
    builder.preregistered = members;
    let agent = builder
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await?;
    assert_eq!(
        agent
            .handle()
            .delegation_orchestrator()
            .expect("orchestrator")
            .config()
            .max_parallel_delegations
            .get(),
        5,
        "the default parallel limit"
    );

    let session = agent.create_session().await?;
    let mut ids = Vec::new();
    for index in 0..5 {
        ids.push(start_delegation(&agent, &session, &format!("stuck-{index}")).await);
    }
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !entered.iter().all(|file| file.exists()) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("all five delegations execute");
    for id in &ids {
        assert_eq!(
            store.get_delegation(id).await?.expect("row").status,
            DelegationStatus::Running
        );
    }

    let started = std::time::Instant::now();
    agent.shutdown().await;
    let stopped_after = started.elapsed();
    // Measured (DEV-99): 2.0 s (the listener's 1 s, then one second for the
    // five together); 5.0 s (the deadline, two still `Running`) and 6.0 s in
    // all when each delegation was waited for in turn.
    assert!(
        stopped_after < std::time::Duration::from_secs(5),
        "the stop overran its deadline: {stopped_after:?}"
    );
    for id in &ids {
        assert_eq!(
            store.get_delegation(id).await?.expect("row").status,
            DelegationStatus::Cancelled,
            "every delegation is Cancelled when shutdown returns"
        );
    }
    // The gated session creations of the aborted runs end.
    std::fs::write(&release, b"")?;
    Ok(())
}

#[tokio::test]
async fn internal_sub_agent_extends_a_standalone_agent() -> Result<()> {
    use crate::session::domain::DelegationStatus;

    let dir = writer_dotagents_workspace();
    let (registry, _reg_dir) = scripted_text_registry()?;
    let agent = Agent::builder()
        .provider("mock", "mock-model")
        .cwd(dir.path())
        .tools(["delegate"])
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(Arc::new(
                crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?,
            )),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .dotagents_options(
            crate::dotagents::DotagentsLoadOptions::enabled()
                .with_workspace(dir.path())
                .with_global_enabled(false),
        )
        .build()
        .await?;

    let delegation = request_delegation(&agent, "writer").await;
    assert_eq!(
        delegation.status,
        DelegationStatus::Complete,
        "delegation to the `.agents` target was never executed"
    );
    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn runtime_with_configured_delegates_and_a_protocol_target_starts() -> Result<()> {
    let dir = writer_dotagents_workspace();
    let toml = format!(
        r#"
[quorum]
cwd = "{cwd}"
delegation = true
snapshot_policy = "none"

[planner]
provider = "mock"
model = "mock-model"
tools = ["delegate"]

[[delegates]]
id = "coder"
provider = "mock"
model = "mock-model"
tools = []

[dotagents]
enabled = true
workspace_root = "{cwd}/.agents"
global_enabled = false
"#,
        cwd = dir.path().display()
    );
    let config: crate::config::QuorumConfig = toml::from_str(&toml)?;
    let (registry, _reg_dir) = scripted_text_registry()?;
    let agent = Agent::lower_quorum_config(config)?
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(Arc::new(
                crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?,
            )),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await?;

    let mut ids: Vec<String> = roster_ids(&agent);
    ids.sort();
    assert_eq!(ids, ["coder", "writer"]);
    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn internal_sub_agent_extends_a_quorum_profile() -> Result<()> {
    use crate::session::domain::DelegationStatus;

    let dir = writer_dotagents_workspace();
    let toml = format!(
        r#"
[quorum]
cwd = "{cwd}"
delegation = true
snapshot_policy = "none"

[planner]
provider = "mock"
model = "mock-model"
tools = ["delegate"]

[[delegates]]
id = "coder"
description = "Writes code"
provider = "mock"
model = "mock-model"
tools = []

[dotagents]
enabled = true
workspace_root = "{cwd}/.agents"
global_enabled = false
"#,
        cwd = dir.path().display()
    );
    let config: crate::config::QuorumConfig = toml::from_str(&toml)?;
    let (registry, _reg_dir) = scripted_text_registry()?;
    let agent = Agent::lower_quorum_config(config)?
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(Arc::new(
                crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?,
            )),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await?;

    // The protocol target is an additional member; the configured delegate is unchanged.
    let mut ids: Vec<String> = roster_ids(&agent);
    ids.sort();
    assert_eq!(ids, ["coder", "writer"]);
    assert_eq!(
        querymt_agent_delegation::members::roster_of(&agent.handle())
            .unwrap()
            .snapshot()
            .get("coder")
            .unwrap()
            .info()
            .description,
        "Writes code"
    );

    let delegation = request_delegation(&agent, "writer").await;
    assert_eq!(
        delegation.status,
        DelegationStatus::Complete,
        "delegation to the `.agents` target of a quorum profile was never executed"
    );
    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_bound_to_a_protocol_member_loads_after_restart() -> Result<()> {
    use crate::profile_host::{ProfileMetadata, ProfileRuntimeView, ProfileSource};

    let dir = writer_dotagents_workspace();
    // Two builds of the same configuration stand for a restart: the protocol
    // member is never built in either until a session needs it.
    for _ in 0..2 {
        let (registry, _reg_dir) = scripted_text_registry()?;
        let agent = Agent::builder()
            .provider("mock", "mock-model")
            .cwd(dir.path())
            .tools(["delegate"])
            .infra(AgentInfra {
                plugin_registry: registry,
                storage: Some(Arc::new(
                    crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                        .await?,
                )),
                session_mcp_attachment_source: None,
                event_fanout: None,
            })
            .dotagents_options(
                crate::dotagents::DotagentsLoadOptions::enabled()
                    .with_workspace(dir.path())
                    .with_global_enabled(false),
            )
            .build()
            .await?;
        assert_eq!(
            agent.handle().local_members().len(),
            0,
            "the protocol member is not built at startup"
        );

        let view = ProfileRuntimeView {
            metadata: ProfileMetadata {
                id: "p".into(),
                name: "p".into(),
                description: None,
                tags: vec![],
                source: ProfileSource::Embedded { key: "p".into() },
                config_kind: None,
                fingerprint: None,
            },
            handle: agent.handle(),
            provider_lock: None,
        };
        let member = view
            .session_handle(Some("writer"))
            .expect("a session bound to the protocol member resolves");
        assert!(view.session_handle(Some("nobody")).is_none());
        assert_eq!(agent.handle().local_members().len(), 1);
        drop(member);
        agent.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn two_profiles_delegate_at_the_same_time() -> Result<()> {
    use crate::session::domain::DelegationStatus;
    use querymt_agent_delegation::test_utils::{
        DelegateBehavior, agent_info, build_delegate_handle,
    };

    // Profile runtimes share one storage and one event stream.
    let (registry, _dir) = scripted_text_registry()?;
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let fanout = Arc::new(crate::event_fanout::EventFanout::new());
    let store: Arc<dyn crate::session::store::SessionStore> = storage.clone();

    let mut agents = Vec::new();
    for (profile, member) in [("a", "coder"), ("b", "writer")] {
        let members = vec![local_member(
            agent_info(member),
            build_delegate_handle(DelegateBehavior::AlwaysOk, store.clone(), None).await,
        )];
        let mut builder = Agent::builder()
            .provider("mock", "mock-model")
            .tools(["delegate"])
            .with_profile_id(profile);
        builder.preregistered = members;
        agents.push(
            builder
                .infra(AgentInfra {
                    plugin_registry: registry.clone(),
                    storage: Some(storage.clone()),
                    session_mcp_attachment_source: None,
                    event_fanout: Some(fanout.clone()),
                })
                .build()
                .await?,
        );
    }

    let (first, second) = tokio::join!(
        request_delegation_for(&agents[0], "coder", Some("a")),
        request_delegation_for(&agents[1], "writer", Some("b")),
    );
    assert_eq!(first.status, DelegationStatus::Complete, "profile a: coder");
    assert_eq!(
        second.status,
        DelegationStatus::Complete,
        "profile b: writer"
    );
    for agent in &agents {
        agent.shutdown().await;
    }
    Ok(())
}

// ── Parent clock through the one runtime (ported from the quorum) ─────────

#[tokio::test]
async fn parent_clock_keeps_three_shell_delegations_terminal_on_wire() {
    use crate::acp::protocol::NewSessionRequest;
    use crate::control::delegation_notifications::{DelegationStage, DelegationUpdateState};
    use crate::events::AgentEventKind;
    use crate::session::domain::{Delegation, DelegationStatus};
    use crate::test_utils::{
        MockChatResponse, MockLlmProvider, SharedLlmProvider, TestProviderFactory,
    };
    use crate::tools::{Tool, ToolRegistry, builtins::ShellTool};
    use querymt::LLMParams;
    use std::collections::{HashMap, HashSet};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let storage = Arc::new(
        crate::session::sqlite_storage::SqliteStorage::connect(dir.path().join("quorum.db"))
            .await
            .unwrap(),
    );
    let release = dir.path().join("release");
    let mut summary_mock = MockLlmProvider::new();
    summary_mock
        .expect_chat()
        .times(3)
        .returning(|_| Ok(MockChatResponse::text_only("fixture summary").into()));
    let summary_factory = Arc::new(TestProviderFactory::new(SharedLlmProvider::new(
        summary_mock,
        vec![],
    )));
    let summary_root = dir.path().join("summary");
    std::fs::create_dir(&summary_root).unwrap();
    let summary_registry =
        crate::test_utils::mock_plugin_registry_in(&summary_root, summary_factory).unwrap();
    let fanout = Arc::new(crate::event_fanout::EventFanout::new());
    let mut members = Vec::new();
    for target in ["coder", "explorer", "linus"] {
        let root = dir.path().to_path_buf();
        let release = release.clone();
        let mut mock = MockLlmProvider::new();
        let command = serde_json::json!({"command":"sh", "args":["-c", ": > \"$2\"; i=0; while test ! -f \"$1\" && test $i -lt 2000; do i=$((i+1)); sleep 0.01; done; test -f \"$1\" && sleep 0.02 && printf done > \"$3\"", "qmt-quorum", release, root.join(format!("entered-{target}")), root.join(format!("done-{target}"))],"workdir":root});
        let respond = Arc::new(move |messages: &[querymt::chat::ChatMessage]| {
            if messages.last().is_some_and(|message| {
                message
                    .portable_input_parts()
                    .iter()
                    .any(|part| part.is_tool_result())
            }) {
                MockChatResponse::text_only("fixture child completed")
            } else {
                MockChatResponse::with_tools(
                    "fixture shell",
                    vec![crate::test_utils::mock_querymt_tool_call(
                        &format!("shell-{target}"),
                        "shell",
                        &command.to_string(),
                    )],
                )
            }
        });
        let tools_response = respond.clone();
        mock.expect_chat_with_tools()
            .returning(move |messages, _| Ok(tools_response(messages).into()));
        mock.expect_chat()
            .returning(move |messages| Ok(respond(messages).into()));
        let factory = Arc::new(TestProviderFactory::new(SharedLlmProvider::new(
            mock,
            vec![ShellTool::new().definition()],
        )));
        let registry_root = dir.path().join(target);
        std::fs::create_dir(&registry_root).unwrap();
        let registry = crate::test_utils::mock_plugin_registry_in(&registry_root, factory).unwrap();
        let mut tools = ToolRegistry::new();
        tools.add(Arc::new(ShellTool::new()));
        let config = crate::agent::AgentConfigBuilder::new(
            Arc::new(registry),
            storage.clone(),
            LLMParams::new()
                .provider("mock")
                .model(format!("model-{target}")),
        )
        .with_agent_id(target)
        .with_event_fanout(fanout.clone())
        .with_tool_registry(tools)
        .build();
        members.push(local_member(
            crate::delegation::AgentInfo {
                id: crate::delegation::roster::AgentId::try_from(target).unwrap(),
                name: target.into(),
                description: String::new(),
                capabilities: vec![],
                required_capabilities: vec![],
                meta: None,
                isolation: Default::default(),
            },
            Arc::new(crate::local_handle(Arc::new(config))),
        ));
    }
    // The root's plugin registry also serves the delegation summarizer.
    let mut builder = Agent::builder()
        .cwd(dir.path())
        .provider("mock", "summary")
        .tools(["delegate"])
        .delegation_settings(crate::config::DelegationSettings {
            verification: true,
            max_parallel: std::num::NonZeroUsize::new(3).unwrap(),
            summary: Some(crate::config::DelegationSummaryConfig {
                provider: "mock".into(),
                model: "summary".into(),
                min_history_tokens: 0,
                ..Default::default()
            }),
            ..Default::default()
        });
    builder.preregistered = members;
    // Do not construct an orchestrator here: exercise the production builder's wiring.
    let agent = builder
        .infra(AgentInfra {
            plugin_registry: Arc::new(summary_registry),
            storage: Some(storage.clone()),
            session_mcp_attachment_source: None,
            event_fanout: Some(fanout.clone()),
        })
        .build()
        .await
        .unwrap();
    let local = agent.handle();
    let parent = crate::send_agent::SendAgent::new_session(
        &*local,
        NewSessionRequest::new(dir.path().to_path_buf()),
    )
    .await
    .unwrap()
    .session_id
    .to_string();
    let store = agent.storage_backend().session_store();
    let parent_row = store.get_session(&parent).await.unwrap().unwrap();
    // Hold the planner's existing projection before the orchestrator records summaries.
    let parent_accounting = local
        .config
        .event_sink
        .session_accounting(&parent)
        .await
        .unwrap();
    let mut rx = agent.subscribe();
    // A real planner stream already exists before the first delegation, as in a prompt.
    for _ in 0..20 {
        local.emit_event(
            &parent,
            AgentEventKind::HookNotice {
                event_name: "fixture".into(),
                message: "planner progress".into(),
                is_error: false,
            },
        );
    }
    let mut ids = HashMap::new();
    for target in ["coder", "explorer", "linus"] {
        let delegation = store
            .create_delegation(Delegation {
                id: 0,
                public_id: String::new(),
                session_id: parent_row.id,
                task_id: None,
                target_agent_id: target.into(),
                objective: format!("bounded fixture {target}"),
                objective_hash: Default::default(),
                context: None,
                constraints: None,
                expected_output: None,
                verification_spec: Some(crate::verification::VerificationSpec {
                    description: "actual shell result exists".into(),
                    strategy: Default::default(),
                    steps: vec![crate::verification::VerificationStep::FileAssertion {
                        path: dir.path().join(format!("done-{target}")),
                        exists: true,
                        contains: Some("done".into()),
                        matches_regex: None,
                    }],
                }),
                planning_summary: None,
                status: DelegationStatus::Requested,
                retry_count: 0,
                created_at: time::OffsetDateTime::now_utc(),
                completed_at: None,
                isolation: Default::default(),
            })
            .await
            .unwrap();
        ids.insert(delegation.public_id.clone(), target);
        local
            .config
            .emit_event_persisted(
                &parent,
                AgentEventKind::DelegationRequested {
                    delegation,
                    tool_call_id: Some(format!("dispatch-{target}")),
                    batch_id: None,
                    cycle_id: None,
                    handoff_from: None,
                },
            )
            .await
            .unwrap();
    }
    let entered = tokio::time::timeout(Duration::from_secs(20), async {
        while !["coder", "explorer", "linus"]
            .iter()
            .all(|id| dir.path().join(format!("entered-{id}")).exists())
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    if entered.is_err() {
        let mut diagnostic = Vec::new();
        while let Ok(event) = rx.try_recv() {
            diagnostic.push(serde_json::to_value(event).unwrap());
        }
        panic!("all three actual builtin shell tools must start: {diagnostic:?}");
    }
    tokio::fs::write(&release, "go").await.unwrap();
    let (events, wire) = tokio::time::timeout(Duration::from_secs(5), async {
        let mut translator = crate::acp::shared::AcpLiveEventTranslator::new();
        let mut events = Vec::new();
        let mut wire = Vec::new();
        let mut cleaned = HashSet::new();
        while cleaned.len() < 3 {
            let event = rx.recv().await.unwrap();
            if event.session_id() != parent {
                continue;
            }
            wire.extend(translator.translate_notifications(&event));
            if let AgentEventKind::DelegationStageChanged {
                delegation_id,
                stage: None,
                ..
            } = event.kind()
            {
                cleaned.insert(delegation_id.clone());
            }
            events.push(event);
        }
        (events, wire)
    })
    .await
    .unwrap();
    for delegation in store.clone().list_delegations(&parent).await.unwrap() {
        assert_eq!(
            delegation.status,
            DelegationStatus::Complete,
            "actual durable execution must succeed before wire assertion"
        );
    }
    let completed: Vec<_> = wire
        .iter()
        .filter(|message| message["params"]["state"] == "completed")
        .collect();
    assert_eq!(
        completed
            .iter()
            .filter_map(|message| message["params"]["delegationId"].as_str())
            .collect::<HashSet<_>>()
            .len(),
        3,
        "real quorum composition dropped durable completions from the actual translator: {wire:?}"
    );
    for (id, target) in ids {
        let observations: Vec<_> = wire
            .iter()
            .filter(|message| message["params"]["delegationId"] == id)
            .map(|message| &message["params"])
            .collect();
        for stage in ["queued", "executing", "verifying", "finalizing"] {
            assert!(
                observations.iter().any(|row| row["stage"] == stage),
                "missing {target} {stage}"
            );
        }
        assert!(observations.iter().any(|row| row["state"] == "forked"));
        let last = observations.last().unwrap();
        assert_eq!(last["state"], "completed");
        assert_eq!(last["activity"], "historical");
        assert!(last["stage"].is_null());
        assert!(last["childSessionId"].as_str().is_some());
        assert_eq!(last["selectedModelId"], format!("mock/model-{target}"));
        assert_eq!(last["toolCallId"], format!("dispatch-{target}"));
        let cached = fanout
            .delegation_snapshots(std::slice::from_ref(&parent))
            .into_iter()
            .find(|row| row.delegation_id == id)
            .unwrap();
        assert_eq!(cached.state, DelegationUpdateState::Completed);
        assert_eq!(cached.stage, None);
        assert!(events.iter().any(|event| matches!(event.kind(), AgentEventKind::DelegationStageChanged { delegation_id, stage: Some(DelegationStage::Verifying), .. } if delegation_id == &id)));
    }
    assert!(
        events
            .windows(2)
            .all(|pair| pair[0].session_seq() < pair[1].session_seq()),
        "parent stages/durable events must use one increasing clock: {:?}",
        events
            .iter()
            .map(|event| event.session_seq())
            .collect::<Vec<_>>()
    );
    assert_eq!(events.iter().filter(|event| matches!(event.kind(), AgentEventKind::LlmAttemptSettled { settlement } if settlement.attempt.purpose == crate::accounting::AttemptPurpose::DelegationSummary)).count(), 3);
    parent_accounting.read(|reducer| {
        assert_eq!(reducer.attempt_count(), 3, "summary attempts must update the already-held planner projection without catch_up or rehydration");
        assert!(reducer.unresolved().is_empty());
    });
    agent.shutdown().await;
}

/// A pre-built local member for `AgentBuilder::preregistered`.
fn local_member(
    info: crate::delegation::AgentInfo,
    handle: Arc<crate::agent::AgentRuntime>,
) -> crate::delegation::roster::Member {
    crate::delegation::roster::Member::built(
        info,
        crate::delegation::roster::MemberOrigin::Config,
        crate::delegation::roster::MemberAgent::Local(handle),
    )
}

/// Ids of the root's roster, in roster order.
fn roster_ids(agent: &Agent) -> Vec<String> {
    querymt_agent_delegation::members::roster_of(&agent.handle())
        .map(|roster| {
            roster
                .snapshot()
                .iter()
                .map(|m| m.id().to_string())
                .collect()
        })
        .unwrap_or_default()
}

// ── Quorum-config lowering and validation (ported from the removed quorum builder tests) ──

mod lowering {
    use super::*;
    use crate::agent::AgentRuntime;
    use crate::agent::core::{AgentMode, ToolPolicy};
    use crate::config::{McpServerConfig, QuorumConfig, ToolSpec};

    fn local(handle: Arc<AgentRuntime>) -> Arc<AgentRuntime> {
        handle
    }

    async fn test_infra() -> (AgentInfra, tempfile::TempDir) {
        let (registry, dir) = empty_plugin_registry().expect("empty registry");
        let storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .expect("storage"),
        );
        (
            AgentInfra {
                plugin_registry: Arc::new(registry),
                storage: Some(storage),
                session_mcp_attachment_source: None,
                event_fanout: None,
            },
            dir,
        )
    }

    fn quorum(toml: &str) -> QuorumConfig {
        toml::from_str(toml).expect("parse quorum config")
    }

    fn skill_config(enabled: bool) -> QuorumConfig {
        quorum(&format!(
            r#"
[quorum]
cwd = "."

[planner]
provider = "test"
model = "planner-model"
tools = ["delegate", "skill"]

[planner.skills]
enabled = {enabled}
include_external = false

[[delegates]]
id = "coder"
provider = "test"
model = "coder-model"
tools = ["skill"]

[delegates.skills]
enabled = {enabled}
include_external = false
"#
        ))
    }

    const MCP: &str = r#"
[quorum]
cwd = "/tmp"

[planner]
provider = "openai"
model = "gpt-4"
tools = ["shell", "stdio-tool.*", "http-tool.lookup"]

[[mcp]]
name = "stdio-tool"
command = "stdio-cmd"
transport = "stdio"

[[mcp]]
name = "http-tool"
url = "https://example.test/mcp"
transport = "http"

[[delegates]]
id = "coder"
provider = "openai"
model = "gpt-4"
tools = ["read_tool", "stdio-tool.fetch"]
"#;

    #[tokio::test]
    async fn build_reports_a_malformed_tool_selector_of_the_root_or_a_delegate() {
        let err = Agent::builder()
            .provider("openai", "gpt-4")
            .tools(["github."])
            .build()
            .await
            .err()
            .expect("malformed selector must fail the build");
        assert!(
            err.to_string().contains("invalid `tools` selector"),
            "{err}"
        );

        let err = Agent::builder()
            .provider("openai", "gpt-4")
            .tools(["delegate"])
            .delegate("coder", |d| {
                d.provider("ollama", "model").tools(["github."])
            })
            .build()
            .await
            .err()
            .expect("malformed selector must fail the build");
        assert!(err.to_string().contains("delegate 'coder'"), "{err}");
    }

    #[test]
    fn delegates_are_stored_with_their_system_prompt_and_no_skills_by_default() {
        let builder = Agent::builder()
            .provider("test", "planner")
            .delegate("coder", |d| {
                d.provider("ollama", "model")
                    .system("Coder system prompt")
                    .tools(["shell"])
            });
        assert_eq!(builder.delegates.len(), 1);
        assert_eq!(
            builder.delegates[0]
                .llm_config
                .as_ref()
                .map(|c| c.system.clone()),
            Some(vec!["Coder system prompt".into()])
        );
        assert!(builder.delegates[0].skills.is_none());
    }

    #[tokio::test]
    async fn an_unconfigured_skill_tool_is_rejected_for_a_quorum_root_only() {
        let (infra, _dir) = test_infra().await;
        // A `[quorum]` root names `skill` without configuring skills: rejected.
        let mut config = skill_config(true);
        config.planner.skills = Default::default();
        config.planner.skills.enabled = false;
        let error = Agent::lower_quorum_config(config)
            .unwrap()
            .infra(infra)
            .build()
            .await
            .err()
            .expect("disabled skill should fail validation");
        assert_eq!(
            error.to_string(),
            "Tool 'skill' requested for planner, but skills are disabled"
        );
    }

    #[tokio::test]
    async fn a_delegate_with_skills_disabled_rejects_its_skill_tool() {
        let (infra, _dir) = test_infra().await;
        let mut config = skill_config(true);
        config.delegates[0].skills.enabled = false;
        let error = Agent::lower_quorum_config(config)
            .unwrap()
            .infra(infra)
            .build()
            .await
            .err()
            .expect("disabled delegate skill should fail validation");
        assert_eq!(
            error.to_string(),
            "Tool 'skill' requested for delegate 'coder', but skills are disabled"
        );
    }

    #[tokio::test]
    async fn skill_tool_is_registered_for_root_and_delegate_when_enabled() {
        let (infra, _dir) = test_infra().await;
        let agent = Agent::lower_quorum_config(skill_config(true))
            .unwrap()
            .infra(infra)
            .build()
            .await
            .expect("skill quorum should build");
        let delegate = local(agent.delegate("coder").expect("coder"));
        for (config, has_catalog) in [
            (
                agent.handle().config.clone(),
                skill_catalog_of(&agent.handle()).is_some(),
            ),
            (
                delegate.config.clone(),
                skill_catalog_of(&delegate).is_some(),
            ),
        ] {
            assert!(has_catalog);
            assert!(
                config
                    .tool_registry
                    .find(crate::skills::SkillTool::NAME)
                    .is_none()
            );
            assert!(config.is_tool_allowed(crate::config::ToolRef::builtin(
                crate::skills::SkillTool::NAME
            )));
        }
        agent.shutdown().await;
    }

    #[tokio::test]
    async fn skill_tool_is_skipped_when_not_selected() {
        let (infra, _dir) = test_infra().await;
        let agent = Agent::builder()
            .infra(infra)
            .provider("test", "planner-model")
            .tools(["delegate"])
            .skills(crate::config::SkillsConfig::default())
            .delegate("coder", |d| {
                d.provider("test", "coder-model")
                    .tools(["question"])
                    .skills(crate::config::SkillsConfig::default())
            })
            .build()
            .await
            .expect("builds");
        assert!(
            agent
                .handle()
                .config
                .tool_registry
                .find(crate::skills::SkillTool::NAME)
                .is_none()
        );
        let coder = local(agent.delegate("coder").unwrap());
        assert!(
            coder
                .config
                .tool_registry
                .find(crate::skills::SkillTool::NAME)
                .is_none()
        );
        agent.shutdown().await;
    }

    #[test]
    fn peer_delegates_are_recorded_only_for_delegates_with_a_peer() {
        #[cfg(feature = "remote")]
        {
            let config = quorum(
                r#"
[quorum]
cwd = "/tmp"
[planner]
provider = "openai"
model = "gpt-4"
[[delegates]]
id = "coder"
provider = "openai"
model = "gpt-4"
peer = "gpu-node"
[[delegates]]
id = "writer"
provider = "openai"
model = "gpt-4"
"#,
            );
            let builder = Agent::lower_quorum_config(config).unwrap();
            assert_eq!(
                builder.peer_delegates,
                vec![crate::agent::remote::peer_routing::PeerRoute {
                    delegate: crate::delegation::roster::AgentId::try_from("coder").unwrap(),
                    peer: "gpu-node".to_string(),
                }]
            );
        }
    }

    #[test]
    fn resolved_mcp_servers_and_selectors_are_kept_for_root_and_delegates() {
        let builder = Agent::lower_quorum_config(quorum(MCP)).unwrap();
        let names: Vec<&str> = builder.mcp_servers.iter().map(|s| s.name()).collect();
        assert!(
            names.contains(&"stdio-tool") && names.contains(&"http-tool"),
            "{names:?}"
        );
        assert!(builder.tools.contains(&"stdio-tool.*".parse().unwrap()));
        assert!(builder.tools.contains(&"http-tool.lookup".parse().unwrap()));
        assert!(!builder.tools.contains(&"lookup".parse().unwrap()));
        assert!(builder.tools.contains(&"shell".parse().unwrap()));
        let coder = builder
            .delegates
            .iter()
            .find(|d| d.id.as_str() == "coder")
            .unwrap();
        assert_eq!(
            coder.tools,
            vec![
                "read_tool".parse::<ToolSpec>().unwrap(),
                "stdio-tool.fetch".parse().unwrap()
            ]
        );
        assert_eq!(coder.mcp_servers.len(), 1);
        assert!(matches!(
            coder.mcp_servers[0],
            McpServerConfig::Stdio { .. }
        ));
    }

    #[tokio::test]
    async fn runtime_config_admits_only_the_resolved_mcp_tools() {
        let (infra, _dir) = test_infra().await;
        let agent = Agent::lower_quorum_config(quorum(MCP))
            .unwrap()
            .infra(infra)
            .build()
            .await
            .expect("builds");
        let root = agent.handle().config.clone();
        assert_eq!(root.tool_config.policy, ToolPolicy::BuiltInAndProvider);
        let allow = root.tool_config.allow.as_ref().expect("allowlist");
        assert!(allow.covers(&"stdio-tool.*".parse().unwrap()));
        assert!(allow.covers(&"http-tool.lookup".parse().unwrap()));
        assert!(!allow.covers(&"lookup".parse().unwrap()));
        assert!(
            root.tool_config
                .allows(crate::config::ToolRef::mcp("stdio-tool", "any"))
        );
        assert!(
            root.tool_config
                .allows(crate::config::ToolRef::mcp("http-tool", "lookup"))
        );
        assert!(
            !root
                .tool_config
                .allows(crate::config::ToolRef::mcp("unattached", "lookup"))
        );
        assert!(
            !root
                .tool_config
                .allows(crate::config::ToolRef::mcp("http-tool", "other"))
        );
        let coder = local(agent.delegate("coder").unwrap()).config.clone();
        assert!(
            coder
                .tool_config
                .allows(crate::config::ToolRef::mcp("stdio-tool", "fetch"))
        );
        assert!(
            !coder
                .tool_config
                .allows(crate::config::ToolRef::mcp("stdio-tool", "read_tool"))
        );
        agent.shutdown().await;
    }

    #[tokio::test]
    async fn duplicate_mcp_tool_names_authorize_per_server() {
        let (infra, _dir) = test_infra().await;
        let config = quorum(
            r#"
[quorum]
cwd = "/tmp"
[planner]
provider = "openai"
model = "gpt-4"
tools = ["alpha.lookup"]
[[mcp]]
name = "alpha"
url = "https://alpha.test/mcp"
transport = "http"
[[mcp]]
name = "beta"
url = "https://beta.test/mcp"
transport = "http"
[[delegates]]
id = "coder"
provider = "openai"
model = "gpt-4"
tools = ["beta.lookup"]
"#,
        );
        let agent = Agent::lower_quorum_config(config)
            .unwrap()
            .infra(infra)
            .build()
            .await
            .expect("builds");
        let root = agent.handle().config.clone();
        assert!(
            root.tool_config
                .allows(crate::config::ToolRef::mcp("alpha", "lookup"))
        );
        assert!(
            !root
                .tool_config
                .allows(crate::config::ToolRef::mcp("beta", "lookup"))
        );
        assert!(
            !root
                .tool_config
                .allows(crate::config::ToolRef::builtin("lookup"))
        );
        let coder = local(agent.delegate("coder").unwrap()).config.clone();
        assert!(
            coder
                .tool_config
                .allows(crate::config::ToolRef::mcp("beta", "lookup"))
        );
        assert!(
            !coder
                .tool_config
                .allows(crate::config::ToolRef::mcp("alpha", "lookup"))
        );
        agent.shutdown().await;
    }

    fn mode_config(root_extra: &str, delegate_extra: &str) -> QuorumConfig {
        quorum(&format!(
            r#"
[quorum]
cwd = "/tmp"
[planner]
provider = "openai"
model = "gpt-4"
tools = ["delegate"]
{root_extra}
[[delegates]]
id = "coder"
provider = "openai"
model = "gpt-4"
{delegate_extra}
"#
        ))
    }

    #[tokio::test]
    async fn agents_start_in_their_configured_mode() {
        let (infra, _dir) = test_infra().await;
        let agent = Agent::lower_quorum_config(mode_config("mode = \"plan\"", "mode = \"review\""))
            .unwrap()
            .infra(infra)
            .build()
            .await
            .expect("builds");
        let mode = |config: &crate::agent::KernelContext| *config.default_mode.lock().unwrap();
        assert_eq!(mode(&agent.handle().config), AgentMode::Plan);
        assert_eq!(
            mode(&local(agent.delegate("coder").unwrap()).config),
            AgentMode::Review
        );
        agent.shutdown().await;
    }

    #[test]
    fn a_mode_typo_fails_loading_naming_the_mode() {
        for (root, delegate) in [("mode = \"plna\"", ""), ("", "mode = \"plna\"")] {
            let toml = format!(
                "[quorum]\n[planner]\nprovider=\"o\"\nmodel=\"m\"\n{root}\n[[delegates]]\nid=\"d\"\nprovider=\"o\"\nmodel=\"m\"\n{delegate}\n"
            );
            let err = toml::from_str::<QuorumConfig>(&toml)
                .expect_err("typo must fail")
                .to_string();
            assert!(err.contains("plna") && err.contains("build"), "{err}");
        }
    }

    #[tokio::test]
    async fn invalid_delegate_middleware_fails_the_build_naming_the_delegate() {
        let (infra, _dir) = test_infra().await;
        let delegate =
            "[[delegates.middleware]]\ntype = \"limits\"\ncache_write_cost_per_million = -2.0\n";
        let err = Agent::lower_quorum_config(mode_config("", delegate))
            .unwrap()
            .infra(infra)
            .build()
            .await
            .err()
            .expect("invalid middleware must fail the build");
        let text = format!("{err:#}");
        assert!(
            text.contains("coder") && text.contains("middleware 'limits'"),
            "{text}"
        );
    }

    /// The configured delegates are built once the root's handle exists
    /// (deviations.md DEV-92 (B), point 3); a bad delegate is still reported
    /// before a bad entry of the root's own middleware, as when the delegates
    /// were built first.
    #[tokio::test]
    async fn a_bad_delegate_is_reported_before_a_bad_root_middleware_entry() {
        let (infra, _dir) = test_infra().await;
        let bad = "type = \"limits\"\ncache_write_cost_per_million = -2.0\n";
        let err = Agent::lower_quorum_config(mode_config(
            &format!("[[planner.middleware]]\n{bad}"),
            &format!("[[delegates.middleware]]\n{bad}"),
        ))
        .unwrap()
        .infra(infra)
        .build()
        .await
        .err()
        .expect("invalid middleware must fail the build");
        let text = format!("{err:#}");
        assert!(
            text.contains("delegate 'coder'") && text.contains("middleware 'limits'"),
            "{text}"
        );
    }

    /// A build that fails after the root's handle exists shuts the members
    /// built so far down, although the root's extensions were never started
    /// (deviations.md DEV-97, point 4).
    #[tokio::test]
    async fn a_failed_build_shuts_the_members_built_so_far_down() {
        use querymt_agent_delegation::test_utils::{
            DelegateBehavior, agent_info, build_delegate_handle,
        };
        let (infra, _dir) = test_infra().await;
        let store = infra
            .storage
            .as_ref()
            .expect("the test infra has storage")
            .session_store();
        let member = build_delegate_handle(DelegateBehavior::AlwaysOk, store, None).await;
        let bad = "type = \"limits\"\ncache_write_cost_per_million = -2.0\n";
        let mut builder =
            Agent::lower_quorum_config(mode_config(&format!("[[planner.middleware]]\n{bad}"), ""))
                .unwrap();
        builder
            .preregistered
            .push(local_member(agent_info("built"), member.clone()));
        let err = builder
            .infra(infra)
            .build()
            .await
            .err()
            .expect("the root's bad middleware entry fails the build");
        assert!(
            format!("{err:#}").contains("middleware 'limits'"),
            "{err:#}"
        );
        assert!(
            member.is_shutdown(),
            "the member built before the failure is shut down"
        );
    }

    fn workspace_config(root: &std::path::Path, isolation: &str) -> QuorumConfig {
        quorum(&format!(
            r#"
[quorum]
cwd = "/tmp"
[quorum.workspace]
enabled = true
storage_root = {root:?}
[planner]
provider = "openai"
model = "gpt-4"
tools = ["delegate"]
[[delegates]]
id = "coder"
provider = "openai"
model = "gpt-4"
{isolation}
[[delegates]]
id = "reviewer"
provider = "openai"
model = "gpt-4"
"#
        ))
    }

    /// The ACP `initialize` `_meta` of a root with the delegate `coder`: the
    /// delegation block lists the roster, with delegation enabled and with it
    /// disabled (the roster and its block are the members extension's, which
    /// every root installs), and the JSON is the one the kernel built before
    /// the block moved to the extension, key and field order included.
    #[tokio::test]
    async fn initialize_meta_lists_the_delegation_targets() -> Result<()> {
        use crate::acp::protocol::{InitializeRequest, ProtocolVersion};

        for tools in [vec!["delegate"], vec!["shell"]] {
            let enabled = tools.contains(&"delegate");
            let (infra, _dir) = test_infra().await;
            let agent = Agent::builder()
                .cwd("/tmp")
                .provider("openai", "gpt-4")
                .tools(tools)
                .delegate("coder", |d| {
                    d.provider("openai", "gpt-4").description("Writes code")
                })
                .infra(infra)
                .build()
                .await?;
            let response = agent
                .inner()
                .initialize(InitializeRequest::new(ProtocolVersion::LATEST))
                .await?;
            let meta = response
                .agent_capabilities
                .meta
                .expect("the delegation targets are in _meta");
            assert_eq!(
                serde_json::to_string(&meta["mt.query.agent.delegation"])?,
                r#"{"version":"1","available":true,"agents":[{"id":"coder","name":"coder","description":"Writes code","capabilities":[]}]}"#,
                "delegation enabled: {enabled}"
            );
            agent.shutdown().await;
        }

        // Explicit parent support is independent of the delegation roster.
        let (infra, _dir) = test_infra().await;
        let agent = Agent::builder()
            .cwd("/tmp")
            .provider("openai", "gpt-4")
            .tools(["delegate"])
            .infra(infra)
            .build()
            .await?;
        let response = agent
            .inner()
            .initialize(InitializeRequest::new(ProtocolVersion::LATEST))
            .await?;
        let response = serde_json::to_value(response)?;
        let meta = &response["agentCapabilities"]["_meta"];
        assert!(meta.get("mt.query.agent.delegation").is_none());
        assert_eq!(meta["querymt"]["sessionNewParent"], true);
        agent.shutdown().await;
        Ok(())
    }

    /// A root with a roster and a workspace service answers `initialize` with
    /// both entries, the delegation block first and `querymt` (the worktree
    /// extension's contribution, taken out and inserted last by the kernel)
    /// after it (task 8.11 part 3).
    #[tokio::test]
    async fn initialize_meta_has_the_delegation_block_then_the_workspace_entry() -> Result<()> {
        use crate::acp::protocol::{InitializeRequest, ProtocolVersion};

        let root = tempfile::TempDir::new()?;
        let (infra, _dir) = test_infra().await;
        let agent = Agent::builder()
            .cwd("/tmp")
            .provider("openai", "gpt-4")
            .tools(["delegate"])
            .delegate("coder", |d| d.provider("openai", "gpt-4"))
            .workspace(crate::config::WorkspaceSettings {
                storage_root: Some(root.path().to_path_buf()),
                ..crate::config::WorkspaceSettings::enabled()
            })
            .infra(infra)
            .build()
            .await?;
        let service = querymt_agent_worktree::WorktreeExtension::service_of(&agent.inner())
            .expect("the service");
        let response = agent
            .inner()
            .initialize(InitializeRequest::new(ProtocolVersion::LATEST))
            .await?;
        let meta = response.agent_capabilities.meta.expect("_meta");
        assert_eq!(
            meta.keys().map(String::as_str).collect::<Vec<_>>(),
            ["mt.query.agent.delegation", "querymt"],
            "delegation first, `querymt` last"
        );
        assert_eq!(
            meta["querymt"],
            serde_json::json!({ "workspace": service.capability_meta(), "sessionNewParent": true })
        );
        agent.shutdown().await;
        Ok(())
    }

    /// The root's delegate model overrides, read through its member-runtimes
    /// port, are cleared for a session that is closed or deleted, and kept
    /// for a session that is only unloaded (deviations.md DEV-100 point 4).
    #[tokio::test]
    async fn delegate_model_overrides_of_the_root_are_cleared_on_close_and_delete_not_on_unload()
    -> Result<()> {
        use crate::acp::protocol::{CloseSessionRequest, DeleteSessionRequest, NewSessionRequest};

        let (infra, _dir) = test_infra().await;
        let cwd = tempfile::TempDir::new()?;
        let agent = Agent::builder()
            .cwd(cwd.path())
            .provider("openai", "gpt-4")
            .tools(["delegate"])
            .delegate("coder", |d| d.provider("openai", "gpt-4"))
            .infra(infra)
            .build()
            .await?;
        let root = agent.inner();
        let store = querymt_agent_delegation::members::model_overrides_of(&root)
            .expect("the root keeps an override store");
        let set = |session: String| {
            let store = store.clone();
            async move {
                store
                    .set(
                        &session,
                        "coder",
                        crate::delegation::DelegateModelOverride {
                            model_id: "openai/gpt-4".into(),
                            node_id: None,
                        },
                    )
                    .await;
            }
        };
        let new_session = || async {
            root.new_session(NewSessionRequest::new(cwd.path().to_path_buf()))
                .await
                .map(|response| response.session_id.to_string())
        };

        let unloaded = new_session().await?;
        set(unloaded.clone()).await;
        assert!(
            !root.unload_session_if_idle(&unloaded).await?,
            "the idle session is unloaded"
        );
        assert!(store.get(&unloaded, "coder").await.is_some(), "unload");

        let closed = new_session().await?;
        set(closed.clone()).await;
        root.close_session(CloseSessionRequest::new(closed.clone()))
            .await?;
        assert!(store.get(&closed, "coder").await.is_none(), "close");

        let deleted = new_session().await?;
        set(deleted.clone()).await;
        root.delete_session(DeleteSessionRequest::new(deleted.clone()))
            .await?;
        assert!(store.get(&deleted, "coder").await.is_none(), "delete");

        agent.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn members_share_one_workspace_service_and_carry_their_isolation() {
        let root = tempfile::TempDir::new().unwrap();
        let (infra, _dir) = test_infra().await;
        let agent =
            Agent::lower_quorum_config(workspace_config(root.path(), "isolation = \"isolated\""))
                .unwrap()
                .infra(infra)
                .build()
                .await
                .expect("builds");
        let service = |runtime: &crate::agent::AgentRuntime| {
            querymt_agent_worktree::WorktreeExtension::service_of(runtime).expect("service")
        };
        let root_service = service(&agent.handle());
        let coder = service(&local(agent.delegate("coder").unwrap()));
        let reviewer = service(&local(agent.delegate("reviewer").unwrap()));
        assert!(Arc::ptr_eq(&root_service, &coder) && Arc::ptr_eq(&root_service, &reviewer));
        assert_eq!(root_service.storage_root(), root.path());
        let snapshot = querymt_agent_delegation::members::roster_of(&agent.handle())
            .unwrap()
            .snapshot();
        let isolation = |id: &str| snapshot.get(id).expect("registered").info().isolation;
        assert_eq!(
            isolation("coder"),
            crate::worktree::DelegationIsolation::Isolated
        );
        assert_eq!(
            isolation("reviewer"),
            crate::worktree::DelegationIsolation::Inherit
        );
        agent.shutdown().await;
    }

    #[tokio::test]
    async fn members_share_one_lazy_repository_registry_only_when_enabled() {
        let root = tempfile::TempDir::new().unwrap();
        for enabled in [true, false] {
            let (infra, _dir) = test_infra().await;
            let mut builder = Agent::lower_quorum_config(workspace_config(root.path(), ""))
                .unwrap()
                .infra(infra);
            if enabled {
                builder = builder
                    .repository_knowledge(crate::config::RepositoryKnowledgeSettings::enabled());
            }
            let agent = builder.build().await.expect("builds");
            let registry_of = |config: &crate::agent::KernelContext| config.repository_knowledge();
            let root_registry = registry_of(&agent.handle().config);
            let coder = registry_of(&local(agent.delegate("coder").unwrap()).config);
            let reviewer = registry_of(&local(agent.delegate("reviewer").unwrap()).config);
            if enabled {
                let (r, c, v) = (root_registry.unwrap(), coder.unwrap(), reviewer.unwrap());
                assert!(Arc::ptr_eq(&r, &c) && Arc::ptr_eq(&r, &v));
                assert_eq!(r.open_services(), 0, "no builder-time discovery");
            } else {
                assert!(root_registry.is_none() && coder.is_none() && reviewer.is_none());
            }
            // The root's explicit `tools = ["delegate"]` stays authoritative; unrestricted
            // delegates follow the host setting.
            assert!(!crate::delivery::policy_applies(&agent.handle().config));
            assert_eq!(
                crate::delivery::policy_applies(&local(agent.delegate("coder").unwrap()).config),
                enabled
            );
            agent.shutdown().await;
        }
    }

    #[tokio::test]
    async fn without_workspace_settings_there_is_no_service_and_isolated_delegates_fail() {
        let (infra, _dir) = test_infra().await;
        let mut config = workspace_config(std::path::Path::new("/unused"), "");
        config.quorum.workspace = crate::config::WorkspaceSettings::default();
        let agent = Agent::lower_quorum_config(config)
            .unwrap()
            .infra(infra)
            .build()
            .await
            .expect("builds without a service");
        assert!(querymt_agent_worktree::WorktreeExtension::service_of(&agent.handle()).is_none());
        agent.shutdown().await;

        let (infra, _dir) = test_infra().await;
        let err = Agent::builder()
            .cwd("/tmp")
            .provider("openai", "gpt-4")
            .tools(["delegate"])
            .delegate("coder", |d| {
                d.provider("openai", "gpt-4")
                    .isolation(crate::worktree::DelegationIsolation::Isolated)
            })
            .infra(infra)
            .build()
            .await
            .err()
            .expect("isolated delegate needs the service");
        assert!(err.to_string().contains("coder"), "{err}");
    }

    #[test]
    fn snapshot_policy_strings_parse() {
        let parse = |p: Option<&str>| {
            let mut config = mode_config("", "");
            config.quorum.snapshot_policy = p.map(str::to_string);
            Agent::lower_quorum_config(config).map(|b| b.snapshot_policy)
        };
        use crate::agent::SnapshotPolicy;
        assert_eq!(parse(None).unwrap(), SnapshotPolicy::None);
        assert_eq!(parse(Some("metadata")).unwrap(), SnapshotPolicy::Metadata);
        assert_eq!(parse(Some("diff")).unwrap(), SnapshotPolicy::Diff);
        assert!(parse(Some("invalid")).is_err());
    }

    #[tokio::test]
    async fn dotagents_prompts_apply_to_root_and_delegates_in_order() {
        use crate::dotagents::*;
        let source = DotagentsSource::singleton(DotagentsLayer::Workspace, "system-prompt.md");
        let mut manifest = DotagentsManifest::empty();
        manifest.system_prompt = Some(DotagentsPrompt {
            metadata: Default::default(),
            body: "protocol system".into(),
            source: source.clone(),
            fingerprint: "system".into(),
        });
        manifest.agents_md = Some(DotagentsPrompt {
            metadata: Default::default(),
            body: "protocol instructions".into(),
            source,
            fingerprint: "agents".into(),
        });
        let (infra, _dir) = test_infra().await;
        let agent = Agent::builder()
            .infra(infra)
            .provider("test", "root")
            .system("root explicit")
            .tools(["delegate"])
            .dotagents_manifest(manifest)
            .delegate("coder", |d| {
                d.provider("test", "coder").system("delegate explicit")
            })
            .build()
            .await
            .expect("builds");
        let expected = |who: &str| {
            vec![
                format!("{who} explicit"),
                "protocol system".to_string(),
                "protocol instructions".to_string(),
            ]
        };
        let system = |config: &crate::agent::KernelContext| {
            config
                .provider
                .initial_config()
                .system
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(system(&agent.handle().config), expected("root"));
        assert_eq!(
            system(&local(agent.delegate("coder").unwrap()).config),
            expected("delegate")
        );
        agent.shutdown().await;
    }
}

#[tokio::test]
async fn agent_roster_methods_forward_to_the_root() -> Result<()> {
    use crate::delegation::member::MemberSpec;
    use crate::delegation::roster::{MemberOrigin, RosterError};

    let (registry, _reg_dir) = scripted_text_registry()?;
    let agent = Agent::builder()
        .provider("mock", "mock-model")
        .tools(["delegate"])
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(Arc::new(
                crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?,
            )),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await?;
    assert!(agent.roster().snapshot().is_empty());
    let mut notifications = agent.inner().subscribe_ext_notifications();

    let spec: MemberSpec = serde_json::from_value(serde_json::json!({
        "kind": "local", "id": "reviewer", "provider": "mock", "model": "mock-model"
    }))?;
    let generation = agent.add_member(spec).await?;
    assert_eq!(generation.get(), 1);
    let snapshot = agent.roster().snapshot();
    assert_eq!(
        snapshot.get("reviewer").map(|member| member.origin()),
        Some(MemberOrigin::Runtime)
    );
    assert!(agent.has_subagents());
    let notification = notifications.try_recv().expect("clients are told");
    assert_eq!(notification.method.as_ref(), "querymt/agents/changed");

    let generation = agent.remove_member("reviewer").await?;
    assert_eq!(generation.get(), 2);
    assert!(agent.roster().snapshot().is_empty());
    assert!(matches!(
        agent.remove_member("reviewer").await,
        Err(RosterError::UnknownAgent(_))
    ));
    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn agent_subagent_aliases_add_list_and_remove_between_turns() -> Result<()> {
    use crate::delegation::roster::{MemberOrigin, RosterError};

    let (registry, _reg_dir) = scripted_text_registry()?;
    let agent = Agent::builder()
        .provider("mock", "mock-model")
        .tools(["delegate"])
        .subagent("coder", |s| {
            s.provider("mock", "mock-model").description("writes code")
        })
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(Arc::new(
                crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?,
            )),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await?;
    assert_eq!(agent.roster_generation(), 0);
    assert_eq!(agent.subagents().len(), 1);
    let mut notifications = agent.inner().subscribe_ext_notifications();

    let generation = agent
        .add_subagent("reviewer", |s| {
            s.provider("mock", "mock-model")
                .description("reviews code")
                .capabilities(["review"])
        })
        .await?;
    assert_eq!(generation.get(), 1);
    assert_eq!(agent.roster_generation(), 1);
    let listed = agent.subagents();
    assert_eq!(
        listed.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["coder", "reviewer"]
    );
    assert_eq!(listed[0].origin, MemberOrigin::Config);
    assert_eq!(listed[1].origin, MemberOrigin::Runtime);
    assert_eq!(listed[1].capabilities, ["review"]);
    let notification = notifications.try_recv().expect("clients are told");
    assert_eq!(notification.method.as_ref(), "querymt/agents/changed");

    assert!(matches!(
        agent
            .add_subagent("reviewer", |s| s.provider("mock", "m"))
            .await,
        Err(RosterError::DuplicateId { .. })
    ));
    assert_eq!(agent.roster_generation(), 1);

    assert_eq!(agent.remove_subagent("coder").await?.get(), 2);
    assert_eq!(agent.subagents().len(), 1);
    assert!(matches!(
        agent.remove_subagent("coder").await,
        Err(RosterError::UnknownAgent(_))
    ));
    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn agent_reports_subagent_changes_to_callbacks_and_subscribers() -> Result<()> {
    use crate::delegation::roster::{MemberOrigin, RosterChangeKind};

    let (registry, _reg_dir) = scripted_text_registry()?;
    let agent = Agent::builder()
        .provider("mock", "mock-model")
        .tools(["delegate"])
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(Arc::new(
                crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?,
            )),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await?;
    assert!(!agent.has_subagents());

    let (tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
    agent.on_subagents_changed(move |change| {
        let _ = tx.send((change.kind, change.id.to_string(), change.origin));
    });
    let mut subscription = agent.subscribe_subagent_changes();

    agent
        .add_subagent("reviewer", |s| s.provider("mock", "mock-model"))
        .await?;
    // A refused change is not reported.
    assert!(
        agent
            .add_subagent("reviewer", |s| s.provider("mock", "mock-model"))
            .await
            .is_err()
    );
    agent.remove_subagent("reviewer").await?;

    let timeout = std::time::Duration::from_secs(5);
    let first = tokio::time::timeout(timeout, seen.recv()).await?.unwrap();
    let second = tokio::time::timeout(timeout, seen.recv()).await?.unwrap();
    assert_eq!(
        first,
        (
            RosterChangeKind::Added,
            "reviewer".to_string(),
            MemberOrigin::Runtime
        )
    );
    assert_eq!(second.0, RosterChangeKind::Removed);
    assert!(seen.try_recv().is_err(), "exactly two changes");

    let added = subscription.try_recv()?;
    assert_eq!(
        (added.kind, added.generation.get()),
        (RosterChangeKind::Added, 1)
    );
    let removed = subscription.try_recv()?;
    assert_eq!(removed.generation.get(), 2);
    assert!(subscription.try_recv().is_err());
    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn agent_configuration_delegates_and_settings_reach_the_runtime() -> Result<()> {
    use crate::config::{Config, ConfigSource, DelegationWaitPolicy, load_config};
    use crate::delegation::roster::MemberOrigin;

    let toml = r#"
[agent]
provider = "mock"
model = "mock-model"

[agent.delegation]
wait_policy = "all"
max_parallel = 2

[[delegates]]
id = "reviewer"
provider = "mock"
model = "mock-model"

[[delegates]]
id = "coder"
provider = "mock"
model = "mock-model"
capabilities = ["coding"]
"#;
    let Config::Single(single) = load_config(ConfigSource::Toml(toml.into())).await? else {
        panic!("expected a single-agent config");
    };
    assert_eq!(
        single.agent.delegation.wait_policy,
        DelegationWaitPolicy::All
    );
    let builder = Agent::builder_from_config(*single)?;
    assert_eq!(builder.delegation_settings.max_parallel.get(), 2);

    let (registry, _reg_dir) = scripted_text_registry()?;
    let agent = builder
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(Arc::new(
                crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?,
            )),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await?;
    let snapshot = agent.roster().snapshot();
    let members: Vec<_> = snapshot
        .iter()
        .map(|member| (member.id().to_string(), member.origin()))
        .collect();
    assert_eq!(
        members,
        [
            ("coder".to_string(), MemberOrigin::Config),
            ("reviewer".to_string(), MemberOrigin::Config)
        ]
    );
    assert_eq!(snapshot.generation().get(), 0);
    agent.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn snapshot_policy_can_be_turned_off() -> Result<()> {
    use crate::config::{Config, ConfigSource, load_config};

    let toml = |policy: &str| {
        format!(
            "[agent]\nprovider = \"mock\"\nmodel = \"mock-model\"\n{policy}\n\
             [[delegates]]\nid = \"coder\"\nprovider = \"mock\"\nmodel = \"mock-model\"\n"
        )
    };
    for (line, expected) in [
        ("snapshot_policy = \"none\"", "none"),
        ("snapshot_policy = \"metadata\"", "metadata"),
        ("", "diff"),
    ] {
        let Config::Single(single) = load_config(ConfigSource::Toml(toml(line))).await? else {
            panic!("expected a single-agent config");
        };
        let (registry, _dir) = scripted_text_registry()?;
        let agent = Agent::builder_from_config(*single)?
            .infra(AgentInfra {
                plugin_registry: registry,
                storage: Some(Arc::new(
                    crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                        .await?,
                )),
                session_mcp_attachment_source: None,
                event_fanout: None,
            })
            .build()
            .await?;
        assert_eq!(agent.handle().config.snapshot_policy.to_string(), expected);
        let member = agent.delegate("coder").expect("delegate");
        assert_eq!(
            member.config.snapshot_policy.to_string(),
            expected,
            "delegate"
        );
        agent.shutdown().await;
    }
    Ok(())
}

// ── Listed todo plans (`_meta["querymt/plans"]`) ───────────────────────────

use crate::session::store::SessionStore as _;

async fn write_todowrite(
    storage: &crate::session::sqlite_storage::SqliteStorage,
    session_id: &str,
    todos: &str,
) -> Result<()> {
    storage
        .append_durable(&NewDurableEvent {
            session_seq: None,
            session_id: session_id.to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            source_node_id: None,
            source_seq: None,
            kind: AgentEventKind::ToolCallStart {
                tool_call_id: "todo-call".into(),
                tool_name: "todowrite".into(),
                arguments: format!(r#"{{"todos":{todos}}}"#),
            },
        })
        .await?;
    Ok(())
}

async fn listed_plans(agent: &Agent, session_id: &str) -> Result<Option<serde_json::Value>> {
    let page = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new())
        .await?;
    let info = page
        .sessions
        .into_iter()
        .find(|info| info.session_id.to_string() == session_id)
        .expect("session is listed");
    Ok(info
        .meta
        .and_then(|meta| meta.get("querymt/plans").cloned()))
}

#[tokio::test]
async fn listed_plan_and_resume_replay_agree() -> Result<()> {
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = test_agent_with_storage(Some(storage.clone())).await?;
    let session = storage
        .create_session(Some("Todos".into()), None, None, None)
        .await?;
    write_todowrite(
        &storage,
        &session.public_id,
        r#"[{"content":"old","status":"pending"}]"#,
    )
    .await?;
    write_todowrite(
        &storage,
        &session.public_id,
        r#"[{"content":"a","status":"completed","priority":"high"},{"content":"b","status":"in_progress"},{"content":"c","status":"cancelled"},{"content":"d","status":"pending","priority":"low"}]"#,
    )
    .await?;

    let listed = listed_plans(&agent, &session.public_id)
        .await?
        .expect("plans are listed");
    let listed = listed.as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["planId"], "querymt-todos");

    let events: Vec<crate::events::AgentEvent> = storage
        .load_session_stream(&session.public_id, None, None)
        .await?
        .into_iter()
        .map(Into::into)
        .collect();
    let replay = crate::acp::shared::replay_agent_events_materialized(
        &session.public_id,
        events,
        &Default::default(),
        &crate::acp::shared::AcpSessionUpdateCapabilities {
            plan_operations: true,
            ..Default::default()
        },
    );
    let replayed: Vec<_> = replay
        .iter()
        .filter_map(|n| serde_json::to_value(&n.update).ok())
        .filter(|update| update["sessionUpdate"] == "plan_update")
        .collect();
    assert_eq!(replayed.len(), 1, "one plan_update on replay");
    assert_eq!(replayed[0]["plan"]["planId"], "querymt-todos");
    assert_eq!(replayed[0]["plan"]["entries"], listed[0]["entries"]);
    assert_eq!(listed[0]["entries"].as_array().unwrap().len(), 3);
    Ok(())
}

#[tokio::test]
async fn listed_plan_survives_restart_and_emptying_removes_it() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    let db = dir.path().join("sessions.db");
    let session_id;
    let before;
    {
        let storage =
            Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(db.clone()).await?);
        let agent = test_agent_with_storage(Some(storage.clone())).await?;
        let session = storage
            .create_session(Some("Persist".into()), None, None, None)
            .await?;
        session_id = session.public_id;
        write_todowrite(
            &storage,
            &session_id,
            r#"[{"content":"keep","status":"in_progress"},{"content":"next","status":"pending"}]"#,
        )
        .await?;
        before = listed_plans(&agent, &session_id).await?.expect("listed");
    }

    let storage = Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(db).await?);
    let agent = test_agent_with_storage(Some(storage.clone())).await?;
    assert_eq!(
        listed_plans(&agent, &session_id).await?,
        Some(before),
        "same plan after restart"
    );

    write_todowrite(&storage, &session_id, "[]").await?;
    assert_eq!(listed_plans(&agent, &session_id).await?, None);
    Ok(())
}

#[tokio::test]
async fn deleted_session_plan_is_not_listed_for_a_new_session() -> Result<()> {
    let storage =
        Arc::new(crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?);
    let agent = test_agent_with_storage(Some(storage.clone())).await?;
    let first = storage.create_session(None, None, None, None).await?;
    write_todowrite(
        &storage,
        &first.public_id,
        r#"[{"content":"a","status":"pending"}]"#,
    )
    .await?;
    assert!(listed_plans(&agent, &first.public_id).await?.is_some());
    storage.delete_session(&first.public_id).await?;

    let second = storage.create_session(None, None, None, None).await?;
    assert_eq!(listed_plans(&agent, &second.public_id).await?, None);
    Ok(())
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn remote_list_entries_have_no_plans_key() -> Result<()> {
    let agent = test_agent().await?;
    let store = agent.storage_backend().session_store();
    store
        .save_remote_session_bookmark(&RemoteSessionBookmark {
            session_id: "remote-with-todos".into(),
            node_id: "peer-a".into(),
            peer_label: "Remote A".into(),
            cwd: Some("/remote/work".into()),
            created_at: 1,
            title: Some("Remote".into()),
            fork_origin: None,
        })
        .await?;
    let mut meta = crate::acp::protocol::Meta::new();
    meta.insert("remoteNodeIds".into(), serde_json::json!(["peer-a"]));
    meta.insert(
        "querymt".into(),
        serde_json::json!({ "sessionSource": "remote" }),
    );
    let page = agent
        .sessions()
        .list_for_acp(AcpListSessionsRequest::new().meta(meta))
        .await?;
    assert_eq!(page.sessions.len(), 1);
    let meta = page.sessions[0].meta.as_ref().unwrap();
    assert_eq!(meta["location"], "remote");
    assert!(!meta.contains_key("querymt/plans"));
    Ok(())
}

/// A built agent watches its global command folder: a new file there reaches
/// an open session as a command list update, and the agent-level registry.
#[tokio::test]
async fn built_agent_reads_global_command_files_without_a_restart() -> Result<()> {
    let global = tempfile::TempDir::new()?;
    let agent = agent_with_slash_config(SlashCommandsConfig {
        enabled: true,
        include_global: true,
        include_project: false,
        paths: vec![],
        scripts: Default::default(),
        global_dir: Some(global.path().to_path_buf()),
    })
    .await?;
    let handle = agent.handle();
    let session = handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            std::path::PathBuf::new(),
        ))
        .await?
        .session_id
        .to_string();
    let mut events = handle.subscribe_events();

    std::fs::write(
        global.path().join("standup.md"),
        "---\ndescription: Daily standup\n---\nSTANDUP\n",
    )?;

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let event = tokio::time::timeout_at(deadline, events.recv())
            .await
            .expect("an update arrives")?;
        if event.session_id() == session
            && let crate::events::AgentEventKind::SlashCommandsChanged { commands } = event.kind()
            && commands
                .as_array()
                .is_some_and(|list| list.iter().any(|command| command["name"] == "standup"))
        {
            break;
        }
    }
    assert!(slash_registry_of(&handle).load().get("standup").is_some());
    Ok(())
}

// ── Repository knowledge for delegates (add-delegate-repository-knowledge) ──

mod delegate_repository_knowledge {
    use super::*;
    use crate::config::{Config, ConfigSource, load_config};
    use crate::prelude::AgentBuilder;
    use crate::tools::builtins::REPOSITORY_TOOL_NAMES;

    async fn infra() -> (AgentInfra, tempfile::TempDir) {
        let (registry, dir) = empty_plugin_registry().expect("empty registry");
        let storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .expect("storage"),
        );
        (
            AgentInfra {
                plugin_registry: Arc::new(registry),
                storage: Some(storage),
                session_mcp_attachment_source: None,
                event_fanout: None,
            },
            dir,
        )
    }

    fn quorum_toml(repository_knowledge: &str, delegate: &str) -> String {
        format!(
            "[quorum]\ncwd = \".\"\n{repository_knowledge}\n\
             [planner]\nprovider = \"p\"\nmodel = \"m\"\ntools = [\"delegate\", \"repo_knowledge_query\"]\n\n\
             [[delegates]]\nid = \"explorer\"\nprovider = \"p\"\nmodel = \"m\"\n{delegate}\n"
        )
    }

    #[expect(deprecated, reason = "exercises the deprecated API")]
    async fn quorum_builder(toml: String) -> Result<AgentBuilder> {
        let Config::Multi(config) = load_config(ConfigSource::Toml(toml)).await? else {
            panic!("expected a quorum config");
        };
        Agent::builder_from_quorum_config(*config)
    }

    #[tokio::test]
    async fn quorum_planner_with_listed_repository_tools_loads() -> Result<()> {
        let toml = quorum_toml(
            "[quorum.repository_knowledge]\nenabled = true\n",
            "tools = [\"read_tool\", \"repo_knowledge_get\"]",
        );
        let (infra, _dir) = infra().await;
        let agent = quorum_builder(toml).await?.infra(infra).build().await?;
        agent.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn quorum_delegate_inherits_the_quorums_delivery_settings() -> Result<()> {
        let toml = quorum_toml(
            "[quorum.repository_knowledge]\nenabled = true\n\
             [quorum.repository_knowledge.delivery]\norientation = true\n",
            "[delegates.repository_knowledge.delivery]\nmax_cards = 1\n",
        );
        let (infra, _dir) = infra().await;
        let agent = quorum_builder(toml).await?.infra(infra).build().await?;
        let explorer = agent.delegate("explorer").expect("delegate");
        let delivery = explorer
            .config
            .repository_delivery()
            .expect("the feature is on");
        assert!(delivery.orientation && !delivery.index_context);
        assert_eq!(delivery.max_cards, 1);
        assert_eq!((delivery.max_tokens, delivery.max_bytes), (600, 4096));
        agent.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn builder_delegate_lists_a_repository_tool_while_the_feature_is_disabled() {
        let (infra, _dir) = infra().await;
        let err = Agent::builder()
            .cwd("/tmp")
            .provider("openai", "gpt-4")
            .tools(["delegate"])
            .delegate("explorer", |d| {
                d.provider("openai", "gpt-4")
                    .tools(["read_tool", "repo_knowledge_query"])
            })
            .infra(infra)
            .build()
            .await
            .err()
            .expect("the feature is off");
        let text = format!("{err:#}");
        assert!(
            text.contains("explorer") && text.contains("repo_knowledge_query"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn root_agent_listing_repository_tools_still_loads_while_the_feature_is_disabled() {
        let (infra, _dir) = infra().await;
        let tools: Vec<&str> = ["read_tool"]
            .into_iter()
            .chain(REPOSITORY_TOOL_NAMES)
            .collect();
        let agent = Agent::builder()
            .cwd("/tmp")
            .provider("openai", "gpt-4")
            .tools(tools)
            .infra(infra)
            .build()
            .await
            .expect("the root is not validated");
        for name in REPOSITORY_TOOL_NAMES {
            assert!(
                agent.handle().config.tool_registry.find(name).is_none(),
                "{name}"
            );
        }
        agent.shutdown().await;
    }
}

/// A mesh configured off keeps its identity: the invite preview reads the
/// membership saved for that identity, not the default one's.
#[cfg(feature = "remote")]
#[tokio::test]
async fn a_disabled_mesh_keeps_its_configured_identity() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    let identity = dir.path().join("custom.key");
    let key = libp2p::identity::Keypair::generate_ed25519();
    let invite = querymt_remote::InviteStore::load_or_create(&dir.path().join("invites.json"))?
        .create_invite(
            &key,
            &key.public().to_peer_id().to_string(),
            Some("studio".into()),
            Some(3600),
            1,
            Default::default(),
        )?;
    let mesh_id = querymt_remote::invite::mesh_id_for(
        &invite.grant.inviter_peer_id,
        invite.grant.mesh_name.as_deref(),
    );
    let token = querymt_remote::invite::MembershipToken::issue(
        mesh_id,
        "joiner",
        &key,
        "invite".to_string(),
        Default::default(),
        0,
    )?;
    querymt_remote::MeshStateStore::shared(&querymt_remote::mesh_state_path(Some(&identity))?)?
        .write()
        .upsert_joined_mesh(token, None, vec![])?;

    let agent = agent_from_single_config(&format!(
        r#"
[agent]
provider = "openai"
model = "gpt-4o-mini"
cwd = "{cwd}"

[mesh]
enabled = false
identity_file = "{identity}"
"#,
        cwd = dir.path().display(),
        identity = identity.display(),
    ))
    .await?;
    let info = querymt_agent_mesh::control::mesh::inspect_invite(
        &agent.handle(),
        querymt_agent_mesh::control::mesh::InspectMeshInviteRequest {
            invite: invite.to_url(),
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    assert!(info.already_joined);
    Ok(())
}

/// The agent-level slash registry the skills extension holds; empty when the
/// agent has none (the extension is installed only when something is
/// configured).
fn slash_registry_of(
    handle: &crate::agent::AgentRuntime,
) -> Arc<arc_swap::ArcSwap<crate::slash_commands::SlashCommandRegistry>> {
    handle
        .runtime_state()
        .get::<querymt_agent_skills::extension::SkillsState>()
        .map(|state| state.registry.clone())
        .unwrap_or_else(|| {
            Arc::new(arc_swap::ArcSwap::from_pointee(
                crate::slash_commands::SlashCommandRegistry::empty(),
            ))
        })
}

/// The skill catalog the skills extension holds, if the agent has one.
fn skill_catalog_of(
    handle: &crate::agent::AgentRuntime,
) -> Option<Arc<crate::skills::SkillCatalog>> {
    handle
        .runtime_state()
        .get::<querymt_agent_skills::extension::SkillsState>()
        .and_then(|state| state.catalog.clone())
}
