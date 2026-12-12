use super::*;

/// The open sessions. The index is weak: a session lives exactly as long as
/// some surface holds its entity.
#[derive(Default)]
pub(super) struct OpenSessions {
    hub: HashMap<SessionKey, WeakEntity<OpenSession>>,
    /// What the store hears from each live session.
    subs: HashMap<SessionKey, Subscription>,
    /// A session a test window starts with in its main pane.
    #[cfg(test)]
    pub(super) test_main: Option<Entity<OpenSession>>,
}

/// The index: what is open is known by key, weakly, so the entity lives as long
/// as some surface holds it (design D7: plain bookkeeping, no `Context`).
impl OpenSessions {
    /// The entity of `key`, when it is still held by someone.
    pub(super) fn get(&self, key: &SessionKey) -> Option<Entity<OpenSession>> {
        self.hub.get(key)?.upgrade()
    }

    /// The live entity of `key`; a dead index entry is pruned with its
    /// subscription.
    pub(super) fn live(&mut self, key: &SessionKey) -> Option<Entity<OpenSession>> {
        match self.get(key) {
            Some(entity) => Some(entity),
            None => {
                self.hub.remove(key);
                self.subs.remove(key);
                None
            }
        }
    }

    /// Every session that is still held.
    pub(super) fn all(&self) -> impl Iterator<Item = Entity<OpenSession>> + '_ {
        self.hub.values().filter_map(WeakEntity::upgrade)
    }

    /// Keys of the sessions that are still held.
    pub(super) fn live_keys(&self) -> Vec<SessionKey> {
        self.hub
            .iter()
            .filter(|(_, session)| session.upgrade().is_some())
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Index `session` under `key`, with what the store hears from it; an
    /// entry of the same key is replaced.
    pub(super) fn insert(
        &mut self,
        key: SessionKey,
        session: WeakEntity<OpenSession>,
        subscription: Subscription,
    ) {
        self.hub.insert(key.clone(), session);
        self.subs.insert(key, subscription);
    }

    #[cfg(test)]
    fn len(&self) -> (usize, usize) {
        (self.hub.len(), self.subs.len())
    }
}

impl AgentsStore {
    /// The live entity of `key`; a dead index entry is pruned.
    pub(super) fn live_session(&mut self, key: &SessionKey) -> Option<Entity<OpenSession>> {
        self.open_sessions.live(key)
    }

    /// Some open session is waiting for its load response.
    pub(super) fn any_session_loading(&self, cx: &App) -> bool {
        self.open_sessions
            .all()
            .any(|session| session.read(cx).view.loading)
    }

    /// What `OpenSession`s of `agent_id` get to talk to the agent with.
    fn link_for(&self, agent_id: &str) -> Link {
        let rt = self.runtime.get(agent_id);
        let has = |method: &str| rt.is_some_and(|rt| rt.supports_method(method));
        let config = self.configs.iter().find(|c| c.id == agent_id);
        let agent_line = rt
            .map(|rt| {
                format!(
                    "{} ({}) · {} {}",
                    config.map_or(agent_id, |c| c.name.as_str()),
                    config.map(AgentConfig::endpoint_label).unwrap_or_default(),
                    rt.connection
                        .agent_title
                        .as_deref()
                        .unwrap_or("unknown agent"),
                    rt.connection.agent_version.as_deref().unwrap_or(""),
                )
            })
            .unwrap_or_default();
        let windowed = rt.is_some_and(|rt| rt.feature("session_history_window"));
        Link {
            rpc: rt.and_then(|rt| rt.connection.rpc.clone()),
            connected: rt.is_some_and(AgentRuntime::is_connected),
            generation: rt.map_or(0, |rt| rt.connection.generation),
            caps: SessionCaps {
                can_control_run: rt.is_some_and(AgentRuntime::can_control_run),
                tool_content: has("querymt/session/toolContent"),
                undo: [
                    "querymt/session/undoStack",
                    "querymt/session/undo",
                    "querymt/session/redo",
                ]
                .iter()
                .all(|m| has(m)),
                discard_queued: has("querymt/session/discardQueuedInput"),
                history_window: windowed,
                mcp_replace: rt.is_some_and(AgentRuntime::can_replace_session_mcp),
                session_tools: has("querymt/session/tools"),
                remote_attach: has("querymt/remote/attachSession"),
            },
            agent_line,
        }
    }

