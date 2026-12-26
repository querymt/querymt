//! Delegate routing of a session (desktop `DelegateModelDialog` and the
//! store's `delegateAssignments*`): which model, and on which mesh node, each
//! delegate of the session's profile uses the next time it starts, and its
//! reasoning effort (`_querymt/session/delegateModels`,
//! `_querymt/session/setDelegateModel`).
//!
//! The New Session page chooses them before there is a session. Its choices
//! are kept like a session's routes, one [`DelegateState`] per agent and
//! profile under a key no session has ([`next_session`]), so those of one
//! profile never show or go out with another. A start takes them all
//! ([`AgentsStore::take_launch_choices`]) and gives them back when it fails;
//! [`route_new_session`] applies them before the first message.

use gpui_kit::*;
use serde_json::{Value, json};

use super::recipes::PickTarget;
use super::{AgentsStore, DEFAULT_PROFILE, Model, model_key};
use crate::rpc::{RpcClient, RpcError};
use crate::session::open::SessionKey;

pub const GET: &str = "querymt/session/delegateModels";
pub const SET: &str = "querymt/session/setDelegateModel";
/// The delegates of a profile, without a session.
const PROFILE_AGENTS: &str = "querymt/profile/agents";
/// Starts the session part of a [`next_session`] key; no session id has it.
const NEXT: &str = "\u{0}next\u{0}";
/// Recent models kept per delegate.
const RECENT_LIMIT: usize = 5;

/// Reasoning efforts a delegate can use; `None` inherits the parent session.
pub const REASONING: [(&str, &str); 5] = [
    ("auto", "Auto"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("max", "Max"),
];

/// A delegate's model on a node (`DelegateModelOverride`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub model_id: String,
    pub node_id: Option<String>,
}

impl Route {
    pub fn key(&self) -> String {
        model_key(&self.model_id, self.node_id.as_deref())
    }

    pub fn of(model: &Model) -> Self {
        Self {
            model_id: model.id.clone(),
            node_id: model.node_id.clone(),
        }
    }

    fn parse(v: Option<&Value>) -> Option<Self> {
        let v = v?;
        Some(Self {
            model_id: v.get("model_id")?.as_str()?.to_owned(),
            node_id: v.get("node_id").and_then(Value::as_str).map(str::to_owned),
        })
    }
}

/// A delegate of the session's profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assignment {
    pub agent_id: String,
    pub name: String,
    pub description: String,
    /// The session's override; `None`: the profile default.
    pub route: Option<Route>,
    pub default_model: Option<String>,
    pub reasoning: Option<String>,
}

impl Assignment {
    /// Something other than the profile's default is chosen.
    pub(crate) fn chosen(&self) -> bool {
        self.route.is_some() || self.reasoning.is_some()
    }
}

/// The delegates chosen for a session about to start, and the profile they
/// belong to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchRoutes {
    pub profile: String,
    pub chosen: Vec<Assignment>,
}

/// Why the delegates of a new session are not as chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteRefusal {
    pub delegates: Vec<Assignment>,
    pub reason: String,
    /// Another choice may go with the same session.
    pub session_fits: bool,
}

/// A saved route for a delegate the profile no longer has.
#[derive(Clone, Debug, PartialEq)]
pub struct Orphan {
    pub agent_id: String,
    pub route: Option<Route>,
    pub reasoning: Option<String>,
}

/// `DelegateAssignmentsInfo`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Routes {
    pub profile_id: String,
    pub revision: Option<u64>,
    /// Saved with the session; otherwise for this run only.
    pub durable: bool,
    /// False for a delegated child: its parent configures routing.
    pub editable: bool,
    pub reasoning_supported: bool,
    pub assignments: Vec<Assignment>,
    pub orphans: Vec<Orphan>,
}

