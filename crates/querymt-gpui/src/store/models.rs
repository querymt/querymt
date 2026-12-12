use super::*;

/// A load response larger than this is decoded off the UI thread (native).
pub(crate) const HYDRATE_BYTES: usize = 256 * 1024;

impl AgentsStore {
    /// Display name of the mesh node serving `m` on `agent`: the catalog's
    /// label, else [`AgentRuntime::peer_name`]. `None` for the agent's own
    /// models.
    pub fn model_node_name(&self, agent: &str, m: &Model) -> Option<String> {
        let id = m.node_id.as_deref()?;
        m.raw
            .get("node_label")
            .and_then(Value::as_str)
            .filter(|label| !label.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| Some(self.runtime(agent)?.peer_name(id)))
            .or_else(|| Some(crate::util::short_peer(id)))
    }

    pub fn models(&self, id: &str) -> &[Model] {
        self.runtime.get(id).map_or(&[], |r| &r.models_state.models)
    }

    /// The model a launch starts on: `choice` (a selection key) when the
    /// agent lists it, else the launch default.
    pub fn model_to_launch(
        &self,
        agent_id: &str,
        mode: &str,
        choice: Option<&str>,
    ) -> Option<&Model> {
        choice
            .and_then(|key| find_model(self.models(agent_id), key))
            .or_else(|| self.launch_model(agent_id, mode))
    }

    /// The model last picked in `mode` on the agent, when the agent offers
    /// it (exactly: a model whose machine is gone is absent, never replaced
    /// by the same model on another machine).
    pub fn mode_pick(&self, agent_id: &str, mode: &str) -> Option<&Model> {
        let key = self.prefs.mode_picks.get(agent_id)?.get(mode)?;
        find_model_exact(self.models(agent_id), key)
    }

    /// The model a new session in `mode` starts on: the mode's pick, else the
    /// one last chosen for new sessions, else the agent's first.
    pub fn launch_model(&self, agent_id: &str, mode: &str) -> Option<&Model> {
        let models = self.models(agent_id);
        self.mode_pick(agent_id, mode)
            .or_else(|| {
                self.prefs
                    .launch_models
                    .get(agent_id)
                    .and_then(|key| find_model(models, key))
            })
            .or_else(|| models.first())
    }

    /// The agent's recent picks (at most five, newest first) that its catalog
    /// resolves.
    pub fn recent_models(&self, agent_id: &str) -> Vec<&Model> {
        let models = self.models(agent_id);
        self.prefs
            .recent_models
            .get(agent_id)
            .into_iter()
            .flatten()
            .filter_map(|key| find_model(models, key))
            .collect()
    }

    /// Record an explicit pick of `key` (a selection key): first in the
    /// agent's recent picks and, when a mode is given, that mode's model.
    /// The one place that writes either; saves.
    pub fn note_pick(&mut self, agent_id: &str, mode: Option<&str>, key: &str) {
        self.prefs.record_pick(agent_id, mode, key);
        self.save();
    }

    /// A model picked for new sessions in `mode` (a selection key): the
    /// mode's model, a recent pick, and the model last chosen for new
    /// sessions.
    pub fn choose_launch_model(
        &mut self,
        agent_id: &str,
        mode: &str,
        key: String,
        cx: &mut Context<Self>,
    ) {
        self.prefs
            .launch_models
            .insert(agent_id.to_string(), key.clone());
        self.note_pick(agent_id, Some(mode), &key);
        cx.notify();
    }

    /// Ask the agent to rebuild its model catalog and answer with the rebuilt
    /// one, then take the list and its capabilities.
    pub fn refresh_models(&mut self, id: &str, cx: &mut Context<Self>) {
        self.load_models(id, ModelsRead::Rebuild, cx);
    }

    /// Re-read the agent's current model catalog (after `models/changed`).
    /// A read already in flight is followed by one more, so the last change
    /// is not missed; models, not sessions or capabilities, are re-read.
    pub fn reload_models(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        if rt.pending.contains("models") {
            rt.models_state.models_reload_queued = true;
            return;
        }
        self.load_models(id, ModelsRead::Current, cx);
    }

