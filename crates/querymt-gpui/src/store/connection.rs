use super::*;

impl AgentsStore {
    pub fn state(&self, id: &str) -> ConnState {
        self.runtime
            .get(id)
            .map(|r| r.connection.state.clone())
            .unwrap_or_default()
    }

    /// Call an agent extension method; `then` runs on the store with the
    /// result. A connect or disconnect in between makes the answer moot: it
    /// then changes nothing (the new generation cleared the pending tag).
    pub(super) fn ext(
        &mut self,
        id: &str,
        tag: &str,
        method: &'static str,
        params: Value,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &str, Result<Value, String>, &mut Context<Self>) + 'static,
    ) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        let Some(rpc) = rt.connection.rpc.clone() else {
            rt.action_error = Some("The agent is not connected.".into());
            cx.notify();
            return;
        };
        rt.action_error = None;
        rt.pending.insert(tag.to_string());
        let (generation, id, tag) = (rt.connection.generation, id.to_string(), tag.to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rpc.request(method, params).await;
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.live(&id, generation) else {
                    return;
                };
                rt.pending.remove(&tag);
                if let Err(err) = &result {
                    rt.action_error = Some(err.clone());
                }
                then(s, &id, result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Re-fetch mesh, providers and profiles (not sessions/models).
    pub fn refresh_extras(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        let Some(rpc) = rt.connection.rpc.clone().filter(|_| rt.is_connected()) else {
            return;
        };
        let has_mesh = rt.feature("mesh");
        let (generation, id) = (rt.connection.generation, id.to_string());
        rt.pending.insert("extras".into());
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            load_extras(this.clone(), id.clone(), generation, rpc, has_mesh, cx).await;
            let _ = this.update(cx, |s, cx| {
                if let Some(rt) = s.runtime.get_mut(&id) {
                    rt.pending.remove("extras");
                }
                cx.notify();
            });
        });
        rt.connection.tasks.retain(|t| !t.is_ready());
        rt.connection.tasks.push(task);
    }

    pub fn connect(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(config) = self.config(id).cloned() else {
            return;
        };
        let config_id = config.id.clone();
        // The old process of this agent holds its mesh identity until it has
        // exited: no second one is started beside it. Files being replaced by
        // an install must not be started either. A WebSocket agent has no
        // process of ours to wait for.
        #[cfg(not(target_family = "wasm"))]
        if matches!(config.endpoint, Endpoint::Process { .. }) {
            let refusal = if self.installing() {
                Some((
                    "An update is being installed; the agent starts again when it is done.",
                    "Not starting: an update is being installed.",
                ))
            } else if self.still_exiting(id) {
                Some((
                    "The previous process has not exited yet; try again in a moment.",
                    "Not starting: the previous process has not exited yet.",
                ))
            } else {
                None
            };
            if let Some((shown, logged)) = refusal {
                let rt = self.runtime.entry(id.to_string()).or_default();
                rt.action_error = Some(shown.into());
                rt.log_warn(logged);
                cx.notify();
                return;
            }
        }
        let developer = self.prefs.developer_mode;
        let telemetry = self.telemetry_enabled();
        let target = config.target(telemetry);
        // A new connection generation: what the old one advertised is stale.
        self.early_commands.clear_agent(id);
        let rt = self.runtime.entry(id.to_string()).or_default();
        rt.connection.wire.set_enabled(developer);
        if let Some(rpc) = rt.connection.rpc.take() {
            rpc.close();
        }
        rt.connection.tasks.clear();
        mesh_access::connection_replaced(&mut rt.mesh_state.sharing);
        rt.connection.generation += 1;
        rt.delegate_references = DelegateReferences::default();
        rt.catalog.title_order = titles::TitleOrder::default();
        // Actions in flight belonged to the old connection.
        rt.pending.clear();
        // So did recipe downloads it reported: the model list says what still runs.
        rt.models_state.recipes = Default::default();
        rt.mesh_state.remote_usage_wake = None;
        let generation = rt.connection.generation;
        rt.schedules = Default::default();
        rt.auth_state.providers_loaded = false;
        rt.auth_state.providers_error = None;
        rt.models_state.models_loaded = false;
        rt.connection.state = ConnState::Connecting;
        rt.connection.pid = None;
        rt.connection.exit = None;
        rt.connection.started_telemetry = telemetry;
        rt.log(format!("Connecting to {}…", config.endpoint_label()));
        cx.notify();

        let id = id.to_string();
        // Connect → initialize → details (capabilities, models, catalog, mesh).
        let connect_span = tracing::info_span!(
            "agent.connect",
            agent.id = %id,
            agent.endpoint = %config.endpoint_label(),
        );
        let task = cx.spawn(async move |this, cx| { async move {
            let conn = match transport::connect(target)
                .instrument(tracing::info_span!("transport.connect"))
                .await
            {
                Ok(conn) => conn,
                Err(err) => {
                    let _ = this.update(cx, |s, cx| s.fail(&id, generation, err, cx));
                    return;
                }
            };
            let rpc = RpcClient::new(conn.outgoing.clone());
            let reader = {
                let (rpc, id, this, incoming) = (rpc.clone(), id.clone(), this.clone(), conn.incoming);
                cx.spawn(async move |cx| {
                    while let Ok(inbound) = incoming.recv().await {
                        match inbound {
                            Inbound::Message(text) => {
                                if let Some(incoming) = rpc.handle(&text) {
                                    let _ = this.update(cx, |s, cx| s.on_incoming(&id, generation, incoming, cx));
                                }
                            }
                            Inbound::Log(line) => {
                                let _ = this.update(cx, |s, cx| {
                                    if let Some(rt) = s.live(&id, generation) {
                                        rt.log_agent(&line);
                                        cx.notify();
                                    }
                                });
                            }
                            Inbound::Note(line) => {
                                let _ = this.update(cx, |s, cx| {
                                    if let Some(rt) = s.live(&id, generation) {
                                        rt.log(line);
                                        cx.notify();
                                    }
                                });
                            }
                            Inbound::Closed(reason) => {
                                rpc.fail_all(&reason);
                                let _ = this.update(cx, |s, cx| s.fail(&id, generation, reason, cx));
                                break;
                            }
                        }
                    }
                })
            };
            let ok = this
                .update(cx, |s, _| {
                    let Some(rt) = s.live(&id, generation) else { return false };
                    rpc.set_wire_log(rt.connection.wire.clone());
                    rt.connection.rpc = Some(rpc.clone());
                    rt.connection.pid = conn.pid;
                    rt.connection.exit = conn.exit;
                    rt.connection.tasks.push(reader);
                    true
                })
                .unwrap_or(false);
            if !ok {
                rpc.close();
                return;
            }

            let init = rpc
                .request(
                    "initialize",
                    json!({
                        "protocolVersion": 1,
                        "clientInfo": { "name": "QueryMT GPUI", "version": crate::util::APP_VERSION },
                        // `session.compaction`: the agent sends ID-addressed
                        // `compaction_update` / `compaction_summary_chunk` only when advertised.
                        // `_meta.querymt.sessionLoadSnapshot.epoch` (as the desktop app): the
                        // transcript is built from the `session/load` snapshot, so the agent
                        // skips the historical `session/update` replay.
                        // `plan` (the todo list as `plan_update`) and `subagents`
                        // (`subagent_update`, tool-call session links): the session
                        // reducer is tested against exactly these shapes.
                        "clientCapabilities": {
                            "fs": {},
                            "terminal": false,
                            "plan": {},
                            "subagents": {},
                            "session": { "compaction": {} },
                            "elicitation": { "form": {} },
                            "_meta": { "querymt": { "sessionLoadSnapshot": { "epoch": 1 } } },
                        },
                    }),
                )
                .await;
            let init = match init {
                Ok(init) => init,
                Err(err) => {
                    rpc.close();
                    let _ = this.update(cx, |s, cx| s.fail(&id, generation, format!("initialize failed: {err}"), cx));
                    return;
                }
            };
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.live(&id, generation) else { return };
                let info = init.get("agentInfo");
                rt.connection.agent_title = info
                    .and_then(|i| i.get("title").or_else(|| i.get("name")))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                rt.connection.agent_version = info.and_then(|i| i.get("version")).and_then(Value::as_str).map(str::to_owned);
                rt.worktrees = launch::worktree_support(&init);
                rt.peer_profiles.clear();
                rt.catalog.can_delete_sessions = init
                    .pointer("/agentCapabilities/sessionCapabilities/delete")
                    .is_some_and(|d| !d.is_null() && d.as_bool() != Some(false));
                rt.catalog.can_fork_sessions = init
                    .pointer("/agentCapabilities/sessionCapabilities/fork")
                    .is_some_and(|d| !d.is_null() && d.as_bool() != Some(false));
                rt.connection.state = ConnState::Connected;
                rt.connection.connected_at = Some(now_ms());
                #[cfg_attr(target_family = "wasm", allow(unused_mut))]
                let mut reconnected = std::mem::take(&mut rt.connection.reconnect_attempt) > 0;
                rt.log(format!(
                    "Initialized {} {}",
                    rt.connection.agent_title.as_deref().unwrap_or("agent"),
                    rt.connection.agent_version.as_deref().unwrap_or("")
                ));
                // A mesh switch that restarted this agent is over; the open
                // sessions were cut off by it like by a dropped connection.
                #[cfg(not(target_family = "wasm"))]
                {
                    reconnected |= s.mesh_restart_done(&id);
                    // So is an install that stopped the agent: it carries no
                    // restart record, but cut the sessions off just the same.
                    reconnected |= s.take_install_reload(&id);
                }
                // The live updates of the open sessions were lost with the
                // old connection: load them again on the new one.
                s.rebind_sessions(&id, reconnected, cx);
                cx.notify();
            });
            load_details(this.clone(), id.clone(), generation, rpc, cx).await;
        }.instrument(connect_span).await });
        if let Some(rt) = self.runtime.get_mut(&config_id) {
            rt.connection.tasks.push(task);
        }
    }

    /// Disconnect a local agent and keep what tells when its process has
    /// exited in [`Self::exiting`], so a caller that starts it again (or
    /// replaces its files) can wait for the old one to go first. Nothing is
    /// kept when there is no process of ours to wait for.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn stop_process(&mut self, id: &str, cx: &mut Context<Self>) {
        // Take the signal first: `disconnect` forgets it.
        if let Some(exit) = self
            .runtime
            .get_mut(id)
            .and_then(|rt| rt.connection.exit.take())
        {
            self.exiting.push((id.to_string(), exit));
        }
        self.disconnect(id, cx);
    }

    /// Start agent `id` once the process it had has exited: the old one holds
    /// the agent's mesh identity, so `connect` would refuse now. The agent
    /// shows as connecting meanwhile. Any connect or disconnect of the agent in
    /// between makes this moot (its generation moves on), and a process that
    /// does not exit in time fails the agent instead.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn connect_after_exit(&mut self, id: &str, cx: &mut Context<Self>) {
        let waits: Vec<_> = self
            .exiting
            .iter()
            .filter(|(agent, _)| agent == id)
            .cloned()
            .collect();
        let rt = self.runtime.entry(id.to_string()).or_default();
        rt.connection.generation += 1;
        rt.connection.state = ConnState::Connecting;
        rt.log("Waiting for the previous process to exit…");
        let generation = rt.connection.generation;
        let wait = cx
            .background_executor()
            .spawn(updates::wait_exits(waits, updates::STOP_TIMEOUT));
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let still_running = wait.await;
            let _ = this.update(cx, |s, cx| {
                if s.live(&id, generation).is_none() {
                    return;
                }
                if still_running.is_empty() {
                    s.connect(&id, cx);
                } else {
                    s.fail(
                        &id,
                        generation,
                        "The previous process did not exit in time.".into(),
                        cx,
                    );
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Whether a process of agent `id` that was stopped is still running.
    /// Forgets the ones that have exited.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn still_exiting(&mut self, id: &str) -> bool {
        self.exiting.retain(|(_, exit)| !exit.has_exited());
        self.exiting.iter().any(|(agent, _)| agent == id)
    }

    pub fn disconnect(&mut self, id: &str, cx: &mut Context<Self>) {
        self.early_commands.clear_agent(id);
        if let Some(rt) = self.runtime.get_mut(id) {
            rt.connection.generation += 1;
            rt.delegate_references = DelegateReferences::default();
            rt.catalog.title_order = titles::TitleOrder::default();
            // Actions in flight belonged to the old connection.
            rt.pending.clear();
            rt.models_state.recipes = Default::default();
            rt.mesh_state.remote_usage_wake = None;
            rt.connection.reconnect_attempt = 0;
            if let Some(rpc) = rt.connection.rpc.take() {
                rpc.close();
            }
            rt.connection.tasks.clear();
            mesh_access::connection_replaced(&mut rt.mesh_state.sharing);
            rt.connection.state = ConnState::Idle;
            rt.connection.pid = None;
            rt.connection.exit = None;
            rt.log("Disconnected.");
            // Whatever a mesh switch was waiting for, it is not this agent
            // coming back (`set_mesh_enabled` records its restart after the
            // stop).
            #[cfg(not(target_family = "wasm"))]
            self.mesh_restart_done(id);
            // Nor is a join waiting for that restart.
            self.join_agent_stopped(id, cx);
            self.retire_requests(id);
            self.rebind_sessions(id, false, cx);
            cx.notify();
        }
    }

    /// Re-fetch capabilities, models, sessions and mesh status of a connected agent.
    pub fn refresh(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        let Some(rpc) = rt.connection.rpc.clone().filter(|_| rt.is_connected()) else {
            return;
        };
        let (generation, id) = (rt.connection.generation, id.to_string());
        rt.connection.busy = true;
        cx.notify();
        let task =
            cx.spawn(async move |this, cx| load_details(this, id, generation, rpc, cx).await);
        rt.connection.tasks.retain(|t| !t.is_ready());
        rt.connection.tasks.push(task);
    }

    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.configs.iter().map(|c| c.id.clone()).collect();
        for id in ids {
            match self.state(&id) {
                ConnState::Connected => self.refresh(&id, cx),
                ConnState::Failed(_) => self.connect(&id, cx),
                _ => {}
            }
        }
    }

    pub(super) fn live(&mut self, id: &str, generation: u64) -> Option<&mut AgentRuntime> {
        self.runtime
            .get_mut(id)
            .filter(|rt| rt.connection.generation == generation)
    }

    fn fail(&mut self, id: &str, generation: u64, reason: String, cx: &mut Context<Self>) {
        let Some(rt) = self.live(id, generation) else {
            return;
        };
        if let Some(rpc) = rt.connection.rpc.take() {
            rpc.close();
        }
        rt.log_error(format!("Error: {reason}"));
        rt.connection.state = ConnState::Failed(reason);
        rt.connection.busy = false;
        self.retire_requests(id);
        self.rebind_sessions(id, false, cx);
        self.schedule_reconnect(id, generation, cx);
        cx.notify();
    }

    /// Like the web client: a WebSocket agent that is set to start
    /// automatically retries after a dropped or failed connection, backing
    /// off from 250 ms to 8 s. A manual connect or disconnect bumps the
    /// generation, which cancels the pending retry.
    fn schedule_reconnect(&mut self, id: &str, generation: u64, cx: &mut Context<Self>) {
        let Some(config) = self.config(id) else {
            return;
        };
        if !config.is_websocket() || !config.auto_start {
            return;
        }
        let Some(rt) = self.live(id, generation) else {
            return;
        };
        let delay = reconnect_delay(rt.connection.reconnect_attempt);
        rt.connection.reconnect_attempt += 1;
        rt.log_warn(format!(
            "Reconnecting in {:.1}s (attempt {})…",
            delay.as_secs_f32(),
            rt.connection.reconnect_attempt
        ));
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |s, cx| {
                let waiting = s
                    .live(&id, generation)
                    .is_some_and(|rt| matches!(rt.connection.state, ConnState::Failed(_)));
                if waiting {
                    s.connect(&id, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn on_incoming(
        &mut self,
        id: &str,
        generation: u64,
        incoming: Incoming,
        cx: &mut Context<Self>,
    ) {
        match incoming {
            Incoming::Request {
                id: request_id,
                method,
                params,
            } => {
                let Some(rpc) = self
                    .live(id, generation)
                    .and_then(|rt| rt.connection.rpc.clone())
                else {
                    return;
                };
                match parse_request(id, request_id.clone(), &method, &params) {
                    Some(request) => self.receive_request(request, cx),
                    None => rpc.respond(
                        request_id,
                        Err((
                            -32601,
                            format!("Method not supported by this client: {method}"),
                        )),
                    ),
                }
            }
            Incoming::Notification { method, params } => {
                // The open session an input is addressed to; inputs for a
                // session no surface holds change no transcript.
                let key = SessionKey::from_update(id, &params);
                if let Some(key) = &key
                    && (method.ends_with("session/stateUpdate")
                        || method.ends_with("session/runtimeChanged")
                        || method.ends_with("session/plansChanged")
                        || method.contains("lifecycle")
                        || params
                            .pointer("/update/sessionUpdate")
                            .and_then(Value::as_str)
                            == Some("agent_message_chunk"))
                {
                    self.invalidate_reference_glance(key);
                }
                if method == "session/update"
                    && let Some(key) = &key
                    && self.live(id, generation).is_some()
                    && self.project_title_notification(key, &params, cx)
                {
                    return;
                }
                let target = key.as_ref().and_then(|k| self.live_session(k));
                if method == "session/update" {
                    match &target {
                        Some(session) => session.update(cx, |o, cx| {
                            o.view.queue_session_update(&params);
                            o.schedule_flush(cx);
                        }),
                        // No surface holds it yet (e.g. `launch` before its
                        // view exists): keep what it advertises.
                        None => self.note_early_commands(id, &params),
                    }
                }
                // Run state of any run, including ones other clients started.
                // Child links arrive as `subagent_update`s through the core.
                if method
                    .trim_start_matches('_')
                    .ends_with("session/stateUpdate")
                    && let Some(session) = &target
                {
                    session.update(cx, |o, cx| {
                        o.view.queue_state_update(&params);
                        o.schedule_flush(cx);
                    });
                }
                if method.ends_with("session/runtimeChanged") {
                    let sid = params
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let phase = params
                        .pointer("/runtime/phase")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if let Some(session) = &target {
                        session.update(cx, |o, cx| {
                            if let Some(rt) = params.get("runtime") {
                                o.view.queue_runtime(rt);
                            }
                            o.schedule_flush(cx);
                        });
                    }
                    if let Some(s) = self
                        .runtime
                        .get_mut(id)
                        .and_then(|rt| rt.catalog.sessions.iter_mut().find(|s| s.id == sid))
                    {
                        s.phase = phase;
                    }
                    cx.notify();
                }
                if method.ends_with("session/inputState")
                    && let Some(session) = &target
                {
                    let input_id = params
                        .get("input_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let delivery = params
                        .get("delivery")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let state = params
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    // The core lists the input for any client; an input
                    // sent from here waits for its submit response to
                    // learn its agent id, so an early state is kept.
                    session.update(cx, |o, cx| {
                        o.view.queue_input_state(&params);
                        o.view.note_input_state(&input_id, &delivery, &state);
                        o.schedule_flush(cx);
                    });
                }
                if method
                    .trim_start_matches('_')
                    .starts_with("querymt/elicitation/")
                    || method == "elicitation/complete"
                {
                    self.on_elicitation_notification(id, &method, &params);
                    cx.notify();
                }
                // Plans of listed sessions are patched in place; no re-list.
                if method.trim_start_matches('_') == "querymt/session/plansChanged" {
                    self.on_plans_changed(id, &params, cx);
                }
                if method.contains("runtimeChanged")
                    || method.contains("lifecycle")
                    || method.ends_with("session/update")
                {
                    self.schedule_sessions_refresh(id, Duration::from_millis(1200), cx);
                } else if method.trim_start_matches('_') == "querymt/session/pinsChanged" {
                    if let Some(key) = &key {
                        self.invalidate_reference_glance(key);
                    }
                    self.on_pins_changed(id, &params, cx);
                } else if mesh_live::is_membership_change(&method) {
                    self.on_mesh_membership_changed(id, cx);
                } else if method.trim_start_matches('_') == mesh_access::CHANGED {
                    self.on_peer_access_changed(id, &params, cx);
                } else if method.trim_start_matches('_') == "querymt/session/toolsChanged" {
                    self.on_tools_changed(id, &params, cx);
                } else if method.trim_start_matches('_') == "querymt/session/mcpAuthRequired" {
                    self.on_mcp_auth_required(id, &params, cx);
                } else if plugins::is_plugin_update(&method) {
                    self.on_plugin_update(id, &method, &params, cx);
                } else if method.trim_start_matches('_') == "querymt/schedules/changed" {
                    if self
                        .live(id, generation)
                        .is_some_and(|rt| rt.schedules.loaded || rt.schedules.loading)
                    {
                        self.refresh_schedules(id, cx);
                    }
                } else if method.ends_with("session/delegateModelsChanged") {
                    if let Some(key) = key.as_ref().filter(|_| target.is_some()) {
                        self.refresh_delegates(key, cx);
                    }
                } else if method.trim_start_matches('_') == recipes::PROGRESS {
                    self.on_recipe_progress(id, &params, cx);
                } else if method.contains("models/changed") {
                    // The agent rebuilt its catalog (credentials, plugins, mesh).
                    self.reload_models(id, cx);
                } else if method.contains("nodesChanged") {
                    self.refresh(id, cx);
                }
            }
        }
    }
}

/// Capabilities, models, sessions, mesh — each applied as soon as it arrives.
pub(super) async fn load_details(
    this: WeakEntity<AgentsStore>,
    id: String,
    generation: u64,
    rpc: Rc<RpcClient>,
    cx: &mut AsyncApp,
) {
    macro_rules! apply {
        ($f:expr) => {
            if this
                .update(cx, |s, cx| {
                    if let Some(rt) = s.live(&id, generation) {
                        #[allow(clippy::redundant_closure_call)]
                        ($f)(rt);
                        cx.notify();
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false)
                == false
            {
                return;
            }
        };
    }

    let caps = rpc
        .request("_querymt/capabilities", json!({}))
        .instrument(tracing::info_span!("agent.capabilities"))
        .await;
    let has_mesh = caps
        .as_ref()
        .ok()
        .and_then(|c| c.pointer("/features/mesh"))
        .and_then(Value::as_bool)
        == Some(true);
    let recovery = caps.as_ref().is_ok_and(supports_elicitation_recovery);
    let caps_error = caps.as_ref().err().map(ToString::to_string);
    apply!(|rt: &mut AgentRuntime| match caps {
        Ok(caps) => rt.connection.capabilities = Some(caps),
        Err(err) => rt.log_warn(format!("Capabilities unavailable: {err}")),
    });
    let _ = this.update(cx, |s, cx| {
        // What the agent can do is known now: open sessions use it.
        s.rebind_sessions(&id, false, cx);
        // So can a join that waited for this restart (or a link for an
        // agent): it needs nothing of the models and sessions read below.
        s.join_after_connect(&id, caps_error, cx);
    });
    if recovery {
        recover_elicitations(&this, &id, generation, &rpc, cx)
            .instrument(tracing::info_span!("agent.recover_elicitations"))
            .await;
    }

    // Pending until hydrated: a `models/changed` meanwhile is read after it,
    // and a later read's answer is not replaced by this one.
    let Ok(Some(read)) = this.update(cx, |s, cx| {
        let read = s.live(&id, generation).map(AgentRuntime::begin_models_read);
        cx.notify();
        read
    }) else {
        return;
    };
    let models = fetch_models(&rpc, ModelsRead::Current)
        .instrument(tracing::info_span!("agent.models"))
        .await;
    let parsed = models.as_ref().ok().cloned();
    apply!(|rt: &mut AgentRuntime| {
        rt.models_state.models_loaded = true;
        match models {
            Ok(models) => rt.apply_models_read(read, models),
            Err(err) => rt.log_warn(format!("Models unavailable: {err}")),
        }
    });
    // Capabilities (context window, modalities) come from a second call; apply
    // them once they arrive so the list is usable immediately.
    if let Some(models) = parsed.filter(|m| !m.models.is_empty()) {
        let models = models
            .hydrated(&rpc)
            .instrument(tracing::info_span!("agent.model_info"))
            .await;
        apply!(|rt: &mut AgentRuntime| rt.apply_models_read(read, models));
    }
    apply!(|rt: &mut AgentRuntime| rt.end_models_read(read));
    let _ = this.update(cx, |s, cx| s.after_models_read(&id, generation, cx));

    // The whole catalog, so lifecycle tab counts and search cover every session.
    let catalog_span = tracing::info_span!(
        "sessions.catalog",
        sessions.count = tracing::field::Empty,
        sessions.apply_ms = tracing::field::Empty,
    );
    // The first page (most recent sessions) is shown at once: the sidebar,
    // the Sessions page and deep links need only it. Paging the whole catalog
    // took ~15s for ~6k sessions and blocked all of them until it finished.
    let remote_nodes = this
        .read_with(cx, |s, _| s.prefs.remote_node_ids())
        .unwrap_or_default();
    let scope = root_scope(&remote_nodes);
    let first = titles::read_catalog(&this, &id, generation, cx, || {
        fetch_session_page(&rpc, &id, Some(&scope), None)
    })
    .instrument(catalog_span.clone())
    .await;
    let next = first.as_ref().ok().and_then(|(_, next)| next.clone());
    let apply_started = now_ms();
    apply!(|rt: &mut AgentRuntime| match first {
        Ok((sessions, _)) => {
            rt.catalog.sessions = sessions;
            rt.catalog.sessions_loaded = true;
            rt.catalog.catalog_loading = next.is_some();
            rt.catalog.sessions_error = None;
            // Expanded children reload on next expansion.
            rt.catalog.children.clear();
        }
        Err(err) => {
            rt.log_warn(format!("Sessions unavailable: {err}"));
            rt.catalog.sessions_loaded = true;
            rt.catalog.catalog_loading = false;
            rt.catalog.sessions_error = Some(err);
        }
    });
    catalog_span.record("sessions.apply_ms", now_ms() - apply_started);

    // The rest of the catalog (tab counts, search) loads alongside the
    // extras, each page shown as it arrives (as the desktop app does).
    let rest = {
        let (rpc, id, span) = (rpc.clone(), id.clone(), catalog_span.clone());
        let (this, mut cx2) = (this.clone(), cx.clone());
        async move {
            let Some(cursor) = next else {
                return Ok(());
            };
            let mut cursor = Some(cursor);
            for _ in 1..CATALOG_PAGES {
                let Some(current) = cursor.take() else { break };
                // The agent answers a `session/load` far slower while catalog
                // pages are in flight (6.1s instead of 0.3s): let an open
                // session load first.
                while this
                    .read_with(&cx2, |s, cx| s.any_session_loading(cx))
                    .unwrap_or(false)
                {
                    cx2.background_executor()
                        .timer(Duration::from_millis(50))
                        .await;
                }
                let (page, next) = titles::read_catalog(&this, &id, generation, &cx2, || {
                    fetch_session_page(&rpc, &id, Some(&scope), Some(&current))
                })
                .await?;
                let live = this
                    .update(&mut cx2, |s, cx| {
                        let Some(rt) = s.live(&id, generation) else {
                            return false;
                        };
                        // Entries listed meanwhile (a refresh) are newer: keep them.
                        let known: std::collections::HashSet<&str> =
                            rt.catalog.sessions.iter().map(|s| s.id.as_str()).collect();
                        let older: Vec<SessionSummary> = page
                            .into_iter()
                            .filter(|s| !known.contains(s.id.as_str()))
                            .collect();
                        merge_sessions(rt, older);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !live {
                    return Ok(());
                }
                // A repeated cursor would loop forever; stop instead.
                cursor = next.filter(|n| *n != current);
            }
            Ok::<_, String>(())
        }
        .instrument(span)
    };
    let extras = load_extras(
        this.clone(),
        id.clone(),
        generation,
        rpc.clone(),
        has_mesh,
        cx,
    )
    .instrument(tracing::info_span!("agent.extras"));
    let (rest, ()) = futures::join!(rest, extras);
    apply!(|rt: &mut AgentRuntime| {
        rt.catalog.catalog_loading = false;
        if let Err(err) = rest {
            rt.log_warn(format!("Older sessions unavailable: {err}"));
        }
    });
    // Separate from the extras: one provider may take seconds to answer.
    let _ = this.update(cx, |s, cx| s.load_accounts(&id, false, cx));
    if let Ok(Some(count)) = this.read_with(cx, |s, _| {
        s.runtime.get(&id).map(|rt| rt.catalog.sessions.len())
    }) {
        catalog_span.record("sessions.count", count);
    }
    drop(catalog_span);
    apply!(|rt: &mut AgentRuntime| {
        rt.connection.busy = false;
        let summary = format!(
            "Loaded control API v{}, {} models, {} sessions",
            rt.control_version().map_or("?".into(), |v| v.to_string()),
            rt.models_state.models.len(),
            rt.catalog.sessions.len()
        );
        rt.log(summary);
    });
}

/// Delay before automatic reconnect attempt `attempt` (0-based): doubling
/// from 250 ms, capped at 8 s, as the web client does.
pub(super) fn reconnect_delay(attempt: u32) -> std::time::Duration {
    let ms = (250u64 << attempt.min(5)).min(8_000);
    std::time::Duration::from_millis(ms)
}

/// Mesh status/nodes/invites, provider auth and profiles; each applied as it arrives.
pub(super) async fn load_extras(
    this: WeakEntity<AgentsStore>,
    id: String,
    generation: u64,
    rpc: Rc<RpcClient>,
    has_mesh: bool,
    cx: &mut AsyncApp,
) {
    let apply = |f: Box<dyn FnOnce(&mut AgentRuntime)>, cx: &mut AsyncApp| -> bool {
        this.update(cx, |s, cx| {
            let Some(rt) = s.live(&id, generation) else {
                return false;
            };
            f(rt);
            cx.notify();
            true
        })
        .unwrap_or(false)
    };
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);

    if has_mesh {
        let status = rpc.request("_querymt/mesh/status", json!({})).await;
        let ok = apply(
            Box::new(move |rt| {
                if let Ok(m) = status {
                    let relays = m
                        .pointer("/iroh/relays")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(|r| {
                            (
                                r.get("url")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                                r.get("connected").and_then(Value::as_bool).unwrap_or(false),
                            )
                        })
                        .collect();
                    rt.mesh_state.mesh = Some(MeshStatus {
                        enabled: m.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                        peer_id: m.get("peer_id").and_then(Value::as_str).map(str::to_owned),
                        hostname: m.get("hostname").and_then(Value::as_str).map(str::to_owned),
                        peers: m
                            .get("known_peer_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                        transport: m
                            .get("transport")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        relays,
                        scopes: m
                            .get("scopes")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|s| {
                                Some(MeshScope {
                                    kind: text(s, "kind")?,
                                    id: text(s, "id")?,
                                    name: text(s, "name").or_else(|| text(s, "mesh_name")),
                                    role: text(s, "role"),
                                })
                            })
                            .collect(),
                    });
                }
            }),
            cx,
        );
        if !ok {
            return;
        }
        let nodes = rpc.request("_querymt/mesh/nodes", json!({})).await;
        let invites = rpc.request("_querymt/mesh/listInvites", json!({})).await;
        if !apply(
            Box::new(move |rt| {
                if let Ok(v) = nodes {
                    rt.mesh_state.mesh_nodes = v
                        .get("nodes")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|n| {
                            Some(MeshNode {
                                id: text(n, "id")?,
                                label: text(n, "label").unwrap_or_default(),
                                active_sessions: n
                                    .get("active_sessions")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0),
                                capabilities: strs(n.get("capabilities")),
                                transport: text(n, "transport").unwrap_or_default(),
                            })
                        })
                        .collect();
                    rt.mesh_state
                        .mesh_nodes
                        .sort_by_key(|a| a.label.to_lowercase());
                    rt.remember_peer_labels();
                    rt.name_model_nodes();
                    rt.mesh_state.managed_peers = mesh_access::managed_peers(&v);
                }
                if let Ok(v) = invites {
                    let num = |i: &Value, k: &str| i.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                    rt.mesh_state.mesh_invites = v
                        .get("invites")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|i| {
                            Some(MeshInvite {
                                id: text(i, "invite_id")?,
                                mesh_name: text(i, "mesh_name"),
                                expires_at: num(i, "expires_at"),
                                max_uses: num(i, "max_uses") as u64,
                                uses_remaining: num(i, "uses_remaining") as u64,
                                status: text(i, "status").unwrap_or_default(),
                                created_at: num(i, "created_at"),
                            })
                        })
                        .collect();
                }
            }),
            cx,
        ) {
            return;
        }
        // What each listed peer and this machine share with each other.
        let _ = this.update(cx, |s, cx| s.load_all_peer_sharing(&id, cx));
    }

    let auth = rpc.request("_querymt/auth/status", json!({})).await;
    let profiles = rpc.request("_querymt/profiles", json!({})).await;
    apply(
        Box::new(move |rt| {
            rt.auth_state.providers_loaded = true;
            rt.auth_state.providers_error = auth.as_ref().err().map(ToString::to_string);
            if let Ok(v) = auth {
                (rt.auth_state.providers, rt.auth_state.mcp_servers) = parse_auth_status(&v);
            }
            if let Ok(v) = profiles {
                rt.auth_state.profiles = parse_profiles(&v);
                rt.auth_state.active_profile = v
                    .get("active_profile_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
        }),
        cx,
    );
    // The connectors are part of what open sessions send.
    let _ = this.update(cx, |s, cx| s.sync_mcp_snapshots(cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_backs_off_like_the_web_client() {
        let ms: Vec<u128> = (0..8).map(|a| reconnect_delay(a).as_millis()).collect();
        assert_eq!(ms, [250, 500, 1000, 2000, 4000, 8000, 8000, 8000]);
    }

    /// An extension call answered after its connection was replaced changes
    /// nothing: no error, no `then`, and the same action started on the new
    /// connection stays pending.
    #[gpui_kit::test]
    fn ext_answer_from_an_old_connection_is_ignored(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = cx.new(|_| automations::schedule_ui_fixture());
        let (old_rpc, old_requests) =
            cx.update(|cx| store.update(cx, |s, _| s.rpc_for_test("test-agent")));
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.create_invite("test-agent", "1h", None, None, cx)
            })
        });
        cx.run_until_parked();
        let old_invite: Value = serde_json::from_str(&old_requests.try_recv().unwrap()).unwrap();

        // Reconnect: the old request fails as the old client closes, and the
        // same action starts on the new connection before that failure lands.
        let (rpc, requests) = cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.disconnect("test-agent", cx);
                let link = s.rpc_for_test("test-agent");
                s.runtime_mut_for_test("test-agent").connection.state = ConnState::Connected;
                s.create_invite("test-agent", "1h", None, None, cx);
                link
            })
        });
        cx.run_until_parked();
        // A late answer to the old request cannot reach the new client either.
        old_rpc.handle(&json!({ "id": old_invite["id"], "result": { "url": "old" } }).to_string());
        cx.run_until_parked();
        cx.update(|cx| {
            let rt = store.read(cx).runtime("test-agent").unwrap();
            assert_eq!(rt.action_error, None, "the old failure is not reported");
            assert!(
                rt.pending.contains("invite"),
                "the new call is still in flight"
            );
            assert_eq!(rt.mesh_state.last_invite, None);
        });

        // The current connection's answer applies as usual.
        let invite: Value = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
        assert_eq!(invite["method"], "_querymt/mesh/createInvite");
        rpc.handle(&json!({ "id": invite["id"], "result": { "url": "new" } }).to_string());
        cx.run_until_parked();
        cx.update(|cx| {
            let rt = store.read(cx).runtime("test-agent").unwrap();
            assert!(!rt.pending.contains("invite"));
            assert_eq!(rt.mesh_state.last_invite.as_deref(), Some("new"));
        });
    }
}