    /// Give every live session of `agent_id` the agent's current link, and
    /// load each again when `reload` (their live updates were lost with the
    /// old connection).
    pub(crate) fn rebind_sessions(&mut self, agent_id: &str, reload: bool, cx: &mut Context<Self>) {
        let link = self.link_for(agent_id);
        let connected = link.connected;
        self.sync_mcp_snapshots(cx);
        let live: Vec<Entity<OpenSession>> = self
            .open_sessions
            .all()
            .filter(|session| session.read(cx).key.agent.as_str() == agent_id)
            .collect();
        for session in live {
            let link = link.clone();
            session.update(cx, |o, cx| {
                o.rebind(link, cx);
                if reload {
                    o.reload(cx);
                }
            });
        }
        if connected {
            // A change whose answer was lost with the old connection.
            self.continue_mcp_agent(agent_id, cx);
        }
    }

    /// Read the open session `key`, if it is open.
    pub(crate) fn with_session<R>(
        &self,
        key: &SessionKey,
        cx: &App,
        read: impl FnOnce(&SessionView) -> R,
    ) -> Option<R> {
        let session = self.open_sessions.get(key)?;
        Some(read(&session.read(cx).view))
    }

    /// Entity for `view`, indexed weakly and heard by the store.
    pub(super) fn adopt(
        &mut self,
        view: SessionView,
        cx: &mut Context<Self>,
    ) -> Entity<OpenSession> {
        let key = SessionKey::new(&view.agent_id, &view.session_id);
        let link = self.link_for(key.agent.as_str());
        let mcp = self.mcp_snapshot(&key);
        // An inventory kept from an earlier opening may be stale: read anew.
        self.mcp_live.tools.forget(&key);
        let session = cx.new(|_| OpenSession::new(view, link, mcp));
        let subscription = cx.subscribe(&session, |this, session, event: &OpenSessionEvent, cx| {
            this.on_session_event(&session, event, cx)
        });
        self.open_sessions
            .insert(key, session.downgrade(), subscription);
        session
    }

    /// The session for `target`: the one that is already open, or a new one
    /// loaded from the agent. The caller holds the returned handle for as long
    /// as it shows the session.
    #[must_use]
    pub(crate) fn open(
        &mut self,
        target: SessionRef,
        cx: &mut Context<Self>,
    ) -> Entity<OpenSession> {
        let SessionRef { key, cwd, title } = target;
        if let Some(existing) = self.live_session(&key) {
            // Shared, not loaded again, unless its last load failed.
            if existing.read(cx).view.error.is_some() {
                let link = self.link_for(key.agent.as_str());
                existing.update(cx, |o, cx| {
                    o.rebind(link, cx);
                    o.reload(cx);
                });
            }
            return existing;
        }
        let (agent_id, session_id) = (key.agent.as_str(), key.session.as_str());
        self.remember_recent_session(agent_id, session_id);
        let mut view = SessionView::new(agent_id, session_id, &cwd, &title);
        // Before the load: a later load or update applies on top of them.
        self.take_early_commands(&mut view);
        if let Some(s) = self
            .runtime
            .get(agent_id)
            .and_then(|rt| rt.catalog.sessions.iter().find(|s| s.id == session_id))
        {
            view.phase = s.phase.clone();
        }
        if self
            .runtime
            .get(agent_id)
            .is_some_and(AgentRuntime::is_connected)
        {
            crate::telemetry::mark_session_open(session_id);
        }
        let session = self.adopt(view, cx);
        session.update(cx, |o, cx| o.load(cx));
        cx.notify();
        session
    }

