//! Manual session title edits and projection of committed ACP metadata.

use std::{collections::HashMap, future::Future, time::Duration};

use gpui_kit::*;
use serde_json::{Value, json};

use super::AgentsStore;
use crate::session::open::SessionKey;

const SET_TITLE: &str = "querymt/session/setTitle";
const SERVICE: &str = "session_title";
const REGENERATE: &str = "regenerate";

/// Observation order within one agent connection; the title itself stays in the views.
#[derive(Default)]
pub(super) struct TitleOrder {
    seq: u64,
    sessions: HashMap<String, u64>,
}

impl TitleOrder {
    fn note(&mut self, session: &str) {
        self.seq += 1;
        self.sessions.insert(session.into(), self.seq);
    }

    pub(super) fn stamp(&self, session: &str) -> Option<u64> {
        self.sessions.get(session).copied()
    }
}

pub(super) fn title_field(value: &Value) -> Option<&Value> {
    value.get("title").filter(|v| v.is_string() || v.is_null())
}

/// Re-read an overlapping catalog response instead of retaining a second cache of titles.
pub(super) async fn read_catalog<T, F: Future<Output = Result<T, String>>>(
    store: &WeakEntity<AgentsStore>,
    agent: &str,
    generation: u64,
    cx: &AsyncApp,
    read: impl Fn() -> F,
) -> Result<T, String> {
    let stamp = || {
        store
            .read_with(cx, |s, _| {
                s.runtime(agent)
                    .filter(|rt| rt.connection.generation == generation)
                    .map(|rt| rt.catalog.title_order.seq)
            })
            .ok()
            .flatten()
            .ok_or_else(|| "The agent connection changed.".to_owned())
    };
    loop {
        let before = stamp()?;
        let answer = read().await?;
        if stamp()? == before {
            return Ok(answer);
        }
    }
}

/// Whether the agent has a ready title service. Agents without services, or
/// with the service turned off, keep manual titles only.
pub(crate) async fn regenerates_titles(
    store: &WeakEntity<AgentsStore>,
    agent: &str,
    rpc: &crate::rpc::RpcClient,
    cx: &AsyncApp,
) -> bool {
    let supported = store.read_with(cx, |store, _| {
        store.runtime(agent).is_some_and(|rt| {
            ["querymt/services/list", "querymt/services/call"]
                .iter()
                .all(|method| rt.supports_method(method))
        })
    });
    if !supported.unwrap_or(false) {
        return false;
    }
    let answer = rpc.request("_querymt/services/list", json!({})).await;
    answer.is_ok_and(|answer| {
        answer["services"].as_array().is_some_and(|services| {
            services.iter().any(|service| {
                service["name"] == SERVICE
                    && service["status"] == "ready"
                    && service["operations"]
                        .as_array()
                        .is_some_and(|operations| operations.iter().any(|op| op == REGENERATE))
            })
        })
    })
}

fn tag(session: &str) -> String {
    format!("session:title:edit:{session}")
}

fn regenerate_tag(session: &str) -> String {
    format!("session:title:regenerate:{session}")
}

impl AgentsStore {
    pub(crate) fn offers_title_edit(&self, key: &SessionKey, cx: &App) -> bool {
        let (agent, sid) = (key.agent.as_str(), key.session.as_str());
        self.runtime(agent).is_some_and(|rt| {
            rt.is_connected()
                && rt.supports_method(SET_TITLE)
                && !rt.delegate_references.ambiguous.contains(sid)
                && !rt
                    .delegate_references
                    .sessions
                    .get(sid)
                    .is_some_and(|s| s.remote.is_some())
        }) && !self
            .session_summary(agent, sid)
            .is_some_and(|s| s.remote.is_some())
            && !self
                .with_session(key, cx, |v| v.remote_link.is_some())
                .unwrap_or(false)
    }

    pub(crate) fn effective_title(&self, key: &SessionKey, cx: &App) -> String {
        self.with_session(key, cx, |v| {
            v.effective_title()
                .map(|title| title.unwrap_or_default().to_owned())
        })
        .flatten()
        .or_else(|| {
            let (agent, sid) = (key.agent.as_str(), key.session.as_str());
            self.session_summary(agent, sid)
                .or_else(|| self.runtime(agent)?.delegate_references.sessions.get(sid))
                .map(|s| s.title.clone())
        })
        .unwrap_or_default()
    }

    pub(crate) fn title_pending(&self, key: &SessionKey) -> bool {
        self.is_pending(key.agent.as_str(), &tag(key.session.as_str()))
            || self.title_regenerating(key)
    }

    pub(crate) fn title_regenerating(&self, key: &SessionKey) -> bool {
        self.is_pending(key.agent.as_str(), &regenerate_tag(key.session.as_str()))
    }

    pub(crate) fn offers_title_regeneration(&self, key: &SessionKey, cx: &App) -> bool {
        self.offers_title_edit(key, cx)
            && self
                .runtime(key.agent.as_str())
                .is_some_and(|rt| rt.connection.regenerates_titles)
    }