impl Routes {
    pub fn parse(v: &Value) -> Option<Self> {
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let list = |k: &str| {
            v.get(k)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        Some(Self {
            profile_id: s(v, "profile_id").unwrap_or_default(),
            revision: v.get("revision").and_then(Value::as_u64),
            durable: v.get("durable").and_then(Value::as_bool) == Some(true),
            editable: v.get("editable").and_then(Value::as_bool) != Some(false),
            reasoning_supported: v.get("reasoning_effort_supported").and_then(Value::as_bool)
                == Some(true),
            assignments: list("assignments")
                .iter()
                .filter_map(|a| {
                    let agent_id = s(a, "agent_id")?;
                    Some(Assignment {
                        name: s(a, "name").unwrap_or_else(|| agent_id.clone()),
                        description: s(a, "description").unwrap_or_default(),
                        route: Route::parse(a.get("model")),
                        default_model: s(a, "configured_default_model_id"),
                        reasoning: s(a, "reasoning_effort"),
                        agent_id,
                    })
                })
                .collect(),
            orphans: list("orphaned_overrides")
                .iter()
                .filter_map(|a| {
                    Some(Orphan {
                        agent_id: s(a, "agent_id")?,
                        route: Route::parse(a.get("model")),
                        reasoning: s(a, "reasoning_effort"),
                    })
                })
                .collect(),
        })
    }

    /// The delegates in `answer` ([`PROFILE_AGENTS`]) of `profile`, with what
    /// was chosen `before` for those it still has.
    fn of_profile(profile: &str, answer: &Value, before: Option<&Self>) -> Result<Self, String> {
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        if s(answer, "profile_id").as_deref() != Some(profile) {
            return Err("The agent returned the delegates of another profile.".into());
        }
        let agents = answer.get("agents").and_then(Value::as_array);
        let agents = agents.ok_or("The agent returned unreadable delegates.")?;
        let assignments = agents.iter().filter_map(|a| {
            // The session's own agent is no delegate.
            let agent_id = s(a, "id").filter(|id| id != "primary")?;
            let (route, reasoning) = before.and_then(|b| b.current(&agent_id)).unzip();
            Some(Assignment {
                name: s(a, "name").unwrap_or_else(|| agent_id.clone()),
                description: s(a, "description").unwrap_or_default(),
                route: route.flatten().cloned(),
                default_model: s(a, "configured_default_model_id"),
                reasoning: reasoning.flatten().map(str::to_owned),
                agent_id,
            })
        });
        Ok(Self {
            profile_id: profile.to_owned(),
            editable: true,
            // Only a session says so; `route_new_session` checks it there.
            reasoning_supported: true,
            assignments: assignments.collect(),
            ..Self::default()
        })
    }

    /// The route and reasoning saved for `agent_id`, as a delegate or orphan.
    fn current(&self, agent_id: &str) -> Option<(Option<&Route>, Option<&str>)> {
        self.assignments
            .iter()
            .find(|a| a.agent_id == agent_id)
            .map(|a| (a.route.as_ref(), a.reasoning.as_deref()))
            .or_else(|| {
                self.orphans
                    .iter()
                    .find(|o| o.agent_id == agent_id)
                    .map(|o| (o.route.as_ref(), o.reasoning.as_deref()))
            })
    }
}

/// Delegate routing of one session.
#[derive(Clone, Debug, Default)]
pub struct DelegateState {
    pub routes: Option<Routes>,
    pub loading: bool,
    pub error: Option<String>,
    /// Delegate whose route is being saved.
    pub pending: Option<String>,
    /// The routes changed elsewhere since they were read.
    pub conflict: bool,
    /// Of the next session: the delegates changed since a start took the choices.
    changed: Vec<String>,
    /// Requests started; a response older than the latest is dropped.
    generation: u64,
}

impl DelegateState {
    /// Configurable delegates, or something to retry or clean up.
    pub fn has_routes(&self) -> bool {
        self.error.is_some()
            || self
                .routes
                .as_ref()
                .is_some_and(|r| !r.assignments.is_empty() || !r.orphans.is_empty())
    }
}

/// What to change; `reasoning: None` leaves the reasoning as it is.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteChange {
    pub route: Option<Route>,
    pub reasoning: Option<Option<String>>,
}