    /// What an open session tells the store: its turn ended, its load ended,
    /// or the user stopped it.
    fn on_session_event(
        &mut self,
        session: &Entity<OpenSession>,
        event: &OpenSessionEvent,
        cx: &mut Context<Self>,
    ) {
        let key = session.read(cx).key.clone();
        let (agent_id, session_id) = (key.agent.as_str(), key.session.as_str());
        match event {
            OpenSessionEvent::TurnFinished { error, limits } => {
                if let (Some(err), Some(rt)) = (error, self.runtime.get_mut(agent_id)) {
                    rt.log_error(format!("Prompt failed: {err}"));
                }
                if let Some(limits) = limits {
                    let title = match self.quota_host(session, cx) {
                        Some(host) => format!("Usage limit reached on {host}"),
                        None => "Usage limit reached".to_string(),
                    };
                    let lines = mesh_access::exhausted_lines(limits, now_ms());
                    session.update(cx, |o, cx| {
                        o.view.push_notice_card(title, lines);
                        cx.notify();
                    });
                }
                self.schedule_sessions_refresh(agent_id, Duration::from_millis(300), cx);
                // The turn used the provider's budget, unless the session
                // runs on a mesh peer (on the peer's account).
                if self
                    .session_summary(agent_id, session_id)
                    .is_none_or(|s| s.remote.is_none())
                {
                    self.refresh_accounts_after_turn(agent_id, cx);
                }
                self.pump_mcp(&key, cx);
            }
            OpenSessionEvent::Idle => self.pump_mcp(&key, cx),
            OpenSessionEvent::Loaded { skipped_mcp, title } => {
                if let Some(title) = title {
                    self.project_catalog_title(
                        &key,
                        title.value.as_deref(),
                        title.updated_at.as_deref(),
                    );
                    cx.notify();
                }
                if let (Some(servers), Some(rt)) = (skipped_mcp, self.runtime.get_mut(agent_id)) {
                    mcp_notice::record(rt, session_id, servers.clone(), false);
                }
                self.refresh_delegates(&key, cx);
                if skipped_mcp.is_some() {
                    // The load answered: servers attached here go to the agent,
                    // else the inventory is read (design D10).
                    self.after_load_mcp(&key, cx);
                }
            }
            OpenSessionEvent::McpLeftOut { unavailable } => {
                self.mcp.set_unavailable(&key, unavailable.clone());
            }
            OpenSessionEvent::ModeChanged { mode, before } => {
                self.follow_mode(session, mode, before, cx)
            }
            OpenSessionEvent::Cancelled => self.cancel_session_requests(&key, cx),
        }
        cx.notify();
    }

    /// The machine that refused `session`'s prompt for a usage limit: the
    /// session's owner, else the node serving its model.
    fn quota_host(&self, session: &Entity<OpenSession>, cx: &App) -> Option<String> {
        let open = session.read(cx);
        let (agent_id, session_id) = (open.key.agent.as_str(), open.key.session.as_str());
        self.session_summary(agent_id, session_id)
            .and_then(|s| s.remote.as_ref())
            .map(RemoteOwner::name)
            .or_else(|| {
                let node = open.view.model_node.as_deref()?;
                let rt = self.runtime.get(agent_id)?;
                let label = rt.models_state.models.iter().find_map(|m| {
                    (m.node_id.as_deref() == Some(node))
                        .then(|| m.node.clone())
                        .flatten()
                });
                Some(label.unwrap_or_else(|| rt.peer_name(node)))
            })
    }

    /// Revert the workspace of `session` to before the user turn `message_id`
    /// (and every later turn), then reload the transcript.
    pub fn undo_workspace_to(
        &mut self,
        session: &Entity<OpenSession>,
        message_id: String,
        cx: &mut Context<Self>,
    ) {
        self.invalidate_reference_glance(&session.read(cx).key);
        let blocked = self.fork_pending_for(session.read(cx).key.agent.as_str());
        session.update(cx, |o, cx| o.undo_to(message_id, blocked, cx));
    }

    /// Re-apply the most recently undone turn (`querymt/session/redo`).
    pub fn redo_workspace(&mut self, session: &Entity<OpenSession>, cx: &mut Context<Self>) {
        self.invalidate_reference_glance(&session.read(cx).key);
        let blocked = self.fork_pending_for(session.read(cx).key.agent.as_str());
        session.update(cx, |o, cx| o.redo(blocked, cx));
    }

    /// Send a prompt to `session`. While a turn runs on an agent with turn
    /// control, `delivery` (steer or queue) picks the QueryMT extension.
    pub fn send_prompt(
        &mut self,
        session: &Entity<OpenSession>,
        text: String,
        attachments: Vec<Attachment>,
        delivery: Delivery,
        cx: &mut Context<Self>,
    ) {
        let image_mode = self.prefs.image_send_mode;
        session.update(cx, |o, cx| {
            o.send(text, attachments, delivery, image_mode, cx)
        });
    }