    /// Ask the agent for a new title. Returns the generated title when a manual
    /// one keeps hiding it.
    pub(crate) fn regenerate_title(
        &mut self,
        key: SessionKey,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<String>, String>> {
        if !self.offers_title_regeneration(&key, cx) {
            return Task::ready(Err("This agent cannot regenerate titles.".into()));
        }
        let sid = key.session.as_str();
        let params = json!({
            "service": SERVICE,
            "operation": REGENERATE,
            "input": {"sessionId": sid},
        });
        let tag = regenerate_tag(sid);
        let request = self.request_title(key, tag, "_querymt/services/call", params, cx);
        cx.spawn(async move |_, _| {
            let answer = request.await?;
            let hidden = answer["manualTitleKept"] == true;
            let generated = answer["generatedTitle"].as_str();
            Ok(generated.filter(|_| hidden).map(str::to_owned))
        })
    }

    pub(crate) fn change_title(
        &mut self,
        key: SessionKey,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        if !self.offers_title_edit(&key, cx) {
            return Task::ready(Err("Title changes are unavailable for this session.".into()));
        }
        let sid = key.session.as_str();
        let params = json!({"sessionId": sid, "title": title});
        let tag = tag(sid);
        let request = self.request_title(key, tag, "_querymt/session/setTitle", params, cx);
        cx.spawn(async move |_, _| request.await.map(drop))
    }

    /// Send a title change and show the title that the agent committed.
    fn request_title(
        &mut self,
        key: SessionKey,
        tag: String,
        method: &str,
        params: Value,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value, String>> {
        if self.title_pending(&key) {
            return Task::ready(Err("A title change is already pending.".into()));
        }
        let sid = key.session.as_str();
        let Some(rt) = self.runtime.get_mut(key.agent.as_str()) else {
            return Task::ready(Err("The agent is not connected.".into()));
        };
        let Some(rpc) = rt.connection.rpc.clone() else {
            return Task::ready(Err("The agent is not connected.".into()));
        };
        rt.pending.insert(tag.clone());
        let generation = rt.connection.generation;
        let before = rt.catalog.title_order.stamp(sid);
        let request = rpc.request_detailed(method, params);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let answer = request.await;
            this.update(cx, |store, cx| {
                let (agent, sid) = (key.agent.as_str(), key.session.as_str());
                let Some(rt) = store.live(agent, generation) else {
                    return Err("The agent connection changed.".into());
                };
                rt.pending.remove(&tag);
                let unchanged = rt.catalog.title_order.stamp(sid) == before;
                cx.notify();
                let mut answer = answer.map_err(|err| {
                    err.raw()
                        .and_then(|v| v["message"].as_str())
                        .map_or_else(|| err.to_string(), str::to_owned)
                })?;
                if let Some(output) = answer.get_mut("output") {
                    answer = output.take();
                }
                if title_field(&answer).is_none()
                    || answer.get("updatedAt").and_then(Value::as_str).is_none()
                {
                    return Err("The agent returned incomplete title metadata.".into());
                }
                if unchanged {
                    answer["sessionUpdate"] = json!("session_info_update");
                    let params = json!({"sessionId": sid, "update": answer.clone()});
                    store.project_title_notification(&key, &params, cx);
                } else {
                    // A live patch raced the reply; ask the owner rather than rolling it back.
                    store.schedule_sessions_refresh(agent, Duration::ZERO, cx);
                }
                Ok(answer)
            })
            .unwrap_or_else(|_| Err("The agent connection closed.".into()))
        })
    }

    pub(super) fn project_title_notification(
        &mut self,
        key: &SessionKey,
        params: &Value,
        cx: &mut Context<Self>,
    ) -> bool {
        let update = &params["update"];
        if update["sessionUpdate"] != "session_info_update" {
            return false;
        }
        let Some(title) = title_field(update) else {
            return false;
        };
        if let Some(rt) = self.runtime.get_mut(key.agent.as_str()) {
            let sid = key.session.as_str();
            rt.catalog.title_order.note(sid);
        }
        self.project_catalog_title(
            key,
            title.as_str(),
            update.get("updatedAt").and_then(Value::as_str),
        );
        self.invalidate_reference_glance(key);
        if let Some(session) = self.live_session(key) {
            session.update(cx, |open, cx| open.queue_title_patch(params, cx));
        }
        cx.notify();
        true
    }

    pub(super) fn project_catalog_title(
        &mut self,
        key: &SessionKey,
        title: Option<&str>,
        updated_at: Option<&str>,
    ) {
        let Some(rt) = self.runtime.get_mut(key.agent.as_str()) else {
            return;
        };
        let sid = key.session.as_str();
        let title = title.unwrap_or_default();
        let apply = |row: &mut super::SessionSummary| {
            let changed = row.title != title || updated_at.is_some_and(|at| row.updated_at != at);
            if changed {
                row.title = title.into();
                if let Some(at) = updated_at {
                    row.updated_at = at.into();
                }
            }
            changed
        };
        let mut changed = false;
        for row in rt.sessions_mut(sid) {
            changed |= apply(row);
        }
        if let Some(row) = rt.delegate_references.sessions.get_mut(sid) {
            changed |= apply(row);
        }
        if changed {
            rt.catalog.title_order.note(sid);
        }
    }
}
