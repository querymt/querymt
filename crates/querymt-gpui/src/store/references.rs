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
            .sessions
            .iter()
            .chain(rt.children.values().flat_map(|list| &list.sessions))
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
            rt.is_connected() && rt.rpc.is_some() && rt.supports_method(LOOKUP_METHOD)
        }) else {
            return false;
        };
        let cache = &rt.delegate_references;
        ids.iter().any(|id| {
            self.reference_on(rt, id).is_none()
                && !cache.wanted.contains(id)
                && !cache.deleted.contains(id)
                && cache.misses.get(id).is_none_or(|until| *until <= now_ms())
        })
    }

    /// Share a resumable metadata-only scan across rendered messages and panes.
    pub(crate) fn discover_delegate_references(
        &mut self,
        agent: &str,
        ids: &[String],
        cx: &mut Context<Self>,
    ) {
        use querymt_agent_session_core::reference::{
            LookupResponse, LookupResult, MAX_LOOKUP_IDS, ReferenceLocation,
        };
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
        let Some(rpc) = rt.rpc.clone() else { return };
        let cache = &mut rt.delegate_references;
        cache.wanted.extend(wanted);
        if cache.running {
            return;
        }
        cache.running = true;
        let (agent, generation) = (agent.to_owned(), rt.generation);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
            while let Ok(Some(batch)) = this.update(cx, |store, _| {
                let rt = store.live(&agent, generation)?;
                let cache = &mut rt.delegate_references;
                if cache.wanted.is_empty() {
                    cache.running = false;
                    return None;
                }
                Some(
                    cache
                        .wanted
                        .iter()
                        .take(MAX_LOOKUP_IDS)
                        .cloned()
                        .collect::<Vec<_>>(),
                )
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
                    let cache = &mut rt.delegate_references;
                    cache.misses.retain(|_, until| *until > now_ms());
                    for id in &batch {
                        if cache.wanted.remove(id) && !cache.deleted.contains(id) {
                            cache.misses.insert(id.clone(), now_ms() + 30_000.);
                        }
                    }
                    let Some(result) = result else { return };
                    for found in result.sessions {
                        let id = found.session_id;
                        if !batch.contains(&id) || cache.deleted.contains(&id) {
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
                                cache.sessions.insert(
                                    id.clone(),
                                    SessionSummary {
                                        agent_id: agent.clone(),
                                        id: id.clone(),
                                        cwd: metadata.cwd.unwrap_or_default(),
                                        title: metadata.title.unwrap_or_default(),
                                        fork_origin: metadata.fork_origin,
                                        remote,
                                        ..SessionSummary::default()
                                    },
                                );
                                cache.ambiguous.remove(&id);
                                cache.misses.remove(&id);
                            }
                            LookupResult::Ambiguous => {
                                cache.ambiguous.insert(id);
                            }
                            LookupResult::NotFound => {
                                cache.ambiguous.remove(&id);
                            }
                        }
                    }
                    cx.notify();
                });
            }
        });
        rt.tasks.retain(|task| !task.is_ready());
        rt.tasks.push(task);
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
                rt.generation,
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
        let rpc = rt.rpc.clone()?;
        let (send, receive) = futures::channel::oneshot::channel();
        let references = &mut rt.delegate_references;
        let remote = summary.remote.as_ref().map(|r| r.node_id.clone());
        let id = summary.id.clone();
        if remote.is_none()
            && let Some((at, glance)) = references.glances.get(&id)
            && now_ms() - at < 30_000.
        {
            let _ = send.send(Some(glance.clone()));
            return Some(receive);
        }
        // Never join an authorization check from an earlier remote hover.
        if !references.glance_in_flight.insert(id.clone()) {
            return None;
        }
        let (agent, generation, revision) = (
            summary.agent_id.clone(),
            rt.generation,
            *references.glance_revisions.entry(id.clone()).or_default(),
        );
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
                    let cache = &mut rt.delegate_references;
                    cache.glance_in_flight.remove(&id);
                    let glance = glance.filter(|_| {
                        cache.glance_revisions.get(&id) == Some(&revision)
                            && !cache.deleted.contains(&id.to_ascii_lowercase())
                    })?;
                    if remote.is_none() {
                        cache.glances.retain(|_, (at, _)| now_ms() - *at < 30_000.);
                        if cache.glances.len() < 64 {
                            cache.glances.insert(id, (now_ms(), glance.clone()));
                        }
                    }
                    Some(glance)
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
            let cache = &mut rt.delegate_references;
            cache.glances.remove(key.session.as_str());
            if let Some(revision) = cache.glance_revisions.get_mut(key.session.as_str()) {
                *revision = revision.wrapping_add(1);
            }
        }
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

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
                s.runtime.get_mut(agent).unwrap().capabilities =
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
                s.runtime_mut_for_test(agent).capabilities =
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
        let (_rpc, requests) =
            cx.update(|cx| {
                store.update(cx, |s, cx| {
                    let pair = s.rpc_for_test(agent);
                    s.runtime.get_mut(agent).unwrap().sessions.push(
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
            state: ConnState::Connected,
            sessions: vec![SessionSummary::from_list_entry(
                agent,
                &json!({"sessionId": id}),
            )],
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