fn set_params(session: &str, agent: &str, change: &RouteChange, revision: Option<u64>) -> Value {
    let mut params = json!({
        "session_id": session,
        "agent_id": agent,
        "model_id": change.route.as_ref().map(|r| r.model_id.clone()),
        "node_id": change.route.as_ref().and_then(|r| r.node_id.clone()),
        "expected_revision": revision,
    });
    if let Some(reasoning) = &change.reasoning {
        params["reasoning_effort"] = json!(reasoning);
    }
    params
}

/// The agent refused because the routes changed elsewhere.
fn is_conflict(error: &crate::rpc::RpcError) -> bool {
    error
        .raw()
        .and_then(|e| e.pointer("/data/code"))
        .and_then(Value::as_str)
        == Some("delegate_assignment_conflict")
}

/// Where the choices for the next session with `profile` on `agent` are kept.
fn next_session(agent: &str, profile: &str) -> SessionKey {
    SessionKey::new(agent, format!("{NEXT}{profile}"))
}

/// The profile of a [`next_session`] key; `None` for a session's.
fn next_profile(key: &SessionKey) -> Option<&str> {
    key.session.as_str().strip_prefix(NEXT)
}

/// What the agent says is wrong, without the name of the JSON-RPC error.
fn error_text(error: &RpcError) -> String {
    let data = error.raw().and_then(|e| e.get("data"));
    data.and_then(|d| d.get("message").unwrap_or(d).as_str())
        .map_or_else(|| error.to_string(), str::to_owned)
}

/// Make the delegates of the new session `session` those of `wanted`, before
/// its first message. Its routes are read first: a choice for another profile
/// or for a delegate that is gone is refused, not dropped, and one that was
/// taken back since an earlier try is cleared.
pub(super) async fn route_new_session(
    rpc: &RpcClient,
    session: &str,
    wanted: &LaunchRoutes,
) -> Result<(), RouteRefusal> {
    let all = |reason: String| RouteRefusal {
        delegates: wanted.chosen.clone(),
        reason,
        session_fits: false,
    };
    let read = rpc.request_detailed(&format!("_{GET}"), json!({ "session_id": session }));
    let now = read
        .await
        .map_err(|e| all(format!("The delegates cannot be set: {}.", error_text(&e))))?;
    let now = Routes::parse(&now).unwrap_or_default();
    if now.profile_id != wanted.profile {
        return Err(all("The session uses another profile.".into()));
    }
    let mut refused: Vec<(Assignment, String)> = Vec::new();
    for choice in &wanted.chosen {
        if now.current(&choice.agent_id).is_none() {
            let why = format!("{} is no longer in this profile.", choice.name);
            refused.push((choice.clone(), why));
        } else if choice.reasoning.is_some() && !now.reasoning_supported {
            let why = format!("{} cannot have its own effort on this agent.", choice.name);
            refused.push((choice.clone(), why));
        }
    }
    for has in &now.assignments {
        let choice = wanted.chosen.iter().find(|c| c.agent_id == has.agent_id);
        let want = Assignment {
            route: choice.and_then(|c| c.route.clone()),
            reasoning: choice.and_then(|c| c.reasoning.clone()),
            ..has.clone()
        };
        if want == *has || refused.iter().any(|(r, _)| r.agent_id == want.agent_id) {
            continue;
        }
        let change = RouteChange {
            route: want.route.clone(),
            reasoning: now.reasoning_supported.then(|| want.reasoning.clone()),
        };
        let params = set_params(session, &want.agent_id, &change, None);
        if let Err(e) = rpc.request_detailed(&format!("_{SET}"), params).await {
            let what = match &want.route {
                Some(route) => format!("cannot use {}", route.model_id),
                None => "cannot be changed".into(),
            };
            let why = format!("{} {what}: {}.", want.name, error_text(&e));
            refused.push((want, why));
        }
    }
    if refused.is_empty() {
        return Ok(());
    }
    let (delegates, reasons): (_, Vec<_>) = refused.into_iter().unzip();
    Err(RouteRefusal {
        delegates,
        reason: reasons.join(" "),
        session_fits: true,
    })
}

