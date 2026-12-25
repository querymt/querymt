use super::*;

impl AgentsStore {
    /// Only listed sessions count. Prefer the owning connection of the transcript;
    /// if more than one other connection knows the ID, do not guess.
    pub(crate) fn session_reference(&self, agent: &str, id: &str) -> Option<&SessionSummary> {
        let id = id.to_ascii_lowercase();
        if self
            .runtime
            .get(agent)
            .is_some_and(|rt| rt.delegate_references.ambiguous.contains(&id))
        {
            return None;
        }
        self.runtime
            .get(agent)
            .and_then(|rt| self.reference_on(rt, &id))
            .or_else(|| {
                let mut others = self.runtime.iter().filter_map(|(key, rt)| {
                    if key == agent {
                        None
                    } else {
                        self.reference_on(rt, &id)
                    }
                });
                let first = others.next()?;
                others.next().is_none().then_some(first)
            })
    }

    fn reference_on<'a>(&self, rt: &'a AgentRuntime, id: &str) -> Option<&'a SessionSummary> {
        if !rt.is_connected()
            || rt.delegate_references.deleted.contains(id)
            || rt.delegate_references.ambiguous.contains(id)
        {
            return None;
        }
        let mut listed = rt
            .catalog
            .sessions
            .iter()
            .chain(rt.catalog.children.values().flat_map(|list| &list.sessions))
            .filter(|s| s.id.eq_ignore_ascii_case(id));
        let first = listed.next();
        if let Some(first) = first {
            if listed.any(|other| {
                other.remote.as_ref().map(|r| &r.node_id)
                    != first.remote.as_ref().map(|r| &r.node_id)
            }) {
                return None;
            }
            return Some(first);
        }
        rt.delegate_references.sessions.get(id)
    }

    pub(crate) fn wants_delegate_references(&self, agent: &str, ids: &[String]) -> bool {
        use querymt_agent_session_core::reference::LOOKUP_METHOD;
        let Some(rt) = self.runtime.get(agent).filter(|rt| {
            rt.is_connected() && rt.connection.rpc.is_some() && rt.supports_method(LOOKUP_METHOD)
        }) else {
            return false;
        };
        let cache = &rt.delegate_references;
        ids.iter()
            .any(|id| self.reference_on(rt, id).is_none() && cache.wants(id, now_ms()))
    }

    /// Share a resumable metadata-only scan across rendered messages and panes.
    pub(crate) fn discover_delegate_references(
        &mut self,
        agent: &str,
        ids: &[String],
        cx: &mut Context<Self>,
    ) {
        use querymt_agent_session_core::reference::{LookupResponse, MAX_LOOKUP_IDS};
        if !self.wants_delegate_references(agent, ids) {
            return;
        }
        let wanted = ids
            .iter()
            .filter(|id| self.wants_delegate_references(agent, std::slice::from_ref(id)))
            .cloned()
            .collect::<Vec<_>>();
        let Some(rt) = self.runtime.get_mut(agent) else {
            return;
        };
        let Some(rpc) = rt.connection.rpc.clone() else {
            return;
        };
        if !rt.delegate_references.want(wanted) {
            return;
        }
        let (agent, generation) = (agent.to_owned(), rt.connection.generation);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
            while let Ok(Some(batch)) = this.update(cx, |store, _| {
                let rt = store.live(&agent, generation)?;
                rt.delegate_references.next_batch(MAX_LOOKUP_IDS)
            }) {
                let result = rpc
                    .request("_querymt/session/lookup", json!({"sessionIds": batch}))
                    .await
                    .ok()
                    .and_then(|value| serde_json::from_value::<LookupResponse>(value).ok());
                let _ = this.update(cx, |store, cx| {
                    let Some(rt) = store.live(&agent, generation) else {
                        return;
                    };
                    if rt
                        .delegate_references
                        .apply_lookup(&agent, &batch, result, now_ms())
                    {
                        cx.notify();
                    }
                });
            }
        });
        rt.connection.tasks.retain(|task| !task.is_ready());
        rt.connection.tasks.push(task);
    }

    /// Ask for the folder of the loaded session `key`, when neither who opened
    /// it nor its load named one.
    pub(super) fn look_up_folder(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        use querymt_agent_session_core::reference::{LOOKUP_METHOD, LookupResponse, LookupResult};
        let unknown = |view: &SessionView| view.cwd.is_empty() && view.error.is_none();
        if self.with_session(key, cx, unknown) != Some(true) {
            return;
        }
        let Some(session) = self.live_session(key) else {
            return;
        };
        let Some(rpc) = self
            .runtime(key.agent.as_str())
            .filter(|rt| rt.supports_method(LOOKUP_METHOD))
            .and_then(|rt| rt.connection.rpc.clone())
        else {
            return;
        };
        let request = rpc.request(
            "_querymt/session/lookup",
            json!({ "sessionIds": [key.session.as_str()] }),
        );
        let session = session.downgrade();
        cx.spawn(async move |_, cx| {
            let found = request
                .await
                .ok()
                .and_then(|value| serde_json::from_value::<LookupResponse>(value).ok())
                .and_then(|response| response.sessions.into_iter().next());
            let Some(LookupResult::Found { metadata, .. }) = found.map(|entry| entry.result) else {
                return;
            };
            let _ = session.update(cx, |o, cx| {
                if let Some(cwd) = metadata.cwd.filter(|_| o.view.cwd.is_empty()) {
                    o.view.cwd = cwd;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Runtime of `id` if `generation` is still the current connection.
    pub(crate) fn known_reference_pin(&self, summary: &SessionSummary) -> Option<bool> {
        // Mesh pins live on the owning node, not in the viewer's catalog.
        if summary.remote.is_some() || !self.runtime.get(&summary.agent_id)?.can_pin() {
            return None;
        }
        self.session_summary(&summary.agent_id, &summary.id)
            .map(|listed| listed.pinned)
    }

    pub(crate) fn reference_glance_stamp(&self, summary: &SessionSummary) -> Option<(u64, u64)> {
        let rt = self.runtime.get(&summary.agent_id)?;
        rt.is_connected().then(|| {
            (
                rt.connection.generation,
                rt.delegate_references
                    .glance_revisions
                    .get(&summary.id)
                    .copied()
                    .unwrap_or_default(),
            )
        })
    }

    pub(crate) fn load_reference_glance(
        &mut self,
        summary: &SessionSummary,
        cx: &mut Context<Self>,
    ) -> Option<
        futures::channel::oneshot::Receiver<
            Option<querymt_agent_session_core::reference::SessionGlance>,
        >,
    > {
        use futures::future::{Either, select};
        use querymt_agent_session_core::reference::{
            LOOKUP_METHOD, LookupResponse, LookupResult, ReferenceLocation, SessionGlance,
        };
        let rt = self.runtime.get_mut(&summary.agent_id)?;
        if !rt.is_connected() || !rt.supports_method(LOOKUP_METHOD) {
            return None;
        }
        let rpc = rt.connection.rpc.clone()?;
        let (send, receive) = futures::channel::oneshot::channel();
        let references = &mut rt.delegate_references;
        let remote = summary.remote.as_ref().map(|r| r.node_id.clone());
        let id = summary.id.clone();
        if remote.is_none()
            && let Some(glance) = references.cached_glance(&id, now_ms())
        {
            let _ = send.send(Some(glance));
            return Some(receive);
        }
        // Never join an authorization check from an earlier remote hover.
        let revision = references.begin_glance(&id)?;
        let (agent, generation) = (summary.agent_id.clone(), rt.connection.generation);
        cx.spawn(async move |store, cx| {
            let request = rpc.request(
                "_querymt/session/lookup",
                json!({"sessionIds": [&id], "includeLastTurn": true}),
            );
            let deadline = cx.background_executor().timer(Duration::from_secs(2));
            let glance = match select(Box::pin(request), Box::pin(deadline)).await {
                Either::Left((Ok(value), _)) => serde_json::from_value::<LookupResponse>(value)
                    .ok()
                    .and_then(|res| {
                        let entry = res
                            .sessions
                            .into_iter()
                            .find(|e| e.session_id.eq_ignore_ascii_case(&id))?;
                        let LookupResult::Found {
                            metadata,
                            last_turn,
                            glance_status,
                        } = entry.result
                        else {
                            return None;
                        };
                        let matches_owner = match metadata.location {
                            ReferenceLocation::Local => remote.is_none(),
                            ReferenceLocation::Remote { owner } => {
                                remote.as_deref() == Some(owner.node_id.as_str())
                            }
                        };
                        matches_owner.then_some(SessionGlance {
                            status: glance_status.map(|status| *status).unwrap_or_default(),
                            last_turn: last_turn.flatten(),
                        })
                    }),
                _ => None,
            };
            let glance = store
                .update(cx, |store, _| {
                    let rt = store.live(&agent, generation)?;
                    rt.delegate_references.finish_glance(
                        &id,
                        revision,
                        glance,
                        remote.is_none(),
                        now_ms(),
                    )
                })
                .ok()
                .flatten();
            let _ = send.send(glance);
        })
        .detach();
        Some(receive)
    }

    pub(super) fn invalidate_reference_glance(&mut self, key: &SessionKey) {
        if let Some(rt) = self.runtime.get_mut(key.agent.as_str()) {
            rt.delegate_references
                .invalidate_glance(key.session.as_str());
        }
    }
}

/// How long a local glance, or a lookup that found nothing, is trusted.
const REFERENCE_TTL_MS: f64 = 30_000.;
/// Glances kept at most.
const MAX_GLANCES: usize = 64;

/// What the app knows about sessions that a transcript names (delegations,
/// forks): what to ask the agent, what it answered, and the hover glances.
/// Plain state (design D7); the store runs the lookups.
#[derive(Default)]
pub(super) struct DelegateReferences {
    pub(super) sessions: HashMap<String, SessionSummary>,
    pub(super) wanted: std::collections::HashSet<String>,
    pub(super) deleted: std::collections::HashSet<String>,
    pub(super) ambiguous: std::collections::HashSet<String>,
    misses: HashMap<String, f64>,
    pub(super) glances:
        HashMap<String, (f64, querymt_agent_session_core::reference::SessionGlance)>,
    pub(super) glance_revisions: HashMap<String, u64>,
    glance_in_flight: std::collections::HashSet<String>,
    running: bool,
}

impl DelegateReferences {
    /// An id worth asking the agent about: not asked for already, not deleted
    /// and not a miss that is still fresh.
    pub(super) fn wants(&self, id: &str, now: f64) -> bool {
        !self.wanted.contains(id)
            && !self.deleted.contains(id)
            && self.misses.get(id).is_none_or(|until| *until <= now)
    }

    /// Queue `ids`; whether a scan has to be started (none is running).
    pub(super) fn want(&mut self, ids: Vec<String>) -> bool {
        self.wanted.extend(ids);
        if self.running {
            return false;
        }
        self.running = true;
        true
    }

    /// The next ids to ask for, or `None` (and the scan ends) when none is queued.
    pub(super) fn next_batch(&mut self, limit: usize) -> Option<Vec<String>> {
        if self.wanted.is_empty() {
            self.running = false;
            return None;
        }
        Some(self.wanted.iter().take(limit).cloned().collect())
    }

    /// Take the agent's answer for `batch`: whatever it did not answer is a
    /// miss for a while. Whether there was an answer to take.
    pub(super) fn apply_lookup(
        &mut self,
        agent: &str,
        batch: &[String],
        result: Option<querymt_agent_session_core::reference::LookupResponse>,
        now: f64,
    ) -> bool {
        use querymt_agent_session_core::reference::{LookupResult, ReferenceLocation};
        self.misses.retain(|_, until| *until > now);
        for id in batch {
            if self.wanted.remove(id) && !self.deleted.contains(id) {
                self.misses.insert(id.clone(), now + REFERENCE_TTL_MS);
            }
        }
        let Some(result) = result else { return false };
        for found in result.sessions {
            let id = found.session_id;
            if !batch.contains(&id) || self.deleted.contains(&id) {
                continue;
            }
            match found.result {
                LookupResult::Found { metadata, .. } => {
                    let remote = match metadata.location {
                        ReferenceLocation::Local => None,
                        ReferenceLocation::Remote { owner } => Some(RemoteOwner {
                            node_id: owner.node_id,
                            label: owner.label,
                            connected: false,
                        }),
                    };
                    self.sessions.insert(
                        id.clone(),
                        SessionSummary {
                            agent_id: agent.to_owned(),
                            id: id.clone(),
                            cwd: metadata.cwd.unwrap_or_default(),
                            title: metadata.title.unwrap_or_default(),
                            fork_origin: metadata.fork_origin,
                            remote,
                            ..SessionSummary::default()
                        },
                    );
                    self.ambiguous.remove(&id);
                    self.misses.remove(&id);
                }
                LookupResult::Ambiguous => {
                    self.ambiguous.insert(id);
                }
                LookupResult::NotFound => {
                    self.ambiguous.remove(&id);
                }
            }
        }
        true
    }

    /// A local glance that is still fresh.
    pub(super) fn cached_glance(
        &self,
        id: &str,
        now: f64,
    ) -> Option<querymt_agent_session_core::reference::SessionGlance> {
        let (at, glance) = self.glances.get(id)?;
        (now - at < REFERENCE_TTL_MS).then(|| glance.clone())
    }

    /// Start reading the glance of `id`: its revision, or `None` when a read
    /// is already in flight.
    pub(super) fn begin_glance(&mut self, id: &str) -> Option<u64> {
        if !self.glance_in_flight.insert(id.to_string()) {
            return None;
        }
        Some(*self.glance_revisions.entry(id.to_string()).or_default())
    }

    /// The read of `id` ended with `glance`: kept (and cached, for a local
    /// session) unless the glance was invalidated or the session deleted
    /// meanwhile.
    pub(super) fn finish_glance(
        &mut self,
        id: &str,
        revision: u64,
        glance: Option<querymt_agent_session_core::reference::SessionGlance>,
        cache_it: bool,
        now: f64,
    ) -> Option<querymt_agent_session_core::reference::SessionGlance> {
        self.glance_in_flight.remove(id);
        let glance = glance.filter(|_| {
            self.glance_revisions.get(id) == Some(&revision)
                && !self.deleted.contains(&id.to_ascii_lowercase())
        })?;
        if cache_it {
            self.glances
                .retain(|_, (at, _)| now - *at < REFERENCE_TTL_MS);
            if self.glances.len() < MAX_GLANCES {
                self.glances.insert(id.to_string(), (now, glance.clone()));
            }
        }
        Some(glance)
    }

    /// Forget the glance of `id` and make a read that is in flight stale.
    pub(super) fn invalidate_glance(&mut self, id: &str) {
        self.glances.remove(id);
        if let Some(revision) = self.glance_revisions.get_mut(id) {
            *revision = revision.wrapping_add(1);
        }
    }
}

#[cfg(test)]
mod tests;
