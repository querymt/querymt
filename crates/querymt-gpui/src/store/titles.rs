//! Desktop title actions and ordering of projected ACP metadata (add-session-titles, D4).

use std::{collections::HashMap, future::Future, time::Duration};

use gpui_kit::*;
use serde_json::{Value, json};

use super::AgentsStore;
use crate::session::open::SessionKey;

const SET_TITLE: &str = "querymt/session/setTitle";
const REGENERATE_TITLE: &str = "querymt/session/regenerateTitle";

pub(crate) enum TitleCommand {
    Set(Option<String>),
    Regenerate,
}

/// Connection-local ordering only. Values live in the catalog and session core.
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

    fn stamp(&self, session: &str) -> Option<u64> {
        self.sessions.get(session).copied()
    }
}

pub(super) fn title_field(value: &Value) -> Option<&Value> {
    value.get("title").filter(|v| v.is_string() || v.is_null())
}

/// A read started before an observed title patch might carry a stale title
/// even when updatedAt is unchanged (automatic titles don't bump activity).
/// Re-read that page/scope rather than retaining a second cache of titles.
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
                    .filter(|rt| rt.generation == generation)
                    .map(|rt| rt.title_order.seq)
            })
            .ok()
            .flatten()
            .ok_or_else(|| "The agent connection changed.".to_string())
    };
    loop {
        let before = stamp()?;
        let answer = read().await?;
        if stamp()? == before {
            return Ok(answer);
        }
    }
}

fn tag(session: &str, regenerating: bool) -> String {
    let action = if regenerating { "regenerate" } else { "edit" };
    format!("session:title:{action}:{session}")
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

    pub(crate) fn offers_title_regeneration(&self, key: &SessionKey, cx: &App) -> bool {
        self.offers_title_edit(key, cx)
            && self
                .runtime(key.agent.as_str())
                .is_some_and(|rt| rt.supports_method(REGENERATE_TITLE))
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
        .or_else(|| self.with_session(key, cx, |v| v.title.clone()))
        .unwrap_or_default()
    }

    pub(crate) fn title_pending(&self, key: &SessionKey) -> bool {
        self.title_regenerating(key)
            || self.is_pending(key.agent.as_str(), &tag(key.session.as_str(), false))
    }

    pub(crate) fn title_regenerating(&self, key: &SessionKey) -> bool {
        self.is_pending(key.agent.as_str(), &tag(key.session.as_str(), true))
    }

    pub(crate) fn change_title(
        &mut self,
        key: SessionKey,
        command: TitleCommand,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let regenerating = matches!(command, TitleCommand::Regenerate);
        if regenerating && !self.offers_title_regeneration(&key, cx) {
            return Task::ready(Err(
                "Title regeneration is unavailable for this session.".into()
            ));
        }
        if !regenerating && !self.offers_title_edit(&key, cx) {
            return Task::ready(Err("Title changes are unavailable for this session.".into()));
        }
        if self.title_pending(&key) {
            return Task::ready(Err("A title change is already pending.".into()));
        }
        let sid = key.session.as_str();
        let Some(rt) = self.runtime.get_mut(key.agent.as_str()) else {
            return Task::ready(Err("The agent is not connected.".into()));
        };
        let Some(rpc) = rt.rpc.clone() else {
            return Task::ready(Err("The agent is not connected.".into()));
        };
        let (method, params) = match command {
            TitleCommand::Set(title) => (
                "_querymt/session/setTitle",
                json!({"sessionId": sid, "title": title}),
            ),
            TitleCommand::Regenerate => (
                "_querymt/session/regenerateTitle",
                json!({"sessionId": sid}),
            ),
        };
        let tag = tag(sid, regenerating);
        rt.pending.insert(tag.clone());
        let generation = rt.generation;
        let before = rt.title_order.stamp(sid);
        let request = rpc.request_detailed(method, params);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let answer = request.await;
            this.update(cx, |s, cx| {
                let (agent, sid) = (key.agent.as_str(), key.session.as_str());
                let Some(rt) = s.live(agent, generation) else {
                    return Err("The agent connection changed.".into());
                };
                rt.pending.remove(&tag);
                let unchanged = rt.title_order.stamp(sid) == before;
                cx.notify();
                let answer = answer.map_err(|err| {
                    let message = err
                        .raw()
                        .and_then(|v| v["message"].as_str())
                        .map_or_else(|| err.to_string(), str::to_owned);
                    if err
                        .raw()
                        .and_then(|v| v.pointer("/data/code"))
                        .and_then(Value::as_str)
                        == Some("title_generation_disabled")
                        && !message.contains("[agent.session_title]")
                    {
                        format!("{message} Configure [agent.session_title] on the owning agent.")
                    } else {
                        message
                    }
                })?;
                let (Some(_), Some(_)) = (
                    title_field(&answer),
                    answer.get("updatedAt").and_then(Value::as_str),
                ) else {
                    return Err("The agent returned incomplete title metadata.".into());
                };
                if unchanged {
                    let mut update = answer;
                    update["sessionUpdate"] = json!("session_info_update");
                    let params = json!({"sessionId": sid, "update": update});
                    s.project_title_notification(&key, &params, cx);
                } else {
                    // A live patch raced this reply. It may be our echo or a
                    // later write. Refresh from the owner without rolling back.
                    s.schedule_sessions_refresh(agent, Duration::ZERO, cx);
                }
                Ok(())
            })
            .unwrap_or_else(|_| Err("The agent connection closed.".into()))
        })
    }

    /// True if the ordinary `session/update` delivery has been handled here.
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
        let updated_at = update.get("updatedAt").and_then(Value::as_str);
        if let Some(rt) = self.runtime.get_mut(key.agent.as_str()) {
            rt.title_order.note(key.session.as_str());
        }
        self.project_catalog_title(key, title.as_str(), updated_at);
        self.invalidate_reference_glance(key);
        if let Some(session) = self.live_session(key) {
            session.update(cx, |o, cx| o.queue_title_patch(params, cx));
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
        let apply = |s: &mut super::SessionSummary| {
            let changed = s.title != title || updated_at.is_some_and(|at| s.updated_at != at);
            if changed {
                s.title = title.into();
                if let Some(at) = updated_at {
                    s.updated_at = at.into();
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
            rt.title_order.note(sid);
        }
    }
}