fn recent_key(owner: &str, profile: &str, delegate: &str) -> String {
    format!("{owner}\u{0}{profile}\u{0}{delegate}")
}

impl AgentsStore {
    pub fn supports_delegate_routing(&self, agent_id: &str) -> bool {
        self.runtime(agent_id)
            .is_some_and(|rt| rt.supports_method(GET) && rt.supports_method(SET))
    }

    /// The selection key of `delegate`'s route in the session `key` (`None`: the profile's
    /// default, or routes not read yet).
    pub(crate) fn delegate_route_key(&self, key: &SessionKey, delegate: &str) -> Option<String> {
        let routes = self.delegate_state(key)?.routes.as_ref()?;
        routes.current(delegate)?.0.map(Route::key)
    }

    /// Delegate routing of the session `key`.
    pub fn delegate_state(&self, key: &SessionKey) -> Option<&DelegateState> {
        self.runtime(key.agent.as_str())?
            .delegates
            .get(key.session.as_str())
    }

    fn delegate_state_mut(&mut self, agent_id: &str, session_id: &str) -> &mut DelegateState {
        self.runtime
            .entry(agent_id.to_owned())
            .or_default()
            .delegates
            .entry(session_id.to_owned())
            .or_default()
    }

    /// Where the delegates of the next session on `agent_id` are chosen.
    /// `None` when they cannot be: it runs on another machine, or the agent
    /// does not say who they are.
    pub(crate) fn launch_delegates_key(&self, agent_id: &str) -> Option<SessionKey> {
        let rt = self.runtime(agent_id)?;
        if self.launch.target.is_some()
            || !rt.supports_method(PROFILE_AGENTS)
            || !self.supports_delegate_routing(agent_id)
        {
            return None;
        }
        // Two ways to choose a profile are one profile.
        let profile = match self.launch_profile(agent_id) {
            DEFAULT_PROFILE => rt.auth_state.active_profile.as_deref()?,
            chosen => chosen,
        };
        Some(next_session(agent_id, profile))
    }

    /// What is chosen for the next session on `agent_id`: known at once after
    /// a change of the profile, its delegates need not be read again first.
    pub(crate) fn launch_routes(&self, agent_id: &str) -> Option<LaunchRoutes> {
        let key = self.launch_delegates_key(agent_id)?;
        let routes = self.delegate_state(&key).and_then(|s| s.routes.as_ref());
        let rows = routes.map_or(&[][..], |r| &r.assignments);
        Some(LaunchRoutes {
            profile: next_profile(&key)?.to_owned(),
            chosen: rows.iter().filter(|a| a.chosen()).cloned().collect(),
        })
    }

    /// Take the choices for the next session, those of every profile: they
    /// were for the draft that starts now.
    pub(crate) fn take_launch_choices(&mut self) -> Vec<(SessionKey, Assignment)> {
        let mut taken = Vec::new();
        for (agent, rt) in &mut self.runtime {
            if let Some(pick) = &mut rt.models_state.recipes.pending {
                pick.starting = match &pick.target {
                    PickTarget::Delegate { owner, .. } => next_profile(owner).is_some(),
                    _ => false,
                };
            }
            for (session, state) in &mut rt.delegates {
                let key = SessionKey::new(agent, session);
                if next_profile(&key).is_none() {
                    continue;
                }
                state.changed.clear();
                let rows = state.routes.iter_mut().flat_map(|r| &mut r.assignments);
                for row in rows.filter(|a| a.chosen()) {
                    taken.push((key.clone(), row.clone()));
                    (row.route, row.reasoning) = (None, None);
                }
            }
        }
        taken
    }

