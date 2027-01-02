//! ACP schedule catalog and mutations, scoped to one agent connection.

use std::collections::BTreeSet;

use super::mesh_access::{AccessError, PeerSharing, sessions_not_shared};
use super::{
    AgentRuntime, AgentsStore, Context, Deserialize, RemoteOwner, RpcClient, Task, Value, json,
};
use crate::rpc::RpcError;

const LIST: &str = "querymt/schedules/list";
pub(crate) const CREATE: &str = "querymt/schedules/create";

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Schedule {
    pub(crate) public_id: String,
    pub(crate) task_public_id: String,
    pub(crate) session_public_id: String,
    pub(crate) node_id: Option<String>,
    pub(crate) trigger: Value,
    pub(crate) state: String,
    pub(crate) last_run_at: Option<String>,
    pub(crate) next_run_at: Option<String>,
    pub(crate) run_count: u32,
    pub(crate) consecutive_failures: u32,
    pub(crate) max_runs: Option<u32>,
    pub(crate) max_runtime_seconds: u64,
    pub(crate) updated_at: String,
}

impl Schedule {
    pub(crate) fn key(&self) -> (Option<String>, String) {
        (self.node_id.clone(), self.public_id.clone())
    }

    fn action_params(&self) -> Value {
        let mut params = json!({ "schedule_public_id": self.public_id });
        if let Some(node) = &self.node_id {
            params["node_id"] = json!(node);
        }
        params
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScheduleAction {
    Pause,
    Resume,
    Run,
    Delete,
}

impl ScheduleAction {
    pub(crate) fn method(self) -> &'static str {
        match self {
            Self::Pause => "querymt/schedules/pause",
            Self::Resume => "querymt/schedules/resume",
            Self::Run => "querymt/schedules/trigger",
            Self::Delete => "querymt/schedules/delete",
        }
    }
}

#[derive(Default)]
pub(crate) struct ScheduleCatalog {
    pub(crate) items: Vec<Schedule>,
    pub(crate) loaded: bool,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    pub(crate) actions: super::HashMap<(Option<String>, String), ScheduleActionState>,
    reload: bool,
    // Remember remote targets used in this connection even if they are not in the session catalog.
    remote_targets: BTreeSet<String>,
    /// Machines whose last answer was that they share no sessions.
    pub(super) refused: BTreeSet<String>,
}

pub(crate) enum ScheduleActionState {
    Pending(ScheduleAction),
    Failed(String),
}

#[derive(Deserialize)]
struct ScheduleList {
    schedules: Vec<Schedule>,
}

pub(crate) enum ScheduleTarget {
    Workspace(String),
    Session { id: String, node: Option<String> },
}

pub(crate) struct NewSchedule {
    pub(crate) target: ScheduleTarget,
    pub(crate) prompt: String,
    pub(crate) interval_seconds: u64,
    pub(crate) max_runs: Option<u32>,
    pub(crate) max_steps: Option<u32>,
    pub(crate) max_cost_usd: Option<f64>,
}

impl NewSchedule {
    fn params(&self, session_id: &str) -> Value {
        let mut params = json!({
            "session_id": session_id,
            "prompt": self.prompt,
            "trigger": { "type": "interval", "seconds": self.interval_seconds }
        });
        if let ScheduleTarget::Session {
            node: Some(node), ..
        } = &self.target
        {
            params["node_id"] = json!(node);
        }
        if let Some(max_runs) = self.max_runs {
            params["max_runs"] = json!(max_runs);
        }
        if let Some(max_steps) = self.max_steps {
            params["max_steps"] = json!(max_steps);
        }
        if let Some(max_cost_usd) = self.max_cost_usd {
            params["max_cost_usd"] = json!(max_cost_usd);
        }
        params
    }
}

fn is_denied(error: &RpcError) -> bool {
    AccessError::from_rpc(error) == AccessError::Denied
}

/// Why the automations of the machine named `machine` could not be loaded.
fn list_failure(machine: &str, error: &RpcError) -> String {
    let get = |path: &str| error.raw().and_then(|raw| raw.pointer(path));
    let kind = get("/data/category")
        .filter(|category| *category == "remote_transport")
        .and_then(|_| get("/data/kind")?.as_str());
    match kind {
        Some("network_timeout" | "reply_timeout" | "mailbox_full") => {
            format!(
                "{machine} did not answer in time, so its automations may be missing or out of date."
            )
        }
        Some("actor_unavailable" | "dial_failure" | "connection_closed") => {
            format!(
                "{machine} could not be reached, so its automations may be missing or out of date."
            )
        }
        // The agent does not find the machine in the mesh.
        _ if get("/code").and_then(Value::as_i64) == Some(-32002) => {
            format!(
                "{machine} could not be reached, so its automations may be missing or out of date."
            )
        }
        _ => {
            let reason = get("/data/error")
                .or_else(|| get("/message"))
                .and_then(Value::as_str)
                .map_or_else(|| error.to_string(), str::to_owned);
            format!("The automations of {machine} could not be loaded: {reason}")
        }
    }
}

async fn list(rpc: &RpcClient, node: Option<&str>) -> Result<Vec<Schedule>, RpcError> {
    let params = node.map_or_else(|| json!({}), |node| json!({ "node_id": node }));
    let response = rpc
        .request_detailed("_querymt/schedules/list", params)
        .await?;
    let mut list: ScheduleList = serde_json::from_value(response)
        .map_err(|err| RpcError::local(&format!("Invalid automation list: {err}")))?;
    // Routing follows the request's scope, not fields repeated in a reply.
    for schedule in &mut list.schedules {
        schedule.node_id = node.map(str::to_owned);
    }
    Ok(list.schedules)
}

impl ScheduleCatalog {
    /// `node`: the ID and the name of the machine asked, `None` for the agent.
    fn apply_list(&mut self, node: Option<(&str, &str)>, result: Result<Vec<Schedule>, RpcError>) {
        let node_id = node.map(|(id, _)| id);
        if let Some(id) = node_id {
            self.refused.remove(id);
        }
        match result {
            Ok(items) => {
                self.items.retain(|s| s.node_id.as_deref() != node_id);
                self.items.extend(items);
                self.loaded = true;
            }
            // It shares no sessions, so it has no automations to show.
            Err(error) if let Some(id) = node_id.filter(|_| is_denied(&error)) => {
                self.items.retain(|s| s.node_id.as_deref() != node_id);
                self.refused.insert(id.to_owned());
            }
            Err(error) => {
                let message = self.error.get_or_insert_with(String::new);
                if !message.is_empty() {
                    message.push('\n');
                }
                match node {
                    Some((_, name)) => message.push_str(&list_failure(name, &error)),
                    None => message.push_str(&error.to_string()),
                }
            }
        }
    }
}

impl AgentRuntime {
    pub(crate) fn supports_schedules(&self) -> bool {
        self.is_connected() && self.supports_method(LIST)
    }

