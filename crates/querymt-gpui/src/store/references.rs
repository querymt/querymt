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
mod tests {
    use super::*;

    fn lookup(entries: Value) -> querymt_agent_session_core::reference::LookupResponse {
        serde_json::from_value(json!({ "sessions": entries })).unwrap()
    }

    #[test]
    fn an_invalidated_glance_is_forgotten_and_a_read_in_flight_goes_stale() {
        use querymt_agent_session_core::reference::SessionGlance;
        let mut refs = DelegateReferences::default();
        let first = refs.begin_glance("s").unwrap();
        assert!(refs.begin_glance("s").is_none(), "one read at a time");
        refs.invalidate_glance("s");
        // The read that began before the invalidation ends: its answer is dropped.
        assert!(
            refs.finish_glance("s", first, Some(SessionGlance::default()), true, 0.)
                .is_none()
        );
        assert!(refs.cached_glance("s", 0.).is_none());

        let second = refs.begin_glance("s").unwrap();
        assert_eq!(second, first + 1);
        assert!(
            refs.finish_glance("s", second, Some(SessionGlance::default()), true, 10.)
                .is_some()
        );
        assert!(refs.cached_glance("s", 10.).is_some());
        refs.invalidate_glance("s");
        assert!(refs.cached_glance("s", 11.).is_none());
    }

    #[test]
    fn a_local_glance_expires_and_a_remote_one_is_not_cached() {
        use querymt_agent_session_core::reference::SessionGlance;
        let mut refs = DelegateReferences::default();
        let local = refs.begin_glance("local").unwrap();
        refs.finish_glance("local", local, Some(SessionGlance::default()), true, 100.);
        assert!(
            refs.cached_glance("local", 100. + REFERENCE_TTL_MS - 1.)
                .is_some()
        );
        assert!(
            refs.cached_glance("local", 100. + REFERENCE_TTL_MS)
                .is_none()
        );

        // A remote glance is returned but never kept: its owner decides each time.
        let remote = refs.begin_glance("remote").unwrap();
        let glance = refs.finish_glance(
            "remote",
            remote,
            Some(SessionGlance::default()),
            false,
            100.,
        );
        assert!(glance.is_some() && refs.cached_glance("remote", 100.).is_none());
        // The read ended, so the next one may begin.
        assert!(refs.begin_glance("remote").is_some());
    }

    #[test]
    fn a_session_deleted_during_a_glance_read_is_not_cached() {
        use querymt_agent_session_core::reference::SessionGlance;
        let mut refs = DelegateReferences::default();
        let revision = refs.begin_glance("abc").unwrap();
        refs.deleted.insert("abc".into());
        assert!(
            refs.finish_glance("abc", revision, Some(SessionGlance::default()), true, 0.)
                .is_none()
        );
        assert!(refs.glances.is_empty());
    }

    #[test]
    fn a_lookup_miss_is_remembered_until_it_expires() {
        let mut refs = DelegateReferences::default();
        assert!(refs.wants("x", 0.));
        assert!(refs.want(vec!["x".into()]), "the first want starts a scan");
        assert!(!refs.want(vec!["y".into()]), "a scan is running");
        assert!(!refs.wants("x", 0.), "already queued");

        let batch = refs.next_batch(10).unwrap();
        assert_eq!(batch.len(), 2);
        // The agent answers without `x` (and `y`): both are misses for a while.
        assert!(refs.apply_lookup("a", &batch, Some(lookup(json!([]))), 100.));
        assert!(!refs.wants("x", 100.));
        assert!(refs.wants("x", 100. + REFERENCE_TTL_MS));
        // Nothing queued: the scan ends and the next want starts one again.
        assert!(refs.next_batch(10).is_none());
        assert!(refs.want(vec!["z".into()]));

        // No answer at all (the request failed) is no news for the views.
        let batch = refs.next_batch(10).unwrap();
        assert!(!refs.apply_lookup("a", &batch, None, 200.));
    }

    #[test]
    fn a_found_reference_replaces_an_ambiguous_one() {
        let mut refs = DelegateReferences::default();
        let batch = vec!["s1".to_string()];
        refs.apply_lookup(
            "a",
            &batch,
            Some(lookup(
                json!([{ "sessionId": "s1", "status": "ambiguous" }]),
            )),
            0.,
        );
        assert!(refs.ambiguous.contains("s1") && refs.sessions.is_empty());

        refs.apply_lookup(
            "a",
            &batch,
            Some(lookup(
                json!([{ "sessionId": "s1", "status": "found", "location": "local",
                "title": "Delegate", "cwd": "/work", "forkOrigin": "delegation" }]),
            )),
            1.,
        );
        assert!(!refs.ambiguous.contains("s1"));
        let found = &refs.sessions["s1"];
        assert_eq!(
            (
                found.cwd.as_str(),
                found.title.as_str(),
                found.agent_id.as_str()
            ),
            ("/work", "Delegate", "a")
        );

        // An id that was not asked for, or was deleted, is ignored.
        refs.deleted.insert("s2".into());
        refs.apply_lookup(
            "a",
            &["s2".to_string()],
            Some(lookup(
                json!([{ "sessionId": "s2", "status": "found", "location": "local" },
                               { "sessionId": "s3", "status": "found", "location": "local" }]),
            )),
            2.,
        );
        assert!(!refs.sessions.contains_key("s2") && !refs.sessions.contains_key("s3"));
    }