    /// The start failed: the choices it took are there again, except where
    /// the user changed them since, if only back to the profile's default.
    pub(crate) fn give_back_launch_choices(&mut self, taken: Vec<(SessionKey, Assignment)>) {
        for (key, choice) in taken {
            let state = self.delegate_state_mut(key.agent.as_str(), key.session.as_str());
            if state.changed.contains(&choice.agent_id) {
                continue;
            }
            let rows = state.routes.iter_mut().flat_map(|r| &mut r.assignments);
            for row in rows.filter(|a| a.agent_id == choice.agent_id) {
                (row.route, row.reasoning) = (choice.route.clone(), choice.reasoning.clone());
            }
        }
    }

    /// A session started with `routes`: their models are recent ones now.
    pub(super) fn remember_launch_routes(&mut self, agent: &str, routes: Option<&LaunchRoutes>) {
        let Some(routes) = routes else { return };
        for a in &routes.chosen {
            if let Some(route) = &a.route {
                self.remember_delegate_model(agent, &routes.profile, &a.agent_id, &route.key());
            }
        }
    }

    /// The session started: a recipe that was downloading for one of its
    /// delegates is not chosen for the session after it.
    pub(crate) fn forget_launch_picks(&mut self) {
        for rt in self.runtime.values_mut() {
            rt.models_state.recipes.pending.take_if(|p| p.starting);
        }
    }

    /// Read the delegates of the profile the next session on `agent_id` uses.
    pub(crate) fn refresh_launch_delegates(&mut self, agent_id: &str, cx: &mut Context<Self>) {
        if let Some(key) = self.launch_delegates_key(agent_id) {
            self.refresh_delegates(&key, cx);
        }
    }

