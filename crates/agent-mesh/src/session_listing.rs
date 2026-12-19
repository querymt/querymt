//! The session listings that reach other nodes (design D9): the remote part
//! of an ACP `session/list`, the lifecycle of remote rows, and the remote
//! groups of the session browser. The kernel's `AgentSessions` asks the
//! `EndpointResolver` port; `MeshEndpoints` calls these functions.

use crate::handle::remote_connect::RemoteConnectCoordinatorInternalExt as _;
use crate::handle::remote_mesh::RemoteMeshExt as _;
use crate::handle::remote_mesh::RemoteMeshInternalExt as _;
use crate::handle::remote_nodes::RemoteNodesExt as _;
use crate::handle::remote_sessions::RemoteSessionsExt as _;
use crate::handle::remote_sessions::RemoteSessionsInternalExt as _;
use anyhow::anyhow;
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use querymt_agent_core::protocol::{Meta, SessionId, SessionInfo};
use querymt_agent_kernel::agent::AgentRuntime;
use querymt_agent_kernel::extension::AcpRemoteQuery;
use querymt_agent_kernel::session::acp_listing::{
    AcpSessionListError, AcpSessionListPage, AcpSessionSource, insert_acp_lifecycle_meta,
    normalize_group_cwd,
};
use querymt_agent_kernel::session::domain::ForkOrigin;
use querymt_agent_kernel::session::lifecycle::{SessionLifecycle, SessionLifecycleFilter};
use querymt_agent_kernel::session::projection::SessionScope;
use querymt_agent_kernel::session::store::SessionStore;
use querymt_agent_protocol_types::session::listing::{
    RemoteSessionConnectionState, SessionGroup, SessionSummary,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use time::format_description::well_known::Rfc3339;

/// Answers an ACP `session/list` request: the nodes the request names are
/// listed here, this node's own sessions come from `local`.
pub(crate) async fn list_remote_acp(
    agent: &AgentRuntime,
    query: AcpRemoteQuery,
    local: BoxFuture<'static, Result<AcpSessionListPage, AcpSessionListError>>,
) -> Result<AcpSessionListPage, AcpSessionListError> {
    let AcpRemoteQuery {
        source,
        meta,
        cursor: request_cursor,
        cwd: remote_cwd,
        scope: remote_scope,
        lifecycle,
        pinned,
    } = query;
    let remote_nodes = acp_remote_node_ids(meta.as_ref());
    if pinned && !remote_nodes.is_empty() && source != AcpSessionSource::Local {
        return Err(anyhow!("pinned session filters cannot be combined with remoteNodeIds").into());
    }
    let remote_cursor = request_cursor
        .as_deref()
        .filter(|cursor| cursor.starts_with("remote:"))
        .map(parse_acp_remote_cursor)
        .transpose()?;
    if remote_cursor.is_some() && (remote_nodes.is_empty() || source == AcpSessionSource::Local) {
        return Err(AcpSessionListError::InvalidCursor);
    }
    // A remote-only listing never accepts a local cursor.
    if source == AcpSessionSource::Remote && request_cursor.is_some() && remote_cursor.is_none() {
        return Err(AcpSessionListError::InvalidCursor);
    }
    if remote_cursor.is_some() || source == AcpSessionSource::Remote {
        if remote_nodes.is_empty() {
            // Remote-only listing with no selected peers has nothing to read.
            return Ok(AcpSessionListPage {
                sessions: Vec::new(),
                next_cursor: None,
                total_count: 0,
            });
        }
        let cursor = remote_cursor.unwrap_or_default();
        return list_acp_remote_page(
            agent,
            &remote_nodes,
            remote_cwd.as_deref(),
            remote_scope,
            lifecycle,
            cursor,
            source == AcpSessionSource::Remote && remote_nodes.len() == 1,
        )
        .await;
    }

    let mut page = local.await?;
    if source == AcpSessionSource::All && !remote_nodes.is_empty() && page.next_cursor.is_none() {
        let remote_page = list_acp_remote_page(
            agent,
            &remote_nodes,
            remote_cwd.as_deref(),
            remote_scope,
            lifecycle,
            AcpRemoteCursor::default(),
            false,
        )
        .await?;
        page.sessions.extend(remote_page.sessions);
        page.next_cursor = remote_page.next_cursor;
        page.total_count += remote_page.total_count;
    }
    Ok(page)
}

/// The lifecycle of each remote row of `summaries`, from its owner.
pub(crate) async fn remote_lifecycles(
    runtime: &AgentRuntime,
    summaries: &[SessionSummary],
) -> HashMap<String, Option<SessionLifecycle>> {
    load_remote_lifecycles_for_summaries(
        summaries,
        move |node_id| async move { runtime.find_node_manager(&node_id).await.ok() },
        move |manager, session_id| async move {
            runtime
                .get_remote_session_lifecycle(&manager, session_id)
                .await
                .ok()
        },
    )
    .await
}

/// A raw offset is valid only for the live or bookmark list that produced it.
#[derive(Debug, Clone, Copy, Default)]
struct AcpRemoteCursor {
    node: usize,
    offset: u32,
    source: Option<AcpRemoteSource>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcpRemoteSource {
    Live,
    Bookmarks,
}

impl AcpRemoteCursor {
    fn next_owner(self, owner_count: usize) -> Option<String> {
        (self.node + 1 < owner_count).then(|| format!("remote:{}:0", self.node + 1))
    }

    fn denied_owner_page(
        self,
        owner_count: usize,
        single_owner: bool,
    ) -> std::result::Result<AcpSessionListPage, AcpSessionListError> {
        if single_owner {
            return Err(AcpSessionListError::MeshAccessDenied);
        }
        Ok(AcpSessionListPage {
            sessions: Vec::new(),
            next_cursor: self.next_owner(owner_count),
            total_count: 0,
        })
    }

    /// Restart after a source switch or an untagged legacy continuation.
    fn offset_for(self, source: AcpRemoteSource) -> u32 {
        if self.source == Some(source) {
            self.offset
        } else {
            0
        }
    }
}

#[cfg(test)]
#[test]
fn denied_acp_owner_page_advances_without_bookmarks_or_an_old_offset() {
    let cursor = parse_acp_remote_cursor("remote:0:100:bookmarks").unwrap();
    let page = cursor.denied_owner_page(2, false).unwrap();
    assert!(page.sessions.is_empty());
    assert_eq!(page.total_count, 0);
    assert_eq!(page.next_cursor.as_deref(), Some("remote:1:0"));
    assert!(
        cursor
            .denied_owner_page(1, false)
            .unwrap()
            .next_cursor
            .is_none()
    );
    assert!(matches!(
        cursor.denied_owner_page(1, true),
        Err(AcpSessionListError::MeshAccessDenied)
    ));
}

const REMOTE_LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(5);
const REMOTE_LIFECYCLE_CONCURRENCY: usize = 8;

async fn load_remote_lifecycles_for_summaries<'a, M, Find, FindFuture, Fetch, FetchFuture>(
    summaries: &[SessionSummary],
    find_manager: Find,
    fetch_lifecycle: Fetch,
) -> HashMap<String, Option<SessionLifecycle>>
where
    M: Clone + Send + Sync + 'a,
    Find: Fn(String) -> FindFuture + Send + Sync + 'a,
    FindFuture: Future<Output = Option<M>> + Send + 'a,
    Fetch: Fn(M, String) -> FetchFuture + Send + Sync + 'a,
    FetchFuture: Future<Output = Option<SessionLifecycle>> + Send + 'a,
{
    let mut node_sessions = BTreeMap::<String, Vec<String>>::new();
    let mut seen_session_ids = HashSet::new();
    for summary in summaries {
        if let Some(node_id) = &summary.node_id
            && seen_session_ids.insert(summary.session_id.clone())
        {
            node_sessions
                .entry(node_id.clone())
                .or_default()
                .push(summary.session_id.clone());
        }
    }

    let mut lifecycles_by_id = node_sessions
        .values()
        .flatten()
        .cloned()
        .map(|session_id| (session_id, None))
        .collect::<HashMap<_, _>>();
    let find_manager = Arc::new(find_manager);
    let fetch_lifecycle = Arc::new(fetch_lifecycle);
    let mut node_requests =
        futures_util::stream::iter(node_sessions.into_iter().map(|(node_id, session_ids)| {
            let find_manager = Arc::clone(&find_manager);
            let fetch_lifecycle = Arc::clone(&fetch_lifecycle);
            async move {
                let deadline = tokio::time::Instant::now() + REMOTE_LIFECYCLE_TIMEOUT;
                let manager = match tokio::time::timeout_at(deadline, find_manager(node_id)).await {
                    Ok(Some(manager)) => manager,
                    Ok(None) | Err(_) => return HashMap::new(),
                };

                let mut session_requests =
                    futures_util::stream::iter(session_ids.into_iter().map(|session_id| {
                        let fetch_lifecycle = Arc::clone(&fetch_lifecycle);
                        let manager = manager.clone();
                        async move {
                            let lifecycle = fetch_lifecycle(manager, session_id.clone()).await;
                            (session_id, lifecycle)
                        }
                    }))
                    .buffer_unordered(REMOTE_LIFECYCLE_CONCURRENCY);
                let mut node_lifecycles = HashMap::new();
                while let Ok(Some((session_id, lifecycle))) =
                    tokio::time::timeout_at(deadline, session_requests.next()).await
                {
                    node_lifecycles.insert(session_id, lifecycle);
                }
                node_lifecycles
            }
        }))
        .buffer_unordered(REMOTE_LIFECYCLE_CONCURRENCY);
    while let Some(node_lifecycles) = node_requests.next().await {
        lifecycles_by_id.extend(node_lifecycles);
    }
    lifecycles_by_id
}

/// Fetch one bounded owner page, keeping its raw offset even when filters
/// remove every entry. Further peers and pages are visited by continuation.
#[expect(clippy::too_many_lines, reason = "baseline debt; split, do not copy")]
async fn list_acp_remote_page(
    agent: &AgentRuntime,
    nodes: &[String],
    cwd: Option<&str>,
    scope: SessionScope,
    lifecycle: SessionLifecycleFilter,
    cursor: AcpRemoteCursor,
    single_owner: bool,
) -> std::result::Result<AcpSessionListPage, AcpSessionListError> {
    let node_id = nodes
        .get(cursor.node)
        .ok_or(AcpSessionListError::InvalidCursor)?;
    let offset = cursor.offset_for(AcpRemoteSource::Live);
    let limit = if cwd.is_some() { 10 } else { 100 };
    let store = agent.config.provider.history_store();
    let bookmarks = store
        .list_remote_session_bookmarks()
        .await
        .map_err(anyhow::Error::from)?;
    let bookmark_owners: HashMap<_, _> = bookmarks
        .iter()
        .map(|bookmark| (bookmark.session_id.as_str(), bookmark.node_id.as_str()))
        .collect();
    // Explicit lifecycle predicates run at the owner; otherwise retain raw-page
    // traversal for workspace and relationship filtering.
    let (owner_cwd, owner_scope) = if lifecycle.is_filtered() {
        (cwd.map(str::to_owned), scope)
    } else {
        (None, SessionScope::All)
    };
    let access_denied = crate::error_mapping::is_acp_mesh_access_denied;
    let owner_page = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let manager = agent.find_node_manager(node_id).await?;
        match agent
            .list_remote_sessions_with_lifecycle(
                &manager,
                Some(offset),
                Some(limit),
                owner_cwd.clone(),
                owner_scope,
                lifecycle,
            )
            .await
        {
            Ok(response) => {
                let lifecycle_by_id: HashMap<String, SessionLifecycle> = response
                    .sessions
                    .iter()
                    .map(|row| (row.session.session_id.clone(), row.lifecycle.clone()))
                    .collect();
                let entries = response
                    .sessions
                    .into_iter()
                    .map(|row| row.session)
                    .collect();
                Ok((entries, response.next_offset, Some(lifecycle_by_id)))
            }
            Err(error) if lifecycle.is_filtered() || access_denied(&error) => Err(error),
            Err(_) => agent
                .list_remote_sessions(&manager, Some(offset), Some(limit))
                .await
                .map(|response| (response.sessions, response.next_offset, None)),
        }
    })
    .await;
    let (entries, next_offset, live, remote_lifecycles) = match owner_page {
        Ok(Ok((entries, next_offset, remote_lifecycles))) => {
            let response = crate::ListRemoteSessionsResponse {
                sessions: entries.clone(),
                next_offset,
                total_count: 0,
            };
            validate_acp_remote_page(&response, offset, limit)?;
            (entries, next_offset, true, remote_lifecycles)
        }
        Ok(Err(error)) if access_denied(&error) => {
            return cursor.denied_owner_page(nodes.len(), single_owner);
        }
        Ok(Err(error)) if lifecycle.is_filtered() => {
            return Err(anyhow!(
                "Remote session owner cannot provide lifecycle-filtered results: {error}"
            )
            .into());
        }
        Err(error) if lifecycle.is_filtered() => {
            return Err(anyhow!(
                "Remote session owner is unavailable for lifecycle-filtered results: {error}"
            )
            .into());
        }
        error => {
            log::debug!("Unable to list sessions from peer {}: {:?}", node_id, error);
            let peer_bookmarks: Vec<_> = bookmarks
                .iter()
                .filter(|bookmark| bookmark.node_id == *node_id)
                .collect();
            let start = cursor.offset_for(AcpRemoteSource::Bookmarks) as usize;
            let entries: Vec<_> = peer_bookmarks
                .iter()
                .skip(start)
                .take(limit as usize)
                .map(|bookmark| crate::RemoteSessionSnapshot {
                    session_id: bookmark.session_id.clone(),
                    actor_id: 0,
                    cwd: bookmark.cwd.clone(),
                    created_at: bookmark.created_at,
                    updated_at: None,
                    title: bookmark.title.clone(),
                    profile_id: None,
                    profile_label: None,
                    peer_label: bookmark.peer_label.clone(),
                    runtime_state: None,
                    parent_session_id: None,
                    fork_origin: bookmark.fork_origin.as_ref().map(ToString::to_string),
                })
                .collect();
            let end = start.saturating_add(entries.len());
            let next = if end < peer_bookmarks.len() {
                Some(u32::try_from(end).map_err(|_| AcpSessionListError::InvalidCursor)?)
            } else {
                None
            };
            (entries, next, false, None)
        }
    };
    let source = if live { "live" } else { "bookmarks" };
    let next_cursor = next_offset
        .map(|offset| format!("remote:{}:{offset}:{source}", cursor.node))
        .or_else(|| cursor.next_owner(nodes.len()));
    // Ask the store about just this page's ids instead of scanning every local session:
    // the scan made each remote page cost O(all local sessions).
    let page_ids: Vec<String> = entries
        .iter()
        .map(|entry| entry.session_id.clone())
        .collect();
    let local_ids: std::collections::HashSet<String> = store
        .resolve_session_locations(&page_ids)
        .await
        .map_err(anyhow::Error::from)?
        .into_iter()
        .filter(|(_, location)| {
            matches!(
                location,
                querymt_agent_kernel::session::location::SessionLocation::Local
                    | querymt_agent_kernel::session::location::SessionLocation::Conflict { .. }
            )
        })
        .map(|(id, _)| id)
        .collect();
    let mut sessions = Vec::new();
    for entry in entries {
        let same_cwd = cwd.is_none_or(|requested| {
            entry
                .cwd
                .as_deref()
                .map(|cwd| normalize_group_cwd(cwd.to_string()))
                .as_deref()
                == Some(requested)
        });
        let same_scope = match scope {
            SessionScope::All => true,
            // A session a delegation opened on the owner has no parent row
            // there, but it is not a root user session.
            SessionScope::Root => {
                entry.parent_session_id.is_none()
                    && entry.fork_origin.as_deref() != Some("delegation")
            }
            SessionScope::Forks => entry
                .fork_origin
                .as_deref()
                .is_some_and(querymt_agent_kernel::session::domain::ForkOrigin::is_visible_fork),
            SessionScope::Delegates => entry.fork_origin.as_deref() == Some("delegation"),
            SessionScope::Children => entry.parent_session_id.is_some(),
        };
        // Durable ownership wins over a peer advertising a conflicting ID.
        if !same_cwd
            || !same_scope
            || local_ids.contains(&entry.session_id)
            || bookmark_owners
                .get(entry.session_id.as_str())
                .is_some_and(|owner| *owner != node_id.as_str())
        {
            continue;
        }
        let lifecycle_metadata = remote_lifecycles
            .as_ref()
            .and_then(|lifecycles| lifecycles.get(&entry.session_id))
            .cloned();
        if live && !bookmark_owners.contains_key(entry.session_id.as_str()) {
            agent.remote_state().listed_session_owners.insert(
                entry.session_id.clone(),
                crate::attachments::ListedSessionOwner {
                    node_id: node_id.clone(),
                    cwd: entry.cwd.clone(),
                    title: entry.title.clone(),
                },
            );
        }
        let mut info = SessionInfo::new(
            SessionId::from(entry.session_id),
            entry.cwd.map(PathBuf::from).unwrap_or_default(),
        );
        info.title = entry.title;
        info.updated_at =
            time::OffsetDateTime::from_unix_timestamp(entry.updated_at.unwrap_or(entry.created_at))
                .ok()
                .and_then(|ts| ts.format(&Rfc3339).ok());
        let mut meta = Meta::new();
        meta.insert("location".into(), serde_json::json!("remote"));
        meta.insert("nodeId".into(), serde_json::json!(node_id));
        meta.insert("nodeLabel".into(), serde_json::json!(entry.peer_label));
        meta.insert("profileId".into(), serde_json::json!(entry.profile_id));
        meta.insert(
            "profileLabel".into(),
            serde_json::json!(entry.profile_label),
        );
        meta.insert(
            "connectionState".into(),
            serde_json::json!(if live { "available" } else { "disconnected" }),
        );
        if let Some(parent) = entry.parent_session_id {
            meta.insert("parentSessionId".into(), serde_json::json!(parent));
        }
        if let Some(origin) = entry.fork_origin {
            meta.insert("forkOrigin".into(), serde_json::json!(origin));
        }
        if let Some(lifecycle) = lifecycle_metadata.as_ref() {
            insert_acp_lifecycle_meta(&mut meta, lifecycle);
        }
        info.meta = Some(meta);
        sessions.push(info);
    }
    // ACP does not expose total_count. Counting remote matches exactly
    // would require the full-history traversal this pagination avoids.
    Ok(AcpSessionListPage {
        total_count: sessions.len() as u64,
        sessions,
        next_cursor,
    })
}

