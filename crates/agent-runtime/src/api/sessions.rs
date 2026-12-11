use super::session::AgentSession;
use crate::acp::protocol::{
    ListSessionsRequest as AcpListSessionsRequest, ListSessionsResponse as AcpListSessionsResponse,
    LoadSessionRequest, Meta, NewSessionRequest, SessionId, SessionInfo,
};
use crate::agent::LocalAgentHandle;
use crate::agent::messages::SessionRuntimeStatus;
use crate::extension::AcpRemoteQuery;
pub use crate::session::lifecycle::{
    ArchiveFilter, ResolutionFilter, SessionLifecycle, SessionLifecycleFilter,
    SessionLifecyclePatch,
};
use crate::session::load_snapshot::{SessionLoadSnapshot, load_session_snapshot};
use crate::session::projection::{SessionListItem, SessionScope, ViewStore};
use crate::session::store::SessionStore;
use anyhow::{Result, anyhow};
use querymt::chat::FinishReason;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use typeshare::typeshare;

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AcpSessionLifecycleFilters {
    resolution: ResolutionFilter,
    archive: ArchiveFilter,
    #[serde(default, deserialize_with = "deserialize_filter_pinned")]
    pinned: Option<bool>,
}

fn deserialize_filter_pinned<'de, D>(deserializer: D) -> std::result::Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    bool::deserialize(deserializer).map(Some)
}

fn acp_session_filters(
    meta: Option<&Meta>,
) -> std::result::Result<(SessionLifecycleFilter, Option<bool>), AcpSessionListError> {
    let Some(querymt) = meta.and_then(|meta| meta.get("querymt")) else {
        return Ok((SessionLifecycleFilter::default(), None));
    };
    let Some(filters) = querymt
        .as_object()
        .ok_or_else(|| anyhow!("_meta.querymt must be an object"))?
        .get("sessionFilters")
    else {
        return Ok((SessionLifecycleFilter::default(), None));
    };
    let filters: AcpSessionLifecycleFilters = serde_json::from_value(filters.clone())
        .map_err(|error| anyhow!("invalid _meta.querymt.sessionFilters: {error}"))?;
    Ok((
        SessionLifecycleFilter {
            resolution: filters.resolution,
            archive: filters.archive,
        },
        filters.pinned,
    ))
}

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

/// Explicit transport connectivity for a remote session (plan §12).
///
/// Local sessions carry no transport connectivity and omit the field. The
/// legacy `attached` flag remains and is derived from this state
/// (`attached = connection_state == connected`) for compatibility.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteSessionConnectionState {
    Connecting,
    Connected,
    Disconnected,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub name: Option<String>,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub parent_session_id: Option<String>,
    pub fork_origin: Option<String>,
    pub session_kind: Option<String>,
    pub has_children: bool,
    #[typeshare(serialized_as = "number")]
    pub fork_count: u64,
    pub node: Option<String>,
    pub node_id: Option<String>,
    pub attached: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_state: Option<RemoteSessionConnectionState>,
    pub runtime_state: Option<String>,
    /// Managed-workspace view; absent for local sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<crate::session::projection::SessionWorkspaceView>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionGroup {
    pub cwd: Option<String>,
    pub sessions: Vec<SessionSummary>,
    pub latest_activity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "number")]
    pub total_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionListPage {
    pub groups: Vec<SessionGroup>,
    pub next_cursor: Option<String>,
    pub total_count: u64,
}

#[derive(Debug, Clone)]
pub struct AcpSessionListPage {
    pub sessions: Vec<SessionInfo>,
    pub next_cursor: Option<String>,
    /// Local query total, plus matches examined in the current bounded remote page.
    /// ACP responses omit this count; remote traversal uses `next_cursor` instead.
    pub total_count: u64,
}

/// Rows per global (non-workspace) ACP list page. Large catalogs need fewer round trips;
/// workspace-scoped pages stay small because they load incrementally.
#[doc(hidden)]
pub const ACP_GLOBAL_PAGE_SIZE: usize = 250;