    /// Read the delegates of `profile`; what is chosen for them stays. The
    /// answer changes this profile's list only, however late it comes.
    fn read_profile_delegates(
        &mut self,
        key: &SessionKey,
        profile: String,
        cx: &mut Context<Self>,
    ) {
        let (agent, session) = (key.agent.to_string(), key.session.to_string());
        let rt = self.runtime(&agent);
        let Some(rpc) = rt.and_then(|rt| rt.connection.rpc.clone()) else {
            return;
        };
        let state = self.delegate_state_mut(&agent, &session);
        state.generation += 1;
        state.loading = true;
        let generation = state.generation;
        cx.notify();
        let request = rpc.request(
            &format!("_{PROFILE_AGENTS}"),
            json!({ "profile_id": profile }),
        );
        cx.spawn(async move |this, cx| {
            let result = request.await;
            let _ = this.update(cx, |s, cx| {
                let state = s.delegate_state_mut(&agent, &session);
                if state.generation != generation {
                    return;
                }
                state.loading = false;
                let before = state.routes.as_ref();
                match result.and_then(|v| Routes::of_profile(&profile, &v, before)) {
                    Ok(routes) => (state.routes, state.error) = (Some(routes), None),
                    Err(error) => state.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Read the delegate routes of `key`: an open session, or the next one.
    pub fn refresh_delegates(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        if let Some(profile) = next_profile(key) {
            return self.read_profile_delegates(key, profile.to_owned(), cx);
        }
        if !self
            .with_session(key, cx, |v| !v.loading)
            .is_some_and(|loaded| loaded)
        {
            return;
        }
        let (agent, session) = (key.agent.to_string(), key.session.to_string());
        if !self.supports_delegate_routing(&agent) {
            return;
        }
        let Some(rpc) = self
            .runtime(&agent)
            .and_then(|rt| rt.connection.rpc.clone())
        else {
            return;
        };
        let state = self.delegate_state_mut(&agent, &session);
        state.generation += 1;
        state.loading = true;
        let generation = state.generation;
        cx.notify();
        let request = rpc.request(&format!("_{GET}"), json!({ "session_id": session }));
        cx.spawn(async move |this, cx| {
            let result = request.await.and_then(|v| {
                if v.get("session_id").and_then(Value::as_str) != Some(session.as_str()) {
                    return Err("The agent returned delegate routes for another session.".into());
                }
                Routes::parse(&v).ok_or_else(|| "The agent returned unreadable routes.".into())
            });
            let _ = this.update(cx, |s, cx| {
                let state = s.delegate_state_mut(&agent, &session);
                if state.generation != generation {
                    return;
                }
                state.loading = false;
                match result {
                    Ok(routes) => {
                        // Never step back to an older revision.
                        let stale = matches!(
                            (state.routes.as_ref().and_then(|r| r.revision), routes.revision),
                            (Some(have), Some(got)) if got < have
                        );
                        if !stale {
                            state.routes = Some(routes);
                        }
                        state.error = None;
                    }
                    Err(error) => state.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Route `delegate` of the session `key`. Unchanged choices are not sent;
    /// one for the next session is kept until it starts.
    pub fn set_delegate_route(
        &mut self,
        key: &SessionKey,
        delegate: &str,
        change: RouteChange,
        cx: &mut Context<Self>,
    ) {
        let (agent, session) = (key.agent.to_string(), key.session.to_string());
        let key = key.clone();
        let Some(rpc) = self
            .runtime(&agent)
            .and_then(|rt| rt.connection.rpc.clone())
        else {
            return;
        };
        let state = self.delegate_state_mut(&agent, &session);
        let Some(routes) = state.routes.clone().filter(|r| r.editable) else {
            return;
        };
        if state.pending.is_some() || (change.reasoning.is_some() && !routes.reasoning_supported) {
            return;
        }
        if next_profile(&key).is_some() {
            let mut rows = state.routes.iter_mut().flat_map(|r| &mut r.assignments);
            if let Some(row) = rows.find(|a| a.agent_id == delegate) {
                let before = row.clone();
                row.route = change.route;
                row.reasoning = change.reasoning.unwrap_or_else(|| row.reasoning.take());
                if *row != before {
                    state.changed.push(delegate.to_owned());
                }
            }
            cx.notify();
            return;
        }
        let (route, reasoning) = routes.current(delegate).unwrap_or((None, None));
        let explicit_pick = change.route.is_some()
            && change.reasoning.is_none()
            && routes.assignments.iter().any(|a| a.agent_id == delegate);
        let unchanged = route == change.route.as_ref()
            && change
                .reasoning
                .as_ref()
                .is_none_or(|r| r.as_deref() == reasoning);
        if unchanged {
            if explicit_pick && let Some(route) = &change.route {
                self.remember_delegate_model(&agent, &routes.profile_id, delegate, &route.key());
            }
            return;
        }
        state.pending = Some(delegate.to_owned());
        state.conflict = false;
        state.error = None;
        cx.notify();
        let params = set_params(&session, delegate, &change, routes.revision);
        let request = rpc.request_detailed(&format!("_{SET}"), params);
        let delegate = delegate.to_owned();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            let _ = this.update(cx, |s, cx| {
                let state = s.delegate_state_mut(&agent, &session);
                state.pending = None;
                match &result {
                    Ok(v)
                        if v.get("agent_id").and_then(Value::as_str) == Some(delegate.as_str()) =>
                    {
                        let confirmed = Route::parse(v.get("model"));
                        if explicit_pick
                            && confirmed == change.route
                            && let Some(route) = &confirmed
                        {
                            s.remember_delegate_model(
                                &agent,
                                &routes.profile_id,
                                &delegate,
                                &route.key(),
                            );
                        }
                    }
                    Ok(_) => {
                        state.error = Some("The agent confirmed a different delegate.".into());
                    }
                    Err(error) if is_conflict(error) => state.conflict = true,
                    Err(error) => {
                        state.error = Some(format!("Could not update the route: {error}"))
                    }
                }
                // Read back the agent's view either way: revision and sources.
                s.refresh_delegates(&key, cx);
            });
        })
        .detach();
    }

    /// Routes of the session `key`, as if the agent had answered.
    #[cfg(test)]
    pub fn set_delegate_routes_for_test(&mut self, key: &SessionKey, v: &Value) {
        self.delegate_state_mut(key.agent.as_str(), key.session.as_str())
            .routes = Routes::parse(v);
    }

    /// The agent `agent` offers the profile `profile`, the active one, and
    /// `answer` ([`PROFILE_AGENTS`]) lists its delegates.
    #[cfg(test)]
    pub fn set_launch_delegates_for_test(&mut self, agent: &str, profile: &str, answer: &Value) {
        let rt = self.runtime.entry(agent.to_owned()).or_default();
        rt.connection.capabilities = Some(json!({ "methods": [GET, SET, PROFILE_AGENTS] }));
        rt.auth_state.active_profile = Some(profile.to_owned());
        rt.auth_state.profiles = vec![super::Profile {
            id: profile.to_owned(),
            name: profile.to_owned(),
            description: String::new(),
        }];
        let key = next_session(agent, profile);
        let routes = Routes::of_profile(profile, answer, None).expect("readable");
        self.delegate_state_mut(agent, key.session.as_str()).routes = Some(routes);
    }

    pub fn dismiss_delegate_conflict(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        self.delegate_state_mut(key.agent.as_str(), key.session.as_str())
            .conflict = false;
        cx.notify();
    }

    fn remember_delegate_model(&mut self, owner: &str, profile: &str, delegate: &str, key: &str) {
        let recent = self
            .prefs
            .recent_delegate_models
            .entry(recent_key(owner, profile, delegate))
            .or_default();
        recent.retain(|k| k != key);
        recent.insert(0, key.to_owned());
        recent.truncate(RECENT_LIMIT);
        self.save();
    }

    /// Models recently routed to `delegate`, still in the agent's catalog.
    pub fn recent_delegate_models(
        &self,
        owner: &str,
        profile: &str,
        delegate: &str,
    ) -> Vec<&Model> {
        let models = self.models(owner);
        self.prefs
            .recent_delegate_models
            .get(&recent_key(owner, profile, delegate))
            .into_iter()
            .flatten()
            .filter_map(|key| models.iter().find(|m| &m.key() == key))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{Route, RouteChange, Routes, set_params};
    use crate::session::open::SessionKey;
    use serde_json::{Value, json};

    fn routes() -> Value {
        serde_json::from_str(
            r#"{"version":1,"reasoning_effort_supported":true,"session_id":"s","profile_id":"dev",
                "revision":4,"durable":true,"editable":true,
                "assignments":[{"agent_id":"coder","name":"Coder","description":"Writes code",
                  "model":{"model_id":"codex/m","node_id":"thor"},"source":"override",
                  "configured_default_model_id":"anthropic/c","reasoning_effort":null}],
                "orphaned_overrides":[{"agent_id":"old","model":null,"reasoning_effort":"high"}]}"#,
        )
        .unwrap()
    }

    #[gpui_kit::test]
    fn reads_routes_saves_a_pick_and_reports_conflicts(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let (sender, requests) = async_channel::unbounded::<String>();
        let rpc = crate::rpc::RpcClient::new(sender);
        let key = SessionKey::new("test-agent", "s");
        let store = cx.new(|cx| {
            let mut store = crate::store::automations::schedule_ui_fixture();
            let rt = store.runtime.get_mut("test-agent").unwrap();
            rt.connection.rpc = Some(rpc.clone());
            rt.connection.capabilities = Some(json!({ "methods": [super::GET, super::SET] }));
            store.install_main_for_test(
                crate::session::SessionView::new("test-agent", "s", "/w", "t"),
                cx,
            );
            store
        });
        let next = || -> Value { serde_json::from_str(&requests.try_recv().unwrap()).unwrap() };
        let reply = |request: &Value, body: Value| {
            let mut message = json!({ "id": request["id"] });
            let key = if body.get("code").is_some() {
                "error"
            } else {
                "result"
            };
            message[key] = body;
            rpc.handle(&message.to_string());
        };

        cx.update(|cx| store.update(cx, |s, cx| s.refresh_delegates(&key, cx)));
        cx.run_until_parked();
        let get = next();
        assert_eq!(get["method"], "_querymt/session/delegateModels");
        reply(&get, routes());
        cx.run_until_parked();
        cx.update(|cx| {
            let state = store.read(cx).delegate_state(&key).unwrap();
            assert!(state.has_routes() && !state.loading);
        });

        // Picking a model sends it with the revision that was read.
        let pick = RouteChange {
            route: Some(Route {
                model_id: "anthropic/c".into(),
                node_id: None,
            }),
            reasoning: None,
        };
        cx.update(|cx| store.update(cx, |s, cx| s.set_delegate_route(&key, "coder", pick, cx)));
        cx.run_until_parked();
        let set = next();
        assert_eq!(set["method"], "_querymt/session/setDelegateModel");
        assert_eq!(set["params"]["model_id"], "anthropic/c");
        assert_eq!(set["params"]["expected_revision"], 4);
        cx.update(|cx| {
            assert!(
                store
                    .read(cx)
                    .delegate_state(&key)
                    .unwrap()
                    .pending
                    .is_some()
            )
        });
        reply(
            &set,
            json!({ "code": -32020, "message": "conflict",
                    "data": { "code": "delegate_assignment_conflict" } }),
        );
        cx.run_until_parked();
        cx.update(|cx| {
            let state = store.read(cx).delegate_state(&key).unwrap();
            assert!(state.conflict && state.pending.is_none());
        });
        // The routes are read again after a conflict.
        assert_eq!(next()["method"], "_querymt/session/delegateModels");
    }

    #[test]
    fn parses_assignments_and_orphans() {
        let r = Routes::parse(&routes()).unwrap();
        assert_eq!(r.revision, Some(4));
        assert!(r.durable && r.editable && r.reasoning_supported);
        let coder = &r.assignments[0];
        assert_eq!(
            coder.route,
            Some(Route {
                model_id: "codex/m".into(),
                node_id: Some("thor".into())
            })
        );
        assert_eq!(coder.default_model.as_deref(), Some("anthropic/c"));
        assert_eq!(coder.reasoning, None);
        assert_eq!(r.orphans[0].reasoning.as_deref(), Some("high"));
        assert_eq!(r.current("old"), Some((None, Some("high"))));
    }

    #[test]
    fn set_sends_null_model_to_reset_and_omits_untouched_reasoning() {
        let reset = RouteChange {
            route: None,
            reasoning: None,
        };
        let p = set_params("s", "coder", &reset, Some(4));
        assert_eq!(p["model_id"], Value::Null);
        assert_eq!(p["expected_revision"], 4);
        assert!(p.get("reasoning_effort").is_none());
        let inherit = RouteChange {
            route: None,
            reasoning: Some(None),
        };
        let p = set_params("s", "coder", &inherit, None);
        assert_eq!(p["reasoning_effort"], Value::Null);
        assert!(p.as_object().unwrap().contains_key("reasoning_effort"));
        let pick = RouteChange {
            route: Some(Route {
                model_id: "m".into(),
                node_id: None,
            }),
            reasoning: Some(Some("low".into())),
        };
        let p = set_params("s", "coder", &pick, None);
        assert_eq!(p["model_id"], "m");
        assert_eq!(p["reasoning_effort"], json!("low"));
    }
}