/// Read a deterministic, deduplicated QueryMT opt-in; absent IDs keep listing local-only.
fn acp_remote_node_ids(meta: Option<&Meta>) -> Vec<String> {
    let mut ids: Vec<String> = meta
        .and_then(|meta| meta.get("remoteNodeIds"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Reject oversized pages and continuations that cannot make forward progress.
fn validate_acp_remote_page(
    response: &crate::ListRemoteSessionsResponse,
    offset: u32,
    limit: u32,
) -> std::result::Result<(), AcpSessionListError> {
    if response.sessions.len() > limit as usize {
        return Err(anyhow!("Remote session page exceeds requested limit").into());
    }
    if let Some(next) = response.next_offset {
        let expected = offset.checked_add(response.sessions.len() as u32);
        if response.sessions.is_empty() || next <= offset || Some(next) != expected {
            return Err(anyhow!("Remote session page has a non-progressing continuation").into());
        }
    }
    Ok(())
}

/// Decode an ACP cursor whose offset is in the owner's unfiltered session list.
fn parse_acp_remote_cursor(
    cursor: &str,
) -> std::result::Result<AcpRemoteCursor, AcpSessionListError> {
    let mut parts = cursor.split(':');
    match (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        (Some("remote"), Some(node), Some(offset), source, None) => {
            let source = match source {
                None => None,
                Some("live") => Some(AcpRemoteSource::Live),
                Some("bookmarks") => Some(AcpRemoteSource::Bookmarks),
                _ => return Err(AcpSessionListError::InvalidCursor),
            };
            Ok(AcpRemoteCursor {
                node: node
                    .parse()
                    .map_err(|_| AcpSessionListError::InvalidCursor)?,
                offset: offset
                    .parse()
                    .map_err(|_| AcpSessionListError::InvalidCursor)?,
                source,
            })
        }
        _ => Err(AcpSessionListError::InvalidCursor),
    }
}

fn push_group_session(groups: &mut Vec<SessionGroup>, group_cwd: String, summary: SessionSummary) {
    if let Some(existing) = groups
        .iter_mut()
        .find(|g| g.cwd.as_deref() == Some(group_cwd.as_str()))
    {
        if !existing
            .sessions
            .iter()
            .any(|session| session.session_id == summary.session_id)
        {
            existing.sessions.push(summary);
        }
        return;
    }

    groups.push(SessionGroup {
        cwd: Some(group_cwd),
        sessions: vec![summary],
        latest_activity: None,
        total_count: None,
        next_cursor: None,
    });
}

/// The sessions of other nodes the runtime knows from attachments and
/// bookmarks, added to `groups`.
pub(crate) async fn merge_remote_bookmarks(
    runtime: &AgentRuntime,
    session_store: &Arc<dyn SessionStore>,
    groups: &mut Vec<SessionGroup>,
) {
    let bookmarks = match session_store.list_remote_session_bookmarks().await {
        Ok(bookmarks) => bookmarks,
        Err(err) => {
            log::warn!("Failed to load remote session bookmarks: {}", err);
            return;
        }
    };
    // Delegated remote sessions are bookmarked and attached, but they
    // are not user sessions.
    let (delegated, bookmarks): (Vec<_>, Vec<_>) = bookmarks
        .into_iter()
        .partition(|bookmark| bookmark.fork_origin == Some(ForkOrigin::Delegation));
    let delegated: std::collections::HashSet<String> = delegated
        .into_iter()
        .map(|bookmark| bookmark.session_id)
        .collect();

    let bookmark_titles: std::collections::HashMap<String, String> = bookmarks
        .iter()
        .filter_map(|bookmark| {
            bookmark
                .title
                .clone()
                .map(|title| (bookmark.session_id.clone(), title))
        })
        .collect();

    let remote = {
        let registry = runtime.registry.lock().await;
        registry.remote_sessions()
    };
    if !remote.is_empty() {
        let cwds: std::collections::HashMap<String, String> = {
            let sessions = match session_store.list_sessions().await {
                Ok(sessions) => sessions,
                Err(err) => {
                    log::warn!(
                        "Failed to load session metadata for remote bookmarks: {}",
                        err
                    );
                    Vec::new()
                }
            };
            sessions
                .into_iter()
                .filter_map(|session| {
                    session
                        .cwd
                        .map(|cwd| (session.public_id, cwd.display().to_string()))
                })
                .collect()
        };
        for (session_id, peer_label, remote_node_id) in remote {
            if delegated.contains(&session_id) {
                continue;
            }
            let summary = SessionSummary {
                session_id: session_id.clone(),
                name: bookmark_titles.get(&session_id).cloned(),
                cwd: cwds.get(&session_id).cloned(),
                title: bookmark_titles.get(&session_id).cloned(),
                created_at: None,
                updated_at: None,
                parent_session_id: None,
                fork_origin: None,
                session_kind: None,
                has_children: false,
                fork_count: 0,
                node: Some(peer_label.clone()),
                node_id: remote_node_id,
                attached: Some(true),
                connection_state: Some(RemoteSessionConnectionState::Connected),
                runtime_state: None,
                workspace: None,
            };
            push_group_session(groups, format!("remote::{}", peer_label), summary);
        }
    }

    if !bookmarks.is_empty() {
        let registry_ids: std::collections::HashSet<String> = {
            let registry = runtime.registry.lock().await;
            registry.session_ids().into_iter().collect()
        };

        for bookmark in bookmarks {
            if registry_ids.contains(&bookmark.session_id) {
                continue;
            }
            // Connecting while an open/recovery attempt is in flight
            // for this session (single-flight gate entry present).
            let connecting = runtime.remote_connect_in_flight(&bookmark.session_id);
            let summary = SessionSummary {
                session_id: bookmark.session_id,
                name: bookmark.title.clone(),
                cwd: bookmark.cwd,
                title: bookmark.title,
                created_at: None,
                updated_at: None,
                parent_session_id: None,
                fork_origin: None,
                session_kind: None,
                has_children: false,
                fork_count: 0,
                node: Some(bookmark.peer_label.clone()),
                node_id: Some(bookmark.node_id),
                attached: Some(false),
                connection_state: Some(if connecting {
                    RemoteSessionConnectionState::Connecting
                } else {
                    RemoteSessionConnectionState::Disconnected
                }),
                runtime_state: Some("stopped".to_string()),
                workspace: None,
            };
            push_group_session(groups, format!("remote::{}", bookmark.peer_label), summary);
        }
    }
}

async fn list_remote_sessions_for_node(
    agent: &AgentRuntime,
    node_id: String,
) -> Option<Vec<crate::RemoteSessionSnapshot>> {
    let nm_ref = agent.find_node_manager(&node_id).await.ok()?;
    agent
        .list_remote_sessions(&nm_ref, None, None)
        .await
        .ok()
        .map(|response| response.sessions)
}

/// The sessions the connected nodes list now, added to `groups`.
pub(crate) async fn merge_remote_live(runtime: &AgentRuntime, groups: &mut Vec<SessionGroup>) {
    if runtime.mesh().is_none() {
        return;
    }

    let attached_sessions: std::collections::HashSet<String> = {
        let registry = runtime.registry.lock().await;
        registry
            .remote_sessions()
            .into_iter()
            .map(|(id, _, _)| id)
            .collect()
    };

    let node_infos = runtime.list_remote_nodes().await;
    let node_id_by_label: std::collections::HashMap<String, String> = node_infos
        .into_iter()
        .map(|n| (n.hostname, n.node_id.to_string()))
        .collect();

    if node_id_by_label.is_empty() {
        return;
    }

    let peer_futures: Vec<_> = node_id_by_label
        .iter()
        .map(|(peer_label, node_id_str)| {
            let peer_label = peer_label.clone();
            let node_id_str = node_id_str.clone();
            let agent = runtime;
            async move {
                let sessions = list_remote_sessions_for_node(agent, node_id_str.clone()).await?;
                Some((peer_label, node_id_str, sessions))
            }
        })
        .collect();

    let peer_results = futures_util::future::join_all(peer_futures).await;
    for result in peer_results.into_iter().flatten() {
        let (peer_label, node_id_str, sessions) = result;
        for session_info in sessions {
            if attached_sessions.contains(&session_info.session_id)
                || session_info.fork_origin.as_deref() == Some("delegation")
            {
                continue;
            }
            let summary = SessionSummary {
                session_id: session_info.session_id,
                name: session_info.title.clone(),
                cwd: session_info.cwd,
                title: session_info.title,
                created_at: None,
                updated_at: None,
                parent_session_id: None,
                fork_origin: None,
                session_kind: None,
                has_children: false,
                fork_count: 0,
                node: Some(peer_label.clone()),
                node_id: Some(node_id_str.clone()),
                attached: Some(false),
                connection_state: Some(RemoteSessionConnectionState::Disconnected),
                runtime_state: session_info.runtime_state,
                workspace: None,
            };
            push_group_session(groups, format!("remote::{}", peer_label), summary);
        }
    }
}

#[cfg(test)]
mod remote_page_tests {
    use super::*;
    use crate::{ListRemoteSessionsResponse, RemoteSessionSnapshot};

    fn response(count: usize, next_offset: Option<u32>) -> ListRemoteSessionsResponse {
        ListRemoteSessionsResponse {
            sessions: (0..count)
                .map(|index| RemoteSessionSnapshot {
                    session_id: format!("remote-{index}"),
                    actor_id: 0,
                    cwd: None,
                    created_at: 0,
                    updated_at: None,
                    title: None,
                    profile_id: None,
                    profile_label: None,
                    peer_label: "owner".into(),
                    runtime_state: None,
                    parent_session_id: None,
                    fork_origin: None,
                })
                .collect(),
            next_offset,
            total_count: 100,
        }
    }

    #[test]
    fn remote_cursor_offsets_are_scoped_to_their_list_source() {
        let live = parse_acp_remote_cursor("remote:2:30:live").expect("live cursor");
        assert_eq!(live.node, 2);
        assert_eq!(live.offset_for(AcpRemoteSource::Live), 30);
        assert_eq!(live.offset_for(AcpRemoteSource::Bookmarks), 0);
        let bookmarks = parse_acp_remote_cursor("remote:2:10:bookmarks").expect("bookmark cursor");
        assert_eq!(bookmarks.offset_for(AcpRemoteSource::Live), 0);
        assert_eq!(bookmarks.offset_for(AcpRemoteSource::Bookmarks), 10);
        let legacy = parse_acp_remote_cursor("remote:2:10").expect("legacy cursor");
        assert_eq!(legacy.offset_for(AcpRemoteSource::Live), 0);
        assert_eq!(legacy.offset_for(AcpRemoteSource::Bookmarks), 0);
        for invalid in [
            "remote:2:10:unknown",
            "remote:2:10:live:extra",
            "remote:2:4294967296:live",
        ] {
            assert!(parse_acp_remote_cursor(invalid).is_err());
        }
    }

    #[test]
    fn owner_pages_are_bounded_and_continuations_are_strictly_monotonic() {
        assert!(validate_acp_remote_page(&response(10, Some(20)), 10, 10).is_ok());
        assert!(validate_acp_remote_page(&response(5, None), 20, 10).is_ok());
        assert!(validate_acp_remote_page(&response(0, None), 100, 10).is_ok());
        for (count, offset, next) in [
            (11, 0, Some(11)),
            (10, 10, Some(10)),
            (10, 20, Some(10)),
            (0, 0, Some(1)),
            (10, 0, Some(1000)),
            (1, u32::MAX, Some(0)),
        ] {
            assert!(validate_acp_remote_page(&response(count, next), offset, 10).is_err());
        }
    }

    fn summary(session_id: &str, node_id: &str) -> SessionSummary {
        SessionSummary {
            session_id: session_id.to_string(),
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
            node: None,
            node_id: Some(node_id.to_string()),
            attached: None,
            connection_state: None,
            runtime_state: None,
            workspace: None,
        }
    }

    fn lifecycle(session_id: &str, resolved: bool) -> SessionLifecycle {
        SessionLifecycle {
            session_id: session_id.to_string(),
            resolved,
            archived: false,
            resolved_at: resolved.then(|| "2026-01-01T00:00:00Z".to_string()),
            archived_at: None,
        }
    }

    #[tokio::test]
    async fn lifecycle_enrichment_discovers_each_node_once_and_fetches_session_states() {
        use std::sync::{Arc, Mutex};

        let find_calls = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let fetch_calls = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let summaries = vec![
            summary("a-open", "node-a"),
            summary("a-resolved", "node-a"),
            summary("b-open", "node-b"),
        ];
        let lifecycles = load_remote_lifecycles_for_summaries(
            &summaries,
            {
                let calls = Arc::clone(&find_calls);
                move |node_id: String| {
                    let calls = Arc::clone(&calls);
                    async move {
                        *calls.lock().unwrap().entry(node_id.clone()).or_default() += 1;
                        Some(node_id)
                    }
                }
            },
            {
                let calls = Arc::clone(&fetch_calls);
                move |_manager: String, session_id: String| {
                    let calls = Arc::clone(&calls);
                    async move {
                        *calls.lock().unwrap().entry(session_id.clone()).or_default() += 1;
                        Some(lifecycle(&session_id, session_id == "a-resolved"))
                    }
                }
            },
        )
        .await;

        assert_eq!(
            find_calls.lock().unwrap().clone(),
            HashMap::from([("node-a".to_string(), 1), ("node-b".to_string(), 1)])
        );
        assert_eq!(
            fetch_calls.lock().unwrap().clone(),
            HashMap::from([
                ("a-open".to_string(), 1),
                ("a-resolved".to_string(), 1),
                ("b-open".to_string(), 1),
            ])
        );
        assert_eq!(
            lifecycles.get("a-open"),
            Some(&Some(lifecycle("a-open", false)))
        );
        assert_eq!(
            lifecycles.get("a-resolved"),
            Some(&Some(lifecycle("a-resolved", true)))
        );
        assert_eq!(
            lifecycles.get("b-open"),
            Some(&Some(lifecycle("b-open", false)))
        );
    }

    #[tokio::test]
    async fn lifecycle_enrichment_processes_rows_beyond_node_and_session_windows() {
        use std::sync::{Arc, Mutex};

        let find_calls = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let fetch_calls = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let mut summaries = (0..8)
            .map(|node| summary(&format!("node-session-{node}"), &format!("node-{node:02}")))
            .collect::<Vec<_>>();
        summaries
            .extend((0..101).map(|session| summary(&format!("session-{session:03}"), "node-08")));

        let lifecycles = load_remote_lifecycles_for_summaries(
            &summaries,
            {
                let calls = Arc::clone(&find_calls);
                move |node_id: String| {
                    let calls = Arc::clone(&calls);
                    async move {
                        *calls.lock().unwrap().entry(node_id).or_default() += 1;
                        Some("healthy-owner".to_string())
                    }
                }
            },
            {
                let calls = Arc::clone(&fetch_calls);
                move |manager: String, session_id: String| {
                    let calls = Arc::clone(&calls);
                    async move {
                        assert_eq!(manager, "healthy-owner");
                        *calls.lock().unwrap().entry(session_id.clone()).or_default() += 1;
                        Some(lifecycle(&session_id, session_id == "session-100"))
                    }
                }
            },
        )
        .await;

        let find_calls = find_calls.lock().unwrap();
        assert_eq!(find_calls.len(), 9);
        assert!(find_calls.values().all(|count| *count == 1));
        let fetch_calls = fetch_calls.lock().unwrap();
        assert_eq!(fetch_calls.len(), 109);
        assert!(fetch_calls.values().all(|count| *count == 1));
        for summary in &summaries {
            let resolved = summary.session_id == "session-100";
            assert_eq!(
                lifecycles.get(&summary.session_id),
                Some(&Some(lifecycle(&summary.session_id, resolved)))
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn lifecycle_enrichment_fetches_100_healthy_sessions_within_shared_deadline() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let find_calls = Arc::new(AtomicUsize::new(0));
        let fetch_calls = Arc::new(AtomicUsize::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let summaries = (0..100)
            .map(|index| summary(&format!("session-{index:03}"), "healthy-owner"))
            .collect::<Vec<_>>();
        let lifecycles = load_remote_lifecycles_for_summaries(
            &summaries,
            {
                let find_calls = Arc::clone(&find_calls);
                move |_node_id: String| {
                    let find_calls = Arc::clone(&find_calls);
                    async move {
                        find_calls.fetch_add(1, Ordering::SeqCst);
                        Some("healthy-owner".to_string())
                    }
                }
            },
            {
                let fetch_calls = Arc::clone(&fetch_calls);
                let in_flight = Arc::clone(&in_flight);
                let max_in_flight = Arc::clone(&max_in_flight);
                move |manager: String, session_id: String| {
                    let fetch_calls = Arc::clone(&fetch_calls);
                    let in_flight = Arc::clone(&in_flight);
                    let max_in_flight = Arc::clone(&max_in_flight);
                    async move {
                        assert_eq!(manager, "healthy-owner");
                        fetch_calls.fetch_add(1, Ordering::SeqCst);
                        let active = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        max_in_flight.fetch_max(active, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                        let index = session_id
                            .strip_prefix("session-")
                            .unwrap()
                            .parse::<usize>()
                            .unwrap();
                        Some(lifecycle(&session_id, index % 2 == 0))
                    }
                }
            },
        )
        .await;

        let completed_count = lifecycles.values().filter(|state| state.is_some()).count();
        assert_eq!(
            completed_count,
            summaries.len(),
            "all healthy lifecycle lookups should fit within the shared node deadline"
        );
        for (index, summary) in summaries.iter().enumerate() {
            assert_eq!(
                lifecycles.get(&summary.session_id),
                Some(&Some(lifecycle(&summary.session_id, index % 2 == 0)))
            );
        }
        assert_eq!(find_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fetch_calls.load(Ordering::SeqCst), summaries.len());
        assert!(max_in_flight.load(Ordering::SeqCst) > 1);
        assert!(max_in_flight.load(Ordering::SeqCst) <= REMOTE_LIFECYCLE_CONCURRENCY);
    }

    #[tokio::test(start_paused = true)]
    #[expect(
        clippy::excessive_nesting,
        reason = "baseline debt; split, do not copy"
    )]
    async fn lifecycle_enrichment_keeps_completed_states_and_bounds_offline_or_slow_nodes() {
        use std::sync::{Arc, Mutex};

        let fetch_calls = Arc::new(Mutex::new(Vec::new()));
        let summaries = vec![
            summary("offline-a", "node-offline"),
            summary("offline-b", "node-offline"),
            summary("known", "node-slow"),
            summary("slow", "node-slow"),
            summary("after-timeout", "node-slow"),
        ];
        let lifecycles = load_remote_lifecycles_for_summaries(
            &summaries,
            |node_id: String| async move {
                if node_id == "node-offline" {
                    None
                } else {
                    Some(node_id)
                }
            },
            {
                let calls = Arc::clone(&fetch_calls);
                move |_manager: String, session_id: String| {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls.lock().unwrap().push(session_id.clone());
                        if session_id == "slow" {
                            tokio::time::sleep(Duration::from_secs(10)).await;
                        }
                        Some(lifecycle(&session_id, true))
                    }
                }
            },
        )
        .await;

        assert_eq!(lifecycles.get("offline-a"), Some(&None));
        assert_eq!(lifecycles.get("offline-b"), Some(&None));
        assert_eq!(
            lifecycles.get("known"),
            Some(&Some(lifecycle("known", true)))
        );
        assert_eq!(lifecycles.get("slow"), Some(&None));
        assert_eq!(
            lifecycles.get("after-timeout"),
            Some(&Some(lifecycle("after-timeout", true)))
        );
        let fetch_calls = fetch_calls.lock().unwrap();
        assert_eq!(fetch_calls.len(), 3);
        assert_eq!(
            fetch_calls
                .iter()
                .cloned()
                .collect::<std::collections::HashSet<_>>(),
            std::collections::HashSet::from([
                "known".to_string(),
                "slow".to_string(),
                "after-timeout".to_string(),
            ])
        );
    }
}