/// Which listing a `session/list` request reads. `All` is the legacy chained listing
/// (local pages, then remote pages behind `remote:` cursors); `Local` and `Remote`
/// let a client walk both independently and in parallel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AcpSessionSource {
    #[default]
    All,
    Local,
    Remote,
}

/// `_meta.querymt.sessionSource` (also accepted at the top level of the meta).
fn acp_session_source_from_meta(
    meta: Option<&Meta>,
) -> std::result::Result<AcpSessionSource, AcpSessionListError> {
    let Some(meta) = meta else {
        return Ok(AcpSessionSource::All);
    };
    let value = meta
        .get(crate::acp::shared::QUERYMT_META_NAMESPACE)
        .and_then(|querymt| querymt.get("sessionSource"))
        .or_else(|| meta.get("sessionSource"));
    let Some(value) = value else {
        return Ok(AcpSessionSource::All);
    };
    match value.as_str() {
        Some("all") => Ok(AcpSessionSource::All),
        Some("local") => Ok(AcpSessionSource::Local),
        Some("remote") => Ok(AcpSessionSource::Remote),
        _ => Err(anyhow!("invalid _meta.querymt.sessionSource: {value}").into()),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AcpSessionListError {
    #[error("invalid session list cursor")]
    InvalidCursor,
    #[error("mesh access denied")]
    MeshAccessDenied,
    #[error(transparent)]
    Backend(#[from] anyhow::Error),
}

#[derive(Debug, Clone, Copy)]
struct AcpSessionCursor(i64);

impl AcpSessionCursor {
    fn parse(cursor: Option<&str>) -> std::result::Result<Option<Self>, AcpSessionListError> {
        cursor
            .map(|cursor| {
                cursor
                    .parse::<i64>()
                    .ok()
                    .filter(|offset| *offset >= 0)
                    .map(Self)
                    .ok_or(AcpSessionListError::InvalidCursor)
            })
            .transpose()
    }

    fn into_string(self) -> String {
        self.0.to_string()
    }
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMeta {
    #[typeshare(serialized_as = "number")]
    #[serde(rename = "messageCount")]
    pub message_count: u32,
    #[typeshare(serialized_as = "number")]
    #[serde(rename = "userMessageCount")]
    pub user_message_count: u32,
    #[serde(rename = "hasErrors")]
    pub has_errors: bool,
    #[serde(rename = "runtimeStatus")]
    pub runtime_status: SessionRuntimeStatus,
}

impl SessionMeta {
    fn to_acp_meta(&self) -> Meta {
        serde_json::to_value(self)
            .ok()
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default()
    }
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
    agent: Arc<LocalAgentHandle>,
    view_store: Arc<dyn ViewStore>,
    session_store: Arc<dyn SessionStore>,
    default_cwd: Option<PathBuf>,
}

impl AgentSessions {
    #[doc(hidden)]
    pub fn new(
        agent: Arc<LocalAgentHandle>,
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
        patch: crate::session::lifecycle::SessionLifecyclePatch,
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
                crate::session::location::SessionLocation::Local => {
                    local_ids.push(session_id.clone());
                }
                crate::session::location::SessionLocation::Conflict { .. } => {
                    return Err(anyhow!(
                        "Session location conflict: {session_id} exists locally and as a remote bookmark"
                    ));
                }
                crate::session::location::SessionLocation::Remote { .. }
                | crate::session::location::SessionLocation::NotFound => {}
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
        agent: &LocalAgentHandle,
        view_store: Arc<dyn ViewStore>,
        request: AcpListSessionsRequest,
    ) -> std::result::Result<AcpSessionListPage, AcpSessionListError> {
        let (lifecycle, pinned) = acp_session_filters(request.meta.as_ref())?;
        let source = acp_session_source_from_meta(request.meta.as_ref())?;
        let remote_query = AcpRemoteQuery {
            source,
            meta: request.meta.clone(),
            cursor: request.cursor.clone(),
            cwd: request
                .cwd
                .as_ref()
                .map(|cwd| normalize_group_cwd(cwd.display().to_string())),
            scope: acp_session_scope_from_meta(request.meta.as_ref()),
            lifecycle,
            pinned: pinned.is_some(),
        };
        let local_view_store = view_store.clone();
        let local = async move {
            if pinned.is_some() {
                Self::list_for_acp_from_view_store_with_pins(
                    local_view_store,
                    request,
                    lifecycle,
                    pinned,
                )
                .await
            } else if lifecycle.is_filtered() {
                Self::list_for_acp_from_view_store_with_lifecycle(
                    local_view_store,
                    request,
                    lifecycle,
                )
                .await
            } else {
                Self::list_for_acp_from_view_store(local_view_store, request).await
            }
        };
        let mut page = match agent.ports().endpoint_resolver() {
            // The nodes the request names are listed through the resolver,
            // which decides whether the local page is read at all.
            Some(endpoints) => {
                endpoints
                    .list_remote_acp(agent, remote_query, Box::pin(local))
                    .await?
            }
            None if source == AcpSessionSource::Remote => AcpSessionListPage {
                sessions: Vec::new(),
                next_cursor: None,
                total_count: 0,
            },
            None => local.await?,
        };
        Self::hydrate_acp_session_meta(agent, view_store, &mut page.sessions).await?;
        Ok(page)
    }

    #[doc(hidden)]
    pub async fn list_for_acp_from_view_store(
        view_store: Arc<dyn ViewStore>,
        request: AcpListSessionsRequest,
    ) -> std::result::Result<AcpSessionListPage, AcpSessionListError> {
        Self::list_for_acp_from_view_store_with_lifecycle(
            view_store,
            request,
            SessionLifecycleFilter::default(),
        )
        .await
    }

    async fn list_for_acp_from_view_store_with_lifecycle(
        view_store: Arc<dyn ViewStore>,
        request: AcpListSessionsRequest,
        lifecycle: SessionLifecycleFilter,
    ) -> std::result::Result<AcpSessionListPage, AcpSessionListError> {
        Self::list_for_acp_from_view_store_with_pins(view_store, request, lifecycle, None).await
    }

    async fn list_for_acp_from_view_store_with_pins(
        view_store: Arc<dyn ViewStore>,
        request: AcpListSessionsRequest,
        lifecycle: SessionLifecycleFilter,
        pinned: Option<bool>,
    ) -> std::result::Result<AcpSessionListPage, AcpSessionListError> {
        let cursor = AcpSessionCursor::parse(request.cursor.as_deref())?;
        let requested_cwd = request
            .cwd
            .map(|cwd| normalize_group_cwd(cwd.display().to_string()));
        let session_scope = acp_session_scope_from_meta(request.meta.as_ref());
        // ACP workspace requests load incrementally; global discovery remains a larger flat page.
        let limit = if requested_cwd.is_some() {
            10
        } else {
            ACP_GLOBAL_PAGE_SIZE
        };

        // `children` + `_meta.querymt.parentSessionId` pages one parent's
        // direct children (forks and worktree siblings; delegates stay hidden).
        if session_scope == SessionScope::Children
            && let Some(parent) = acp_parent_session_id_from_meta(request.meta.as_ref())
        {
            if pinned.is_some() {
                return Err(anyhow!("pin filters are unsupported for child listings").into());
            }
            let (group, total_count) = view_store
                .list_session_children_with_lifecycle(
                    parent,
                    cursor.map(AcpSessionCursor::into_string),
                    limit,
                    lifecycle,
                )
                .await
                .map_err(anyhow::Error::from)?;
            return Ok(AcpSessionListPage {
                sessions: group
                    .sessions
                    .into_iter()
                    .map(session_list_item_to_acp_info)
                    .collect(),
                next_cursor: group.next_cursor,
                total_count: total_count as u64,
            });
        }

        let (sessions, next_cursor, total_count) = view_store
            .list_session_items_with_pins(
                requested_cwd,
                cursor.map(AcpSessionCursor::into_string),
                limit,
                session_scope,
                lifecycle,
                pinned,
            )
            .await
            .map_err(anyhow::Error::from)?;

        Ok(AcpSessionListPage {
            sessions: sessions
                .into_iter()
                .map(session_list_item_to_acp_info)
                .collect(),
            next_cursor,
            total_count: total_count as u64,
        })
    }

    pub(crate) async fn hydrate_acp_session_meta(
        agent: &LocalAgentHandle,
        view_store: Arc<dyn ViewStore>,
        sessions: &mut [SessionInfo],
    ) -> Result<()> {
        let session_ids: Vec<String> = sessions
            .iter()
            .map(|info| info.session_id.to_string())
            .collect();
        if session_ids.is_empty() {
            return Ok(());
        }

        let session_store = agent.config.provider.history_store();
        let locations = session_store
            .resolve_session_locations(&session_ids)
            .await?;
        let mut local_session_ids = Vec::with_capacity(session_ids.len());
        for session_id in &session_ids {
            let Some(location) = locations.get(session_id) else {
                continue;
            };
            match location {
                crate::session::location::SessionLocation::Local => {
                    local_session_ids.push(session_id.clone());
                }
                crate::session::location::SessionLocation::Conflict { .. } => {
                    return Err(anyhow!(
                        "Session location conflict: {session_id} exists locally and as a remote bookmark"
                    ));
                }
                crate::session::location::SessionLocation::Remote { .. }
                | crate::session::location::SessionLocation::NotFound => {}
            }
        }

        let persisted_stats = if local_session_ids.is_empty() {
            HashMap::new()
        } else {
            view_store
                .get_session_list_meta_stats(&local_session_ids)
                .await?
        };
        let lifecycles = if view_store.supports_session_lifecycle() && !local_session_ids.is_empty()
        {
            view_store
                .get_session_list_lifecycles(&local_session_ids)
                .await?
        } else {
            HashMap::new()
        };
        let pins = if session_store.supports_session_pins() && !local_session_ids.is_empty() {
            session_store.get_session_pins(&local_session_ids).await?
        } else {
            HashMap::new()
        };
        let runtime_statuses = agent.observe_session_runtimes(&session_ids).await;

        for info in sessions {
            let session_id = info.session_id.to_string();
            let runtime_status = runtime_statuses
                .get(&session_id)
                .cloned()
                .unwrap_or_else(|| SessionRuntimeStatus::unavailable("observation_unavailable"));
            let mut acp_meta = info.meta.take().unwrap_or_default();
            if matches!(
                locations.get(&session_id),
                Some(crate::session::location::SessionLocation::Local)
            ) {
                let stats = persisted_stats
                    .get(&session_id)
                    .cloned()
                    .unwrap_or_default();
                let meta = SessionMeta {
                    message_count: stats.message_count,
                    user_message_count: stats.user_message_count,
                    has_errors: stats.last_finish_reason == Some(FinishReason::Error),
                    runtime_status,
                };
                acp_meta.extend(meta.to_acp_meta());
            } else {
                // Viewer-local statistics cannot describe a remote or unknown owner.
                acp_meta.insert(
                    "runtimeStatus".into(),
                    serde_json::to_value(runtime_status)?,
                );
            }
            if let Some(lifecycle) = lifecycles.get(&session_id) {
                insert_acp_lifecycle_meta(&mut acp_meta, lifecycle);
            }
            if let Some(pin) = pins.get(&session_id) {
                insert_acp_pin_meta(&mut acp_meta, pin);
            }
            info.meta = Some(acp_meta);
        }

        Ok(())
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
        self.agent
            .load_session(LoadSessionRequest::new(
                SessionId::from(session_id.clone()),
                PathBuf::new(),
            ))
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        let workspace = self.durable_workspace_disclosure(&session_id).await?;
        Ok(AgentSession::new(self.agent.clone(), session_id).with_workspace(workspace))
    }

    /// The session's durable managed-workspace binding, disclosed in the same
    /// shape as `session/new`; `None` for local sessions or when no workspace
    /// service is configured.
    async fn durable_workspace_disclosure(
        &self,
        session_id: &str,
    ) -> Result<Option<serde_json::Value>> {
        let Some(service) = self.agent.config.workspace_service() else {
            return Ok(None);
        };
        let binding = service
            .resolve_existing_session(session_id, None)
            .await
            .map_err(|e| anyhow!("failed to resolve workspace binding: {e}"))?;
        Ok(binding.map(|b| b.disclosure()))
    }

    pub async fn load_with_snapshot(
        &self,
        session_id: impl AsRef<str>,
    ) -> Result<AgentLoadedSession> {
        let session_id = session_id.as_ref().to_string();
        self.agent
            .load_session(LoadSessionRequest::new(
                SessionId::from(session_id.clone()),
                PathBuf::new(),
            ))
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        let snapshot = load_session_snapshot(&self.agent, self.view_store()?, &session_id).await?;
        let workspace = self.durable_workspace_disclosure(&session_id).await?;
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

impl From<crate::session::projection::SessionGroup> for SessionGroup {
    fn from(group: crate::session::projection::SessionGroup) -> Self {
        Self {
            cwd: group.cwd,
            sessions: group.sessions.into_iter().map(Into::into).collect(),
            latest_activity: group.latest_activity.and_then(|t| t.format(&Rfc3339).ok()),
            total_count: group.total_count.map(|v| v as u64),
            next_cursor: group.next_cursor,
        }
    }
}

pub(crate) fn insert_acp_lifecycle_meta(meta: &mut Meta, lifecycle: &SessionLifecycle) {
    let namespace = meta
        .entry("querymt")
        .or_insert_with(|| serde_json::json!({}));
    if !namespace.is_object() {
        *namespace = serde_json::json!({});
    }
    if let Some(namespace) = namespace.as_object_mut() {
        namespace.insert(
            "lifecycle".into(),
            serde_json::to_value(lifecycle).expect("serialize lifecycle metadata"),
        );
    }
}

fn insert_acp_pin_meta(meta: &mut Meta, pin: &crate::session::store::SessionPin) {
    let namespace = meta
        .entry("querymt")
        .or_insert_with(|| serde_json::json!({}));
    if !namespace.is_object() {
        *namespace = serde_json::json!({});
    }
    if let Some(namespace) = namespace.as_object_mut() {
        namespace.insert(
            "pin".into(),
            serde_json::json!({
                "pinned": pin.pinned,
                "pinned_at": pin.pinned_at,
            }),
        );
    }
}

fn acp_session_scope_from_meta(meta: Option<&Meta>) -> SessionScope {
    let Some(meta) = meta else {
        return SessionScope::All;
    };

    let value = meta
        .get("session_scope")
        .or_else(|| meta.get("sessionScope"));
    match value {
        Some(serde_json::Value::String(scope)) => SessionScope::from_option(Some(scope.as_str())),
        _ => SessionScope::All,
    }
}

/// `_meta.querymt.parentSessionId` (also accepted at the top level of the meta
/// for symmetry with `sessionScope`), if a non-empty string.
fn acp_parent_session_id_from_meta(meta: Option<&Meta>) -> Option<String> {
    let meta = meta?;
    meta.get(crate::acp::shared::QUERYMT_META_NAMESPACE)
        .and_then(|querymt| querymt.get("parentSessionId"))
        .or_else(|| meta.get("parentSessionId"))
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

/// Project a local list row to ACP. Peer entries are built separately and
/// never carry `querymt/plans`.
fn session_list_item_to_acp_info(item: SessionListItem) -> SessionInfo {
    let mut info = SessionInfo::new(
        SessionId::from(item.session_id),
        item.cwd.map(PathBuf::from).unwrap_or_default(),
    );
    info.title = item.name.or(item.title);
    info.updated_at = item
        .updated_at
        .and_then(|updated_at| updated_at.format(&Rfc3339).ok());

    let mut meta = Meta::new();
    if let Some(parent_session_id) = item.parent_session_id {
        meta.insert(
            "parentSessionId".to_string(),
            serde_json::Value::String(parent_session_id),
        );
    }
    if let Some(fork_origin) = item.fork_origin {
        meta.insert(
            "forkOrigin".to_string(),
            serde_json::Value::String(fork_origin),
        );
    }
    if let Some(session_kind) = item.session_kind {
        meta.insert(
            "sessionKind".to_string(),
            serde_json::Value::String(session_kind),
        );
    }
    meta.insert(
        "hasChildren".to_string(),
        serde_json::Value::Bool(item.has_children),
    );
    meta.insert(
        "forkCount".to_string(),
        serde_json::Value::from(item.fork_count),
    );
    if let Some(workspace) = &item.workspace {
        let mut querymt = serde_json::Map::new();
        querymt.insert("workspace".to_string(), workspace.to_meta());
        meta.insert(
            crate::acp::shared::QUERYMT_META_NAMESPACE.to_string(),
            querymt.into(),
        );
    }
    if let Some(plans) = item
        .todo_plan
        .and_then(querymt_agent_core::replay::todo_plans_meta)
    {
        meta.insert(
            querymt_agent_core::replay::QUERYMT_PLANS_META_KEY.to_string(),
            plans,
        );
    }
    info.meta = Some(meta);
    info
}

impl From<SessionListItem> for SessionSummary {
    fn from(value: SessionListItem) -> Self {
        Self {
            session_id: value.session_id,
            name: value.name,
            cwd: value.cwd,
            title: value.title,
            created_at: value.created_at.and_then(|t| t.format(&Rfc3339).ok()),
            updated_at: value.updated_at.and_then(|t| t.format(&Rfc3339).ok()),
            parent_session_id: value.parent_session_id,
            fork_origin: value.fork_origin,
            session_kind: value.session_kind,
            has_children: value.has_children,
            fork_count: value.fork_count as u64,
            node: None,
            node_id: None,
            attached: None,
            connection_state: None,
            runtime_state: None,
            workspace: value.workspace,
        }
    }
}

pub(crate) fn normalize_group_cwd(cwd: String) -> String {
    let path = std::path::Path::new(&cwd);
    if path.is_absolute() {
        path.components().collect::<PathBuf>().display().to_string()
    } else {
        cwd
    }
}

#[cfg(test)]
mod remote_page_tests {
    use super::*;

    #[tokio::test]
    async fn acp_hydration_preserves_nonlocal_metadata_and_local_statistics() {
        use crate::session::backend::StorageBackend;
        use crate::session::store::RemoteSessionBookmark;

        let fixture = crate::test_utils::TestAgent::new().await;
        let store = fixture.storage.session_store();
        let local = store.create_session(None, None, None, None).await.unwrap();
        let remote_id = "owner-metadata".to_string();
        let missing_id = "unbookmarked-owner".to_string();
        store
            .save_remote_session_bookmark(&RemoteSessionBookmark {
                session_id: remote_id.clone(),
                node_id: "owner-node".into(),
                peer_label: "Owner".into(),
                cwd: None,
                created_at: 0,
                title: None,
                fork_origin: None,
            })
            .await
            .unwrap();
        let ids = vec![
            local.public_id.clone(),
            remote_id.clone(),
            missing_id.clone(),
        ];
        let stats = fixture
            .storage
            .get_session_list_meta_stats(&ids)
            .await
            .unwrap();
        assert!(
            stats.contains_key(&remote_id),
            "stats map membership is not locality"
        );
        assert!(stats.contains_key(&missing_id));
        let incoming = serde_json::json!({
            "messageCount": 17, "userMessageCount": 8, "hasErrors": true,
            "location": "remote", "nodeId": "owner-node", "nodeLabel": "Owner",
            "profileId": "coder", "profileLabel": "Coder", "connectionState": "available",
            "parentSessionId": "parent", "forkOrigin": "delegation",
            "querymt": {
                "lifecycle": {"resolved": true, "archived": false},
                "pin": {"pinned": true, "pinned_at": "owner-time"},
                "workspace": {"owner": "preserved"}, "access": {"owner": "preserved"}
            },
            "runtimeStatus": {"phase": "idle"}
        })
        .as_object()
        .unwrap()
        .clone();
        let mut rows = vec![
            SessionInfo::new(local.public_id.clone(), PathBuf::new()).meta(incoming.clone()),
            SessionInfo::new(remote_id, PathBuf::new()).meta(incoming.clone()),
            SessionInfo::new(missing_id, PathBuf::new()),
        ];
        AgentSessions::hydrate_acp_session_meta(
            &fixture.handle,
            fixture.storage.view_store().unwrap(),
            &mut rows,
        )
        .await
        .unwrap();
        let local_meta = rows[0].meta.as_ref().unwrap();
        assert_eq!(local_meta["messageCount"], 0);
        assert_eq!(local_meta["userMessageCount"], 0);
        assert_eq!(local_meta["hasErrors"], false);
        let remote_meta = rows[1].meta.as_ref().unwrap();
        for (key, value) in &incoming {
            if key != "runtimeStatus" {
                assert_eq!(remote_meta.get(key), Some(value), "lost owner field {key}");
            }
        }
        for row in &rows[1..] {
            let meta = row.meta.as_ref().unwrap();
            assert_eq!(meta["runtimeStatus"]["phase"], "unknown");
            assert_eq!(
                meta["runtimeStatus"]["observation"]["availability"],
                "unavailable"
            );
        }
        let missing_meta = rows[2].meta.as_ref().unwrap();
        for field in ["messageCount", "userMessageCount", "hasErrors"] {
            assert!(
                !missing_meta.contains_key(field),
                "missing owner fabricated {field}"
            );
        }
    }
}

#[cfg(test)]
mod listed_plans_tests {
    use super::*;
    use crate::acp::protocol::PlanEntry;
    use crate::session::backend::StorageBackend;
    use crate::session::projection::{EventJournal, NewDurableEvent};
    use querymt_agent_core::events::{AgentEventKind, EventOrigin};

    fn item(todo_plan: Option<Vec<PlanEntry>>) -> SessionListItem {
        SessionListItem {
            session_id: "s1".into(),
            workspace: None,
            name: None,
            cwd: None,
            title: None,
            created_at: None,
            updated_at: None,
            parent_session_id: None,
            fork_origin: None,
            session_kind: None,
            has_children: false,
            fork_count: 0,
            pending_isolation: false,
            todo_plan,
        }
    }

    fn entries(arguments: &str) -> Vec<PlanEntry> {
        querymt_agent_core::replay::todo_entries_from_arguments(arguments).unwrap()
    }

    async fn write_todos(fixture: &crate::test_utils::TestAgent, session: &str, todos: &str) {
        fixture
            .storage
            .append_durable(&NewDurableEvent {
                session_seq: None,
                session_id: session.to_string(),
                origin: EventOrigin::Local,
                source_node: None,
                source_node_id: None,
                source_seq: None,
                kind: AgentEventKind::ToolCallStart {
                    tool_call_id: "call".into(),
                    tool_name: "todowrite".into(),
                    arguments: format!(r#"{{"todos":{todos}}}"#),
                },
            })
            .await
            .unwrap();
    }

    async fn listed_meta(fixture: &crate::test_utils::TestAgent, session: &str) -> Meta {
        let page = AgentSessions::list_for_acp_with_runtime(
            &fixture.handle,
            fixture.storage.view_store().unwrap(),
            AcpListSessionsRequest::new(),
        )
        .await
        .unwrap();
        page.sessions
            .into_iter()
            .find(|info| info.session_id.to_string() == session)
            .unwrap_or_else(|| panic!("{session} is listed"))
            .meta
            .unwrap()
    }

    #[test]
    fn plans_key_holds_one_items_plan_with_the_todo_entries() {
        let info = session_list_item_to_acp_info(item(Some(entries(
            r#"{"todos":[{"content":"a","status":"completed"},{"content":"b","status":"pending"},{"content":"c","status":"pending"}]}"#,
        ))));
        let plans = &info.meta.unwrap()["querymt/plans"];
        let plans = plans.as_array().unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0]["type"], "items");
        assert_eq!(plans[0]["planId"], "querymt-todos");
        let statuses: Vec<_> = plans[0]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["status"].as_str().unwrap())
            .collect();
        assert_eq!(statuses, ["completed", "pending", "pending"]);
    }

    #[test]
    fn sessions_without_or_with_an_empty_plan_omit_the_key() {
        for todo_plan in [None, Some(Vec::new())] {
            let meta = session_list_item_to_acp_info(item(todo_plan)).meta.unwrap();
            assert!(!meta.contains_key("querymt/plans"));
        }
    }

    #[test]
    fn plans_key_is_top_level_and_leaves_the_querymt_namespace_alone() {
        let meta = session_list_item_to_acp_info(item(Some(entries(
            r#"{"todos":[{"content":"a","status":"pending"}]}"#,
        ))))
        .meta
        .unwrap();
        assert!(meta.contains_key("querymt/plans"));
        assert!(
            meta.get("querymt")
                .is_none_or(|ns| ns.get("plans").is_none())
        );
    }

    #[tokio::test]
    async fn session_with_todos_lists_its_plan_and_cancelled_todos_are_left_out() {
        let fixture = crate::test_utils::TestAgent::new().await;
        let session = fixture
            .storage
            .session_store()
            .create_session(None, None, None, None)
            .await
            .unwrap();
        write_todos(
            &fixture,
            &session.public_id,
            r#"[{"content":"a","status":"in_progress"},{"content":"b","status":"cancelled"}]"#,
        )
        .await;

        let meta = listed_meta(&fixture, &session.public_id).await;
        let plans = meta["querymt/plans"].as_array().unwrap();
        assert_eq!(plans.len(), 1);
        let listed = plans[0]["entries"].as_array().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["status"], "in_progress");
        assert_eq!(listed[0]["content"], "a");
    }

    #[tokio::test]
    async fn session_without_todos_and_emptied_list_omit_the_key() {
        let fixture = crate::test_utils::TestAgent::new().await;
        let store = fixture.storage.session_store();
        let never = store.create_session(None, None, None, None).await.unwrap();
        let emptied = store.create_session(None, None, None, None).await.unwrap();
        write_todos(
            &fixture,
            &emptied.public_id,
            r#"[{"content":"a","status":"pending"}]"#,
        )
        .await;
        assert!(
            listed_meta(&fixture, &emptied.public_id)
                .await
                .contains_key("querymt/plans")
        );
        write_todos(&fixture, &emptied.public_id, "[]").await;

        assert!(
            !listed_meta(&fixture, &never.public_id)
                .await
                .contains_key("querymt/plans")
        );
        assert!(
            !listed_meta(&fixture, &emptied.public_id)
                .await
                .contains_key("querymt/plans")
        );
    }
}

#[cfg(test)]
mod session_source_tests {
    use super::*;

    fn meta(value: serde_json::Value) -> Meta {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn session_source_defaults_to_all_only_when_absent() {
        assert_eq!(
            acp_session_source_from_meta(None).unwrap(),
            AcpSessionSource::All
        );
        let empty = meta(serde_json::json!({}));
        assert_eq!(
            acp_session_source_from_meta(Some(&empty)).unwrap(),
            AcpSessionSource::All
        );
    }

    #[test]
    fn session_source_prefers_nested_key_and_rejects_non_strings() {
        let nested = meta(serde_json::json!({
            "querymt": { "sessionSource": "local" },
            "sessionSource": "remote",
        }));
        assert_eq!(
            acp_session_source_from_meta(Some(&nested)).unwrap(),
            AcpSessionSource::Local
        );
        let top = meta(serde_json::json!({ "sessionSource": "remote" }));
        assert_eq!(
            acp_session_source_from_meta(Some(&top)).unwrap(),
            AcpSessionSource::Remote
        );
        for bad in [
            serde_json::json!({ "sessionSource": null }),
            serde_json::json!({ "sessionSource": 5 }),
            serde_json::json!({ "querymt": { "sessionSource": null } }),
            serde_json::json!({ "querymt": { "sessionSource": "nope" } }),
        ] {
            let bad = meta(bad);
            assert!(acp_session_source_from_meta(Some(&bad)).is_err());
        }
    }
}