    fn load_models(&mut self, id: &str, read: ModelsRead, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        let Some(rpc) = rt.connection.rpc.clone().filter(|_| rt.is_connected()) else {
            return;
        };
        let (generation, id) = (rt.connection.generation, id.to_string());
        let seq = rt.begin_models_read();
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let models = match fetch_models(&rpc, read).await {
                Ok(models) => models,
                Err(err) => {
                    let _ = this.update(cx, |s, cx| {
                        if let Some(rt) = s.live(&id, generation) {
                            rt.log_warn(format!("Models unavailable: {err}"));
                            rt.end_models_read(seq);
                        }
                        s.after_models_read(&id, generation, cx);
                        cx.notify();
                    });
                    return;
                }
            };
            let models = models.hydrated(&rpc).await;
            let _ = this.update(cx, |s, cx| {
                if let Some(rt) = s.live(&id, generation) {
                    rt.apply_models_read(seq, models);
                    rt.end_models_read(seq);
                }
                s.after_models_read(&id, generation, cx);
                cx.notify();
            });
        });
        rt.connection.tasks.retain(|t| !t.is_ready());
        rt.connection.tasks.push(task);
    }

    /// Runs the read that a `models/changed` queued during the last one.
    pub(super) fn after_models_read(&mut self, id: &str, generation: u64, cx: &mut Context<Self>) {
        if self
            .live(id, generation)
            .is_some_and(|rt| rt.models_state.models_reload_queued)
        {
            self.reload_models(id, cx);
        }
    }

    /// The model of `view`, with a node only when it is not the agent's own
    /// machine.
    pub fn session_model_key(&self, view: &SessionView) -> Option<String> {
        let own = self
            .runtime(&view.agent_id)
            .and_then(|rt| rt.mesh_state.mesh.as_ref())
            .and_then(|m| m.peer_id.as_deref());
        let node = view.model_node.as_deref().filter(|n| Some(*n) != own);
        Some(model_key(view.model.as_deref()?, node))
    }

    /// The model of `view` in its agent's catalog.
    pub fn session_model(&self, view: &SessionView) -> Option<&Model> {
        find_model(self.models(&view.agent_id), &self.session_model_key(view)?)
    }

    /// Change a session's model. `pick`: it is an explicit pick, so it is
    /// the mode's model and a recent pick; the switch that follows a mode
    /// change writes no preference.
    pub(super) fn apply_session_model(
        &mut self,
        session: &Entity<OpenSession>,
        model: Model,
        pick: bool,
        cx: &mut Context<Self>,
    ) {
        let key = model.key();
        if pick {
            let o = session.read(cx);
            let (agent_id, mode) = (o.key.agent.to_string(), o.view.mode.clone());
            self.note_pick(&agent_id, mode.as_deref(), &key);
            cx.notify();
        }
        // The session's memory of the mode takes the model once the agent
        // confirms it (`OpenSession::set_option`).
        session.update(cx, |o, cx| {
            o.set_option("model", &key, Some(model), None, cx)
        });
    }

    /// The agent confirmed a mode change the user made: end the session on
    /// the app's target, whatever model the agent moved it to: the model it
    /// last had in `mode`, else the mode's pick, else `before`, the model it
    /// had (mode-models). Writes no preference.
    pub(super) fn follow_mode(
        &mut self,
        session: &Entity<OpenSession>,
        mode: &str,
        before: &str,
        cx: &mut Context<Self>,
    ) {
        let o = session.read(cx);
        if o.view.mode.as_deref() != Some(mode) || o.link().rpc.is_none() {
            return;
        }
        let agent_id = o.key.agent.to_string();
        let models = self.models(&agent_id);
        let current = self.session_model_key(&o.view);
        let pending = o.view.pending_options.contains("model");
        let target = o
            .mode_model(mode)
            .and_then(|key| find_model_exact(models, key))
            .or_else(|| self.mode_pick(&agent_id, mode))
            .or_else(|| {
                (!before.is_empty())
                    .then(|| find_model_exact(models, before))
                    .flatten()
            })
            .cloned();
        let Some(target) = target else { return };
        // With a model change still unconfirmed, the target must supersede
        // it (it waits and is sent unless the session ends on it anyway).
        if !pending && current.as_deref() == Some(target.key().as_str()) {
            return;
        }
        self.apply_session_model(session, target, false, cx);
    }
}

