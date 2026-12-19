//! The fake agent of a fixture world (design D3): it answers the app's
//! requests the way the quick-panel test rig does, and builds the
//! notifications a scene's agent steps send.

use serde_json::{Value, json};

use super::scene::{MeshCfg, NotifySpec, SessionCfg, ToolCall};

/// How the fake agent answers one request: a result or an error message,
/// after `delay` seconds; `joins` once that join has gone through.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Reply {
    pub body: Result<Value, String>,
    pub delay: f64,
    pub joins: bool,
}

impl Reply {
    pub(super) fn ok(value: Value) -> Option<Self> {
        Some(Self {
            body: Ok(value),
            delay: 0.0,
            joins: false,
        })
    }

    fn err(message: &str) -> Option<Self> {
        Some(Self {
            body: Err(message.to_owned()),
            delay: 0.0,
            joins: false,
        })
    }
}

/// The mesh of a scene as the agent keeps it: what it reports, whether this
/// machine has joined the scene's invite yet, and the invites it created.
pub(super) struct MeshWorld {
    pub cfg: MeshCfg,
    pub joined: bool,
    created: Vec<Value>,
    /// Meshes the scene's machine left.
    left: Vec<String>,
    /// What this machine shares with each peer: `(revision, grant, quotas)`.
    access: std::collections::HashMap<String, (u64, Value, Vec<Value>)>,
}

/// Epoch seconds, the clock the app compares expiry times with.
fn epoch_secs() -> f64 {
    crate::util::now_ms() / 1000.0
}

impl MeshWorld {
    pub(super) fn new(cfg: MeshCfg) -> Self {
        Self {
            cfg,
            joined: false,
            created: Vec::new(),
            left: Vec::new(),
            access: Default::default(),
        }
    }

    /// What `querymt/capabilities` says: the methods, and mesh access when
    /// the scene shares.
    pub(super) fn capabilities(&self, on: bool) -> Value {
        let mut methods: Vec<&str> = self.methods();
        let mut caps = json!({ "features": { "mesh": on } });
        if self.cfg.share.is_some() {
            methods.extend([
                "querymt/mesh/getPeerAccess",
                "querymt/mesh/setPeerAccess",
                "querymt/mesh/setPeerQuota",
                "querymt/mesh/resetPeerQuota",
            ]);
            caps["mesh_access_version"] = json!(1);
            caps["notifications"] = json!(["querymt/mesh/peerAccessChanged"]);
        }
        caps["methods"] = json!(methods);
        caps
    }

    /// One peer's access as `getPeerAccess` and the writes answer it.
    fn peer_access(&self, peer: &str, with_rest: bool) -> Value {
        let (revision, grant, quotas) =
            self.access
                .get(peer)
                .cloned()
                .unwrap_or((0, json!({ "mode": "none" }), Vec::new()));
        let mut out = json!({
            "version": 1,
            "peer_id": peer,
            "outgoing": {
                "revision": format!("r{revision}"),
                "grant": grant,
                "quotas": quotas,
                "source": { "kind": "explicit", "defaults": [] },
            },
        });
        if with_rest && let Some(share) = &self.cfg.share {
            out["incoming"] = json!({
                "status": "granted",
                "effective": {
                    "mode": "custom", "sessions": true, "filesystem": false, "shell": false,
                    "providers": share.providers.iter().take(1)
                        .map(|p| json!({ "provider_id": p.id, "models": { "mode": "all" } }))
                        .collect::<Vec<_>>(),
                },
                "quotas": [],
            });
            out["shareable_catalog"] = json!(
                share
                    .providers
                    .iter()
                    .map(|p| json!({
                        "provider_id": p.id,
                        "models": p.models.iter().map(|m| json!({
                            "model_id": m, "finite_quota_supported": true,
                        })).collect::<Vec<_>>(),
                    }))
                    .collect::<Vec<_>>()
            );
        }
        out
    }