    /// Change a config option of `session` (`session/set_config_option`);
    /// an empty `config_id` means the mode of an agent that only has
    /// `session/set_mode`. For `model`, `value` is a selection key
    /// ([`model_key`]), so the model on the chosen machine is sent.
    pub fn set_session_option(
        &mut self,
        session: &Entity<OpenSession>,
        config_id: &str,
        value: &str,
        cx: &mut Context<Self>,
    ) {
        let agent_id = session.read(cx).key.agent.to_string();
        if session.read(cx).link().rpc.is_none() {
            return;
        }
        let mode_option = session.read(cx).view.mode_option().map(|o| o.id.clone());
        let is_mode = config_id.is_empty() || mode_option.as_deref() == Some(config_id);
        if config_id == "model" {
            // The model control is busy while a mode change is unconfirmed:
            // a pick always belongs to the confirmed mode.
            if self.mode_change_pending(&session.read(cx).view) {
                return;
            }
            let model = find_model(self.models(&agent_id), value).cloned();
            if let Some(model) = model {
                // A pick: the mode's model and a recent pick.
                self.apply_session_model(session, model, true, cx);
                return;
            }
        }
        let before = if is_mode {
            let reported = self.session_model_key(&session.read(cx).view);
            session.update(cx, |o, _| o.leave_mode(reported))
        } else {
            None
        };
        // A mode change the user makes follows with the model; one without
        // a known model has nothing to return to.
        let follow = before.or_else(|| is_mode.then(String::new));
        session.update(cx, |o, cx| o.set_option(config_id, value, None, follow, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::AppContext as _;

    fn adopt(
        store: &Entity<AgentsStore>,
        cx: &mut gpui_kit::TestAppContext,
        agent: &str,
        id: &str,
    ) -> Entity<OpenSession> {
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.adopt(SessionView::new(agent, id, "/w", "title"), cx)
            })
        })
    }

    #[gpui_kit::test]
    fn a_dropped_session_is_pruned_with_its_subscription(cx: &mut gpui_kit::TestAppContext) {
        let store = cx.new(|_| automations::schedule_ui_fixture());
        let key = SessionKey::new("a", "s1");
        let session = adopt(&store, cx, "a", "s1");
        cx.update(|cx| {
            store.update(cx, |s, _| {
                assert_eq!(s.live_session(&key), Some(session.clone()));
                assert_eq!(s.open_sessions.len(), (1, 1));
            })
        });

        // Nobody shows the session any more: the weak entry is stale until
        // someone asks for it, and then it goes, subscription included.
        drop(session);
        cx.run_until_parked();
        cx.update(|cx| {
            store.update(cx, |s, _| {
                assert_eq!(s.open_sessions.len(), (1, 1), "still indexed");
                assert!(s.open_sessions.get(&key).is_none());
                assert!(s.open_sessions.live_keys().is_empty());
                assert!(s.live_session(&key).is_none());
                assert_eq!(s.open_sessions.len(), (0, 0), "pruned");
            })
        });
    }

    #[gpui_kit::test]
    fn adopting_the_same_key_again_points_the_index_at_the_new_entity(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let store = cx.new(|_| automations::schedule_ui_fixture());
        let key = SessionKey::new("a", "s1");
        let first = adopt(&store, cx, "a", "s1");
        let second = adopt(&store, cx, "a", "s1");
        assert_ne!(first.entity_id(), second.entity_id());
        cx.update(|cx| {
            store.update(cx, |s, _| {
                assert_eq!(s.open_sessions.len(), (1, 1));
                assert_eq!(s.live_session(&key), Some(second.clone()));
            })
        });
    }

    #[gpui_kit::test]
    fn open_sessions_are_found_by_key_and_by_agent(cx: &mut gpui_kit::TestAppContext) {
        let store = cx.new(|_| automations::schedule_ui_fixture());
        let _held = [
            adopt(&store, cx, "a", "s1"),
            adopt(&store, cx, "a", "s2"),
            adopt(&store, cx, "b", "s3"),
        ];
        cx.update(|cx| {
            let s = store.read(cx);
            assert_eq!(s.open_sessions.all().count(), 3);
            assert_eq!(s.open_sessions.live_keys().len(), 3);
            assert_eq!(s.open_session_count("a", cx), 2);
            assert_eq!(s.open_session_count("b", cx), 1);
            assert_eq!(s.open_session_count("c", cx), 0);
            assert!(
                s.with_session(&SessionKey::new("b", "s3"), cx, |v| v.session_id.clone())
                    == Some("s3".to_string())
            );
            assert!(
                s.with_session(&SessionKey::new("b", "s1"), cx, |_| ())
                    .is_none()
            );
        });
    }
}