/// Which catalog [`fetch_models`] reads.
#[derive(Clone, Copy, Debug)]
pub(super) enum ModelsRead {
    /// The agent's current catalog (`_querymt/models`).
    Current,
    /// A rebuilt catalog: `_querymt/refreshModels` answers once the rebuild
    /// completed (agents that ignore `wait_for_completion` answer at once and
    /// announce the rebuilt catalog with `models/changed`).
    Rebuild,
}

/// The models of a `_querymt/models` or `refreshModels` answer and the
/// providers whose listing failed.
#[derive(Clone, Debug, Default)]
pub(super) struct ModelsAnswer {
    pub(super) models: Vec<Model>,
    pub(super) errors: std::collections::BTreeMap<String, String>,
}

impl ModelsAnswer {
    fn parse(v: &Value) -> Self {
        Self {
            models: parse_models(v),
            errors: parse_provider_errors(v),
        }
    }

    pub(super) async fn hydrated(self, rpc: &RpcClient) -> Self {
        if self.models.is_empty() {
            return self;
        }
        Self {
            models: hydrate_model_info(rpc, self.models).await,
            errors: self.errors,
        }
    }
}

pub(super) async fn fetch_models(
    rpc: &RpcClient,
    read: ModelsRead,
) -> Result<ModelsAnswer, String> {
    let answer = match read {
        ModelsRead::Current => rpc.request("_querymt/models", json!({})).await,
        ModelsRead::Rebuild => {
            rpc.request(
                "_querymt/refreshModels",
                json!({ "wait_for_completion": true }),
            )
            .await
        }
    };
    answer.map(|v| ModelsAnswer::parse(&v))
}

/// Models of a `_querymt/models` (or `refreshModels`) response.
pub(super) fn parse_models(v: &Value) -> Vec<Model> {
    v.get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let s = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_owned);
            let id = s("id")?;
            let model =
                s("model").unwrap_or_else(|| id.rsplit('/').next().unwrap_or(&id).to_string());
            Some(Model {
                label: s("label").unwrap_or_else(|| model.clone()),
                provider: s("provider").unwrap_or_default(),
                model,
                node: s("node_label")
                    .filter(|l| !l.trim().is_empty())
                    .or_else(|| s("node_id").map(|n| crate::util::short_peer(&n))),
                node_id: s("node_id"),
                context: None,
                modalities: Vec::new(),
                raw: m.clone(),
                id,
            })
        })
        .collect()
}