    /// The methods this agent lists in its capabilities.
    pub(super) fn methods(&self) -> Vec<&'static str> {
        let mut methods = vec![
            "querymt/mesh/status",
            "querymt/mesh/nodes",
            "querymt/mesh/listInvites",
            "querymt/mesh/createInvite",
            "querymt/mesh/revokeInvite",
            "querymt/mesh/join",
        ];
        if self.cfg.invite.is_some() {
            methods.push("querymt/mesh/inspectInvite");
        }
        if self.cfg.invite.is_some() || !self.cfg.joined.is_empty() {
            methods.push("querymt/mesh/leave");
        }
        methods
    }

    /// The meshes of the status: the ones the scene starts in, and the one
    /// the scene's invite led to, minus the ones left.
    fn scopes(&self) -> Vec<Value> {
        let mut scopes: Vec<(String, Option<String>)> = self
            .cfg
            .joined
            .iter()
            .map(|m| (m.id.clone(), m.name.clone()))
            .collect();
        if self.joined
            && let Some(invite) = &self.cfg.invite
        {
            scopes.push(("scene-mesh".into(), invite.mesh_name.clone()));
        }
        scopes
            .into_iter()
            .filter(|(id, _)| !self.left.contains(id))
            .map(|(id, name)| json!({ "kind": "iroh", "id": id, "name": name, "role": "member" }))
            .collect()
    }

    fn nodes(&self, on: bool) -> Vec<&super::scene::MeshNodeCfg> {
        // After leaving every joined mesh, its peers are gone.
        let all_left = !self.left.is_empty() && self.scopes().is_empty();
        let known = (self.cfg.invite.is_none() || self.joined) && !all_left;
        if on && known {
            self.cfg.nodes.iter().collect()
        } else {
            Vec::new()
        }
    }

    /// What the agent answers a mesh request with; `on`: it runs with
    /// `--mesh`. `None` for a request that is not about the mesh.
    pub(super) fn answer(&mut self, on: bool, request: &Value) -> Option<Reply> {
        let method = request["method"].as_str()?;
        match method {
            "_querymt/capabilities" => Reply::ok(self.capabilities(on)),
            "_querymt/mesh/getPeerAccess" if self.cfg.share.is_some() => {
                let peer = request["params"]["peer_id"].as_str().unwrap_or_default();
                Reply::ok(self.peer_access(peer, true))
            }
            "_querymt/mesh/setPeerAccess" if self.cfg.share.is_some() => {
                let params = &request["params"];
                let peer = params["peer_id"].as_str().unwrap_or_default().to_owned();
                let entry = self.access.entry(peer.clone()).or_insert((
                    0,
                    json!({ "mode": "none" }),
                    Vec::new(),
                ));
                entry.0 += 1;
                entry.1 = params["grant"].clone();
                Reply::ok(self.peer_access(&peer, false))
            }
            "_querymt/mesh/setPeerQuota" if self.cfg.share.is_some() => {
                let params = &request["params"];
                let peer = params["peer_id"].as_str().unwrap_or_default().to_owned();
                let limit = params["limit"].clone();
                let quota = json!({
                    "scope": params["scope"],
                    "limit": limit,
                    "active": true,
                    "usage": {
                        "known_tokens": "0", "estimated_tokens": "0",
                        "has_unknown_usage": false, "reserved_tokens": "0",
                        "available_tokens": limit["limit_tokens"],
                        "window_started_at": "2026-12-01T00:00:00Z",
                        "next_reset_at": "2026-12-02T00:00:00Z",
                    },
                });
                let entry = self.access.entry(peer.clone()).or_insert((
                    0,
                    json!({ "mode": "none" }),
                    Vec::new(),
                ));
                entry.0 += 1;
                entry.2.retain(|q| q["scope"] != params["scope"]);
                entry.2.push(quota);
                Reply::ok(self.peer_access(&peer, false))
            }
            "_querymt/mesh/status" => {
                let m = &self.cfg;
                Reply::ok(json!({
                    "enabled": on,
                    "peer_id": on.then(|| m.peer_id.clone()).flatten(),
                    "hostname": on.then(|| m.hostname.clone()).flatten(),
                    "known_peer_count": self.nodes(on).len(),
                    "scopes": self.scopes(),
                    "transport": on.then(|| m.transport.clone()),
                    "iroh": { "relays": m.relays.iter().filter(|_| on)
                        .map(|url| json!({ "url": url, "connected": true }))
                        .collect::<Vec<_>>() },
                }))
            }
            "_querymt/mesh/nodes" => Reply::ok(json!({
                "nodes": self.nodes(on).into_iter().map(|n| json!({
                    "id": n.id,
                    "label": n.label,
                    "active_sessions": n.active_sessions,
                    "capabilities": n.capabilities,
                    "transport": n.transport,
                })).collect::<Vec<_>>(),
            })),
            "_querymt/mesh/listInvites" => {
                let now = epoch_secs();
                let mut invites: Vec<Value> = self
                    .cfg
                    .invites
                    .iter()
                    .filter(|_| on)
                    .map(|i| {
                        json!({
                            "invite_id": i.id,
                            "mesh_name": i.mesh_name,
                            "expires_at": now + i.expires_in,
                            "max_uses": i.max_uses,
                            "uses_remaining": i.max_uses,
                            "status": "pending",
                            "created_at": now,
                        })
                    })
                    .collect();
                invites.extend(self.created.iter().cloned());
                Reply::ok(json!({ "invites": invites }))
            }
            "_querymt/mesh/inspectInvite" => {
                let Some(invite) = &self.cfg.invite else {
                    return Reply::err("invalid mesh invite");
                };
                Reply::ok(json!({
                    "mesh_name": invite.mesh_name,
                    "inviter_peer_id": invite.inviter,
                    "expires_at": epoch_secs() + invite.expires_in,
                    "expired": false,
                    "already_joined": self.joined,
                }))
            }
            "_querymt/mesh/join" => {
                let Some(invite) = &self.cfg.invite else {
                    return Reply::err("invalid mesh invite");
                };
                if !on {
                    return Reply::err("mesh not running");
                }
                let body = match &invite.join_error {
                    Some(message) => Err(message.clone()),
                    None => Ok(json!({
                        "joined": true,
                        "peer_id": self.cfg.peer_id,
                        "mesh_id": "scene-mesh",
                        "mesh_name": invite.mesh_name,
                        "inviter_peer_id": invite.inviter,
                        "already_joined": false,
                    })),
                };
                Some(Reply {
                    joins: body.is_ok(),
                    body,
                    delay: invite.join_delay,
                })
            }
            "_querymt/mesh/leave" => {
                let id = request["params"]["mesh_id"].as_str().unwrap_or_default();
                let member = self.scopes().iter().any(|s| s["id"] == id);
                if member && id == "scene-mesh" {
                    // The invite's mesh: out of it, so it can be joined again
                    // and its preview no longer says "already joined".
                    self.joined = false;
                } else if member {
                    self.left.push(id.to_owned());
                }
                Reply::ok(json!({ "left": member }))
            }
            "_querymt/mesh/createInvite" => {
                if !on {
                    return Reply::err("mesh not running");
                }
                let url = self.cfg.created_url.clone().unwrap_or_else(|| {
                    "qmt://mesh/join/QMTDEMOINVITE0000000000000000000000000000000000".to_owned()
                });
                let name = request["params"]["mesh_name"].clone();
                let id = format!("inv-{}", self.created.len() + 1);
                self.created.push(json!({
                    "invite_id": id,
                    "mesh_name": name,
                    "expires_at": epoch_secs() + 86_460.0,
                    "max_uses": request["params"]["max_uses"].as_u64().unwrap_or(1),
                    "uses_remaining": request["params"]["max_uses"].as_u64().unwrap_or(1),
                    "status": "pending",
                    "created_at": epoch_secs(),
                }));
                Reply::ok(json!({ "url": url, "invite_id": id }))
            }
            _ => None,
        }
    }
}