    pub(crate) fn supports_remote_schedules(&self) -> bool {
        self.feature("remote_schedules")
    }
}

impl AgentsStore {
    /// The name of the machine `node`, as the session list shows it.
    fn schedule_machine(&self, id: &str, node: &str) -> String {
        let owner = self
            .runtime(id)
            .into_iter()
            .flat_map(|rt| &rt.catalog.sessions)
            .filter_map(|s| s.remote.as_ref())
            .find(|owner| owner.node_id == node)
            .cloned();
        self.machine_name(
            id,
            &owner.unwrap_or_else(|| RemoteOwner {
                node_id: node.to_owned(),
                label: None,
                connected: true,
            }),
        )
    }

    pub(crate) fn refresh_schedules(&mut self, id: &str, cx: &mut Context<Self>) {
        let included = self.prefs.remote_node_ids();
        let Some(rt) = self.runtime.get_mut(id).filter(|r| r.supports_schedules()) else {
            return;
        };
        let Some(rpc) = rt.connection.rpc.clone() else {
            return;
        };
        // A machine that shares no sessions has no automations to show and is
        // not asked for any.
        let sharing = &rt.mesh_state.sharing;
        let shares = |node: &String| !sharing.get(node).is_some_and(PeerSharing::denies_sessions);
        rt.schedules
            .items
            .retain(|s| s.node_id.as_ref().is_none_or(shares));
        if rt.schedules.loading {
            rt.schedules.reload = true;
            return;
        }
        rt.schedules.loading = true;
        rt.schedules.error = None;
        let nodes: BTreeSet<_> = if rt.supports_remote_schedules() {
            rt.mesh_state
                .mesh_nodes
                .iter()
                .map(|node| &node.id)
                .chain(
                    rt.catalog
                        .sessions
                        .iter()
                        .filter_map(|s| s.remote.as_ref().map(|node| &node.node_id)),
                )
                .filter(|node| included.contains(node))
                .chain(&rt.schedules.remote_targets)
                .filter(|node| shares(node))
                .cloned()
                .collect()
        } else {
            BTreeSet::new()
        };
        let (id, generation) = (id.to_owned(), rt.connection.generation);
        cx.notify();
        cx.spawn(async move |this, cx| {
            // A slow or offline peer must not block the local list from appearing.
            let local = list(&rpc, None).await;
            let _ = this.update(cx, |store, cx| {
                let Some(rt) = store.live(&id, generation) else {
                    return;
                };
                let catalog = &mut rt.schedules;
                catalog
                    .items
                    .retain(|s| s.node_id.as_ref().is_none_or(|node| nodes.contains(node)));
                catalog.apply_list(None, local);
                cx.notify();
            });
            let results = futures::future::join_all(nodes.into_iter().map(|node| {
                let rpc = rpc.clone();
                async move {
                    let result = list(&rpc, Some(&node)).await;
                    (node, result)
                }
            }))
            .await;
            let _ = this.update(cx, |store, cx| {
                let results: Vec<_> = results
                    .into_iter()
                    .map(|(node, result)| (store.schedule_machine(&id, &node), node, result))
                    .collect();
                let Some(rt) = store.live(&id, generation) else {
                    return;
                };
                let catalog = &mut rt.schedules;
                catalog.loading = false;
                for (name, node, result) in results {
                    catalog.apply_list(Some((&node, &name)), result);
                }
                let present: std::collections::HashSet<_> =
                    catalog.items.iter().map(Schedule::key).collect();
                catalog.actions.retain(|key, state| {
                    matches!(state, ScheduleActionState::Pending(_)) || present.contains(key)
                });
                if std::mem::take(&mut catalog.reload) {
                    store.refresh_schedules(&id, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn run_schedule_action(
        &mut self,
        id: &str,
        schedule: &Schedule,
        action: ScheduleAction,
        cx: &mut Context<Self>,
    ) {
        let method = action.method();
        let Some(rt) = self
            .runtime
            .get_mut(id)
            .filter(|r| r.supports_schedules() && r.supports_method(method))
        else {
            return;
        };
        let Some(rpc) = rt.connection.rpc.clone() else {
            return;
        };
        let key = schedule.key();
        if matches!(
            rt.schedules.actions.get(&key),
            Some(ScheduleActionState::Pending(_))
        ) {
            return;
        }
        rt.schedules
            .actions
            .insert(key.clone(), ScheduleActionState::Pending(action));
        let params = schedule.action_params();
        let (id, generation) = (id.to_owned(), rt.connection.generation);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rpc
                .request_detailed(&format!("_{method}"), params)
                .await
                .and_then(|value| {
                    if value.get("success").and_then(Value::as_bool) == Some(true) {
                        Ok(())
                    } else {
                        Err(RpcError::local(
                            "The agent did not complete the action. Refresh before retrying.",
                        ))
                    }
                });
            let _ = this.update(cx, |store, cx| {
                let result = result.map_err(|error| match &key.0 {
                    Some(node) if is_denied(&error) => {
                        sessions_not_shared(&store.schedule_machine(&id, node))
                    }
                    _ => error.to_string(),
                });
                let Some(rt) = store.live(&id, generation) else {
                    return;
                };
                match result {
                    Ok(()) => {
                        rt.schedules.actions.remove(&key);
                        if matches!(action, ScheduleAction::Delete) {
                            rt.schedules.items.retain(|s| s.key() != key);
                        }
                        store.refresh_schedules(&id, cx);
                    }
                    Err(error) => {
                        rt.schedules
                            .actions
                            .insert(key, ScheduleActionState::Failed(error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn create_schedule(
        &mut self,
        id: &str,
        request: NewSchedule,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let Some(rt) = self
            .runtime
            .get(id)
            .filter(|r| r.supports_schedules() && r.supports_method(CREATE))
        else {
            return Task::ready(Err(
                "The agent is not connected or cannot create automations.".into(),
            ));
        };
        let Some(rpc) = rt.connection.rpc.clone() else {
            return Task::ready(Err("The agent is not connected.".into()));
        };
        if matches!(
            request.target,
            ScheduleTarget::Session { node: Some(_), .. }
        ) && !rt.supports_remote_schedules()
        {
            return Task::ready(Err(
                "This agent does not support scheduling on mesh peers.".into()
            ));
        }
        let (id, generation, can_delete) = (
            id.to_owned(),
            rt.connection.generation,
            rt.catalog.can_delete_sessions,
        );
        let profile = self.launch_profile(&id).to_owned();
        let node = match &request.target {
            ScheduleTarget::Session { node, .. } => node.clone(),
            ScheduleTarget::Workspace(_) => None,
        };
        let machine = node.as_deref().map(|n| self.schedule_machine(&id, n));
        cx.spawn(async move |this, cx| {
            let result = create(&rpc, request, &profile, can_delete, machine).await;
            let _ = this.update(cx, |store, cx| {
                if let Some(rt) = store.live(&id, generation) {
                    if let Some(node) = node {
                        rt.schedules.remote_targets.insert(node);
                    }
                    store.refresh_schedules(&id, cx);
                    if result.is_ok() {
                        store.schedule_sessions_refresh(&id, super::Duration::ZERO, cx);
                    }
                }
            });
            result
        })
    }
}

async fn create(
    rpc: &RpcClient,
    request: NewSchedule,
    profile: &str,
    can_delete: bool,
    // The name of the machine it runs on, unless that is the agent's.
    machine: Option<String>,
) -> Result<(), String> {
    let (session, created) = match &request.target {
        ScheduleTarget::Session { id, .. } => (id.clone(), false),
        ScheduleTarget::Workspace(path) => {
            let result = rpc
                .request(
                    "session/new",
                    super::launch::new_session_params(
                        path,
                        profile,
                        super::launch::WorktreeMode::Local,
                        Vec::new(),
                    ),
                )
                .await
                .map_err(|err| format!("Could not create the background session: {err}"))?;
            let id = result
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or("The agent did not return an ID for the background session.")?;
            (id.to_owned(), true)
        }
    };
    match rpc
        .request_detailed("_querymt/schedules/create", request.params(&session))
        .await
    {
        Ok(response)
            if response
                .pointer("/schedule/public_id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty()) =>
        {
            Ok(())
        }
        Ok(_) => Err(
            "The agent did not return an automation ID. Check Automations before retrying.".into(),
        ),
        Err(error) => {
            // A lost response does not tell us whether the schedule was created.
            if error.raw().is_none() {
                return Err(format!(
                    "Creation could not be confirmed: {error}. Check Automations before retrying."
                ));
            }
            let why = machine
                .filter(|_| is_denied(&error))
                .map_or_else(|| error.to_string(), |name| sessions_not_shared(&name));
            let mut message = format!("Could not create the automation: {why}");
            if created && (!can_delete || !discard_unused_session(rpc, &session).await) {
                message.push_str(&format!(
                    ". Background session {session} was kept. Check Automations before retrying."
                ));
            }
            Err(message)
        }
    }
}

async fn discard_unused_session(rpc: &RpcClient, session: &str) -> bool {
    // The server may have committed the schedule before returning an error.
    let result = rpc
        .request("_querymt/schedules/list", json!({ "session_id": session }))
        .await;
    let unused = result
        .ok()
        .and_then(|response| serde_json::from_value::<ScheduleList>(response).ok())
        .is_some_and(|list| list.schedules.is_empty());
    unused
        && rpc
            .request("session/delete", json!({ "sessionId": session }))
            .await
            .is_ok()
}

#[cfg(test)]
pub(crate) fn schedule_ui_fixture() -> AgentsStore {
    use super::{AgentConfig, ConnState, Connection, Endpoint, HashMap};

    let id = "test-agent".to_owned();
    let config = AgentConfig {
        id: id.clone(),
        name: "Test agent".into(),
        endpoint: Endpoint::Process {
            command: String::new(),
        },
        auto_start: false,
        host_managed: false,
    };
    let runtime = AgentRuntime {
        connection: Connection {
            state: ConnState::Connected,
            capabilities: Some(json!({ "methods": [LIST, CREATE] })),
            ..Default::default()
        },
        schedules: ScheduleCatalog {
            loaded: true,
            ..Default::default()
        },
        ..Default::default()
    };
    AgentsStore {
        configs: vec![config],
        prefs: Default::default(),
        launch: Default::default(),
        mcp: Default::default(),
        mcp_live: Default::default(),
        open_sessions: Default::default(),
        requests: Default::default(),
        runtime: HashMap::from([(id, runtime)]),
        sidebar: Default::default(),
        early_commands: Default::default(),
        quotes: Default::default(),
        drafts: Default::default(),
        btw: Default::default(),
        #[cfg(not(target_family = "wasm"))]
        updates: Default::default(),
        #[cfg(not(target_family = "wasm"))]
        mesh_switch: Default::default(),
        #[cfg(not(target_family = "wasm"))]
        exiting: Default::default(),
        first_run: false,
        join: None,
        waiting_links: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::{NewSchedule, RpcClient, ScheduleTarget, Value, create, json};

    #[test]
    fn new_workspace_creates_session_before_submitting_schedule() {
        let (sender, requests) = async_channel::unbounded();
        let rpc = RpcClient::new(sender);
        let draft = NewSchedule {
            target: ScheduleTarget::Workspace("/workspace".into()),
            prompt: "Prepare the weekly report".into(),
            interval_seconds: 3600,
            max_runs: Some(1),
            max_steps: None,
            max_cost_usd: None,
        };
        let agent = async {
            let request: Value = serde_json::from_str(&requests.recv().await.unwrap()).unwrap();
            assert_eq!(request["method"], "session/new");
            assert_eq!(request["params"]["cwd"], "/workspace");
            rpc.handle(
                &json!({ "id": request["id"], "result": { "sessionId": "new-session" } })
                    .to_string(),
            );

            let request: Value = serde_json::from_str(&requests.recv().await.unwrap()).unwrap();
            assert_eq!(request["method"], "_querymt/schedules/create");
            assert_eq!(request["params"]["session_id"], "new-session");
            assert_eq!(request["params"]["max_runs"], 1);
            rpc.handle(&json!({ "id": request["id"], "result": { "schedule": { "public_id": "schedule-1" } } }).to_string());
        };
        let (result, ()) = futures::executor::block_on(async {
            futures::join!(create(&rpc, draft, "default", true, None), agent)
        });
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn create_payload_uses_interval_limits_and_remote_owner() {
        let draft = NewSchedule {
            target: ScheduleTarget::Session {
                id: "s".into(),
                node: Some("peer".into()),
            },
            prompt: "Prepare the weekly report".into(),
            interval_seconds: 3600,
            max_runs: Some(2),
            max_steps: None,
            max_cost_usd: Some(0.5),
        };
        assert_eq!(
            draft.params("s"),
            json!({
                "session_id": "s", "node_id": "peer", "prompt": "Prepare the weekly report",
                "trigger": { "type": "interval", "seconds": 3600 }, "max_runs": 2, "max_cost_usd": 0.5
            })
        );
    }

    /// The test agent with two machines whose sessions are shown: `thor-id`
    /// and `freya-id` (a name each). It answers schedule requests by hand.
    struct Rig {
        store: gpui_kit::Entity<super::AgentsStore>,
        rpc: std::rc::Rc<RpcClient>,
        requests: async_channel::Receiver<String>,
    }

    impl Rig {
        fn new(cx: &mut gpui_kit::TestAppContext) -> Self {
            use gpui_kit::AppContext as _;
            let mut store = crate::store::launch::peer_fixture();
            crate::store::launch::share_for_test(&mut store, "freya-id", Value::Null);
            store.prefs_mut().show_remote_sessions = true;
            store.prefs_mut().remote_session_peers = vec!["thor-id".into(), "freya-id".into()];
            let (rpc, requests) = store.rpc_for_test("test-agent");
            store
                .runtime_mut_for_test("test-agent")
                .connection
                .capabilities = Some(json!({
                "features": { "remote_schedules": true },
                "mesh_access_version": 1,
                "methods": [super::LIST, super::CREATE, "querymt/schedules/pause",
                            "querymt/mesh/getPeerAccess"],
            }));
            Self {
                store: cx.new(|_| store),
                rpc,
                requests,
            }
        }

        /// Answer every waiting request with `answer(method, node)`; the
        /// machines whose automations were asked for.
        fn serve(
            &self,
            cx: &mut gpui_kit::TestAppContext,
            answer: impl Fn(&str, Option<&str>) -> Value,
        ) -> Vec<String> {
            let mut asked = Vec::new();
            cx.run_until_parked();
            while let Ok(request) = self.requests.try_recv() {
                let request: Value = serde_json::from_str(&request).unwrap();
                let method = request["method"].as_str().unwrap();
                let node = request["params"]["node_id"].as_str();
                if method.ends_with("schedules/list") {
                    asked.extend(node.map(str::to_owned));
                }
                let mut answer = answer(method, node);
                answer["id"] = request["id"].clone();
                self.rpc.handle(&answer.to_string());
                cx.run_until_parked();
            }
            asked.sort();
            asked
        }

        fn refresh(&self, cx: &mut gpui_kit::TestAppContext) {
            self.store
                .update(cx, |s, cx| s.refresh_schedules("test-agent", cx));
        }

        /// The machines of the listed automations, and the error.
        fn shown(&self, cx: &gpui_kit::TestAppContext) -> (Vec<String>, Option<String>) {
            self.store.read_with(cx, |s, _| {
                let catalog = &s.runtime("test-agent").unwrap().schedules;
                let mut nodes: Vec<_> = catalog
                    .items
                    .iter()
                    .filter_map(|s| s.node_id.clone())
                    .collect();
                nodes.sort();
                (nodes, catalog.error.clone())
            })
        }
    }

    fn one_schedule() -> Value {
        json!({ "result": { "schedules": [{
            "public_id": "a", "task_public_id": "t", "session_public_id": "s", "node_id": null,
            "trigger": { "type": "interval", "seconds": 60 }, "state": "armed",
            "last_run_at": null, "next_run_at": null, "run_count": 0,
            "consecutive_failures": 0, "max_runs": null, "max_runtime_seconds": 60,
            "updated_at": "2026-12-20T10:00:00Z"
        }] } })
    }

    fn denied() -> Value {
        json!({ "error": { "code": -32000, "message": "mesh access denied",
                           "data": { "code": "mesh_access_denied" } } })
    }

    fn shares(node: &str, sessions: bool) -> Value {
        json!({ "version": 1, "peer_id": node,
            "outgoing": { "revision": "1", "grant": { "mode": "none" }, "quotas": [] },
            "incoming": { "status": "granted", "quotas": [], "effective": { "mode": "custom",
                "sessions": sessions, "filesystem": false, "shell": false, "providers": [] } } })
    }

    /// A machine that shares no sessions is not asked for its automations;
    /// one that only then says so is no error. Both follow a later change.
    #[gpui_kit::test]
    fn automations_follow_what_a_machine_shares(cx: &mut gpui_kit::TestAppContext) {
        let rig = Rig::new(cx);
        let sharing = |cx: &mut gpui_kit::TestAppContext, sessions: bool| {
            rig.store.update(cx, |s, cx| {
                s.load_peer_sharing("test-agent", "freya-id", cx)
            });
            rig.serve(cx, |method, node| {
                if method.ends_with("getPeerAccess") {
                    json!({ "result": shares("freya-id", sessions) })
                } else if node == Some("freya-id") && !sessions {
                    denied()
                } else {
                    one_schedule()
                }
            })
        };
        let both = vec!["freya-id".to_owned(), "thor-id".to_owned()];
        let thor = vec!["thor-id".to_owned()];

        // Its sharing is not known yet: asked, and refused.
        rig.refresh(cx);
        let asked = rig.serve(cx, |_, node| match node {
            Some("freya-id") => denied(),
            _ => one_schedule(),
        });
        assert_eq!(asked, both);
        assert_eq!(rig.shown(cx), (thor.clone(), None), "a refusal is no error");

        assert_eq!(sharing(cx, true), both, "asked again once it shares them");
        assert_eq!(rig.shown(cx), (both, None));

        assert_eq!(sharing(cx, false), thor, "not asked any more");
        assert_eq!(rig.shown(cx), (thor.clone(), None), "nor are the old shown");
        rig.refresh(cx);
        assert_eq!(rig.serve(cx, |_, _| one_schedule()), thor);
    }

    /// Any other failure stays visible, in words and with the machine's name.
    #[gpui_kit::test]
    fn a_failed_machine_is_named_in_plain_words(cx: &mut gpui_kit::TestAppContext) {
        let transport = |kind: &str| {
            json!({ "code": -32603, "message": "remote transport failure",
                    "data": { "category": "remote_transport", "kind": kind } })
        };
        for (error, said) in [
            (transport("dial_failure"), "thor could not be reached"),
            (transport("reply_timeout"), "thor did not answer in time"),
            (
                json!({ "code": -32002, "message": "Remote node id 'thor-id' not found" }),
                "thor could not be reached",
            ),
            (
                json!({ "code": -32603, "message": "scheduler not available",
                        "data": { "code": "no_scheduler" } }),
                "The automations of thor could not be loaded: scheduler not available",
            ),
        ] {
            let rig = Rig::new(cx);
            rig.refresh(cx);
            rig.serve(cx, |_, node| match node {
                Some("thor-id") => json!({ "error": error }),
                _ => one_schedule(),
            });
            let (_, shown) = rig.shown(cx);
            let shown = shown.expect("an error");
            assert!(shown.starts_with(said), "{shown}");
            assert!(
                !shown.contains("thor-id") && !shown.contains('['),
                "{shown}"
            );
        }
    }

    /// Changing or creating an automation there meets the same refusal.
    #[gpui_kit::test]
    fn a_refused_change_says_that_sessions_are_not_shared(cx: &mut gpui_kit::TestAppContext) {
        let rig = Rig::new(cx);
        rig.refresh(cx);
        rig.serve(cx, |_, _| one_schedule());
        let schedule = rig.store.read_with(cx, |s, _| {
            let items = &s.runtime("test-agent").unwrap().schedules.items;
            let thor = |s: &&super::Schedule| s.node_id.as_deref() == Some("thor-id");
            items.iter().find(thor).unwrap().clone()
        });
        rig.store.update(cx, |s, cx| {
            s.run_schedule_action("test-agent", &schedule, super::ScheduleAction::Pause, cx)
        });
        rig.serve(cx, |_, _| denied());
        let words = "thor does not share sessions with you.";
        rig.store.read_with(cx, |s, _| {
            let actions = &s.runtime("test-agent").unwrap().schedules.actions;
            match actions.get(&schedule.key()) {
                Some(super::ScheduleActionState::Failed(why)) => {
                    assert!(why.starts_with(words), "{why}")
                }
                _ => panic!("the action failed"),
            }
        });

        let draft = NewSchedule {
            target: ScheduleTarget::Session {
                id: "s".into(),
                node: Some("thor-id".into()),
            },
            prompt: "Prepare the weekly report".into(),
            interval_seconds: 3600,
            max_runs: None,
            max_steps: None,
            max_cost_usd: None,
        };
        let task = rig
            .store
            .update(cx, |s, cx| s.create_schedule("test-agent", draft, cx));
        rig.serve(cx, |_, _| denied());
        let why = futures::FutureExt::now_or_never(task).unwrap().unwrap_err();
        assert!(why.contains(words) && !why.contains('['), "{why}");
    }
}