/// Fill `context` and `modalities` from `_querymt/modelInfo`; models stay as they are on failure.
pub(super) async fn hydrate_model_info(rpc: &RpcClient, mut models: Vec<Model>) -> Vec<Model> {
    let mut seen = std::collections::HashSet::new();
    let identities: Vec<Value> = models
        .iter()
        .filter(|m| seen.insert(format!("{}/{}", m.provider, m.model)))
        .map(|m| json!({ "provider": m.provider, "model": m.model }))
        .collect();
    let Ok(resp) = rpc
        .request("_querymt/modelInfo", json!({ "models": identities }))
        .await
    else {
        return models;
    };
    let Some(infos) = resp.get("models").and_then(Value::as_object) else {
        return models;
    };
    for m in &mut models {
        let Some(info) = infos
            .get(&format!("{}/{}", m.provider, m.model))
            .filter(|i| !i.is_null())
        else {
            continue;
        };
        // The wire shape is flat (`limit`, `modalities`) but older agents nest it.
        m.context = info
            .pointer("/limit/context")
            .or_else(|| info.pointer("/limits/context"))
            .and_then(Value::as_u64);
        let input = info
            .pointer("/modalities/input")
            .or_else(|| info.pointer("/capabilities/modalities/input"));
        m.modalities = input
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        m.modalities.dedup();
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `querymt/models/changed` re-reads only the models (not capabilities
    /// or sessions), and takes the providers whose listing failed.
    #[gpui_kit::test]
    fn models_changed_rereads_the_models_and_their_errors(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        const ID: &str = "test-agent";
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test(ID);
        let store = cx.update(|cx| cx.new(|_| store));

        store.update(cx, |s, cx| {
            s.notify_for_test(
                ID,
                "_querymt/models/changed",
                json!({"reason": "refresh_completed"}),
                cx,
            );
            // A second announcement during the read is queued, not sent.
            s.notify_for_test(ID, "querymt/models/changed", json!({}), cx);
        });
        cx.run_until_parked();
        let read = next_request(&requests);
        assert_eq!(read["method"], "_querymt/models");
        assert!(requests.try_recv().is_err(), "one read at a time");

        rpc.handle(
            &json!({"id": read["id"], "result": {
                "models": [{ "id": "anthropic/claude-x", "provider": "anthropic", "model": "claude-x" }],
                "meta": { "provider_errors": { "openai": "401 Unauthorized" } }
            }})
            .to_string(),
        );
        cx.run_until_parked();
        let info = next_request(&requests);
        assert_eq!(info["method"], "_querymt/modelInfo");
        rpc.handle(&json!({"id": info["id"], "result": {"models": {}}}).to_string());
        cx.run_until_parked();
        store.read_with(cx, |s, _| {
            let rt = s.runtime(ID).unwrap();
            assert_eq!(rt.models_state.models.len(), 1);
            assert_eq!(rt.models_state.models[0].id, "anthropic/claude-x");
            assert_eq!(
                rt.models_state
                    .model_errors
                    .get("openai")
                    .map(String::as_str),
                Some("401 Unauthorized")
            );
        });
        // The queued announcement is read now.
        assert_eq!(next_request(&requests)["method"], "_querymt/models");
    }

    /// The refresh button asks for the rebuilt catalog and takes its answer.
    #[gpui_kit::test]
    fn refresh_models_waits_for_the_rebuilt_catalog(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        const ID: &str = "test-agent";
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test(ID);
        let store = cx.update(|cx| cx.new(|_| store));
        store.update(cx, |s, cx| {
            s.runtime_mut_for_test(ID)
                .models_state
                .model_errors
                .insert("anthropic".into(), "old".into());
            s.refresh_models(ID, cx);
        });
        cx.run_until_parked();
        let refresh = next_request(&requests);
        assert_eq!(refresh["method"], "_querymt/refreshModels");
        assert_eq!(refresh["params"]["wait_for_completion"], true);
        rpc.handle(
            &json!({"id": refresh["id"], "result": {
                "models": [], "meta": { "provider_errors": {} }
            }})
            .to_string(),
        );
        cx.run_until_parked();
        assert!(
            requests.try_recv().is_err(),
            "no fallback read and nothing to hydrate"
        );
        store.read_with(cx, |s, _| {
            assert!(
                s.runtime(ID).unwrap().models_state.model_errors.is_empty(),
                "errors cleared"
            );
        });
    }

    /// Every request the store sent so far, as JSON.
    fn sent_requests(requests: &async_channel::Receiver<String>) -> Vec<Value> {
        std::iter::from_fn(|| requests.try_recv().ok())
            .map(|r| serde_json::from_str(&r).unwrap())
            .collect()
    }

    /// Starts `load_details` for `ID` and answers its capabilities read;
    /// returns the first models read it sent.
    fn start_load_details(
        store: &gpui_kit::Entity<AgentsStore>,
        rpc: &Rc<crate::rpc::RpcClient>,
        requests: &async_channel::Receiver<String>,
        cx: &mut gpui_kit::TestAppContext,
    ) -> Value {
        const ID: &str = "test-agent";
        let details_rpc = rpc.clone();
        store.update(cx, |s, cx| {
            let generation = s.runtime(ID).unwrap().connection.generation;
            cx.spawn(async move |this, cx| {
                load_details(this, ID.into(), generation, details_rpc, cx).await;
            })
            .detach();
        });
        cx.run_until_parked();
        let caps = next_request(requests);
        assert_eq!(caps["method"], "_querymt/capabilities");
        rpc.handle(&json!({"id": caps["id"], "result": {}}).to_string());
        cx.run_until_parked();
        let read = next_request(requests);
        assert_eq!(read["method"], "_querymt/models");
        read
    }

    /// The first models read is pending until its `modelInfo` came back: a
    /// `models/changed` meanwhile is read after it, not alongside it.
    #[gpui_kit::test]
    fn models_changed_during_the_first_read_waits_for_its_model_info(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::AppContext as _;
        const ID: &str = "test-agent";
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test(ID);
        let store = cx.update(|cx| cx.new(|_| store));
        let read = start_load_details(&store, &rpc, &requests, cx);

        store.update(cx, |s, cx| {
            s.notify_for_test(ID, "querymt/models/changed", json!({}), cx);
        });
        cx.run_until_parked();
        assert!(requests.try_recv().is_err(), "queued behind the first read");
        rpc.handle(
            &json!({"id": read["id"], "result": {
                "models": [{ "id": "anthropic/claude-a", "provider": "anthropic", "model": "claude-a" }]
            }})
            .to_string(),
        );
        cx.run_until_parked();
        let info = next_request(&requests);
        assert_eq!(info["method"], "_querymt/modelInfo");
        store.update(cx, |s, cx| {
            assert!(s.runtime(ID).unwrap().pending.contains("models"));
            // Also during the hydration: still queued, not sent.
            s.notify_for_test(ID, "querymt/models/changed", json!({}), cx);
        });
        cx.run_until_parked();
        assert!(requests.try_recv().is_err(), "queued during the modelInfo");

        rpc.handle(&json!({"id": info["id"], "result": {"models": {}}}).to_string());
        cx.run_until_parked();
        let sent = sent_requests(&requests);
        assert_eq!(
            sent.iter()
                .filter(|r| r["method"] == "_querymt/models")
                .count(),
            1,
            "the queued change is read once, after the first read: {sent:?}"
        );
    }

    /// A catalog a later read applied (here a refresh) is not replaced by
    /// the first read's late `modelInfo` answer, nor are its errors.
    #[gpui_kit::test]
    fn the_first_read_does_not_replace_a_later_catalog(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        const ID: &str = "test-agent";
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test(ID);
        let store = cx.update(|cx| cx.new(|_| store));
        let read = start_load_details(&store, &rpc, &requests, cx);

        rpc.handle(
            &json!({"id": read["id"], "result": {
                "models": [{ "id": "anthropic/claude-a", "provider": "anthropic", "model": "claude-a" }],
                "meta": { "provider_errors": { "openai": "old" } }
            }})
            .to_string(),
        );
        cx.run_until_parked();
        let first_info = next_request(&requests);
        assert_eq!(first_info["method"], "_querymt/modelInfo");

        store.update(cx, |s, cx| s.refresh_models(ID, cx));
        cx.run_until_parked();
        let refresh = next_request(&requests);
        assert_eq!(refresh["method"], "_querymt/refreshModels");
        rpc.handle(
            &json!({"id": refresh["id"], "result": {
                "models": [{ "id": "openai/gpt-b", "provider": "openai", "model": "gpt-b" }],
                "meta": { "provider_errors": {} }
            }})
            .to_string(),
        );
        cx.run_until_parked();
        let refresh_info = next_request(&requests);
        assert_eq!(refresh_info["method"], "_querymt/modelInfo");
        rpc.handle(&json!({"id": refresh_info["id"], "result": {"models": {}}}).to_string());
        cx.run_until_parked();

        // The first read's hydration answers last.
        rpc.handle(&json!({"id": first_info["id"], "result": {"models": {}}}).to_string());
        cx.run_until_parked();
        store.read_with(cx, |s, _| {
            let rt = s.runtime(ID).unwrap();
            let ids: Vec<_> = rt
                .models_state
                .models
                .iter()
                .map(|m| m.id.as_str())
                .collect();
            assert_eq!(ids, ["openai/gpt-b"]);
            assert!(
                rt.models_state.model_errors.is_empty(),
                "{:?}",
                rt.models_state.model_errors
            );
            assert!(!rt.pending.contains("models"));
        });
    }

    #[test]
    fn same_model_on_two_machines_stays_distinct() {
        let models = parse_models(&json!({ "models": [
            { "id": "codex/gpt-6.1-sol", "provider": "codex", "model": "gpt-6.1-sol" },
            { "id": "codex/gpt-6.1-sol", "provider": "codex", "model": "gpt-6.1-sol",
              "node_id": "peer-thor", "node_label": "thor" },
        ]}));
        let (local, remote) = (&models[0], &models[1]);
        assert_eq!(local.key(), "codex/gpt-6.1-sol");
        assert_ne!(local.key(), remote.key());
        assert_eq!(
            find_model(&models, &remote.key()).unwrap().node.as_deref(),
            Some("thor")
        );
        assert!(find_model(&models, &local.key()).unwrap().node_id.is_none());
        // A bare id saved before keys had nodes prefers the agent's own model.
        assert!(find_model(&models[1..], "codex/gpt-6.1-sol").is_some());
        assert_eq!(remote.describe(), "gpt-6.1-sol from codex on thor");

        let mut store = automations::schedule_ui_fixture();
        store
            .runtime
            .entry("a".into())
            .or_default()
            .models_state
            .models = models.clone();
        store.note_pick("a", None, &remote.key());
        store.note_pick("a", None, &local.key());
        let recent: Vec<String> = store.recent_models("a").iter().map(|m| m.key()).collect();
        assert_eq!(recent, [local.key(), remote.key()]);
    }

    /// A store whose agent `a` offers the models `ids` (a mesh node's copy of
    /// `qwen3` is `thor/qwen3`).
    fn model_store(ids: &[&str]) -> AgentsStore {
        let entries: Vec<Value> = ids
            .iter()
            .map(|id| match id.strip_prefix("thor/") {
                Some(bare) => json!({ "id": bare, "provider": "p", "model": bare,
                                      "node_id": "peer-thor", "node_label": "thor" }),
                None => json!({ "id": id, "provider": "p", "model": id }),
            })
            .collect();
        let mut store = automations::schedule_ui_fixture();
        store
            .runtime
            .entry("a".into())
            .or_default()
            .models_state
            .models = parse_models(&json!({ "models": entries }));
        store
    }

    fn picked(store: &AgentsStore, mode: &str) -> Option<String> {
        store.mode_pick("a", mode).map(Model::key)
    }

    #[test]
    fn mode_model_after_a_restart() {
        let mut store = model_store(&["m1", "m2"]);
        store.note_pick("a", Some("plan"), "m1");
        store.note_pick("a", Some("build"), "m2");
        let text = serde_json::to_string(&store.prefs).unwrap();
        assert!(text.contains("mode_picks"));
        let back: Prefs = serde_json::from_str(&text).unwrap();
        assert_eq!(back.mode_picks, store.prefs.mode_picks);
        assert_eq!(back.recent_models, store.prefs.recent_models);
        store.prefs = back;
        assert_eq!(picked(&store, "plan").as_deref(), Some("m1"));
        assert_eq!(picked(&store, "build").as_deref(), Some("m2"));
    }

    /// A file written without the key, or by the first implementation (with
    /// `mode_models` lists), gives no mode a model.
    #[test]
    fn preferences_without_the_key() {
        let prefs: Prefs = serde_json::from_str(
            r#"{"launch_models":{"a":"m1"},"recent_models":{"a":["m1"]},
                "mode_models":{"a":{"plan":["m0"]}}}"#,
        )
        .unwrap();
        assert!(prefs.mode_picks.is_empty());
        let mut store = model_store(&["m0", "m1"]);
        store.prefs = prefs;
        for mode in ["build", "plan", "review"] {
            assert!(store.mode_pick("a", mode).is_none());
            assert_eq!(
                store.launch_model("a", mode).map(Model::key).as_deref(),
                Some("m1")
            );
        }
    }

    #[test]
    fn a_pick_is_recent_and_the_modes_model() {
        let mut store = model_store(&[]);
        for id in ["a", "b", "c", "d", "e", "f"] {
            store.note_pick("a", Some("build"), id);
        }
        assert_eq!(store.prefs.mode_picks["a"]["build"], "f");
        assert_eq!(store.prefs.recent_models["a"], ["f", "e", "d", "c", "b"]);
        // Without a mode only the recent list changes.
        store.note_pick("a", None, "c");
        assert_eq!(store.prefs.recent_models["a"], ["c", "f", "e", "d", "b"]);
        assert_eq!(store.prefs.mode_picks["a"]["build"], "f");
    }

    #[test]
    fn same_model_on_two_machines() {
        let mut store = model_store(&["qwen3", "thor/qwen3"]);
        let thor = store.models("a")[1].key();
        assert_ne!(thor, "qwen3");
        store.note_pick("a", Some("build"), &thor);
        let best = store.mode_pick("a", "build").unwrap();
        assert_eq!(best.node_id.as_deref(), Some("peer-thor"));
        assert_eq!(store.prefs.mode_picks["a"]["build"], thor);
    }

    #[test]
    fn model_no_longer_offered() {
        let mut store = model_store(&["a", "b"]);
        store.prefs.launch_models.insert("a".into(), "b".into());
        store.note_pick("a", Some("plan"), "a");
        let shown = |s: &AgentsStore| s.launch_model("a", "plan").map(Model::key);
        assert_eq!(shown(&store).as_deref(), Some("a"));
        let all = store.runtime["a"].models_state.models.clone();
        store.runtime.get_mut("a").unwrap().models_state.models = all[1..].to_vec();
        assert_eq!(shown(&store).as_deref(), Some("b"));
        assert_eq!(store.prefs.mode_picks["a"]["plan"], "a", "kept");
        store.runtime.get_mut("a").unwrap().models_state.models = all;
        assert_eq!(shown(&store).as_deref(), Some("a"));
    }

    #[test]
    fn mode_without_a_model() {
        let mut store = model_store(&["m0", "m1"]);
        let shown = |s: &AgentsStore, mode: &str| s.launch_model("a", mode).map(Model::key);
        assert_eq!(
            shown(&store, "review").as_deref(),
            Some("m0"),
            "first model"
        );
        store.prefs.launch_models.insert("a".into(), "m1".into());
        assert_eq!(
            shown(&store, "review").as_deref(),
            Some("m1"),
            "launch model"
        );
        store.note_pick("a", Some("plan"), "m0");
        assert_eq!(shown(&store, "plan").as_deref(), Some("m0"));
        assert_eq!(shown(&store, "review").as_deref(), Some("m1"));
        // An explicit choice still goes first.
        let chosen = store
            .model_to_launch("a", "plan", Some("m1"))
            .map(Model::key);
        assert_eq!(chosen.as_deref(), Some("m1"));
    }

    /// A mode's model whose machine is gone is absent, not replaced by the
    /// same model on another machine.
    #[test]
    fn a_mode_model_on_a_gone_machine_is_not_replaced() {
        let mut store = model_store(&["qwen3", "thor/qwen3", "m1"]);
        store.note_pick("a", Some("build"), "qwen3");
        let all = store.runtime["a"].models_state.models.clone();
        store.runtime.get_mut("a").unwrap().models_state.models = all[1..].to_vec();
        assert!(store.mode_pick("a", "build").is_none());
    }

    #[gpui_kit::test]
    fn deleted_agent(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = cx.new(|_| model_store(&["m1"]));
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.note_pick("a", Some("plan"), "m1");
                s.note_pick("test-agent", Some("plan"), "m1");
                s.delete_config("test-agent", cx);
            })
        });
        cx.update(|cx| {
            let prefs = &store.read(cx).prefs;
            assert!(!prefs.mode_picks.contains_key("test-agent"));
            assert!(
                prefs.mode_picks.contains_key("a"),
                "other agents keep theirs"
            );
        });
    }

    #[test]
    fn session_tracks_the_machine_of_its_model() {
        let option = |node: Option<&str>| {
            let mut entry = json!({ "id": "codex/m", "provider": "codex", "model": "m" });
            if let Some(node) = node {
                entry["node_id"] = json!(node);
            }
            json!([{ "id": "model", "type": "select", "currentValue": "codex/m",
                     "_meta": { "querymt": { "modelEntry": entry } } }])
        };
        let mut view = crate::session::SessionView::default();
        view.apply_config(Some(&option(Some("peer-thor"))));
        assert_eq!(view.model_node.as_deref(), Some("peer-thor"));
        // A confirmation without the entry keeps the machine of the same model…
        view.apply_config(Some(&json!([{ "id": "model", "currentValue": "codex/m" }])));
        assert_eq!(view.model_node.as_deref(), Some("peer-thor"));
        // …and drops it for another model.
        view.apply_config(Some(&json!([{ "id": "model", "currentValue": "codex/n" }])));
        assert!(view.model_node.is_none());
        view.apply_config(Some(&option(None)));
        assert!(view.model_node.is_none());
    }
}
