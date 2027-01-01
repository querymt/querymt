use super::*;

impl AgentsStore {
    /// Pin or unpin a session (`_querymt/session/setPinned`), optimistically.
    pub fn set_pinned(
        &mut self,
        agent_id: &str,
        session_id: &str,
        pinned: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.runtime.get_mut(agent_id) else {
            return;
        };
        let Some(rpc) = rt.connection.rpc.clone() else {
            return;
        };
        for s in rt.sessions_mut(session_id) {
            s.pinned = pinned;
        }
        rt.begin_session_action(session_id);
        self.invalidate_reference_glance(&SessionKey::new(agent_id, session_id));
        cx.notify();
        let (agent_id, session_id) = (agent_id.to_string(), session_id.to_string());
        cx.spawn(async move |this, cx| {
            let result = rpc
                .request(
                    "_querymt/session/setPinned",
                    json!({ "session_id": session_id, "pinned": pinned }),
                )
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.runtime.get_mut(&agent_id) else {
                    return;
                };
                let error = result.err().map(|err| {
                    for sess in rt.sessions_mut(&session_id) {
                        sess.pinned = !pinned;
                    }
                    let verb = if pinned { "pin" } else { "unpin" };
                    format!("Could not {verb} the session: {err}")
                });
                rt.end_session_action(&session_id, error);
                cx.notify();
            });
        })
        .detach();
    }

    /// Record an opened root session for the Sessions page's Recent group
    /// (desktop `rememberRecentSession`): forks, delegates and other children
    /// are never recorded.
    pub(super) fn remember_recent_session(&mut self, agent_id: &str, session_id: &str) {
        const LIMIT: usize = 50;
        let root = self
            .session_summary(agent_id, session_id)
            .is_some_and(|s| s.root && s.fork_origin.is_none());
        let entry = (agent_id.to_string(), session_id.to_string());
        if !root || self.prefs.recent_sessions.first() == Some(&entry) {
            return;
        }
        let recent = &mut self.prefs.recent_sessions;
        recent.retain(|e| e != &entry);
        recent.insert(0, entry);
        recent.truncate(LIMIT);
        self.save();
    }

    /// Delete a session and its history (`session/delete`). Only offered when
    /// `initialize` advertised `sessionCapabilities.delete`.
    pub fn delete_session(&mut self, agent_id: &str, session_id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(agent_id) else {
            return;
        };
        let Some(rpc) = rt
            .connection
            .rpc
            .clone()
            .filter(|_| rt.catalog.can_delete_sessions)
        else {
            return;
        };
        rt.begin_session_action(session_id);
        cx.notify();
        let (agent_id, session_id) = (agent_id.to_string(), session_id.to_string());
        cx.spawn(async move |this, cx| {
            let result = rpc
                .request("session/delete", json!({ "sessionId": session_id }))
                .await;
            let _ = this.update(cx, |s, cx| {
                if result.is_ok() {
                    let before = s.prefs.recent_sessions.len();
                    s.prefs
                        .recent_sessions
                        .retain(|(a, id)| a != &agent_id || id != &session_id);
                    if s.prefs.recent_sessions.len() != before {
                        s.save();
                    }
                    let key = SessionKey::new(&agent_id, &session_id);
                    s.retire_btw(&key, cx);
                    s.forget_quotes(&key);
                    s.forget_draft(&key);
                }
                let Some(rt) = s.runtime.get_mut(&agent_id) else {
                    return;
                };
                match result {
                    Ok(_) => {
                        rt.end_session_action(&session_id, None);
                        rt.catalog.sessions.retain(|x| x.id != session_id);
                        let id = session_id.to_ascii_lowercase();
                        rt.delegate_references.sessions.remove(&id);
                        rt.delegate_references.glances.remove(&id);
                        rt.delegate_references.glance_revisions.remove(&id);
                        rt.delegate_references.wanted.remove(&id);
                        rt.delegate_references.deleted.insert(id);
                        rt.catalog.children.remove(&session_id);
                        for list in rt.catalog.children.values_mut() {
                            list.sessions.retain(|x| x.id != session_id);
                        }
                        cx.emit(StoreEvent::Deleted(SessionKey::new(&agent_id, &session_id)));
                    }
                    Err(err) => rt.end_session_action(
                        &session_id,
                        Some(format!("Could not delete the session: {err}")),
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Direct children of a session (forks and worktree children; the agent
    /// leaves delegates out), via `session/list` with the `children` scope.
    pub fn load_children(&mut self, agent_id: &str, parent_id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(agent_id) else {
            return;
        };
        let Some(rpc) = rt.connection.rpc.clone().filter(|_| rt.is_connected()) else {
            return;
        };
        let list = rt
            .catalog
            .children
            .entry(parent_id.to_string())
            .or_default();
        if list.loading {
            return;
        }
        list.loading = true;
        list.error = None;
        cx.notify();
        let (generation, agent_id, parent_id) = (
            rt.connection.generation,
            agent_id.to_string(),
            parent_id.to_string(),
        );
        let task = cx.spawn(async move |this, cx| {
            let meta =
                json!({ "session_scope": "children", "querymt": { "parentSessionId": parent_id } });
            let result = titles::read_catalog(&this, &agent_id, generation, cx, || {
                fetch_session_pages(&rpc, &agent_id, Some(meta.clone()), CHILD_PAGES)
            })
            .await;
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.live(&agent_id, generation) else {
                    return;
                };
                let list = rt.catalog.children.entry(parent_id.clone()).or_default();
                list.loading = false;
                match result {
                    Ok(mut children) => {
                        children.retain(|c| {
                            c.parent.as_deref() == Some(parent_id.as_str())
                                && c.fork_origin.as_deref() != Some("delegation")
                        });
                        children.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                        list.sessions = children;
                        list.loaded = true;
                    }
                    Err(err) => list.error = Some(format!("Could not load child sessions: {err}")),
                }
                cx.notify();
            });
        });
        rt.connection.tasks.push(task);
        rt.connection.tasks.retain(|t| !t.is_ready());
    }

    /// Resolve / archive flags (`_querymt/session/setLifecycle`), optimistically.
    pub fn set_lifecycle(
        &mut self,
        agent_id: &str,
        session_id: &str,
        resolved: Option<bool>,
        archived: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.runtime.get_mut(agent_id) else {
            return;
        };
        let Some(rpc) = rt.connection.rpc.clone() else {
            return;
        };
        // Previous state of every loaded copy, restored if the agent refuses.
        let mut previous = None;
        for s in rt.sessions_mut(session_id) {
            previous.get_or_insert((s.resolved, s.archived, s.lifecycle_known));
            if let Some(r) = resolved {
                s.resolved = r;
            }
            if let Some(a) = archived {
                s.archived = a;
            }
            s.open = !s.resolved && !s.archived;
            s.lifecycle_known = true;
        }
        rt.begin_session_action(session_id);
        cx.notify();
        let mut params = json!({ "session_id": session_id });
        if let Some(r) = resolved {
            params["resolved"] = json!(r);
        }
        if let Some(a) = archived {
            params["archived"] = json!(a);
        }
        let (agent_id, session_id) = (agent_id.to_string(), session_id.to_string());
        cx.spawn(async move |this, cx| {
            let result = rpc.request("_querymt/session/setLifecycle", params).await;
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.runtime.get_mut(&agent_id) else {
                    return;
                };
                match result {
                    Err(err) => {
                        if let Some((r, a, known)) = previous {
                            for sess in rt.sessions_mut(&session_id) {
                                (sess.resolved, sess.archived, sess.lifecycle_known) =
                                    (r, a, known);
                                sess.open = !r && !a;
                            }
                        }
                        rt.end_session_action(
                            &session_id,
                            Some(format!("Could not update the session: {err}")),
                        );
                    }
                    Ok(_) => {
                        rt.end_session_action(&session_id, None);
                        s.schedule_sessions_refresh(&agent_id, Duration::from_millis(200), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The listed session `session_id`: in the root catalog, else in an
    /// expanded parent's children (worktree children and forks only show
    /// up there).
    pub fn session_summary(&self, agent_id: &str, session_id: &str) -> Option<&SessionSummary> {
        let rt = self.runtime.get(agent_id)?;
        rt.catalog
            .sessions
            .iter()
            .chain(rt.catalog.children.values().flat_map(|c| c.sessions.iter()))
            .find(|s| s.id == session_id)
    }

    /// The name of the machine that runs a session of `owner`: the peer's name,
    /// else the one the agent sent with the session, else the short peer ID.
    /// For a host without a name the agent also sends the peer ID.
    pub fn machine_name(&self, agent_id: &str, owner: &RemoteOwner) -> String {
        let short = crate::util::short_peer(&owner.node_id);
        let peer = self
            .runtime(agent_id)
            .map(|rt| rt.peer_name(&owner.node_id));
        [peer, owner.label.clone()]
            .into_iter()
            .flatten()
            .find(|name| {
                crate::util::known_name(name).is_some() && *name != owner.node_id && *name != short
            })
            .unwrap_or(short)
    }

    /// Debounced `session/list` refresh after runtime notifications.
    pub(super) fn schedule_sessions_refresh(
        &mut self,
        id: &str,
        delay: Duration,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        let Some(rpc) = rt.connection.rpc.clone() else {
            return;
        };
        if rt.catalog.refresh_scheduled {
            return;
        }
        rt.catalog.refresh_scheduled = true;
        let has_forks = rt.connection.capabilities.is_some();
        let (generation, id) = (rt.connection.generation, id.to_string());
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            // The first page holds everything that changed recently; merge it in.
            let remote_nodes = this
                .read_with(cx, |s, _| s.prefs.remote_node_ids())
                .unwrap_or_default();
            let scope = root_scope(&remote_nodes);
            let sessions = titles::read_catalog(&this, &id, generation, cx, || {
                fetch_session_page(&rpc, &id, Some(&scope), None)
            })
            .await
            .map(|(page, _)| page);
            // Forks of any lifecycle, so one closed elsewhere is known as such.
            let forks = if has_forks && sessions.is_ok() {
                let scope = json!({ "session_scope": "forks" });
                titles::read_catalog(&this, &id, generation, cx, || {
                    fetch_session_page(&rpc, &id, Some(&scope), None)
                })
                .await
                .map_or_else(|_| Vec::new(), |(page, _)| page)
            } else {
                Vec::new()
            };
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.live(&id, generation) else {
                    return;
                };
                rt.catalog.refresh_scheduled = false;
                match sessions {
                    Ok(mut fresh) => {
                        fresh.extend(forks.into_iter().filter(|s| !s.root && s.users_own()));
                        merge_sessions(rt, fresh);
                        rt.catalog.sessions_loaded = true;
                        rt.catalog.sessions_error = None;
                    }
                    Err(err) => rt.catalog.sessions_error = Some(err),
                }
                cx.notify();
            });
        });
        rt.connection.tasks.push(task);
        rt.connection.tasks.retain(|t| !t.is_ready());
    }
}

/// Safety cap on `session/list` pages for the full catalog (250 per page):
/// the whole history is loaded so tab counts and search are complete.
pub(super) const CATALOG_PAGES: usize = 200;

/// Children pages of one parent (10 per page).
pub(super) const CHILD_PAGES: usize = 50;

/// `session/list` scope of the catalog: root sessions only, as the desktop
/// app lists (`DEFAULT_SESSION_LIST_SCOPE`). The Sessions page loads forks
/// per parent; the open ones are listed for the sidebar ([`open_forks_scope`]).
pub(super) fn root_scope(remote_nodes: &[String]) -> Value {
    let mut meta = json!({ "session_scope": "root" });
    // Mesh peers whose sessions are listed too (desktop `remoteNodeIds`).
    if !remote_nodes.is_empty() {
        meta["remoteNodeIds"] = json!(remote_nodes);
    }
    meta
}

/// `session/list` scope of the open forks and worktree sessions of this
/// machine, or of the mesh peer `node`, whoever their parents are.
pub(super) fn open_forks_scope(node: Option<&str>) -> Value {
    let mut meta = json!({
        "session_scope": "forks",
        "querymt": { "sessionFilters": { "resolution": "open", "archive": "excluded" } }
    });
    if let Some(node) = node {
        meta["remoteNodeIds"] = json!([node]);
        meta["querymt"]["sessionSource"] = json!("remote");
    }
    meta
}

/// Merge listed sessions into `rt`, newest first; listed entries replace
/// the known ones of the same id.
pub(super) fn merge_sessions(rt: &mut AgentRuntime, listed: Vec<SessionSummary>) {
    // The agent picks these ids: a randomized hasher, not `FastSet`.
    let ids: std::collections::HashSet<String> = listed.iter().map(|s| s.id.clone()).collect();
    let mut merged = listed;
    merged.extend(
        rt.catalog
            .sessions
            .drain(..)
            .filter(|s| !ids.contains(&s.id)),
    );
    // Two runs that are each newest first already: the stable sort merges
    // them in one pass instead of sorting the catalog again per page.
    merged.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    rt.catalog.sessions = merged;
}

/// Follow `session/list` cursors up to `max_pages`, with optional `_meta`.
pub(super) async fn fetch_session_pages(
    rpc: &RpcClient,
    agent_id: &str,
    meta: Option<Value>,
    max_pages: usize,
) -> Result<Vec<SessionSummary>, String> {
    let mut sessions = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..max_pages {
        let (page, next) =
            fetch_session_page(rpc, agent_id, meta.as_ref(), cursor.as_deref()).await?;
        sessions.extend(page);
        // A repeated cursor would loop forever; stop instead.
        if next.is_none() || next == cursor {
            break;
        }
        cursor = next;
    }
    Ok(sessions)
}

/// One `session/list` page and the cursor of the next, if any.
pub(super) async fn fetch_session_page(
    rpc: &RpcClient,
    agent_id: &str,
    meta: Option<&Value>,
    cursor: Option<&str>,
) -> Result<(Vec<SessionSummary>, Option<String>), String> {
    let mut params = match cursor {
        Some(c) => json!({ "cursor": c }),
        None => json!({}),
    };
    if let Some(meta) = meta {
        params["_meta"] = meta.clone();
    }
    let page = rpc
        .request("session/list", params)
        .instrument(tracing::info_span!(
            "sessions.page",
            page.cursor = cursor.is_some()
        ))
        .await?;
    let sessions = page
        .get("sessions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|s| SessionSummary::from_list_entry(agent_id, s))
        .filter(|s| !s.id.is_empty())
        .collect();
    let next = page
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .map(str::to_owned);
    Ok((sessions, next))
}
