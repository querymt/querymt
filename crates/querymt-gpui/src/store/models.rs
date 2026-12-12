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
mod tests;
