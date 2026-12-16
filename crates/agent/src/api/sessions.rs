use super::session::AgentSession;
use anyhow::{Result, anyhow};
use querymt_agent_runtime::acp::protocol::{
    ListSessionsRequest as AcpListSessionsRequest, ListSessionsResponse as AcpListSessionsResponse,
    LoadSessionRequest, NewSessionRequest, SessionId,
};
use querymt_agent_runtime::agent::AgentRuntime;
use querymt_agent_runtime::session::acp_listing;
pub use querymt_agent_runtime::session::lifecycle::{
    ArchiveFilter, ResolutionFilter, SessionLifecycle, SessionLifecycleFilter,
    SessionLifecyclePatch,
};
use querymt_agent_runtime::session::load_snapshot::{SessionLoadSnapshot, load_session_snapshot};
use querymt_agent_runtime::session::projection::{SessionScope, ViewStore};
use querymt_agent_runtime::session::store::SessionStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionListMode {
    #[default]
    Browse,
    Group,
    Search,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RemoteSessionMode {
    #[default]
    None,
    Bookmarks,
    Live,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ListSessionsOptions {
    #[serde(default)]
    pub mode: SessionListMode,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub session_scope: Option<SessionScope>,
    #[serde(default)]
    pub remote: RemoteSessionMode,
}

pub use querymt_agent_protocol_types::session::listing::{
    RemoteSessionConnectionState, SessionGroup, SessionSummary,
};
pub use querymt_agent_runtime::session::acp_listing::{
    ACP_GLOBAL_PAGE_SIZE, AcpSessionListError, AcpSessionListPage, AcpSessionSource, SessionMeta,
    insert_acp_lifecycle_meta, normalize_group_cwd,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionListPage {
    pub groups: Vec<SessionGroup>,
    pub next_cursor: Option<String>,
    pub total_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionChildrenPage {
    pub parent_session_id: String,
    pub sessions: Vec<SessionSummary>,
    pub next_cursor: Option<String>,
    pub total_count: u64,
}

/// A session summary paired with authoritative lifecycle metadata when available.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummaryWithLifecycle {
    #[serde(flatten)]
    pub summary: SessionSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<SessionLifecycle>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionGroupWithLifecycle {
    pub cwd: Option<String>,
    pub sessions: Vec<SessionSummaryWithLifecycle>,
    pub latest_activity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionListPageWithLifecycle {
    pub groups: Vec<SessionGroupWithLifecycle>,
    pub next_cursor: Option<String>,
    pub total_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionChildrenPageWithLifecycle {
    pub parent_session_id: String,
    pub sessions: Vec<SessionSummaryWithLifecycle>,
    pub next_cursor: Option<String>,
    pub total_count: u64,
}

pub struct AgentLoadedSession {
    pub session: AgentSession,
    pub snapshot: SessionLoadSnapshot,
}

pub struct AgentSessions {
    agent: Arc<AgentRuntime>,
    view_store: Arc<dyn ViewStore>,
    session_store: Arc<dyn SessionStore>,
    default_cwd: Option<PathBuf>,
}

impl AgentSessions {
    #[doc(hidden)]
    pub fn new(
        agent: Arc<AgentRuntime>,
        view_store: Arc<dyn ViewStore>,
        session_store: Arc<dyn SessionStore>,
        default_cwd: Option<PathBuf>,
    ) -> Self {
        Self {
            agent,
            view_store,
            session_store,
            default_cwd,
        }
    }

    pub async fn list(&self, options: ListSessionsOptions) -> Result<SessionListPage> {
        let view_store = self.view_store()?;
        let ListSessionsOptions {
            mode,
            cursor,
            limit,
            cwd,
            query,
            session_scope,
            remote,
        } = options;

        let page_limit = limit.unwrap_or(20).clamp(1, 200) as usize;
        let session_scope = session_scope.unwrap_or_default();

        let mut page = match mode {
            SessionListMode::Group => {
                let cwd_value = match cwd.as_deref() {
                    Some("__none__") => None,
                    _ => cwd.map(normalize_group_cwd),
                };
                let (group, total) = view_store
                    .list_group_sessions(cwd_value, cursor, page_limit, session_scope)
                    .await?;
                SessionListPage {
                    next_cursor: group.next_cursor.clone(),
                    total_count: total as u64,
                    groups: vec![group.into()],
                }
            }
            SessionListMode::Search => {
                let (groups, next_cursor, total) = view_store
                    .search_sessions(query.unwrap_or_default(), cursor, page_limit, session_scope)
                    .await?;
                SessionListPage {
                    groups: groups.into_iter().map(Into::into).collect(),
                    next_cursor,
                    total_count: total as u64,
                }
            }
            SessionListMode::Browse => {
                let (groups, next_cursor, total) = view_store
                    .browse_session_groups(cursor, page_limit, 10, session_scope)
                    .await?;
                SessionListPage {
                    groups: groups.into_iter().map(Into::into).collect(),
                    next_cursor,
                    total_count: total as u64,
                }
            }
        };

        match remote {
            RemoteSessionMode::None => {}
            RemoteSessionMode::Bookmarks => {
                if let Some(endpoints) = self.agent.ports().endpoint_resolver() {
                    endpoints
                        .merge_remote_bookmarks(
                            &self.agent,
                            &self.session_store(),
                            &mut page.groups,
                        )
                        .await;
                }
            }
            RemoteSessionMode::Live => {
                if let Some(endpoints) = self.agent.ports().endpoint_resolver() {
                    endpoints
                        .merge_remote_bookmarks(
                            &self.agent,
                            &self.session_store(),
                            &mut page.groups,
                        )
                        .await;
                    endpoints
                        .merge_remote_live(&self.agent, &mut page.groups)
                        .await;
                }
            }
        }

        Ok(page)
    }

    /// List sessions with lifecycle filtering and per-row authoritative metadata.
    pub async fn list_with_lifecycle(
        &self,
        options: ListSessionsOptions,
        lifecycle: SessionLifecycleFilter,
    ) -> Result<SessionListPageWithLifecycle> {
        let page = if lifecycle.is_filtered() {
            if options.remote != RemoteSessionMode::None {
                return Err(anyhow!(
                    "Lifecycle-filtered API listing requires a complete local owner query; remote bookmark/live merge is unsupported"
                ));
            }
            let view_store = self.view_store()?;
            if !view_store.supports_session_lifecycle()
                || !view_store.supports_session_lifecycle_filtering()
            {
                return Err(anyhow!(
                    "Session lifecycle filtering is unsupported by this view store"
                ));
            }
            let page_limit = options.limit.unwrap_or(20).clamp(1, 200) as usize;
            let scope = options.session_scope.unwrap_or_default();
            match options.mode {
                SessionListMode::Group => {
                    let cwd = match options.cwd.as_deref() {
                        Some("__none__") => None,
                        _ => options.cwd.map(normalize_group_cwd),
                    };
                    let (group, total) = view_store
                        .list_group_sessions_with_lifecycle(
                            cwd,
                            options.cursor,
                            page_limit,
                            scope,
                            lifecycle,
                        )
                        .await?;
                    SessionListPage {
                        next_cursor: group.next_cursor.clone(),
                        total_count: total as u64,
                        groups: vec![group.into()],
                    }
                }
                SessionListMode::Search => {
                    let (groups, next_cursor, total) = view_store
                        .search_sessions_with_lifecycle(
                            options.query.unwrap_or_default(),
                            options.cursor,
                            page_limit,
                            scope,
                            lifecycle,
                        )
                        .await?;
                    SessionListPage {
                        groups: groups.into_iter().map(Into::into).collect(),
                        next_cursor,
                        total_count: total as u64,
                    }
                }
                SessionListMode::Browse => {
                    let (groups, next_cursor, total) = view_store
                        .browse_session_groups_with_lifecycle(
                            options.cursor,
                            page_limit,
                            10,
                            scope,
                            lifecycle,
                        )
                        .await?;
                    SessionListPage {
                        groups: groups.into_iter().map(Into::into).collect(),
                        next_cursor,
                        total_count: total as u64,
                    }
                }
            }
        } else {
            self.list(options).await?
        };
        self.enrich_session_page_with_lifecycle(page).await
    }

    pub async fn browse_with_lifecycle(
        &self,
        mut options: ListSessionsOptions,
        lifecycle: SessionLifecycleFilter,
    ) -> Result<SessionListPageWithLifecycle> {
        options.mode = SessionListMode::Browse;
        self.list_with_lifecycle(options, lifecycle).await
    }

    pub async fn search_with_lifecycle(
        &self,
        query: impl Into<String>,
        mut options: ListSessionsOptions,
        lifecycle: SessionLifecycleFilter,
    ) -> Result<SessionListPageWithLifecycle> {
        options.mode = SessionListMode::Search;
        options.query = Some(query.into());
        self.list_with_lifecycle(options, lifecycle).await
    }

    pub async fn list_group_with_lifecycle(
        &self,
        cwd: Option<String>,
        mut options: ListSessionsOptions,
        lifecycle: SessionLifecycleFilter,
    ) -> Result<SessionListPageWithLifecycle> {
        options.mode = SessionListMode::Group;
        options.cwd = cwd;
        self.list_with_lifecycle(options, lifecycle).await
    }

    pub async fn children_with_lifecycle(
        &self,
        parent_session_id: impl Into<String>,
        cursor: Option<String>,
        limit: Option<u32>,
        lifecycle: SessionLifecycleFilter,
    ) -> Result<SessionChildrenPageWithLifecycle> {
        let parent_session_id = parent_session_id.into();
        let page_limit = limit.unwrap_or(20).clamp(1, 200) as usize;
        let view_store = self.view_store()?;
        let (group, total) = if lifecycle.is_filtered() {
            if !view_store.supports_session_lifecycle()
                || !view_store.supports_session_lifecycle_filtering()
            {
                return Err(anyhow!(
                    "Session lifecycle filtering is unsupported by this view store"
                ));
            }
            view_store
                .list_session_children_with_lifecycle(
                    parent_session_id.clone(),
                    cursor,
                    page_limit,
                    lifecycle,
                )
                .await?
        } else {
            view_store
                .list_session_children(parent_session_id.clone(), cursor, page_limit)
                .await?
        };
        let summaries: Vec<SessionSummary> = group.sessions.into_iter().map(Into::into).collect();
        let lifecycle_by_id = self
            .enrich_summaries_with_lifecycle(summaries.clone())
            .await?;
        let sessions = summaries
            .into_iter()
            .map(|summary| SessionSummaryWithLifecycle {
                lifecycle: lifecycle_by_id
                    .get(&summary.session_id)
                    .and_then(Clone::clone),
                summary,
            })
            .collect();
        Ok(SessionChildrenPageWithLifecycle {
            parent_session_id,
            sessions,
            next_cursor: group.next_cursor,
            total_count: total as u64,
        })
    }

    pub async fn get_session_lifecycle(
        &self,
        session_id: impl AsRef<str>,
    ) -> Result<SessionLifecycle> {
        self.agent
            .get_session_lifecycle_unloaded(session_id.as_ref())
            .await
            .map_err(anyhow::Error::from)
    }

    pub async fn set_session_lifecycle(
        &self,
        session_id: impl AsRef<str>,
        patch: querymt_agent_runtime::session::lifecycle::SessionLifecyclePatch,
    ) -> Result<SessionLifecycle> {
        self.agent
            .patch_session_lifecycle_unloaded(session_id.as_ref(), &patch)
            .await
            .map_err(anyhow::Error::from)
    }

    async fn enrich_session_page_with_lifecycle(
        &self,
        page: SessionListPage,
    ) -> Result<SessionListPageWithLifecycle> {
        let summaries: Vec<_> = page
            .groups
            .iter()
            .flat_map(|group| group.sessions.iter().cloned())
            .collect();
        let lifecycle_by_id = self
            .enrich_summaries_with_lifecycle(summaries.clone())
            .await?;
        let groups = page
            .groups
            .into_iter()
            .map(|group| SessionGroupWithLifecycle {
                cwd: group.cwd,
                sessions: group
                    .sessions
                    .into_iter()
                    .map(|summary| SessionSummaryWithLifecycle {
                        lifecycle: lifecycle_by_id
                            .get(&summary.session_id)
                            .and_then(|state| state.clone()),
                        summary,
                    })
                    .collect(),
                latest_activity: group.latest_activity,
                total_count: group.total_count,
                next_cursor: group.next_cursor,
            })
            .collect();
        Ok(SessionListPageWithLifecycle {
            groups,
            next_cursor: page.next_cursor,
            total_count: page.total_count,
        })
    }

    async fn enrich_summaries_with_lifecycle(
        &self,
        summaries: Vec<SessionSummary>,
    ) -> Result<HashMap<String, Option<SessionLifecycle>>> {
        let mut lifecycle_by_id = HashMap::new();
        let session_store = self.agent.config.provider.history_store();
        let local_candidate_ids = summaries
            .iter()
            .filter(|summary| summary.node_id.is_none())
            .map(|summary| summary.session_id.clone())
            .collect::<Vec<_>>();
        let locations = session_store
            .resolve_session_locations(&local_candidate_ids)
            .await?;
        let mut local_ids = Vec::new();
        for session_id in &local_candidate_ids {
            let Some(location) = locations.get(session_id) else {
                continue;
            };
            match location {
                querymt_agent_runtime::session::location::SessionLocation::Local => {
                    local_ids.push(session_id.clone());
                }
                querymt_agent_runtime::session::location::SessionLocation::Conflict { .. } => {
                    return Err(anyhow!(
                        "Session location conflict: {session_id} exists locally and as a remote bookmark"
                    ));
                }
                querymt_agent_runtime::session::location::SessionLocation::Remote { .. }
                | querymt_agent_runtime::session::location::SessionLocation::NotFound => {}
            }
        }

        let view_store = self.view_store()?;
        if view_store.supports_session_lifecycle() && !local_ids.is_empty() {
            lifecycle_by_id.extend(
                view_store
                    .get_session_list_lifecycles(&local_ids)
                    .await?
                    .into_iter()
                    .map(|(id, state)| (id, Some(state))),
            );
        }
        if let Some(endpoints) = self.agent.ports().endpoint_resolver() {
            lifecycle_by_id.extend(endpoints.remote_lifecycles(&self.agent, &summaries).await);
        }
        Ok(lifecycle_by_id)
    }

    pub async fn list_acp(
        &self,
        request: AcpListSessionsRequest,
    ) -> Result<AcpListSessionsResponse> {
        let page = self.list_for_acp(request).await?;
        Ok(AcpListSessionsResponse::new(page.sessions).next_cursor(page.next_cursor))
    }

    pub async fn list_for_acp(
        &self,
        request: AcpListSessionsRequest,
    ) -> Result<AcpSessionListPage> {
        Self::list_for_acp_with_runtime(&self.agent, self.view_store()?, request)
            .await
            .map_err(anyhow::Error::from)
    }

    #[doc(hidden)]
    pub async fn list_for_acp_with_runtime(
        agent: &AgentRuntime,
        view_store: Arc<dyn ViewStore>,
        request: AcpListSessionsRequest,
    ) -> std::result::Result<AcpSessionListPage, AcpSessionListError> {
        acp_listing::list_for_acp_with_runtime(agent, view_store, request).await
    }

    #[doc(hidden)]
    pub async fn list_for_acp_from_view_store(
        view_store: Arc<dyn ViewStore>,
        request: AcpListSessionsRequest,
    ) -> std::result::Result<AcpSessionListPage, AcpSessionListError> {
        acp_listing::list_for_acp_from_view_store(view_store, request).await
    }

    pub async fn browse(&self, options: ListSessionsOptions) -> Result<SessionListPage> {
        self.list(ListSessionsOptions {
            mode: SessionListMode::Browse,
            ..options
        })
        .await
    }

    pub async fn search(
        &self,
        query: impl Into<String>,
        options: ListSessionsOptions,
    ) -> Result<SessionListPage> {
        self.list(ListSessionsOptions {
            mode: SessionListMode::Search,
            query: Some(query.into()),
            ..options
        })
        .await
    }

    pub async fn list_group(
        &self,
        cwd: Option<String>,
        options: ListSessionsOptions,
    ) -> Result<SessionListPage> {
        self.list(ListSessionsOptions {
            mode: SessionListMode::Group,
            cwd,
            ..options
        })
        .await
    }

    pub async fn children(
        &self,
        parent_session_id: impl Into<String>,
        cursor: Option<String>,
        limit: Option<u32>,
    ) -> Result<SessionChildrenPage> {
        let parent_session_id = parent_session_id.into();
        let page_limit = limit.unwrap_or(20).clamp(1, 200) as usize;
        let view_store = self.view_store()?;
        let (group, total) = view_store
            .list_session_children(parent_session_id.clone(), cursor, page_limit)
            .await?;
        Ok(SessionChildrenPage {
            parent_session_id,
            sessions: group.sessions.into_iter().map(Into::into).collect(),
            next_cursor: group.next_cursor,
            total_count: total as u64,
        })
    }

    pub async fn create(&self, cwd: Option<PathBuf>) -> Result<AgentSession> {
        let request = match cwd.or_else(|| self.default_cwd.clone()) {
            Some(cwd) => NewSessionRequest::new(cwd),
            None => NewSessionRequest::new(PathBuf::new()),
        };
        let response = self
            .agent
            .new_session(request)
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        Ok(AgentSession::new(
            self.agent.clone(),
            response.session_id.to_string(),
        ))
    }

    pub async fn load(&self, session_id: impl AsRef<str>) -> Result<AgentSession> {
        let session_id = session_id.as_ref().to_string();
        let response = self
            .agent
            .load_session(LoadSessionRequest::new(
                SessionId::from(session_id.clone()),
                PathBuf::new(),
            ))
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        let workspace = self
            .durable_workspace_disclosure(&session_id, response.meta.as_ref())
            .await?;
        Ok(AgentSession::new(self.agent.clone(), session_id).with_workspace(workspace))
    }

    /// The session's durable managed-workspace binding, disclosed in the same
    /// shape as `session/new`; `None` for local sessions or when no placement
    /// provider is installed. It is read from the load response; only a
    /// read-only session (the response carries `sessionAccess`) is asked of
    /// the provider, so that a workspace that cannot be attached still fails
    /// the load as it always did.
    async fn durable_workspace_disclosure(
        &self,
        session_id: &str,
        meta: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<Option<serde_json::Value>> {
        let namespace =
            meta.and_then(|meta| meta.get(querymt_agent_core::meta::QUERYMT_META_NAMESPACE));
        if let Some(workspace) = namespace
            .and_then(|namespace| namespace.get(crate::worktree::SESSION_WORKSPACE_META_KEY))
        {
            return Ok(Some(workspace.clone()));
        }
        if namespace.is_none_or(|namespace| namespace.get("sessionAccess").is_none()) {
            return Ok(None);
        }
        let Some(placement) = self.agent.ports().session_placement().cloned() else {
            return Ok(None);
        };
        let bound = placement
            .resolve_bound(session_id, None)
            .await
            .map_err(|e| {
                anyhow!(
                    "failed to resolve workspace binding: {}",
                    querymt_agent_runtime::agent::handle::utils::error_message_of(&e)
                )
            })?;
        Ok(bound
            .and_then(|bound| bound.meta)
            .and_then(|mut meta| meta.remove(crate::worktree::SESSION_WORKSPACE_META_KEY)))
    }

    pub async fn load_with_snapshot(
        &self,
        session_id: impl AsRef<str>,
    ) -> Result<AgentLoadedSession> {
        let session_id = session_id.as_ref().to_string();
        let response = self
            .agent
            .load_session(LoadSessionRequest::new(
                SessionId::from(session_id.clone()),
                PathBuf::new(),
            ))
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        let snapshot = load_session_snapshot(&self.agent, self.view_store()?, &session_id).await?;
        let workspace = self
            .durable_workspace_disclosure(&session_id, response.meta.as_ref())
            .await?;
        Ok(AgentLoadedSession {
            session: AgentSession::new(self.agent.clone(), session_id).with_workspace(workspace),
            snapshot,
        })
    }

    pub async fn delete(&self, session_id: impl AsRef<str>) -> Result<()> {
        let session_id = session_id.as_ref().to_string();
        let store = self.session_store();
        // One spawned task owns the whole guarded delete and its cleanup, so
        // a caller that stops waiting cannot release the guards early or
        // skip the cleanup and the notification.
        let agent = self.agent.clone();
        tokio::spawn(async move { agent.delete_session_owned(store, &session_id).await })
            .await
            .map_err(|err| anyhow!("session delete task failed: {err}"))??;
        Ok(())
    }

    fn view_store(&self) -> Result<Arc<dyn ViewStore>> {
        Ok(self.view_store.clone())
    }

    fn session_store(&self) -> Arc<dyn SessionStore> {
        self.session_store.clone()
    }
}