/// What a scripted `qmtcode --acp [--mesh]` process answers to `request`
/// (the bundled agent the app restarts when mesh is switched). It reports
/// the mesh feature only when its command line has `--mesh`, as the real
/// agent does, and then the identity and peers of the scene's `mesh`. It
/// lists the world's sessions, so they survive the restart.
///
/// `None` for a request the process does not answer by itself (a prompt, a
/// new session): those go to the scene's [`FakeAgent`], so a turn after the
/// restart is scripted by the same `stream` and `end_turn` steps.
pub(super) fn process_answer(
    command_line: &str,
    world: Option<&mut MeshWorld>,
    sessions: &[SessionCfg],
    request: &Value,
) -> Option<Reply> {
    let on = command_line.split_whitespace().any(|word| word == "--mesh");
    match request["method"].as_str().unwrap_or_default() {
        "initialize" => Reply::ok(json!({
            "protocolVersion": 1,
            "agentInfo": { "name": "qmtcode", "title": "qmtcode", "version": "0.1.0" },
            "agentCapabilities": {},
        })),
        "session/list" => Reply::ok(json!({
            "sessions": sessions.iter().map(|s| json!({
                "sessionId": s.id,
                "cwd": s.cwd,
                "title": s.title,
                "updatedAt": s.updated,
                "_meta": { "querymt": {
                    "lifecycle": { "resolved": false, "archived": false },
                    "runtimeStatus": { "phase": s.phase },
                }, "querymt/plans": s.plans_json() },
            })).collect::<Vec<_>>(),
        })),
        method => match world {
            Some(world) => world.answer(on, request),
            // No mesh in the scene: the agent has none to report.
            None => match method {
                "_querymt/capabilities" => {
                    Reply::ok(json!({ "methods": [], "features": { "mesh": on } }))
                }
                "_querymt/mesh/status" => Reply::ok(json!({ "enabled": on })),
                "_querymt/mesh/nodes" => Reply::ok(json!({ "nodes": [] })),
                "_querymt/mesh/listInvites" => Reply::ok(json!({ "invites": [] })),
                _ => None,
            },
        },
    }
}

/// A message for the app: a notification, or the response to a request.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Out {
    Notify { method: String, params: Value },
    Reply { id: Value, result: Value },
}

/// A `session/prompt` that has not been answered yet.
#[derive(Debug, Clone, PartialEq)]
struct Turn {
    id: Value,
    session: String,
    message_id: String,
}

pub(super) struct FakeAgent {
    /// What `session/new` answers: the world's session, or `q1`.
    new_session: String,
    /// Where notifications go without an open turn.
    default_session: String,
    turn: Option<Turn>,
    turns: u32,
    /// The listed sessions, for what `session/load` replays.
    sessions: Vec<SessionCfg>,
    /// Every request seen: `(method, params)`, in order.
    pub log: Vec<(String, Value)>,
}