    #[gpui_kit::test]
    fn rendered_messages_share_exact_discovery(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let agent = "test-agent";
        let id = "01a17a64-9b92-7769-9277-2cebc12467da";
        let other = "01a17a64-9b92-7769-9277-2cebc12467db";
        let store = cx.new(|_| automations::schedule_ui_fixture());
        let (rpc, requests) = cx.update(|cx| {
            store.update(cx, |s, _| {
                let pair = s.rpc_for_test(agent);
                s.runtime.get_mut(agent).unwrap().connection.capabilities =
                    Some(json!({"methods": ["querymt/session/lookup"]}));
                pair
            })
        });
        let discover = |cx: &mut gpui_kit::TestAppContext, ids: &[&str]| {
            cx.update(|cx| {
                store.update(cx, |s, cx| {
                    s.discover_delegate_references(
                        agent,
                        &ids.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
                        cx,
                    )
                })
            });
            cx.run_until_parked();
        };
        discover(cx, &[id]);
        discover(cx, &[id, other]);
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        let req: Value = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
        assert_eq!(req["method"], "_querymt/session/lookup");
        let ids = req["params"]["sessionIds"].as_array().unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&json!(id)) && ids.contains(&json!(other)));
        assert!(req["params"].get("includeLastTurn").is_none());
        discover(cx, &[other]);
        assert!(requests.is_empty());
        rpc.handle(&json!({"id": req["id"], "result": {"sessions": [
            {"sessionId": id, "status": "found", "location": "local", "title": "Delegate", "cwd": "/work", "forkOrigin": "delegation"},
            {"sessionId": other, "status": "notFound"}
        ]}}).to_string());
        cx.run_until_parked();
        cx.update(|cx| {
            let store = store.read(cx);
            assert_eq!(store.session_reference(agent, id).unwrap().cwd, "/work");
            assert!(store.session_reference(agent, other).is_none());
            assert!(store.all_sessions().is_empty());
        });
        discover(cx, &[id, other]);
        assert!(requests.is_empty());
    }

    #[gpui_kit::test]
    fn a_local_glance_is_reused_until_invalidated(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let agent = "test-agent";
        let id = "01a17a64-9b92-7769-9277-2cebc12467da";
        let store = cx.new(|_| automations::schedule_ui_fixture());
        let (rpc, requests) = cx.update(|cx| {
            store.update(cx, |s, _| {
                let pair = s.rpc_for_test(agent);
                s.runtime_mut_for_test(agent).connection.capabilities =
                    Some(json!({"methods": ["querymt/session/lookup"]}));
                pair
            })
        });
        let summary = SessionSummary::from_list_entry(agent, &json!({"sessionId": id}));
        let request = |cx: &mut gpui_kit::TestAppContext| {
            cx.update(|cx| store.update(cx, |s, cx| s.load_reference_glance(&summary, cx).unwrap()))
        };
        let mut first = request(cx);
        cx.run_until_parked();
        let req: Value = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
        rpc.handle(&json!({"id": req["id"], "result": {"sessions": [{"sessionId": id, "status": "found", "location": "local", "title": null, "cwd": null, "lastTurn": {"completedAt": "2026-01-01T00:00:00Z", "replyExcerpt": "done"}}]}}).to_string());
        cx.run_until_parked();
        assert!(
            first
                .try_recv()
                .unwrap()
                .unwrap()
                .unwrap()
                .last_turn
                .is_some()
        );
        let mut cached = request(cx);
        assert!(
            cached
                .try_recv()
                .unwrap()
                .unwrap()
                .unwrap()
                .last_turn
                .is_some()
        );
        assert!(requests.is_empty());
        cx.update(|cx| {
            store.update(cx, |s, _| {
                s.invalidate_reference_glance(&SessionKey::new(agent, id))
            })
        });
        let _fresh = request(cx);
        cx.run_until_parked();
        assert!(
            requests.try_recv().is_ok(),
            "a rewritten session must be read again"
        );
    }

    #[gpui_kit::test]
    fn an_older_agent_keeps_known_references_usable(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let agent = "test-agent";
        let known = "01a17a64-9b92-7769-9277-2cebc12467da";
        let unknown = "01a17a64-9b92-7769-9277-2cebc12467db";
        let store = cx.new(|_| automations::schedule_ui_fixture());
        let (_rpc, requests) = cx.update(|cx| {
            store.update(cx, |s, cx| {
                let pair = s.rpc_for_test(agent);
                s.runtime.get_mut(agent).unwrap().catalog.sessions.push(
                    SessionSummary::from_list_entry(agent, &json!({"sessionId": known})),
                );
                s.discover_delegate_references(agent, &[known.into(), unknown.into()], cx);
                pair
            })
        });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|cx| {
            let s = store.read(cx);
            assert!(s.session_reference(agent, known).is_some());
            assert!(s.session_reference(agent, unknown).is_none());
        });
        assert!(requests.is_empty());
    }

    #[test]
    fn owning_connection_wins_without_guessing_across_connections() {
        let id = "01a17a64-9b92-7769-9277-2cebc12467da";
        let mut store = automations::schedule_ui_fixture();
        let listed = |agent| AgentRuntime {
            connection: Connection {
                state: ConnState::Connected,
                ..Default::default()
            },
            catalog: Catalog {
                sessions: vec![SessionSummary::from_list_entry(
                    agent,
                    &json!({"sessionId": id}),
                )],
                ..Default::default()
            },
            ..AgentRuntime::default()
        };
        store.runtime.insert("a".into(), listed("a"));
        assert_eq!(
            store.session_reference("test-agent", id).unwrap().agent_id,
            "a"
        );
        store.runtime.insert("b".into(), listed("b"));
        assert!(store.session_reference("test-agent", id).is_none());
        assert_eq!(
            store
                .session_reference("b", &id.to_ascii_uppercase())
                .unwrap()
                .agent_id,
            "b"
        );
    }
}