impl FakeAgent {
    /// `new_session`: what `session/new` answers, when the world has a session open
    /// that a new chat must not take over (the quick panel's chat over a main chat).
    pub(super) fn new(world_session: Option<&str>, new_session: Option<&str>) -> Self {
        let session = world_session.unwrap_or("q1").to_owned();
        FakeAgent {
            new_session: new_session.map_or_else(|| session.clone(), str::to_owned),
            default_session: session,
            turn: None,
            turns: 0,
            sessions: Vec::new(),
            log: Vec::new(),
        }
    }

    /// The world's listed sessions: a `session/load` of one replays its history.
    pub(super) fn with_sessions(mut self, sessions: &[SessionCfg]) -> Self {
        self.sessions = sessions.to_vec();
        self
    }

    /// The answer to `session/load` of `id`: the load snapshot of its history, or an
    /// empty answer for a session the world gave none.
    fn load_result(&self, id: &str) -> Value {
        let Some(listed) = self
            .sessions
            .iter()
            .find(|s| s.id == id && !s.history.is_empty())
        else {
            return json!({});
        };
        let mut seq = 0_i64;
        let mut event = |kind: &str, data: Value| {
            seq += 1;
            json!({ "seq": seq, "session_seq": seq, "timestamp": 1000 + seq * 100,
                "session_id": id, "origin": "local",
                "kind": { "type": kind, "data": data } })
        };
        let mut events = Vec::new();
        for (n, turn) in listed.history.iter().enumerate() {
            events.push(event(
                "prompt_received",
                json!({ "message_id": format!("u{n}"), "content": turn.user }),
            ));
            if let Some(command) = &turn.command {
                let call = format!("t{n}");
                events.push(event(
                    "tool_call_start",
                    json!({ "tool_call_id": call, "tool_name": "shell",
                        "arguments": json!({ "command": command }).to_string() }),
                ));
                if !turn.live {
                    events.push(event(
                        "tool_call_end",
                        json!({ "tool_call_id": call, "tool_name": "shell",
                            "is_error": false, "result": turn.output }),
                    ));
                }
            }
            if turn.live {
                // Still streaming: the text so far is a delta, not a stored message.
                if !turn.agent.is_empty() {
                    events.push(event(
                        "assistant_content_delta",
                        json!({ "message_id": format!("a{n}"), "content": turn.agent }),
                    ));
                }
            } else {
                events.push(event(
                    "assistant_message_stored",
                    json!({ "message_id": format!("a{n}"), "content": turn.agent }),
                ));
            }
        }
        let totals = json!({ "knownSubtotalUsd": 0.0, "completeTotalUsd": 0.0,
            "complete": true, "billing": "empty", "reasons": [], "pricedAttempts": 0,
            "excludedAttempts": 0, "unresolvedAttempts": 0, "incompleteAttempts": 0,
            "unaccountedGenerations": 0 });
        json!({ "_meta": { "querymt/sessionLoadSnapshot.v1": {
            "runtimeStatus": { "phase": listed.phase,
                "active_run_id": (listed.phase != "idle").then_some("r-live"),
                "steerable": false, "pending_steering_count": 0, "queued_input_count": 0,
                "run_started_at_ms": null, "observation": { "availability": "live" } },
            "audit": { "session_id": id, "events": events, "tasks": [], "intent_snapshots": [],
                "decisions": [], "progress_entries": [], "artifacts": [], "delegations": [],
                "generated_at": "2026-01-01T00:00:00Z" },
            "cursor": { "local_seq": 0, "remote_seq_by_source": {} },
            "accounting": { "version": 1, "session": totals, "cycle": null },
            "subagentUpdates": [],
        } },
        // The model the session runs on: the header and the composer read it from here.
        "configOptions": listed.model.iter().map(|model| json!({
            "id": "model", "name": "Model", "type": "select", "currentValue": model,
            "options": [{ "value": model, "name": model }],
        })).collect::<Vec<_>>() })
    }

    /// What the agent sends back for `request`. A `session/prompt` is held
    /// open until `end_turn`; like a real agent, it is acknowledged by
    /// echoing the prompt as `user_message_chunk`, which turns the app's
    /// pending "Sending prompt…" row into the user's message.
    pub(super) fn answer(&mut self, request: &Value) -> Vec<Out> {
        let method = request["method"].as_str().unwrap_or_default().to_owned();
        let id = request["id"].clone();
        self.log.push((method.clone(), request["params"].clone()));
        let result = match method.as_str() {
            "session/new" => json!({ "sessionId": self.new_session }),
            "session/prompt" => {
                self.turns += 1;
                self.turn = Some(Turn {
                    id,
                    session: request["params"]["sessionId"]
                        .as_str()
                        .unwrap_or(&self.default_session)
                        .to_owned(),
                    message_id: format!("a{}", self.turns),
                });
                // The id of the app's pending row rides in the update's own
                // `_meta`; the run id in the notification's.
                let client_id = request
                    .pointer("/params/_meta/querymt/client_prompt_id")
                    .cloned();
                let blocks = request["params"]["prompt"].as_array();
                return blocks
                    .into_iter()
                    .flatten()
                    .map(|block| {
                        let mut update = json!({
                            "sessionUpdate": "user_message_chunk",
                            "messageId": format!("u{}", self.turns),
                            "content": block,
                        });
                        if let Some(id) = &client_id {
                            update["_meta"] = json!({ "querymt": { "client_prompt_id": id } });
                        }
                        Out::Notify {
                            method: "session/update".into(),
                            params: json!({
                                "sessionId": self.session(),
                                "update": update,
                                "_meta": { "querymt": { "runId": self.run() } },
                            }),
                        }
                    })
                    .collect();
            }
            "session/load" => {
                let id = request["params"]["sessionId"].as_str().unwrap_or_default();
                self.load_result(id)
            }
            // `session/list` and the rest: the sessions come from the world, not from
            // the agent.
            _ => json!({}),
        };
        vec![Out::Reply { id, result }]
    }

    /// The run id the scripted notifications of the current turn carry
    /// (`_meta.querymt.runId`): `r0` before any prompt (a scripted opening), then
    /// one per prompt, so a second turn is not taken for the first.
    fn run(&self) -> String {
        format!("r{}", self.turns)
    }

    fn session(&self) -> &str {
        self.turn
            .as_ref()
            .map_or(&self.default_session, |t| &t.session)
    }

    fn message_id(&self) -> String {
        self.turn
            .as_ref()
            .map_or_else(|| "a0".to_owned(), |t| t.message_id.clone())
    }

    fn update(&self, update: Value) -> Out {
        Out::Notify {
            method: "session/update".into(),
            params: json!({
                "sessionId": self.session(),
                "update": update,
                "_meta": { "querymt": { "runId": self.run() } },
            }),
        }
    }

    /// A piece of the reply.
    pub(super) fn stream(&self, text: &str) -> Out {
        self.update(json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": self.message_id(),
            "content": { "type": "text", "text": text },
        }))
    }

    pub(super) fn tool_call(&self, call: &ToolCall) -> Out {
        let mut update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": call.id,
            "title": call.title,
            "kind": call.kind,
            "status": call.status,
        });
        if let Some(text) = &call.content {
            update["content"] = json!([
                { "type": "content", "content": { "type": "text", "text": text } }
            ]);
        }
        self.update(update)
    }

    /// `running` (the spinner shows) or `idle`.
    pub(super) fn state(&self, state: &str) -> Out {
        Out::Notify {
            method: "_querymt/session/stateUpdate".into(),
            params: json!({
                "sessionId": self.session(),
                "state": state,
                "runId": self.run(),
                "stopReason": "end_turn",
            }),
        }
    }

    /// A raw notification, as written.
    pub(super) fn notify(&self, spec: &NotifySpec) -> Out {
        Out::Notify {
            method: spec.method.clone(),
            params: spec.params.clone(),
        }
    }

    /// Answer the open prompt with `stop_reason`, then go idle. Without an
    /// open turn only the state update is sent.
    pub(super) fn end_turn(&mut self, stop_reason: &str) -> Vec<Out> {
        let mut out = Vec::new();
        let idle = self.state("idle");
        if let Some(turn) = self.turn.take() {
            out.push(Out::Reply {
                id: turn.id,
                result: json!({ "stopReason": stop_reason }),
            });
        }
        out.push(idle);
        out
    }

    pub(super) fn has_open_turn(&self) -> bool {
        self.turn.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: u64, method: &str, params: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    }

    #[test]
    fn session_load_replays_the_history_of_a_listed_session() {
        let listed: Vec<SessionCfg> = serde_json::from_value(json!([
            { "id": "s-1", "title": "One", "phase": "tools", "model": "m", "history": [
                { "user": "hi", "agent": "hello", "command": "ls", "output": "a" },
                { "user": "more", "agent": "", "command": "make", "live": true } ] },
            { "id": "s-2", "title": "Two" },
        ]))
        .unwrap();
        let mut agent = FakeAgent::new(None, None).with_sessions(&listed);
        let mut load = |id: &str| {
            let out = agent.answer(&request(1, "session/load", json!({ "sessionId": id })));
            let [Out::Reply { result, .. }] = out.as_slice() else {
                panic!("one reply");
            };
            result.clone()
        };
        let one = load("s-1");
        let snapshot = &one["_meta"]["querymt/sessionLoadSnapshot.v1"];
        let events = snapshot["audit"]["events"].as_array().map(|e| e.len());
        // Turn one: prompt, tool start, tool end, reply. The live turn: prompt, tool start.
        assert_eq!(events, Some(6));
        assert_eq!(snapshot["runtimeStatus"]["phase"], "tools");
        assert_eq!(snapshot["runtimeStatus"]["active_run_id"], "r-live");
        assert_eq!(one["configOptions"][0]["currentValue"], "m");
        assert_eq!(load("s-2"), json!({}), "no history, nothing replayed");
        assert_eq!(load("nope"), json!({}));
    }

    #[test]
    fn session_new_gets_the_world_session_or_q1() {
        let mut agent = FakeAgent::new(Some("film"), None);
        assert_eq!(
            agent.answer(&request(1, "session/new", json!({ "cwd": "/w" }))),
            vec![Out::Reply {
                id: json!(1),
                result: json!({ "sessionId": "film" })
            }]
        );
        let mut agent = FakeAgent::new(None, None);
        let out = agent.answer(&request(2, "session/new", json!({})));
        let [Out::Reply { result, .. }] = out.as_slice() else {
            panic!("session/new is answered");
        };
        assert_eq!(result, &json!({ "sessionId": "q1" }));
    }

    #[test]
    fn a_process_reports_mesh_only_with_the_flag() {
        let mesh: MeshCfg = serde_json::from_value(json!({
            "hostname": "studio",
            "peer_id": "p1",
            "relays": ["https://r/"],
            "nodes": [{ "id": "n1", "label": "thor", "active_sessions": 2 }],
        }))
        .unwrap();
        let mut world = MeshWorld::new(mesh);
        let sessions = [SessionCfg {
            id: "s-1".into(),
            title: "One".into(),
            cwd: "/w".into(),
            updated: String::new(),
            phase: "idle".into(),
            plan: Vec::new(),
            history: Vec::new(),
            model: None,
            node: None,
            appears: None,
            done: None,
            archived: None,
        }];
        let mut ask = |command: &str, method: &str| {
            process_answer(
                command,
                Some(&mut world),
                &sessions,
                &request(1, method, json!({})),
            )
            .expect("the process answers it")
            .body
            .expect("without an error")
        };
        let mut caps =
            |command: &str| ask(command, "_querymt/capabilities")["features"]["mesh"].clone();
        assert_eq!(caps("qmtcode --acp"), json!(false));
        assert_eq!(caps("qmtcode --acp --mesh"), json!(true));
        // Without the flag the agent knows no peers.
        assert!(
            ask("qmtcode --acp", "_querymt/mesh/nodes")["nodes"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let nodes = ask("qmtcode --acp --mesh", "_querymt/mesh/nodes");
        assert_eq!(nodes["nodes"][0]["label"], "thor");
        assert_eq!(nodes["nodes"][0]["active_sessions"], 2);
        let status = ask("qmtcode --acp --mesh", "_querymt/mesh/status");
        assert_eq!(status["enabled"], true);
        assert_eq!(status["known_peer_count"], 1);
        assert_eq!(status["iroh"]["relays"][0]["connected"], true);
        // The sessions are listed as open, so a restart keeps them.
        let listed = ask("qmtcode --acp --mesh", "session/list");
        assert_eq!(listed["sessions"][0]["sessionId"], "s-1");
        assert_eq!(
            listed["sessions"][0]["_meta"]["querymt"]["lifecycle"]["archived"],
            false
        );
        // A prompt or a new session is the fake agent's, not the process's.
        for method in ["session/prompt", "session/new", "x/y"] {
            let asked = request(1, method, json!({}));
            assert_eq!(
                process_answer("qmtcode --acp", Some(&mut world), &sessions, &asked),
                None,
                "{method}"
            );
        }
    }

    #[test]
    fn an_invite_is_previewed_then_joined_and_the_peers_follow() {
        let mesh: MeshCfg = serde_json::from_value(json!({
            "hostname": "me",
            "peer_id": "p1",
            "nodes": [{ "id": "n1", "label": "thor" }],
            "invite": { "mesh_name": "studio.local", "inviter": "n1", "join_delay": 2.0 },
        }))
        .unwrap();
        let mut world = MeshWorld::new(mesh);
        let ask = |world: &mut MeshWorld, method: &str| {
            world
                .answer(true, &request(1, method, json!({})))
                .expect("a mesh request")
        };
        // Previewing joins nothing and shows no peers yet.
        let preview = ask(&mut world, "_querymt/mesh/inspectInvite").body.unwrap();
        assert_eq!(preview["mesh_name"], "studio.local");
        assert_eq!(preview["already_joined"], false);
        let nodes = ask(&mut world, "_querymt/mesh/nodes").body.unwrap();
        assert!(nodes["nodes"].as_array().unwrap().is_empty());
        // The join answers after its delay and tells the world it went through.
        let join = ask(&mut world, "_querymt/mesh/join");
        assert_eq!(join.delay, 2.0);
        assert!(join.joins);
        assert_eq!(join.body.unwrap()["inviter_peer_id"], "n1");
        world.joined = true;
        let nodes = ask(&mut world, "_querymt/mesh/nodes").body.unwrap();
        assert_eq!(nodes["nodes"][0]["label"], "thor");
        // Leaving it takes its peers away, and the same invite can be
        // previewed and joined again.
        let left = world
            .answer(
                true,
                &request(1, "_querymt/mesh/leave", json!({ "mesh_id": "scene-mesh" })),
            )
            .unwrap()
            .body
            .unwrap();
        assert_eq!(left, json!({ "left": true }));
        let nodes = ask(&mut world, "_querymt/mesh/nodes").body.unwrap();
        assert!(nodes["nodes"].as_array().unwrap().is_empty());
        let preview = ask(&mut world, "_querymt/mesh/inspectInvite").body.unwrap();
        assert_eq!(preview["already_joined"], false);
        world.joined = true;
        let nodes = ask(&mut world, "_querymt/mesh/nodes").body.unwrap();
        assert_eq!(nodes["nodes"][0]["label"], "thor");
        // Mesh off: the agent cannot join.
        let off = world.answer(false, &request(1, "_querymt/mesh/join", json!({})));
        assert_eq!(off.unwrap().body, Err("mesh not running".into()));
    }

    #[test]
    fn leaving_a_scripted_mesh_removes_it_and_its_peers() {
        let mesh: MeshCfg = serde_json::from_value(json!({
            "peer_id": "p1",
            "nodes": [{ "id": "n1", "label": "thor" }],
            "joined": [{ "id": "m1", "name": "studio" }, { "id": "m2" }],
        }))
        .unwrap();
        let mut world = MeshWorld::new(mesh);
        let ask = |world: &mut MeshWorld, method: &str, params: Value| {
            world
                .answer(true, &request(1, method, params))
                .expect("a mesh request")
                .body
                .expect("without an error")
        };
        assert!(
            world.methods().contains(&"querymt/mesh/leave"),
            "advertised when the scene has joined meshes"
        );
        let status = ask(&mut world, "_querymt/mesh/status", json!({}));
        assert_eq!(
            status["scopes"][0],
            json!({ "kind": "iroh", "id": "m1", "name": "studio", "role": "member" })
        );
        // Not a member: nothing changes.
        let none = ask(
            &mut world,
            "_querymt/mesh/leave",
            json!({ "mesh_id": "zz" }),
        );
        assert_eq!(none, json!({ "left": false }));
        let one = ask(
            &mut world,
            "_querymt/mesh/leave",
            json!({ "mesh_id": "m1" }),
        );
        assert_eq!(one, json!({ "left": true }));
        let status = ask(&mut world, "_querymt/mesh/status", json!({}));
        assert_eq!(status["scopes"].as_array().unwrap().len(), 1);
        assert_eq!(
            status["known_peer_count"], 1,
            "the other mesh keeps its peers"
        );
        ask(
            &mut world,
            "_querymt/mesh/leave",
            json!({ "mesh_id": "m2" }),
        );
        let nodes = ask(&mut world, "_querymt/mesh/nodes", json!({}));
        assert!(nodes["nodes"].as_array().unwrap().is_empty());
    }

    #[test]
    fn a_created_invite_is_listed_with_its_name() {
        let mesh: MeshCfg = serde_json::from_value(json!({})).unwrap();
        let mut world = MeshWorld::new(mesh);
        let created = world
            .answer(
                true,
                &request(
                    1,
                    "_querymt/mesh/createInvite",
                    json!({ "mesh_name": "studio.local", "max_uses": 1, "ttl": "24h" }),
                ),
            )
            .unwrap()
            .body
            .unwrap();
        assert!(
            created["url"]
                .as_str()
                .unwrap()
                .starts_with("qmt://mesh/join/")
        );
        let listed = world
            .answer(true, &request(2, "_querymt/mesh/listInvites", json!({})))
            .unwrap()
            .body
            .unwrap();
        assert_eq!(listed["invites"][0]["mesh_name"], "studio.local");
        assert_eq!(listed["invites"][0]["status"], "pending");
    }

    #[test]
    fn everything_else_gets_an_empty_result() {
        let mut agent = FakeAgent::new(None, None);
        for method in ["session/load", "session/list", "_querymt/models", "x/y"] {
            assert_eq!(
                agent.answer(&request(7, method, json!({}))),
                vec![Out::Reply {
                    id: json!(7),
                    result: json!({})
                }],
                "{method}"
            );
        }
        assert_eq!(agent.log.len(), 4);
        assert!(!agent.has_open_turn());
    }

    #[test]
    fn a_prompt_is_held_until_end_turn() {
        let mut agent = FakeAgent::new(Some("film"), None);
        let sent = agent.answer(&request(
            5,
            "session/prompt",
            json!({ "sessionId": "s-9",
                    "prompt": [{ "type": "text", "text": "Hi there" }],
                    "_meta": { "querymt": { "client_prompt_id": "c1" } } }),
        ));
        // Held: no reply, only the echo of the prompt.
        assert!(sent.iter().all(|o| matches!(o, Out::Notify { .. })));
        let [Out::Notify { method, params }] = sent.as_slice() else {
            panic!("one echo");
        };
        assert_eq!(method, "session/update");
        assert_eq!(params["sessionId"], "s-9");
        assert_eq!(params["update"]["sessionUpdate"], "user_message_chunk");
        assert_eq!(params["update"]["messageId"], "u1");
        assert_eq!(params["update"]["content"]["text"], "Hi there");
        assert_eq!(
            params["update"]["_meta"]["querymt"]["client_prompt_id"],
            "c1"
        );
        assert!(agent.has_open_turn());
        assert_eq!(agent.log[0].0, "session/prompt");

        // Notifications target the open turn's session, with a message id
        // that is fixed for the turn.
        let Out::Notify { method, params } = agent.stream("Hello ") else {
            panic!("a notification");
        };
        assert_eq!(method, "session/update");
        assert_eq!(params["sessionId"], "s-9");
        assert_eq!(params["update"]["sessionUpdate"], "agent_message_chunk");
        assert_eq!(params["update"]["messageId"], "a1");
        assert_eq!(params["update"]["content"]["text"], "Hello ");
        assert_eq!(params["_meta"]["querymt"]["runId"], "r1");

        let out = agent.end_turn("end_turn");
        assert_eq!(
            out[0],
            Out::Reply {
                id: json!(5),
                result: json!({ "stopReason": "end_turn" })
            }
        );
        let Out::Notify { method, params } = &out[1] else {
            panic!("a state update");
        };
        assert_eq!(method, "_querymt/session/stateUpdate");
        assert_eq!(params["state"], "idle");
        assert_eq!(params["sessionId"], "s-9");
        assert!(!agent.has_open_turn());

        // The next turn gets its own message id.
        agent.answer(&request(
            6,
            "session/prompt",
            json!({ "sessionId": "s-9", "prompt": [] }),
        ));
        let Out::Notify { params, .. } = agent.stream("x") else {
            panic!("a notification");
        };
        assert_eq!(params["update"]["messageId"], "a2");
    }

    #[test]
    fn without_a_turn_notifications_target_the_world_session() {
        let mut agent = FakeAgent::new(Some("film"), None);
        let Out::Notify { params, .. } = agent.stream("hi") else {
            panic!("a notification");
        };
        assert_eq!(params["sessionId"], "film");
        assert_eq!(params["update"]["messageId"], "a0");
        // Ending a turn that is not open only goes idle.
        let out = agent.end_turn("end_turn");
        assert_eq!(out.len(), 1);
        assert!(matches!(&out[0], Out::Notify { params, .. } if params["state"] == "idle"));
    }

    #[test]
    fn tool_calls_and_raw_notifications_have_their_wire_shape() {
        let agent = FakeAgent::new(Some("film"), None);
        let call = ToolCall {
            id: "t1".into(),
            title: "Read src/lib.rs".into(),
            kind: "read".into(),
            status: "completed".into(),
            content: Some("42 lines".into()),
        };
        let Out::Notify { params, .. } = agent.tool_call(&call) else {
            panic!("a notification");
        };
        let u = &params["update"];
        assert_eq!(u["sessionUpdate"], "tool_call");
        assert_eq!(u["toolCallId"], "t1");
        assert_eq!(u["title"], "Read src/lib.rs");
        assert_eq!(u["kind"], "read");
        assert_eq!(u["status"], "completed");
        assert_eq!(u["content"][0]["content"]["text"], "42 lines");
        let bare = ToolCall {
            content: None,
            ..call
        };
        let Out::Notify { params, .. } = agent.tool_call(&bare) else {
            panic!("a notification");
        };
        assert!(params["update"].get("content").is_none());

        let Out::Notify { method, params } = agent.state("running") else {
            panic!("a notification");
        };
        assert_eq!(method, "_querymt/session/stateUpdate");
        assert_eq!(params["state"], "running");

        let raw = NotifySpec {
            method: "x/y".into(),
            params: json!({ "a": 1 }),
        };
        assert_eq!(
            agent.notify(&raw),
            Out::Notify {
                method: "x/y".into(),
                params: json!({ "a": 1 })
            }
        );
    }

    /// A second prompt is a second run, and a scripted opening (before any prompt) is run 0:
    /// the app keeps a turn's rows apart by run id.
    #[test]
    fn each_turn_has_its_own_run_id() {
        let mut agent = FakeAgent::new(Some("film"), None);
        let run = |out: Out| match out {
            Out::Notify { params, .. } => params["_meta"]["querymt"]["runId"].clone(),
            other => panic!("a notification, got {other:?}"),
        };
        assert_eq!(run(agent.stream("opening")), "r0");
        for (n, id) in [(1, 1), (2, 2)] {
            let prompt = json!({ "id": id, "method": "session/prompt",
                "params": { "sessionId": "film", "prompt": [{ "type": "text", "text": "q" }] } });
            agent.answer(&prompt);
            assert_eq!(run(agent.stream("a")), format!("r{n}"));
            agent.end_turn("end_turn");
        }
    }

    /// A chat the scene starts is not the chat already open in the window.
    #[test]
    fn a_new_session_can_differ_from_the_open_one() {
        let mut agent = FakeAgent::new(Some("film"), Some("q1"));
        let new = json!({ "id": 1, "method": "session/new", "params": {} });
        let Out::Reply { result, .. } = &agent.answer(&new)[0] else {
            panic!("a reply");
        };
        assert_eq!(result["sessionId"], "q1");
        // Notifications outside a turn still go to the open session.
        let Out::Notify { params, .. } = agent.stream("x") else {
            panic!("a notification");
        };
        assert_eq!(params["sessionId"], "film");
    }
}
