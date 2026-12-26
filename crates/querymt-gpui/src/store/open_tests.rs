//! Several sessions open at once: routing of agent inputs to each, sharing,
//! lifetime and reconnects (spec `open-sessions`).

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::{AppContext as _, Entity, TestAppContext};
use serde_json::{Value, json};

use super::{AgentsStore, ConnState};
use crate::rpc::RpcClient;
use crate::session::open::{Delivery, OpenSession, SessionKey, SessionRef};

fn target(session: &str) -> SessionRef {
    SessionRef {
        key: SessionKey::new("test-agent", session),
        cwd: "/w".into(),
        title: session.into(),
    }
}

/// A connected agent whose requests the test reads and answers.
struct Agent {
    store: Entity<AgentsStore>,
    rpc: Rc<RpcClient>,
    requests: async_channel::Receiver<String>,
}

impl Agent {
    fn new(cx: &mut TestAppContext) -> Self {
        let store = cx.new(|_| crate::store::automations::schedule_ui_fixture());
        let (rpc, requests) = cx.update(|cx| store.update(cx, |s, _| s.rpc_for_test("test-agent")));
        Self {
            store,
            rpc,
            requests,
        }
    }

    /// Requests sent since the last call.
    fn sent(&self, cx: &mut TestAppContext) -> Vec<Value> {
        cx.run_until_parked();
        std::iter::from_fn(|| self.requests.try_recv().ok())
            .map(|text| serde_json::from_str(&text).unwrap())
            .collect()
    }

    fn reply(&self, cx: &mut TestAppContext, request: &Value, result: Value) {
        self.rpc
            .handle(&json!({ "id": request["id"], "result": result }).to_string());
        cx.run_until_parked();
    }

    fn open(&self, cx: &mut TestAppContext, session: &str) -> Entity<OpenSession> {
        cx.update(|cx| self.store.update(cx, |s, cx| s.open(target(session), cx)))
    }

    /// Answer the `session/load` requests sent so far.
    fn finish_loads(&self, cx: &mut TestAppContext) -> usize {
        let loads: Vec<Value> = self
            .sent(cx)
            .into_iter()
            .filter(|r| r["method"] == "session/load")
            .collect();
        for load in &loads {
            self.reply(cx, load, json!({}));
        }
        loads.len()
    }

    fn notify(&self, cx: &mut TestAppContext, method: &str, params: Value) {
        cx.update(|cx| {
            self.store.update(cx, |s, cx| {
                s.notify_for_test("test-agent", method, params, cx)
            })
        });
    }

    /// Let the sessions' flush timers fire.
    fn flush(&self, cx: &mut TestAppContext) {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
    }
}

fn chunk(session: &str, text: &str) -> Value {
    json!({
        "sessionId": session,
        "update": {
            "sessionUpdate": "agent_message_chunk",
            "messageId": format!("m-{session}"),
            "content": { "type": "text", "text": text },
        },
    })
}

/// Everything the transcript of `session` shows, as text.
fn transcript(cx: &mut TestAppContext, session: &Entity<OpenSession>) -> String {
    session.read_with(cx, |o, _| {
        o.view
            .items
            .iter()
            .map(|item| format!("{:?}", item.kind))
            .collect()
    })
}

#[gpui_kit::test]
fn two_open_sessions_receive_only_their_updates(cx: &mut TestAppContext) {
    let agent = Agent::new(cx);
    let a = agent.open(cx, "a");
    let b = agent.open(cx, "b");
    assert_eq!(agent.finish_loads(cx), 2);

    agent.notify(cx, "session/update", chunk("a", "text for a"));
    agent.notify(cx, "session/update", chunk("b", "text for b"));
    agent.notify(cx, "session/update", chunk("a", " and more for a"));
    agent.flush(cx);

    let (ta, tb) = (transcript(cx, &a), transcript(cx, &b));
    assert!(
        ta.contains("text for a") && ta.contains("and more for a"),
        "{ta}"
    );
    assert!(!ta.contains("for b"), "{ta}");
    assert!(tb.contains("text for b"), "{tb}");
    assert!(!tb.contains("for a"), "{tb}");
}

fn command_names(cx: &mut TestAppContext, session: &Entity<OpenSession>) -> Vec<String> {
    session.read_with(cx, |o, _| {
        o.view
            .slash_commands
            .iter()
            .map(|c| c.name.clone())
            .collect()
    })
}

/// Commands reach an open session directly; for a session nobody holds they
/// are kept until it opens, and survive its load (design D3).
#[gpui_kit::test]
fn commands_go_to_the_open_session_or_wait_for_it(cx: &mut TestAppContext) {
    use super::early_commands::commands_update;
    let agent = Agent::new(cx);
    let a = agent.open(cx, "a");
    agent.finish_loads(cx);

    agent.notify(cx, "session/update", commands_update("a", &["compact"]));
    agent.notify(cx, "session/update", commands_update("b", &["worktree"]));
    agent.flush(cx);
    assert_eq!(command_names(cx, &a), ["compact"]);
    let held = agent.store.read_with(cx, |s, _| s.early_commands_len());
    assert_eq!(held, 1, "only the unopened session's update is held");

    let b = agent.open(cx, "b");
    assert_eq!(agent.finish_loads(cx), 1);
    agent.flush(cx);
    assert_eq!(command_names(cx, &b), ["worktree"]);
    let held = agent.store.read_with(cx, |s, _| s.early_commands_len());
    assert_eq!(held, 0, "the view took the entry");
}

#[gpui_kit::test]
fn opening_an_open_session_sends_no_second_load(cx: &mut TestAppContext) {
    let agent = Agent::new(cx);
    let first = agent.open(cx, "a");
    let second = agent.open(cx, "a");
    assert_eq!(first.entity_id(), second.entity_id());
    assert_eq!(agent.finish_loads(cx), 1);
    // Still one load after both surfaces showed it.
    let third = agent.open(cx, "a");
    assert_eq!(first.entity_id(), third.entity_id());
    assert_eq!(agent.finish_loads(cx), 0);
}

#[gpui_kit::test]
fn update_for_unshown_session_changes_no_transcript(cx: &mut TestAppContext) {
    let agent = Agent::new(cx);
    let a = agent.open(cx, "a");
    agent.finish_loads(cx);
    cx.update(|cx| {
        agent.store.update(cx, |s, _| {
            s.runtime_mut_for_test("test-agent")
                .catalog
                .sessions
                .push(super::SessionSummary {
                    agent_id: "test-agent".into(),
                    id: "unshown".into(),
                    phase: "idle".into(),
                    ..Default::default()
                });
        })
    });

    agent.notify(cx, "session/update", chunk("unshown", "nobody sees this"));
    agent.notify(
        cx,
        "_querymt/session/runtimeChanged",
        json!({ "session_id": "unshown", "runtime": { "phase": "running" } }),
    );
    agent.flush(cx);

    assert!(transcript(cx, &a).is_empty());
    // The session list still follows the session's run state.
    let phase = agent.store.read_with(cx, |s, _| {
        s.session_summary("test-agent", "unshown")
            .map(|s| s.phase.clone())
    });
    assert_eq!(phase.as_deref(), Some("running"));
}

#[gpui_kit::test]
fn late_load_after_drop_is_ignored(cx: &mut TestAppContext) {
    let agent = Agent::new(cx);
    let kept = agent.open(cx, "kept");
    let dropped = agent.open(cx, "gone");
    let loads = agent.sent(cx);
    assert_eq!(loads.len(), 2);

    // The surface stops showing "gone" before its response arrives.
    drop(dropped);
    cx.run_until_parked();
    for load in &loads {
        agent.reply(cx, load, json!({}));
    }
    agent.flush(cx);

    let key = SessionKey::new("test-agent", "gone");
    cx.update(|cx| {
        agent.store.update(cx, |s, cx| {
            assert!(s.with_session(&key, cx, |_| ()).is_none(), "closed");
            assert!(
                s.with_session(&SessionKey::new("test-agent", "kept"), cx, |_| ())
                    .is_some()
            );
        })
    });
    assert!(kept.read_with(cx, |o, _| !o.view.loading && o.view.error.is_none()));
}

#[gpui_kit::test]
fn reconnect_rebinds_every_open_session(cx: &mut TestAppContext) {
    let agent = Agent::new(cx);
    let a = agent.open(cx, "a");
    let b = agent.open(cx, "b");
    agent.finish_loads(cx);
    let linked = |cx: &mut TestAppContext, s: &Entity<OpenSession>| {
        s.read_with(cx, |o, _| (o.link().rpc.is_some(), o.link().connected))
    };
    assert_eq!(
        (linked(cx, &a), linked(cx, &b)),
        ((true, true), (true, true))
    );

    cx.update(|cx| {
        agent
            .store
            .update(cx, |s, cx| s.disconnect("test-agent", cx))
    });
    assert_eq!(
        (linked(cx, &a), linked(cx, &b)),
        ((false, false), (false, false))
    );

    // A new connection: both sessions get it and load again on it.
    let (rpc, requests) = cx.update(|cx| {
        agent.store.update(cx, |s, cx| {
            let linked = s.rpc_for_test("test-agent");
            s.runtime_mut_for_test("test-agent").connection.state = ConnState::Connected;
            s.rebind_sessions("test-agent", true, cx);
            linked
        })
    });
    cx.run_until_parked();
    let loads: Vec<Value> = std::iter::from_fn(|| requests.try_recv().ok())
        .map(|text| serde_json::from_str(&text).unwrap())
        .collect();
    let mut ids: Vec<&str> = loads
        .iter()
        .filter(|r| r["method"] == "session/load")
        .filter_map(|r| r["params"]["sessionId"].as_str())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["a", "b"]);
    assert_eq!(
        (linked(cx, &a), linked(cx, &b)),
        ((true, true), (true, true))
    );
    drop(rpc);
}

/// A session opened without a folder (a delegate, a link from the Inbox)
/// whose load does not name one either: the agent is asked for it.
#[gpui_kit::test]
fn an_unknown_folder_is_looked_up(cx: &mut TestAppContext) {
    let agent = Agent::new(cx);
    cx.update(|cx| {
        agent.store.update(cx, |s, _| {
            let rt = s.runtime_mut_for_test("test-agent");
            rt.connection.capabilities = Some(json!({ "methods": ["querymt/session/lookup"] }));
        })
    });
    let open = |cx: &mut TestAppContext, id: &str, cwd: &str| {
        let target = SessionRef {
            cwd: cwd.into(),
            ..target(id)
        };
        cx.update(|cx| agent.store.update(cx, |s, cx| s.open(target, cx)))
    };
    let lookups = |cx: &mut TestAppContext| -> Vec<Value> {
        let sent = agent.sent(cx).into_iter();
        sent.filter(|r| r["method"] == "_querymt/session/lookup")
            .collect()
    };
    let _known = open(cx, "a", "/w");
    agent.finish_loads(cx);
    assert!(lookups(cx).is_empty(), "its folder is known");

    let session = open(cx, "b", "");
    agent.finish_loads(cx);
    let asked = lookups(cx);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["params"]["sessionIds"], json!(["b"]));
    let found = json!({ "sessionId": "b", "status": "found", "title": null,
        "cwd": "/shared", "location": "local" });
    agent.reply(cx, &asked[0], json!({ "sessions": [found] }));
    session.read_with(cx, |o, _| assert_eq!(o.view.cwd, "/shared"));
}

/// A session that belongs to another folder says so in words, and opening it
/// again with the right one does not repeat the wrong one.
#[gpui_kit::test]
fn a_session_of_another_folder_says_so(cx: &mut TestAppContext) {
    let agent = Agent::new(cx);
    let session = agent.open(cx, "a");
    let load = agent.sent(cx).remove(0);
    let error = json!({ "code": -32602, "message": "Invalid params", "data": {
        "code": "conflicting_cwd",
        "message": "session a is bound to workspace ws at /wt/a; refusing conflicting cwd /w" } });
    agent
        .rpc
        .handle(&json!({ "id": load["id"], "error": error }).to_string());
    cx.run_until_parked();
    session.read_with(cx, |o, _| {
        let error = o.view.error.as_deref().expect("an error");
        assert!(
            error.contains("does not belong to the folder /w"),
            "{error}"
        );
        assert!(!error.contains("conflicting_cwd"), "{error}");
        let details = o.view.error_details.as_deref().expect("the raw error");
        assert!(details.contains("conflicting_cwd"));
    });

    let right = SessionRef {
        cwd: "/wt/a".into(),
        ..target("a")
    };
    let again = cx.update(|cx| agent.store.update(cx, |s, cx| s.open(right, cx)));
    assert_eq!(again, session);
    let load = agent.sent(cx).remove(0);
    assert_eq!(load["params"]["cwd"], "/wt/a");
}

#[gpui_kit::test]
fn nested_update_does_not_double_lease(cx: &mut TestAppContext) {
    let agent = Agent::new(cx);
    let a = agent.open(cx, "a");
    let b = agent.open(cx, "b");
    agent.finish_loads(cx);

    // Prompt both, one after the other.
    for session in [&a, &b] {
        cx.update(|cx| {
            agent.store.update(cx, |s, cx| {
                s.send_prompt(session, "hello".into(), Vec::new(), Delivery::Steer, cx);
            })
        });
    }
    let prompts: Vec<Value> = agent
        .sent(cx)
        .into_iter()
        .filter(|r| r["method"] == "session/prompt")
        .collect();
    assert_eq!(prompts.len(), 2);
    // Completing a turn makes the session emit an event the store handles.
    for prompt in &prompts {
        agent.reply(cx, prompt, json!({ "stopReason": "end_turn" }));
    }
    assert!(a.read_with(cx, |o, _| !o.view.prompting));
    assert!(b.read_with(cx, |o, _| !o.view.prompting));

    // And a reconnect updates every session from the store.
    cx.update(|cx| {
        agent
            .store
            .update(cx, |s, cx| s.rebind_sessions("test-agent", true, cx))
    });
    cx.run_until_parked();
    let reloads = agent
        .sent(cx)
        .into_iter()
        .filter(|r| r["method"] == "session/load")
        .count();
    assert_eq!(reloads, 2);
}

/// A run that ends on a limit says so once: in the agent's words when it
/// sent them, else from the stop reason. Other warnings are not shown.
#[gpui_kit::test]
fn a_run_stopped_by_a_limit_says_why_once(cx: &mut TestAppContext) {
    use crate::session::ItemKind;
    let agent = Agent::new(cx);
    let a = agent.open(cx, "a");
    agent.finish_loads(cx);
    let warn = |cx: &mut TestAppContext, reason: &str| {
        let update = json!({ "sessionUpdate": "notice", "severity": "warning",
            "title": "Warning", "description": reason });
        let params = json!({ "sessionId": "a", "update": update });
        agent.notify(cx, "session/update", params);
    };
    let state = |cx: &mut TestAppContext, state: &str, stop: &str| {
        let params = json!({ "sessionId": "a", "state": state, "runId": "r", "stopReason": stop });
        agent.notify(cx, "querymt/session/stateUpdate", params);
    };
    let prompt = |cx: &mut TestAppContext, reason: Option<&str>, stop: &str| {
        cx.update(|cx| {
            agent.store.update(cx, |s, cx| {
                s.send_prompt(&a, "hello".into(), Vec::new(), Delivery::Prompt, cx);
            })
        });
        let sent = agent.sent(cx);
        let request = sent.iter().find(|r| r["method"] == "session/prompt");
        let request = request.expect("the prompt").clone();
        state(cx, "running", "");
        if let Some(reason) = reason {
            warn(cx, reason);
        }
        agent.reply(cx, &request, json!({ "stopReason": stop }));
        state(cx, "idle", stop);
    };
    let notices = |cx: &mut TestAppContext| -> Vec<String> {
        a.read_with(cx, |o, _| {
            o.view
                .items
                .iter()
                .filter_map(|item| match &item.kind {
                    ItemKind::Notice { text, .. } => Some(text.to_string()),
                    _ => None,
                })
                .collect()
        })
    };

    prompt(cx, Some("1 skill problem"), "end_turn");
    assert_eq!(notices(cx), [""; 0]);

    prompt(cx, Some("Max steps (2) reached"), "max_turn_requests");
    let mut expected = vec!["Stopped: Max steps (2) reached"];
    assert_eq!(notices(cx), expected);

    prompt(cx, None, "max_turn_requests");
    expected.push("Stopped: the agent ended this run early, for example at a step or turn limit.");
    assert_eq!(notices(cx), expected);

    // A run without a prompt from here: a queued message.
    state(cx, "running", "");
    warn(cx, "Turn limit (5) reached");
    state(cx, "idle", "max_turn_requests");
    expected.push("Stopped: Turn limit (5) reached");
    assert_eq!(notices(cx), expected);
}

fn launch_request(agent: &str, cwd: &str, prompt: &str) -> super::launch::LaunchRequest {
    super::launch::LaunchRequest {
        agent_id: agent.into(),
        cwd: cwd.into(),
        prompt: prompt.into(),
        attachments: Vec::new(),
        placement: super::launch::Placement::local(),
        model: None,
        reasoning: None,
        mode: None,
        mcp: Vec::new(),
        delegates: None,
        prepared: None,
    }
}

type Launch = gpui_kit::Task<Result<Entity<OpenSession>, super::launch::LaunchError>>;

fn launch(cx: &mut TestAppContext, agent: &Agent, request: super::launch::LaunchRequest) -> Launch {
    cx.update(|cx| agent.store.update(cx, |s, cx| s.launch(request, cx)))
}

/// Answer `session/new` with an id named after its workspace, and return the
/// `session/prompt` requests seen.
fn serve_launches(cx: &mut TestAppContext, agent: &Agent) -> Vec<Value> {
    let mut prompts = Vec::new();
    loop {
        let sent = agent.sent(cx);
        if sent.is_empty() {
            break;
        }
        for request in sent {
            match request["method"].as_str() {
                Some("session/new") => {
                    let cwd = request["params"]["cwd"]
                        .as_str()
                        .unwrap()
                        .trim_start_matches('/');
                    agent.reply(cx, &request, json!({ "sessionId": format!("s-{cwd}") }));
                }
                Some("session/prompt") => prompts.push(request),
                _ => agent.reply(cx, &request, json!({})),
            }
        }
    }
    prompts
}

#[gpui_kit::test]
fn two_launches_both_complete(cx: &mut TestAppContext) {
    let agent = Agent::new(cx);
    // The second starts before the first finished: neither cancels the other.
    let first = launch(cx, &agent, launch_request("test-agent", "/a", "one"));
    let second = launch(cx, &agent, launch_request("test-agent", "/b", "two"));
    let prompts = serve_launches(cx, &agent);
    assert_eq!(prompts.len(), 2);

    let first = futures::FutureExt::now_or_never(first)
        .expect("first finished")
        .expect("first session");
    let second = futures::FutureExt::now_or_never(second)
        .expect("second finished")
        .expect("second session");
    assert_eq!(first.read_with(cx, |o, _| o.key.session.to_string()), "s-a");
    assert_eq!(
        second.read_with(cx, |o, _| o.key.session.to_string()),
        "s-b"
    );
    // Launching shows nothing anywhere: each caller shows its own.
    // Both are open sessions, routed independently.
    agent.notify(cx, "session/update", chunk("s-a", "only for a"));
    agent.flush(cx);
    assert!(transcript(cx, &first).contains("only for a"));
    assert!(!transcript(cx, &second).contains("only for a"));
}

#[gpui_kit::test]
fn launch_error_reaches_only_its_caller(cx: &mut TestAppContext) {
    let agent = Agent::new(cx);
    let good = launch(cx, &agent, launch_request("test-agent", "/a", "fine"));
    // An agent without a connection fails its own launch at once.
    let bad = launch(cx, &agent, launch_request("no-such-agent", "/b", "lost"));
    assert!(matches!(
        futures::FutureExt::now_or_never(bad),
        Some(Err(super::launch::LaunchError::NotConnected))
    ));

    serve_launches(cx, &agent);
    let good = futures::FutureExt::now_or_never(good)
        .expect("finished")
        .expect("the other launch is not affected");
    assert_eq!(good.read_with(cx, |o, _| o.key.session.to_string()), "s-a");
}

/// A new session is never loaded, so its delegates are read when it starts:
/// they are there while its first turn runs.
#[gpui_kit::test]
fn a_new_session_reads_its_delegates(cx: &mut TestAppContext) {
    use super::delegates::{GET, SET};
    let agent = Agent::new(cx);
    cx.update(|cx| {
        agent.store.update(cx, |s, _| {
            s.runtime_mut_for_test("test-agent").connection.capabilities =
                Some(json!({ "methods": [GET, SET] }));
        })
    });
    let launched = launch(cx, &agent, launch_request("test-agent", "/a", "one"));
    let new = agent.sent(cx).remove(0);
    agent.reply(cx, &new, json!({ "sessionId": "s-a" }));

    let sent = agent.sent(cx);
    assert!(sent.iter().any(|r| r["method"] == "session/prompt"));
    let read = sent
        .iter()
        .find(|r| r["method"] == format!("_{GET}"))
        .expect("the delegates are read");
    let routes = json!({ "session_id": "s-a", "assignments": [{ "agent_id": "coder" }] });
    agent.reply(cx, read, routes);
    let session = futures::FutureExt::now_or_never(launched)
        .expect("finished")
        .expect("a session");
    let key = session.read_with(cx, |o, _| o.key.clone());
    assert!(session.read_with(cx, |o, _| o.view.running()));
    agent.store.read_with(cx, |s, _| {
        assert!(s.delegate_state(&key).is_some_and(|d| d.has_routes()));
    });
}

/// Opening a listed session attaches it, so the list stops saying it is not.
#[gpui_kit::test]
fn an_opened_remote_session_is_listed_as_attached(cx: &mut TestAppContext) {
    for (state, attached) in [("attached", true), ("detached", false)] {
        let agent = Agent::new(cx);
        cx.update(|cx| {
            agent.store.update(cx, |s, _| {
                s.runtime_mut_for_test("test-agent").catalog.sessions =
                    vec![super::SessionSummary {
                        agent_id: "test-agent".into(),
                        id: "s".into(),
                        phase: "unknown".into(),
                        not_attached: true,
                        ..Default::default()
                    }];
            })
        });
        let _open = agent.open(cx, "s");
        let load = agent
            .sent(cx)
            .into_iter()
            .find(|r| r["method"] == "session/load")
            .expect("a load");
        let attachment = json!({ "state": state, "nodeId": "peer-a-id" });
        agent.reply(
            cx,
            &load,
            json!({ "_meta": { "querymt": { "remoteAttachment": attachment } } }),
        );
        agent.store.read_with(cx, |s, _| {
            let listed = s.session_summary("test-agent", "s").expect("listed");
            assert_eq!(listed.not_attached, !attached, "{state}");
        });
    }
}

/// A mesh host that refuses the prompt for a used-up usage limit: the
/// session explains which limit, on which machine, instead of the raw error.
#[gpui_kit::test]
fn a_used_up_mesh_limit_explains_itself(cx: &mut TestAppContext) {
    let agent = Agent::new(cx);
    cx.update(|cx| {
        agent.store.update(cx, |s, _| {
            s.runtime_mut_for_test("test-agent").catalog.sessions = vec![super::SessionSummary {
                agent_id: "test-agent".into(),
                id: "s".into(),
                remote: Some(super::RemoteOwner {
                    node_id: "peer-a-id".into(),
                    label: Some("peer-a".into()),
                    connected: true,
                }),
                ..Default::default()
            }];
        })
    });
    let session = agent.open(cx, "s");
    agent.finish_loads(cx);
    cx.update(|cx| {
        agent.store.update(cx, |s, cx| {
            s.send_prompt(&session, "hello".into(), Vec::new(), Delivery::Prompt, cx);
        })
    });
    let prompt = agent
        .sent(cx)
        .into_iter()
        .find(|r| r["method"] == "session/prompt")
        .expect("a prompt");
    // The error querymt sends (`quota_denial_identifies_the_relevant_reset_time`).
    agent.rpc.handle(
        &json!({ "id": prompt["id"], "error": {
            "code": -32000, "message": "provider dispatch refused",
            "data": { "code": "mesh_quota_exhausted", "retryable": false, "limits": [
                { "scope": { "provider_id": "codex", "model_id": "gpt-6.2-sol" },
                  "available_tokens": "0" } ] } } })
        .to_string(),
    );
    cx.run_until_parked();
    session.read_with(cx, |o, _| {
        let card = o.view.items.iter().find_map(|i| match &i.kind {
            crate::session::ItemKind::Notice { text, detail, .. } if !detail.is_empty() => {
                Some((text.clone(), detail.clone()))
            }
            _ => None,
        });
        let (title, detail) = card.expect("a usage limit card");
        assert_eq!(title, "Usage limit reached on peer-a");
        assert_eq!(detail.len(), 1);
        assert!(
            detail[0].starts_with("The limit for gpt-6.2-sol (codex) is used up."),
            "{detail:?}"
        );
        // No raw error anywhere in the transcript.
        let all = o
            .view
            .items
            .iter()
            .map(|i| format!("{:?}", i.kind))
            .collect::<String>();
        assert!(
            !all.contains("mesh_quota_exhausted") && !all.contains("dispatch refused"),
            "{all}"
        );
    });
}

// ---- attached MCP servers in session requests (attach-session-mcp-servers 6.1, 6.3)

mod attached_servers {
    use gpui_kit::TestAppContext;
    use serde_json::{Value, json};

    use super::{Agent, launch, launch_request};
    use crate::session::open::SessionKey;
    use crate::store::mcp_secrets::{SecretError, testing};
    use crate::store::mcp_servers::{McpForm, McpKind, McpServers, connector_id};
    use crate::store::mcp_session::ChipState;
    use crate::store::{Persisted, RemoteOwner, SessionSummary};

    pub(super) fn docs() -> McpForm {
        McpForm {
            name: "docs".into(),
            command: "/usr/local/bin/docs-mcp".into(),
            args: vec!["--stdio".into()],
            ..McpForm::default()
        }
    }

    pub(super) fn api() -> McpForm {
        McpForm {
            name: "api".into(),
            kind: McpKind::Url,
            url: "https://mcp.example.com/mcp?key=abc123".into(),
            headers: vec![("Authorization".into(), "Bearer token123".into())],
            ..McpForm::default()
        }
    }

    pub(super) fn key(session: &str) -> SessionKey {
        SessionKey::new("test-agent", session)
    }

    /// Save `form`, as the dialog does; the id of the saved server.
    pub(super) fn save(
        cx: &mut TestAppContext,
        agent: &Agent,
        id: Option<String>,
        form: McpForm,
    ) -> String {
        let task = cx.update(|cx| {
            agent
                .store
                .update(cx, |s, cx| s.save_mcp_server(id, form, cx))
        });
        cx.run_until_parked();
        futures::executor::block_on(task).expect("saved")
    }

    pub(super) fn attach(cx: &mut TestAppContext, agent: &Agent, session: &str, ids: &[&String]) {
        let ids: Vec<String> = ids.iter().map(|id| (*id).clone()).collect();
        cx.update(|cx| {
            agent
                .store
                .update(cx, |s, cx| s.attach_for_test(&key(session), ids, cx))
        });
    }

    /// The `session/load` the agent got, if it got one.
    fn load_request(agent: &Agent, cx: &mut TestAppContext) -> Value {
        agent
            .sent(cx)
            .into_iter()
            .find(|r| r["method"] == "session/load")
            .expect("a session/load request")
    }

    fn names(request: &Value) -> Vec<String> {
        request["params"]["mcpServers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_owned())
            .collect()
    }

    fn left_out(
        cx: &mut TestAppContext,
        agent: &Agent,
        session: &str,
    ) -> crate::store::mcp_servers::LeftOut {
        cx.update(|cx| agent.store.read(cx).mcp_left_out(&key(session)))
    }

    /// A new app run: the saved list and attachments are read back from the
    /// state file and the secrets cache is empty.
    fn restarted(cx: &mut TestAppContext, before: &Agent) -> Agent {
        let text =
            cx.update(|cx| serde_json::to_string(&before.store.read(cx).persisted()).unwrap());
        let reloaded: Persisted = serde_json::from_str(&text).unwrap();
        let after = Agent::new(cx);
        cx.update(|cx| {
            after.store.update(cx, |s, _| {
                s.mcp = McpServers::new(reloaded.mcp_servers, reloaded.session_mcp);
            })
        });
        after
    }

    #[gpui_kit::test]
    fn reopen_after_an_app_restart(cx: &mut TestAppContext) {
        testing::install_mock();
        let first = Agent::new(cx);
        let docs_id = save(cx, &first, None, docs());
        attach(cx, &first, "s", &[&docs_id]);

        let second = restarted(cx, &first);
        let _session = second.open(cx, "s");
        let load = load_request(&second, cx);
        let servers = load["params"]["mcpServers"].as_array().unwrap();
        assert_eq!(servers.len(), 1, "{load}");
        assert_eq!(servers[0]["name"], "docs");
        assert_eq!(servers[0]["command"], "/usr/local/bin/docs-mcp");
        assert_eq!(servers[0]["args"], json!(["--stdio"]));
    }

    #[gpui_kit::test]
    fn secrets_come_from_the_credential_store_after_a_restart(cx: &mut TestAppContext) {
        testing::install_mock();
        let first = Agent::new(cx);
        let api_id = save(cx, &first, None, api());
        attach(cx, &first, "s", &[&api_id]);

        let second = restarted(cx, &first);
        let _session = second.open(cx, "s");
        let load = load_request(&second, cx);
        let server = &load["params"]["mcpServers"][0];
        assert_eq!(server["type"], "http");
        assert_eq!(server["url"], "https://mcp.example.com/mcp?key=abc123");
        assert_eq!(server["headers"][0]["value"], "Bearer token123");
    }

    #[gpui_kit::test]
    fn fork_keeps_attached_servers(cx: &mut TestAppContext) {
        testing::install_mock();
        let agent = Agent::new(cx);
        let docs_id = save(cx, &agent, None, docs());
        attach(cx, &agent, "s", &[&docs_id]);
        let source = SessionSummary {
            agent_id: "test-agent".into(),
            id: "s".into(),
            cwd: "/w".into(),
            ..Default::default()
        };
        cx.update(|cx| {
            agent.store.update(cx, |s, _| {
                let rt = s.runtime_mut_for_test("test-agent");
                rt.catalog.can_fork_sessions = true;
                rt.catalog.sessions = vec![source.clone()];
            })
        });
        let task = cx
            .update(|cx| {
                agent
                    .store
                    .update(cx, |s, cx| s.fork_session_latest(&source, cx))
            })
            .expect("a fork starts");
        let fork = agent
            .sent(cx)
            .into_iter()
            .find(|r| r["method"] == "session/fork")
            .expect("session/fork");
        // The agent does not start the fork: it gets no servers.
        assert_eq!(fork["params"]["mcpServers"], json!([]));
        agent.reply(cx, &fork, json!({ "sessionId": "f1" }));
        assert_eq!(futures::executor::block_on(task), Ok("f1".to_owned()));

        cx.update(|cx| {
            let store = agent.store.read(cx);
            assert_eq!(
                store.mcp.attached(&key("f1")),
                std::slice::from_ref(&docs_id)
            );
            assert_eq!(
                store.mcp.attached(&key("s")),
                std::slice::from_ref(&docs_id)
            );
        });
        // The `session/load` that opens the fork carries the server.
        let _fork = agent.open(cx, "f1");
        let load = load_request(&agent, cx);
        assert_eq!(load["params"]["sessionId"], "f1");
        assert_eq!(names(&load), ["docs"]);
    }

    #[gpui_kit::test]
    fn saved_server_deleted(cx: &mut TestAppContext) {
        testing::install_mock();
        let agent = Agent::new(cx);
        let docs_id = save(cx, &agent, None, docs());
        let api_id = save(cx, &agent, None, api());
        attach(cx, &agent, "s", &[&docs_id, &api_id]);
        cx.update(|cx| {
            agent.store.update(cx, |s, cx| {
                s.toggle_launch_mcp(&docs_id, cx);
                s.toggle_launch_mcp(&api_id, cx);
            })
        });
        let task = cx.update(|cx| {
            agent
                .store
                .update(cx, |s, cx| s.delete_mcp_server(docs_id.clone(), cx))
        });
        cx.run_until_parked();
        assert_eq!(futures::executor::block_on(task), Ok(()));
        // Nor is it checked for the next session any more.
        cx.update(|cx| {
            assert_eq!(
                agent.store.read(cx).launch_mcp("test-agent"),
                std::slice::from_ref(&api_id)
            )
        });

        let _session = agent.open(cx, "s");
        let load = load_request(&agent, cx);
        assert_eq!(names(&load), ["api"], "later requests do not carry docs");
        let out = left_out(cx, &agent, "s");
        assert_eq!(out.missing, [docs_id]);
        assert!(out.unavailable.is_empty());
    }

    #[gpui_kit::test]
    fn renamed_server_stays_attached(cx: &mut TestAppContext) {
        testing::install_mock();
        let agent = Agent::new(cx);
        let docs_id = save(cx, &agent, None, docs());
        attach(cx, &agent, "s", &[&docs_id]);
        // The session is open when the server is renamed: its next load
        // builds the request from the renamed entry.
        let _session = agent.open(cx, "s");
        let first = load_request(&agent, cx);
        assert_eq!(names(&first), ["docs"]);
        let renamed = McpForm {
            name: "handbook".into(),
            ..docs()
        };
        assert_eq!(save(cx, &agent, Some(docs_id.clone()), renamed), docs_id);
        _session.update(cx, |o, cx| o.reload(cx));
        let again = load_request(&agent, cx);
        assert_eq!(names(&again), ["handbook"]);
        cx.update(|cx| {
            assert_eq!(agent.store.read(cx).mcp.attached(&key("s")), [docs_id]);
        });
    }

    #[gpui_kit::test]
    fn new_session_with_a_server(cx: &mut TestAppContext) {
        testing::install_mock();
        let agent = Agent::new(cx);
        super::inventory::enable(cx, &agent);
        let docs_id = save(cx, &agent, None, docs());
        let api_id = save(cx, &agent, None, api());
        cx.update(|cx| {
            agent.store.update(cx, |s, cx| {
                s.toggle_launch_mcp(&docs_id, cx);
                s.toggle_launch_mcp(&api_id, cx);
                s.toggle_launch_mcp(&api_id, cx); // unchecked again
                // A connector this agent does not list is neither shown
                // nor sent for it.
                s.toggle_launch_mcp(&connector_id("elsewhere"), cx);
                assert_eq!(s.launch_mcp("test-agent"), std::slice::from_ref(&docs_id));
            })
        });
        let mut request = launch_request("test-agent", "/a", "hi");
        request.mcp = cx.update(|cx| agent.store.read(cx).launch_mcp("test-agent"));
        let task = launch(cx, &agent, request);

        let new = agent
            .sent(cx)
            .into_iter()
            .find(|r| r["method"] == "session/new");
        let new = new.expect("session/new");
        assert_eq!(names(&new), ["docs"]);
        assert_eq!(
            new["params"]["mcpServers"][0]["command"],
            "/usr/local/bin/docs-mcp"
        );
        agent.reply(cx, &new, json!({ "sessionId": "s-a" }));
        // Its servers' state is read while the first turn runs.
        let reads = super::inventory::tool_requests(&agent, cx);
        let _session = futures::FutureExt::now_or_never(task)
            .expect("finished")
            .expect("a session");
        assert_eq!(reads.len(), 1);
        let rows = json!([super::inventory::docs_row(3)]);
        agent.reply(cx, &reads[0].1, super::inventory::answer("s-a", rows));
        let chips = cx.update(|cx| agent.store.read(cx).mcp_chips(&key("s-a")));
        assert_eq!(chips[0].state, ChipState::Connected { tools: 3 });

        cx.update(|cx| {
            let store = agent.store.read(cx);
            assert_eq!(
                store.mcp.attached(&key("s-a")),
                std::slice::from_ref(&docs_id)
            );
            assert!(
                store.launch_mcp("test-agent").is_empty(),
                "the choice is used up"
            );
            assert_eq!(
                store.launch.mcp,
                [connector_id("elsewhere")],
                "another agent's choice stays"
            );
        });
        // A launch without a choice sends none.
        let plain = launch(cx, &agent, launch_request("test-agent", "/b", "hi"));
        let new = agent
            .sent(cx)
            .into_iter()
            .find(|r| r["method"] == "session/new");
        assert_eq!(new.expect("session/new")["params"]["mcpServers"], json!([]));
        drop(plain);
    }

    #[gpui_kit::test]
    fn secrets_missing_when_a_session_is_reopened(cx: &mut TestAppContext) {
        testing::install_mock();
        let first = Agent::new(cx);
        let docs_id = save(cx, &first, None, docs());
        let api_id = save(cx, &first, None, api());
        attach(cx, &first, "s", &[&docs_id, &api_id]);

        let agent = restarted(cx, &first);
        // The credential store no longer has the entry of `api`.
        cx.update(|cx| {
            agent
                .store
                .read(cx)
                .mcp
                .secrets()
                .remove(&api_id)
                .expect("removed")
        });
        let _session = agent.open(cx, "s");
        let load = load_request(&agent, cx);
        assert_eq!(names(&load), ["docs"], "docs is sent, api is not");
        let out = left_out(cx, &agent, "s");
        assert_eq!(out.unavailable, [(api_id.clone(), SecretError::Missing)]);
        assert!(out.missing.is_empty());
        // It stays attached, so the chip can offer to try again.
        cx.update(|cx| {
            let attached = agent.store.read(cx).mcp.attached(&key("s")).to_vec();
            assert_eq!(attached, [docs_id, api_id]);
        });
    }

    #[gpui_kit::test]
    fn session_on_another_node(cx: &mut TestAppContext) {
        testing::install_mock();
        let agent = Agent::new(cx);
        let docs_id = save(cx, &agent, None, docs());
        attach(cx, &agent, "s", &[&docs_id]);
        cx.update(|cx| {
            agent.store.update(cx, |s, _| {
                s.runtime_mut_for_test("test-agent").catalog.sessions = vec![SessionSummary {
                    agent_id: "test-agent".into(),
                    id: "s".into(),
                    remote: Some(RemoteOwner {
                        node_id: "peer-a-id".into(),
                        label: Some("peer-a".into()),
                        connected: true,
                    }),
                    ..Default::default()
                }];
            })
        });
        let _session = agent.open(cx, "s");
        let load = load_request(&agent, cx);
        assert_eq!(load["params"]["mcpServers"], json!([]));
        // Nothing was left out for a reason that could be fixed.
        assert_eq!(left_out(cx, &agent, "s").unavailable, []);
    }

    /// A load builds its servers off the UI thread before it sends: a load
    /// replaced meanwhile (a reload) and a session closed meanwhile send
    /// nothing.
    #[gpui_kit::test]
    fn a_superseded_or_closed_load_sends_nothing(cx: &mut TestAppContext) {
        testing::install_mock();
        let agent = Agent::new(cx);
        let docs_id = save(cx, &agent, None, docs());
        attach(cx, &agent, "s", &[&docs_id]);
        attach(cx, &agent, "t", &[&docs_id]);

        let session = agent.open(cx, "s");
        session.update(cx, |o, cx| o.reload(cx));
        let loads: Vec<Value> = agent
            .sent(cx)
            .into_iter()
            .filter(|r| r["method"] == "session/load")
            .collect();
        assert_eq!(loads.len(), 1, "only the newest load is sent: {loads:?}");
        assert_eq!(names(&loads[0]), ["docs"]);

        drop(agent.open(cx, "t"));
        let loads: Vec<Value> = agent
            .sent(cx)
            .into_iter()
            .filter(|r| r["method"] == "session/load")
            .collect();
        assert!(
            loads.is_empty(),
            "a closed session is not loaded: {loads:?}"
        );
    }

    /// The copyable report of a failed load names the servers, never their
    /// URLs, arguments or values.
    #[gpui_kit::test]
    fn a_failed_load_report_has_no_secrets(cx: &mut TestAppContext) {
        testing::install_mock();
        let agent = Agent::new(cx);
        let api_id = save(cx, &agent, None, api());
        attach(cx, &agent, "s", &[&api_id]);
        let session = agent.open(cx, "s");
        let load = load_request(&agent, cx);
        assert_eq!(
            load["params"]["mcpServers"][0]["headers"][0]["value"],
            "Bearer token123"
        );
        agent.rpc.handle(
            &json!({ "id": load["id"], "error": { "code": -32000, "message": "boom" } })
                .to_string(),
        );
        cx.run_until_parked();
        let report = session.read_with(cx, |o, _| o.view.error_details.clone().expect("a report"));
        assert!(report.contains("api"), "{report}");
        assert!(
            !report.contains("abc123") && !report.contains("token123"),
            "{report}"
        );
    }

    /// 6.1: what the agent's capabilities mean for a session.
    #[gpui_kit::test]
    fn caps_read_the_mcp_flags(cx: &mut TestAppContext) {
        let agent = Agent::new(cx);
        let caps = |cx: &mut TestAppContext, agent: &Agent, session: &str| {
            let open = agent.open(cx, session);
            open.read_with(cx, |o, _| {
                (o.link().caps.mcp_replace, o.link().caps.session_tools)
            })
        };
        assert_eq!(caps(cx, &agent, "none"), (false, false), "an older agent");
        cx.update(|cx| {
            agent.store.update(cx, |s, _| {
                s.runtime_mut_for_test("test-agent").connection.capabilities = Some(json!({
                    "features": { "session_mcp_replace": true },
                    "methods": ["querymt/session/tools"],
                }));
            })
        });
        assert_eq!(caps(cx, &agent, "both"), (true, true));
        cx.update(|cx| {
            agent.store.update(cx, |s, _| {
                s.runtime_mut_for_test("test-agent").connection.capabilities = Some(json!({
                    "features": { "session_mcp_replace": false },
                    "methods": ["querymt/session/tools"],
                }));
            })
        });
        assert_eq!(caps(cx, &agent, "inventory"), (false, true));
    }
}

// ---- the tool inventory of open sessions (attach-session-mcp-servers 6.2) ----

mod inventory {
    use gpui_kit::{Entity, TestAppContext};
    use serde_json::{Value, json};

    use super::Agent;
    use crate::session::open::{OpenSession, SessionKey};
    use crate::store::mcp_tools::ToolsState;

    /// The agent lists the inventory method and replaces servers.
    pub(super) fn enable(cx: &mut TestAppContext, agent: &Agent) {
        cx.update(|cx| {
            agent.store.update(cx, |s, _| {
                s.runtime_mut_for_test("test-agent").connection.capabilities = Some(json!({
                    "methods": ["querymt/session/tools"],
                    "features": { "session_mcp_replace": true },
                }));
            })
        });
    }

    pub(super) fn key(session: &str) -> SessionKey {
        SessionKey::new("test-agent", session)
    }

    /// An inventory answer with the given server rows.
    pub(super) fn answer(session: &str, servers: Value) -> Value {
        json!({ "sessionId": session, "tools": [], "leftOut": [], "servers": servers })
    }

    pub(super) fn docs_row(tools: u64) -> Value {
        json!({ "name": "docs", "origin": "client", "status": "connected", "toolCount": tools })
    }

    pub(super) fn state(cx: &mut TestAppContext, agent: &Agent, session: &str) -> ToolsState {
        cx.update(|cx| agent.store.read(cx).tools(&key(session)).clone())
    }

    /// The `querymt/session/tools` requests sent so far, with their session.
    pub(super) fn tool_requests(agent: &Agent, cx: &mut TestAppContext) -> Vec<(String, Value)> {
        agent
            .sent(cx)
            .into_iter()
            .filter(|r| r["method"] == "_querymt/session/tools")
            .map(|r| (r["params"]["sessionId"].as_str().unwrap().to_owned(), r))
            .collect()
    }

    /// Open `sessions` and answer their loads. Returns the sessions (the
    /// caller holds them: the store holds them only weakly) and the loads'
    /// inventory reads, unanswered.
    pub(super) fn open_all(
        agent: &Agent,
        cx: &mut TestAppContext,
        sessions: &[&str],
    ) -> (Vec<Entity<OpenSession>>, Vec<(String, Value)>) {
        let open: Vec<_> = sessions.iter().map(|s| agent.open(cx, s)).collect();
        let sent = agent.sent(cx);
        for load in sent.iter().filter(|r| r["method"] == "session/load") {
            agent.reply(cx, load, json!({}));
        }
        (open, tool_requests(agent, cx))
    }

    #[gpui_kit::test]
    fn inventory_is_cached_per_session(cx: &mut TestAppContext) {
        let agent = Agent::new(cx);
        enable(cx, &agent);
        // Opening a session reads its inventory (nothing attached to send).
        let (_open, reads) = open_all(&agent, cx, &["a", "b", "c"]);
        let mut asked: Vec<&str> = reads.iter().map(|(s, _)| s.as_str()).collect();
        asked.sort_unstable();
        assert_eq!(asked, ["a", "b", "c"]);
        assert!(state(cx, &agent, "a").is_loading());

        let read = |session: &str| &reads.iter().find(|(s, _)| s == session).unwrap().1;
        agent.reply(cx, read("a"), answer("a", json!([docs_row(3)])));
        agent.reply(
            cx,
            read("b"),
            answer(
                "b",
                json!([{ "name": "api", "origin": "client", "status": "skipped", "toolCount": 0,
                         "skipKind": "connect_failed", "error": "exited" }]),
            ),
        );
        // The third answers with an error: that session fails, the others stay.
        agent.rpc.handle(
            &json!({ "id": read("c")["id"],
                     "error": { "code": -32002, "message": "session not running" } })
            .to_string(),
        );
        cx.run_until_parked();

        let rows = |cx: &mut TestAppContext, session: &str| {
            state(cx, &agent, session).inventory().map(|i| {
                i.servers
                    .iter()
                    .map(|s| (s.name.clone(), s.tool_count))
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(rows(cx, "a"), Some(vec![("docs".into(), 3)]));
        assert_eq!(rows(cx, "b"), Some(vec![("api".into(), 0)]));
        assert_eq!(rows(cx, "c"), None);
        let failed = state(cx, &agent, "c");
        assert!(
            failed
                .error()
                .is_some_and(|e| e.contains("session not running"))
        );
        // A session nobody asked about has nothing cached.
        assert_eq!(state(cx, &agent, "never-opened"), ToolsState::Idle);
    }

    #[gpui_kit::test]
    fn tools_changed_reloads_the_inventory(cx: &mut TestAppContext) {
        let agent = Agent::new(cx);
        enable(cx, &agent);
        let (open, first) = open_all(&agent, cx, &["a"]);
        agent.reply(cx, &first[0].1, answer("a", json!([docs_row(1)])));

        // A hint for the open session reads the inventory again, and the
        // earlier answer is shown while it runs.
        agent.notify(
            cx,
            "querymt/session/toolsChanged",
            json!({ "session_id": "a" }),
        );
        let reads = tool_requests(&agent, cx);
        assert_eq!(reads.len(), 1, "one read per hint");
        let loading = state(cx, &agent, "a");
        assert!(loading.is_loading());
        assert_eq!(loading.inventory().unwrap().servers[0].tool_count, 1);

        // The hint repeats while that read runs: no second read now, one
        // more after it (a burst of hints is not a burst of reads).
        for _ in 0..3 {
            agent.notify(
                cx,
                "querymt/session/toolsChanged",
                json!({ "session_id": "a" }),
            );
        }
        assert!(
            tool_requests(&agent, cx).is_empty(),
            "held while a read runs"
        );
        agent.reply(cx, &reads[0].1, answer("a", json!([docs_row(2)])));
        let again = tool_requests(&agent, cx);
        assert_eq!(again.len(), 1, "one more read for the held hints");
        agent.reply(cx, &again[0].1, answer("a", json!([docs_row(3)])));
        assert!(tool_requests(&agent, cx).is_empty());
        assert_eq!(
            state(cx, &agent, "a").inventory().unwrap().servers[0].tool_count,
            3
        );

        // Two reads of the same session: the newest wins even when the
        // older answer arrives last.
        let k = key("a");
        cx.update(|cx| {
            agent.store.update(cx, |s, cx| {
                s.request_tools(&k, cx).detach();
                s.request_tools(&k, cx).detach();
            })
        });
        let both = tool_requests(&agent, cx);
        assert_eq!(both.len(), 2);
        agent.reply(cx, &both[1].1, answer("a", json!([docs_row(4)])));
        agent.reply(cx, &both[0].1, answer("a", json!([docs_row(2)])));
        let loaded = state(cx, &agent, "a");
        assert_eq!(loaded.inventory().unwrap().servers[0].tool_count, 4);
        assert!(!loaded.is_loading());

        // A session no surface holds is not read.
        agent.notify(
            cx,
            "querymt/session/toolsChanged",
            json!({ "session_id": "other" }),
        );
        assert!(tool_requests(&agent, cx).is_empty());

        // The session closes while a read runs: its answer is not kept.
        agent.notify(
            cx,
            "querymt/session/toolsChanged",
            json!({ "session_id": "a" }),
        );
        let last = tool_requests(&agent, cx);
        drop(open);
        cx.run_until_parked();
        agent.reply(cx, &last[0].1, answer("a", json!([docs_row(9)])));
        assert_eq!(state(cx, &agent, "a"), ToolsState::Idle);
    }
}

// ---- attaching servers to the open session (attach-session-mcp-servers 6.4) ----

mod attach_changes {
    use gpui_kit::{Entity, TestAppContext};
    use serde_json::{Value, json};

    use super::Agent;
    use super::attached_servers::{api, docs, key, save};
    use super::inventory::{answer, docs_row, enable};
    use crate::session::open::OpenSession;
    use crate::store::mcp_secrets::testing;
    use crate::store::mcp_servers::McpForm;
    use crate::store::mcp_session::{ChipState, McpPhase};

    fn search() -> McpForm {
        McpForm {
            name: "search".into(),
            command: "/usr/local/bin/search-mcp".into(),
            ..McpForm::default()
        }
    }

    /// An open, idle session `s` with three saved servers and nothing
    /// attached; the agent replaces servers and reads inventories.
    pub(super) struct Rig {
        pub(super) agent: Agent,
        pub(super) session: Entity<OpenSession>,
        pub(super) docs: String,
        pub(super) search: String,
        pub(super) api: String,
    }

    pub(super) fn rig(cx: &mut TestAppContext) -> Rig {
        rig_reporting(cx, json!([]))
    }

    /// [`rig`], with the agent reporting `rows` when the open session's
    /// inventory is first read.
    pub(super) fn rig_reporting(cx: &mut TestAppContext, rows: Value) -> Rig {
        testing::install_mock();
        let agent = Agent::new(cx);
        enable(cx, &agent);
        let docs_id = save(cx, &agent, None, docs());
        let search_id = save(cx, &agent, None, search());
        let api_id = save(cx, &agent, None, api());
        let session = agent.open(cx, "s");
        let loads = of(&agent.sent(cx), "session/load");
        for load in &loads {
            agent.reply(cx, load, json!({}));
        }
        // The load reads the inventory: nothing is attached, so nothing else.
        for read in of(&agent.sent(cx), "_querymt/session/tools") {
            agent.reply(cx, &read, answer("s", rows.clone()));
        }
        Rig {
            agent,
            session,
            docs: docs_id,
            search: search_id,
            api: api_id,
        }
    }

    pub(super) fn of(requests: &[Value], method: &str) -> Vec<Value> {
        requests
            .iter()
            .filter(|r| r["method"] == method)
            .cloned()
            .collect()
    }

    pub(super) fn row(name: &str, status: &str, tools: u64) -> Value {
        json!({ "name": name, "origin": "client", "status": status, "toolCount": tools })
    }

    pub(super) fn toggle(rig: &Rig, cx: &mut TestAppContext, id: &str) {
        cx.update(|cx| {
            rig.agent
                .store
                .update(cx, |s, cx| s.toggle_session_mcp(&key("s"), id, cx))
        });
        cx.run_until_parked();
    }

    pub(super) fn phase(rig: &Rig, cx: &mut TestAppContext) -> McpPhase {
        cx.update(|cx| rig.agent.store.read(cx).mcp_phase(&key("s")))
    }

    pub(super) fn chips(rig: &Rig, cx: &mut TestAppContext) -> Vec<(String, ChipState)> {
        cx.update(|cx| {
            rig.agent
                .store
                .read(cx)
                .mcp_chips(&key("s"))
                .into_iter()
                .map(|c| (c.name, c.state))
                .collect()
        })
    }

    pub(super) fn attached(rig: &Rig, cx: &mut TestAppContext) -> Vec<String> {
        cx.update(|cx| rig.agent.store.read(cx).mcp.attached(&key("s")).to_vec())
    }

    /// The turn starts (`model`, `tools`, ...) or ends (`idle`), as the
    /// agent's `runtimeChanged` says.
    pub(super) fn set_phase(rig: &Rig, cx: &mut TestAppContext, phase: &str) {
        rig.agent.notify(
            cx,
            "_querymt/session/runtimeChanged",
            json!({ "session_id": "s", "runtime": {
                "phase": phase,
                "active_run_id": (phase != "idle").then_some("run-1"),
                "steerable": false,
                "pending_steering_count": 0,
                "queued_input_count": 0,
                "run_started_at_ms": null,
                "observation": { "availability": "live" },
            } }),
        );
        rig.agent.flush(cx);
        let (running, seen) = rig
            .session
            .read_with(cx, |o, _| (o.view.running(), o.view.phase.clone()));
        assert_eq!(running, phase != "idle", "view phase {seen:?}");
    }

    pub(super) fn names(resume: &Value) -> Vec<String> {
        resume["params"]["mcpServers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The agent answers `resume` and then reports `rows` for the session.
    pub(super) fn settle(rig: &Rig, cx: &mut TestAppContext, resume: &Value, rows: Value) {
        rig.agent.reply(cx, resume, json!({}));
        let reads = of(&rig.agent.sent(cx), "_querymt/session/tools");
        assert_eq!(reads.len(), 1, "the inventory is read after the answer");
        rig.agent.reply(cx, &reads[0], answer("s", rows));
    }

    /// Check `id` and let the agent apply it, reporting `rows`.
    pub(super) fn attach_applied(rig: &Rig, cx: &mut TestAppContext, id: &str, rows: Value) {
        toggle(rig, cx, id);
        let sent = rig.agent.sent(cx);
        let resumes = of(&sent, "session/resume");
        assert_eq!(resumes.len(), 1, "{sent:?}");
        settle(rig, cx, &resumes[0], rows);
    }

    #[gpui_kit::test]
    fn attach_a_server_to_the_open_session(cx: &mut TestAppContext) {
        let rig = rig(cx);
        toggle(&rig, cx, &rig.docs);

        let resumes = of(&rig.agent.sent(cx), "session/resume");
        assert_eq!(resumes.len(), 1);
        let params = resumes[0]["params"].as_object().unwrap();
        assert_eq!(params["sessionId"], "s");
        assert!(!params.contains_key("replayFrom"));
        let servers = params["mcpServers"].as_array().unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0]["name"], "docs");
        assert_eq!(servers[0]["command"], "/usr/local/bin/docs-mcp");
        // The secret arguments come from the credential store.
        assert_eq!(servers[0]["args"], json!(["--stdio"]));
        // On its way: the chip says connecting and nothing is applied yet.
        assert_eq!(phase(&rig, cx), McpPhase::Sending);
        assert_eq!(chips(&rig, cx), [("docs".into(), ChipState::Connecting)]);
        assert!(attached(&rig, cx).is_empty());

        settle(&rig, cx, &resumes[0], json!([docs_row(4)]));
        assert_eq!(phase(&rig, cx), McpPhase::Applied);
        assert_eq!(attached(&rig, cx), std::slice::from_ref(&rig.docs));
        assert_eq!(
            chips(&rig, cx),
            [("docs".into(), ChipState::Connected { tools: 4 })]
        );
    }

    #[gpui_kit::test]
    fn detach_a_server(cx: &mut TestAppContext) {
        let rig = rig(cx);
        attach_applied(&rig, cx, &rig.docs, json!([docs_row(1)]));
        attach_applied(
            &rig,
            cx,
            &rig.api,
            json!([docs_row(1), row("api", "connected", 2)]),
        );
        assert_eq!(attached(&rig, cx), [rig.docs.clone(), rig.api.clone()]);

        toggle(&rig, cx, &rig.docs);
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        assert_eq!(names(&resumes[0]), ["api"]);
        // The remaining server goes with its URL and header value.
        let api_server = &resumes[0]["params"]["mcpServers"][0];
        assert_eq!(api_server["url"], "https://mcp.example.com/mcp?key=abc123");
        assert_eq!(api_server["headers"][0]["value"], "Bearer token123");
        settle(&rig, cx, &resumes[0], json!([row("api", "connected", 2)]));
        assert_eq!(attached(&rig, cx), std::slice::from_ref(&rig.api));
        assert_eq!(
            chips(&rig, cx),
            [("api".into(), ChipState::Connected { tools: 2 })]
        );
    }

    /// The agent lists OAuth server `linear` (a connector, design D13).
    fn list_connector(rig: &Rig, cx: &mut TestAppContext, signed_in: bool) {
        cx.update(|cx| {
            rig.agent.store.update(cx, |s, cx| {
                s.runtime_mut_for_test("test-agent").auth_state.mcp_servers =
                    vec![crate::store::ProviderAuth {
                        provider: "mcp:linear".into(),
                        display_name: "MCP: linear".into(),
                        oauth_status: Some(
                            if signed_in {
                                "connected"
                            } else {
                                "not_authenticated"
                            }
                            .into(),
                        ),
                        supports_oauth: true,
                        mcp_url: Some("https://mcp.linear.app/mcp".into()),
                        ..Default::default()
                    }];
                s.sync_mcp_snapshots(cx);
            })
        });
    }

    /// Spec "Attach a connector to a running session": it goes as an HTTP
    /// server with its URL and the OAuth marker, no headers, and its chip
    /// works like a saved server's.
    #[gpui_kit::test]
    fn attach_a_connector_to_a_running_session(cx: &mut TestAppContext) {
        let rig = rig(cx);
        list_connector(&rig, cx, true);
        let linear = crate::store::mcp_servers::connector_id("linear");
        let choices: Vec<(String, Option<bool>)> = cx.update(|cx| {
            rig.agent
                .store
                .read(cx)
                .mcp_choices("test-agent")
                .into_iter()
                .map(|c| (c.name, c.connector))
                .collect()
        });
        assert_eq!(
            choices,
            [
                ("api".into(), None),
                ("docs".into(), None),
                ("linear".into(), Some(true)),
                ("search".into(), None),
            ],
            "one list by name"
        );

        toggle(&rig, cx, &linear);
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        assert_eq!(resumes.len(), 1);
        assert_eq!(
            resumes[0]["params"]["mcpServers"],
            json!([{
                "type": "http",
                "name": "linear",
                "url": "https://mcp.linear.app/mcp",
                "headers": [],
                "_meta": { "querymt": { "auth": { "type": "oauth" } } },
            }])
        );
        settle(
            &rig,
            cx,
            &resumes[0],
            json!([row("linear", "connected", 3)]),
        );
        assert_eq!(attached(&rig, cx), std::slice::from_ref(&linear));
        assert_eq!(
            chips(&rig, cx),
            [("linear".into(), ChipState::Connected { tools: 3 })]
        );
    }

    /// Spec "Connector no longer listed": an attached connector the agent
    /// does not list any more is left out of requests and shown missing,
    /// under its own name.
    #[gpui_kit::test]
    fn connector_no_longer_listed(cx: &mut TestAppContext) {
        let rig = rig(cx);
        list_connector(&rig, cx, true);
        let linear = crate::store::mcp_servers::connector_id("linear");
        attach_applied(&rig, cx, &linear, json!([row("linear", "connected", 1)]));
        cx.update(|cx| {
            rig.agent.store.update(cx, |s, cx| {
                s.runtime_mut_for_test("test-agent")
                    .auth_state
                    .mcp_servers
                    .clear();
                s.sync_mcp_snapshots(cx);
            })
        });
        assert_eq!(chips(&rig, cx), [("linear".into(), ChipState::Missing)]);
        let snapshot = cx.update(|cx| rig.agent.store.read(cx).mcp_snapshot(&key("s")));
        let built = snapshot.build();
        assert!(built.servers.is_empty(), "not sent");
        assert_eq!(built.missing, [linear]);
    }

    #[gpui_kit::test]
    fn attach_during_a_turn(cx: &mut TestAppContext) {
        let rig = rig(cx);
        set_phase(&rig, cx, "model");
        toggle(&rig, cx, &rig.docs);

        assert!(of(&rig.agent.sent(cx), "session/resume").is_empty());
        assert_eq!(phase(&rig, cx), McpPhase::Pending);
        assert_eq!(chips(&rig, cx), [("docs".into(), ChipState::Pending)]);

        // The turn ends: the held change goes out.
        set_phase(&rig, cx, "idle");
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        assert_eq!(resumes.len(), 1);
        assert_eq!(names(&resumes[0]), ["docs"]);
    }

    /// The user's own change is asked about at once, also while a turn runs:
    /// it says what it would do, and goes out after the turn once agreed.
    #[gpui_kit::test]
    fn a_change_during_a_turn_is_asked_about_at_once(cx: &mut TestAppContext) {
        let rig = rig(cx);
        cx.update(|cx| {
            let (store, docs) = (&rig.agent.store, vec![rig.docs.clone()]);
            store.update(cx, |s, cx| s.attach_for_test(&key("s"), docs, cx))
        });
        rig.agent.notify(
            cx,
            "querymt/session/toolsChanged",
            json!({ "session_id": "s" }),
        );
        let reads = of(&rig.agent.sent(cx), "_querymt/session/tools");
        let servers = json!([row("docs", "connected", 1), row("search", "connected", 2)]);
        rig.agent
            .reply(cx, reads.last().unwrap(), answer("s", servers));
        set_phase(&rig, cx, "model");

        let request = |cx: &mut TestAppContext, selection: Vec<String>| {
            cx.update(|cx| {
                rig.agent.store.update(cx, |s, cx| {
                    let held = s.request_session_mcp(&key("s"), selection, false, cx);
                    (held, s.mcp_held_change(&key("s")))
                })
            })
        };
        let (held, change) = request(cx, vec![rig.api.clone()]);
        assert!(held);
        let change = change.unwrap();
        assert_eq!(change.elsewhere, ["search"]);
        assert_eq!(
            (change.removed, change.added),
            (vec!["docs".into()], vec!["api".into()])
        );
        let (held, _) = request(cx, vec![rig.docs.clone()]);
        assert!(!held, "changed back: nothing would be removed");

        let (_, change) = request(cx, vec![rig.docs.clone(), rig.api.clone()]);
        assert_eq!(change.unwrap().kept, ["docs"]);
        cx.update(|cx| {
            let store = &rig.agent.store;
            store.update(cx, |s, cx| s.confirm_held_mcp(&key("s"), cx))
        });
        assert!(of(&rig.agent.sent(cx), "session/resume").is_empty());
        set_phase(&rig, cx, "idle");
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        assert_eq!(names(&resumes[0]), ["docs", "api"]);
    }

    /// A refused change is kept to be made once more, on top of what is
    /// selected by then; not when a server it added was deleted.
    #[gpui_kit::test]
    fn a_refused_change_can_be_tried_again(cx: &mut TestAppContext) {
        let rig = rig(cx);
        toggle(&rig, cx, &rig.docs);
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        let error = json!({ "code": -32600, "message": "Invalid request", "data": "busy" });
        rig.agent
            .rpc
            .handle(&json!({ "id": resumes[0]["id"], "error": error }).to_string());
        cx.run_until_parked();
        let reads = of(&rig.agent.sent(cx), "_querymt/session/tools");
        rig.agent
            .reply(cx, reads.last().unwrap(), answer("s", json!([])));
        let again = |cx: &mut TestAppContext| {
            cx.update(|cx| rig.agent.store.read(cx).mcp_failed_change(&key("s")))
        };
        cx.update(|cx| {
            let store = rig.agent.store.read(cx);
            assert!(store.mcp_selection(&key("s")).is_empty());
            let error = store.mcp_error(&key("s")).expect("the error is kept");
            assert_eq!(error.reason, "busy");
            assert_eq!(error.servers.len(), 1);
            assert_eq!(error.servers[0].name, "docs");
            assert!(error.servers[0].added);
        });
        assert_eq!(again(cx), Some(vec![rig.docs.clone()]));

        let deleting = cx.update(|cx| {
            let store = &rig.agent.store;
            store.update(cx, |s, cx| s.delete_mcp_server(rig.docs.clone(), cx))
        });
        cx.run_until_parked();
        futures::executor::block_on(deleting).expect("deleted");
        assert_eq!(again(cx), None);
    }

    /// Leave session `s` and open it again; the inventory reads it sends.
    fn open_again(rig: &mut Rig, cx: &mut TestAppContext) -> Vec<Value> {
        // The old entity goes first, as when the window shows another session.
        rig.session = rig.agent.open(cx, "other");
        cx.run_until_parked();
        rig.session = rig.agent.open(cx, "s");
        for load in of(&rig.agent.sent(cx), "session/load") {
            rig.agent.reply(cx, &load, json!({}));
        }
        of(&rig.agent.sent(cx), "_querymt/session/tools")
            .into_iter()
            .filter(|r| r["params"]["sessionId"] == "s")
            .collect()
    }

    /// Opened again while a change waits for the turn, the session shows what
    /// its servers do now; the change made before the answer came stands.
    #[gpui_kit::test]
    fn opened_again_while_a_change_waits(cx: &mut TestAppContext) {
        let mut rig = rig(cx);
        attach_applied(&rig, cx, &rig.docs, json!([docs_row(2)]));
        set_phase(&rig, cx, "model");
        toggle(&rig, cx, &rig.search);

        let reads = open_again(&mut rig, cx);
        assert_eq!(reads.len(), 1, "the state is read although a change waits");
        set_phase(&rig, cx, "model");
        toggle(&rig, cx, &rig.search);
        toggle(&rig, cx, &rig.api);
        rig.agent
            .reply(cx, &reads[0], answer("s", json!([docs_row(2)])));
        assert_eq!(
            chips(&rig, cx),
            [
                ("docs".into(), ChipState::Connected { tools: 2 }),
                ("api".into(), ChipState::Pending),
            ]
        );
        assert!(of(&rig.agent.sent(cx), "session/resume").is_empty());

        set_phase(&rig, cx, "idle");
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        assert_eq!(resumes.len(), 1);
        assert_eq!(names(&resumes[0]), ["docs", "api"]);
    }

    /// Opened again while a change waits for the user's answer: dropping the
    /// change shows the servers as they are.
    #[gpui_kit::test]
    fn a_held_change_dropped_after_opening_again(cx: &mut TestAppContext) {
        let rows = json!([docs_row(2), row("search", "connected", 1)]);
        let mut rig = rig(cx);
        attach_applied(&rig, cx, &rig.docs, rows.clone());
        toggle(&rig, cx, &rig.api);
        assert!(cx.update(|cx| rig.agent.store.read(cx).mcp_held(&key("s")).is_some()));

        for read in open_again(&mut rig, cx) {
            rig.agent.reply(cx, &read, answer("s", rows.clone()));
        }
        cx.update(|cx| {
            rig.agent
                .store
                .update(cx, |s, cx| s.drop_held_mcp(&key("s"), cx))
        });
        assert_eq!(
            chips(&rig, cx),
            [
                ("docs".into(), ChipState::Connected { tools: 2 }),
                ("search".into(), ChipState::Elsewhere),
            ]
        );
    }

    /// A change waits for the turn; meanwhile another client attaches
    /// `search`. When the turn ends the change would remove it, which the
    /// user never agreed to: it is held instead of sent, until they do.
    #[gpui_kit::test]
    fn change_held_when_another_client_attached_meanwhile(cx: &mut TestAppContext) {
        let rig = rig(cx);
        set_phase(&rig, cx, "model");
        toggle(&rig, cx, &rig.docs);
        rig.agent.notify(
            cx,
            "querymt/session/toolsChanged",
            json!({ "session_id": "s" }),
        );
        let reads = of(&rig.agent.sent(cx), "_querymt/session/tools");
        rig.agent.reply(
            cx,
            reads.last().unwrap(),
            answer("s", json!([row("search", "connected", 2)])),
        );

        set_phase(&rig, cx, "idle");
        assert!(of(&rig.agent.sent(cx), "session/resume").is_empty());
        let held = cx.update(|cx| {
            rig.agent
                .store
                .read(cx)
                .mcp_held(&key("s"))
                .map(<[String]>::to_vec)
        });
        assert_eq!(held, Some(vec!["search".to_string()]));

        cx.update(|cx| {
            rig.agent
                .store
                .update(cx, |s, cx| s.confirm_held_mcp(&key("s"), cx))
        });
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        assert_eq!(resumes.len(), 1);
        assert_eq!(names(&resumes[0]), ["docs"]);
    }

    /// The turn ends while the inventory is still being read: the change
    /// waits for the answer, which then holds it because another client
    /// attached `search` meanwhile.
    #[gpui_kit::test]
    fn change_waits_for_an_inventory_read_in_flight(cx: &mut TestAppContext) {
        let rig = rig(cx);
        set_phase(&rig, cx, "model");
        toggle(&rig, cx, &rig.docs);
        rig.agent.notify(
            cx,
            "querymt/session/toolsChanged",
            json!({ "session_id": "s" }),
        );
        let reads = of(&rig.agent.sent(cx), "_querymt/session/tools");

        set_phase(&rig, cx, "idle");
        assert!(
            of(&rig.agent.sent(cx), "session/resume").is_empty(),
            "not before the read answers"
        );

        rig.agent.reply(
            cx,
            reads.last().unwrap(),
            answer("s", json!([row("search", "connected", 2)])),
        );
        assert!(of(&rig.agent.sent(cx), "session/resume").is_empty());
        let held = cx.update(|cx| {
            rig.agent
                .store
                .read(cx)
                .mcp_held(&key("s"))
                .map(<[String]>::to_vec)
        });
        assert_eq!(held, Some(vec!["search".to_string()]));
    }

    #[gpui_kit::test]
    fn several_changes_during_a_turn(cx: &mut TestAppContext) {
        let rig = rig(cx);
        set_phase(&rig, cx, "model");
        toggle(&rig, cx, &rig.docs);
        toggle(&rig, cx, &rig.docs);
        set_phase(&rig, cx, "idle");

        // Equal to what is applied: nothing to send, nothing left pending.
        assert!(of(&rig.agent.sent(cx), "session/resume").is_empty());
        assert_eq!(phase(&rig, cx), McpPhase::Applied);
        assert!(chips(&rig, cx).is_empty());
    }

    #[gpui_kit::test]
    fn a_newer_change_waits_for_the_resume_in_flight(cx: &mut TestAppContext) {
        let rig = rig(cx);
        toggle(&rig, cx, &rig.docs);
        toggle(&rig, cx, &rig.search);
        let first = of(&rig.agent.sent(cx), "session/resume");
        assert_eq!(first.len(), 1, "one resume per session at a time");
        assert_eq!(names(&first[0]), ["docs"]);

        // The first settles; the newer selection goes out with both.
        rig.agent.reply(cx, &first[0], json!({}));
        let sent = rig.agent.sent(cx);
        let read = of(&sent, "_querymt/session/tools");
        rig.agent
            .reply(cx, &read[0], answer("s", json!([docs_row(1)])));
        let second = of(&rig.agent.sent(cx), "session/resume");
        assert_eq!(second.len(), 1);
        assert_eq!(names(&second[0]), ["docs", "search"]);
        settle(
            &rig,
            cx,
            &second[0],
            json!([docs_row(1), row("search", "connected", 3)]),
        );
        assert_eq!(attached(&rig, cx), [rig.docs.clone(), rig.search.clone()]);
    }

    #[gpui_kit::test]
    fn rejected_change(cx: &mut TestAppContext) {
        let rig = rig(cx);
        toggle(&rig, cx, &rig.docs);
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        rig.agent.rpc.handle(
            &json!({ "id": resumes[0]["id"], "error": { "code": -32600,
                "message": "Invalid request",
                "data": { "message": "MCP servers can only change while the session is idle" } } })
            .to_string(),
        );
        cx.run_until_parked();
        let reads = of(&rig.agent.sent(cx), "_querymt/session/tools");
        assert_eq!(reads.len(), 1, "an error is followed by a read too");
        rig.agent.reply(cx, &reads[0], answer("s", json!([])));

        // The agent reports no `docs`: not attached, and the error is shown.
        assert!(attached(&rig, cx).is_empty());
        assert!(chips(&rig, cx).is_empty());
        let error = cx.update(|cx| rig.agent.store.read(cx).mcp_error(&key("s")).cloned());
        let error = error.expect("the error is kept");
        assert_eq!(
            error.text,
            "Could not change the servers: MCP servers can only change while the session is idle"
        );
        assert!(
            error
                .details
                .is_some_and(|raw| raw.contains("Invalid request")),
            "the raw error stays available"
        );
    }

    /// The agent's reason is in `data`, in one of three places; without one
    /// the message is all there is.
    #[gpui_kit::test]
    fn refusal_says_the_agents_reason(cx: &mut TestAppContext) {
        for (data, reason) in [
            (
                json!("server 'docs' has no command"),
                "server 'docs' has no command",
            ),
            (json!({ "message": "read-only", "code": "x" }), "read-only"),
            (
                json!({ "error": "database is locked" }),
                "database is locked",
            ),
            (json!({ "message": " " }), "Invalid request"),
            (Value::Null, "Invalid request"),
        ] {
            let rig = rig(cx);
            toggle(&rig, cx, &rig.docs);
            let resumes = of(&rig.agent.sent(cx), "session/resume");
            let error = json!({ "code": -32600, "message": "Invalid request", "data": data });
            rig.agent
                .rpc
                .handle(&json!({ "id": resumes[0]["id"], "error": error }).to_string());
            cx.run_until_parked();
            let text = cx.update(|cx| {
                let error = rig.agent.store.read(cx).mcp_error(&key("s")).cloned();
                error.expect("an error").text
            });
            assert_eq!(text, format!("Could not change the servers: {reason}"));
        }
    }

    fn fail_read(rig: &Rig, cx: &mut TestAppContext, read: &Value) {
        rig.agent.rpc.handle(
            &json!({ "id": read["id"],
                     "error": { "code": -32002, "message": "session not running" } })
            .to_string(),
        );
        cx.run_until_parked();
    }

    /// The agent refused the change and its inventory cannot be read: the
    /// list from before the change.
    #[gpui_kit::test]
    fn the_selection_from_before_shows_when_refused_and_the_inventory_fails(
        cx: &mut TestAppContext,
    ) {
        let rig = rig(cx);
        attach_applied(&rig, cx, &rig.docs, json!([docs_row(1)]));
        toggle(&rig, cx, &rig.search);
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        rig.agent.rpc.handle(
            &json!({ "id": resumes[0]["id"],
                     "error": { "code": -32602, "message": "refused" } })
            .to_string(),
        );
        cx.run_until_parked();
        let reads = of(&rig.agent.sent(cx), "_querymt/session/tools");
        fail_read(&rig, cx, reads.last().unwrap());

        assert_eq!(phase(&rig, cx), McpPhase::Applied);
        assert_eq!(attached(&rig, cx), std::slice::from_ref(&rig.docs));
        let shown: Vec<String> = chips(&rig, cx).into_iter().map(|c| c.0).collect();
        assert_eq!(shown, ["docs"]);
    }

    /// A newer inventory read starts while the change's own read runs: the
    /// older answer (which did not reach the cache) does not settle the
    /// change; the inventory is read again and the newest answer does.
    #[gpui_kit::test]
    fn an_overtaken_read_does_not_settle_the_change(cx: &mut TestAppContext) {
        let rig = rig(cx);
        toggle(&rig, cx, &rig.docs);
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        rig.agent.reply(cx, &resumes[0], json!({}));
        let own = of(&rig.agent.sent(cx), "_querymt/session/tools");
        assert_eq!(own.len(), 1);
        // Something else (the tools view) reads too.
        cx.update(|cx| {
            rig.agent
                .store
                .update(cx, |s, cx| s.request_tools(&key("s"), cx).detach())
        });
        let other = of(&rig.agent.sent(cx), "_querymt/session/tools");
        assert_eq!(other.len(), 1);

        // The change's read answers first, without `docs`.
        rig.agent.reply(cx, &own[0], answer("s", json!([])));
        assert_eq!(phase(&rig, cx), McpPhase::Reconciling);
        assert!(attached(&rig, cx).is_empty());

        rig.agent
            .reply(cx, &other[0], answer("s", json!([docs_row(1)])));
        let again = of(&rig.agent.sent(cx), "_querymt/session/tools");
        assert_eq!(again.len(), 1, "the change reads the newest inventory");
        rig.agent
            .reply(cx, &again[0], answer("s", json!([docs_row(1)])));
        assert_eq!(phase(&rig, cx), McpPhase::Applied);
        assert_eq!(attached(&rig, cx), std::slice::from_ref(&rig.docs));
    }

    /// The agent took the change but its inventory cannot be read: the
    /// change stays unsettled (the old list is not saved over it) and the
    /// inventory is read again, which settles it.
    #[gpui_kit::test]
    fn an_accepted_change_waits_for_a_readable_inventory(cx: &mut TestAppContext) {
        let rig = rig(cx);
        attach_applied(&rig, cx, &rig.docs, json!([docs_row(1)]));
        toggle(&rig, cx, &rig.search);
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        rig.agent.reply(cx, &resumes[0], json!({}));
        let reads = of(&rig.agent.sent(cx), "_querymt/session/tools");
        fail_read(&rig, cx, reads.last().unwrap());

        assert_eq!(phase(&rig, cx), McpPhase::Reconciling);
        assert_eq!(attached(&rig, cx), std::slice::from_ref(&rig.docs));

        assert!(
            of(&rig.agent.sent(cx), "_querymt/session/tools").is_empty(),
            "not read again at once"
        );
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        let reads = of(&rig.agent.sent(cx), "_querymt/session/tools");
        assert_eq!(reads.len(), 1, "the inventory is read again");
        rig.agent.reply(
            cx,
            reads.last().unwrap(),
            answer("s", json!([docs_row(1), row("search", "connected", 2)])),
        );

        assert_eq!(phase(&rig, cx), McpPhase::Applied);
        assert_eq!(attached(&rig, cx), [rig.docs.clone(), rig.search.clone()]);
    }

    /// The inventory read goes out as the ACP extension method
    /// `_querymt/session/tools`: over stdio the agent does not know the bare
    /// name. An agent that answers "Method not found" anyway has no
    /// inventory to give: the accepted change is settled on what was sent,
    /// without reading again.
    #[gpui_kit::test]
    fn unknown_inventory_method_settles_on_what_was_sent(cx: &mut TestAppContext) {
        let rig = rig(cx);
        toggle(&rig, cx, &rig.docs);
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        rig.agent.reply(cx, &resumes[0], json!({}));
        let sent = rig.agent.sent(cx);
        assert!(of(&sent, "querymt/session/tools").is_empty(), "{sent:?}");
        let reads = of(&sent, "_querymt/session/tools");
        assert_eq!(reads.len(), 1, "{sent:?}");
        rig.agent.rpc.handle(
            &json!({ "id": reads[0]["id"],
                     "error": { "code": -32601, "message": "Method not found" } })
            .to_string(),
        );
        cx.run_until_parked();

        assert_eq!(phase(&rig, cx), McpPhase::Applied);
        assert_eq!(attached(&rig, cx), std::slice::from_ref(&rig.docs));
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(60));
        cx.run_until_parked();
        assert!(of(&rig.agent.sent(cx), "_querymt/session/tools").is_empty());
    }

    /// The agent took the change but every read of its inventory fails: after
    /// five failed reads the change settles on what was sent instead of
    /// waiting forever.
    #[gpui_kit::test]
    fn failing_inventory_reads_stop_after_five(cx: &mut TestAppContext) {
        let rig = rig(cx);
        toggle(&rig, cx, &rig.docs);
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        rig.agent.reply(cx, &resumes[0], json!({}));
        let mut failed = 0;
        loop {
            let reads = of(&rig.agent.sent(cx), "_querymt/session/tools");
            let Some(read) = reads.last() else {
                break;
            };
            fail_read(&rig, cx, read);
            failed += 1;
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(30));
            cx.run_until_parked();
            assert!(failed <= 5, "read {failed} times");
        }
        assert_eq!(failed, 5);
        assert_eq!(phase(&rig, cx), McpPhase::Applied);
        assert_eq!(attached(&rig, cx), std::slice::from_ref(&rig.docs));
    }

    #[gpui_kit::test]
    fn answer_lost_but_change_applied(cx: &mut TestAppContext) {
        let rig = rig(cx);
        toggle(&rig, cx, &rig.docs);
        assert_eq!(of(&rig.agent.sent(cx), "session/resume").len(), 1);

        // The connection drops before the answer; whether it applied is not
        // known, so the chip waits.
        cx.update(|cx| {
            rig.agent
                .store
                .update(cx, |s, cx| s.disconnect("test-agent", cx))
        });
        cx.run_until_parked();
        assert_eq!(phase(&rig, cx), McpPhase::Reconciling);
        assert_eq!(chips(&rig, cx), [("docs".into(), ChipState::Connecting)]);

        // The agent is back and reports `docs` connected for the session.
        let (rpc, requests) = cx.update(|cx| {
            rig.agent.store.update(cx, |s, cx| {
                let linked = s.rpc_for_test("test-agent");
                s.runtime_mut_for_test("test-agent").connection.state = super::ConnState::Connected;
                s.rebind_sessions("test-agent", true, cx);
                linked
            })
        });
        cx.run_until_parked();
        let sent: Vec<Value> = std::iter::from_fn(|| requests.try_recv().ok())
            .map(|text| serde_json::from_str(&text).unwrap())
            .collect();
        let reads = of(&sent, "_querymt/session/tools");
        assert_eq!(reads.len(), 1, "{sent:?}");
        assert!(
            of(&sent, "session/resume").is_empty(),
            "the lost change is not sent again"
        );
        rpc.handle(
            &json!({ "id": reads[0]["id"], "result": answer("s", json!([docs_row(3)])) })
                .to_string(),
        );
        cx.run_until_parked();

        assert_eq!(phase(&rig, cx), McpPhase::Applied);
        assert_eq!(attached(&rig, cx), std::slice::from_ref(&rig.docs));
        assert_eq!(
            chips(&rig, cx),
            [("docs".into(), ChipState::Connected { tools: 3 })]
        );
    }

    #[gpui_kit::test]
    fn retry_a_skipped_server(cx: &mut TestAppContext) {
        let rig = rig(cx);
        let skipped = json!([{ "name": "docs", "origin": "client", "status": "skipped",
            "toolCount": 0, "skipKind": "connect_failed", "error": "exited with status 1" }]);
        attach_applied(&rig, cx, &rig.docs, skipped);
        let chip = chips(&rig, cx);
        assert!(matches!(
            &chip[0].1,
            ChipState::Skipped { error: Some(e), .. } if e.contains("exited")
        ));

        // Retry: the list again, unchanged; the agent's new state shows after.
        cx.update(|cx| {
            rig.agent
                .store
                .update(cx, |s, cx| s.retry_session_mcp(&key("s"), cx))
        });
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        assert_eq!(resumes.len(), 1);
        assert_eq!(names(&resumes[0]), ["docs"]);
        assert_eq!(chips(&rig, cx), [("docs".into(), ChipState::Connecting)]);
        settle(&rig, cx, &resumes[0], json!([docs_row(2)]));
        assert_eq!(
            chips(&rig, cx),
            [("docs".into(), ChipState::Connected { tools: 2 })]
        );
    }

    #[gpui_kit::test]
    fn edit_an_attached_server(cx: &mut TestAppContext) {
        let rig = rig(cx);
        attach_applied(&rig, cx, &rig.api, json!([row("api", "connected", 2)]));

        let edited = McpForm {
            headers: vec![("Authorization".into(), "Bearer newtoken456".into())],
            ..api()
        };
        save(cx, &rig.agent, Some(rig.api.clone()), edited);
        let resumes = of(&rig.agent.sent(cx), "session/resume");
        assert_eq!(resumes.len(), 1, "the list goes out again");
        assert_eq!(
            resumes[0]["params"]["mcpServers"][0]["headers"][0]["value"],
            "Bearer newtoken456"
        );
        // Another client has attached `search` meanwhile: the resend would
        // remove it, so it waits for the user's confirmation (asked by the
        // edit dialog) instead of going out.
        settle(
            &rig,
            cx,
            &resumes[0],
            json!([row("api", "connected", 2), row("search", "connected", 1)]),
        );
        let edited_again = McpForm {
            headers: vec![("Authorization".into(), "Bearer third789".into())],
            ..api()
        };
        save(cx, &rig.agent, Some(rig.api.clone()), edited_again);
        assert!(of(&rig.agent.sent(cx), "session/resume").is_empty());
        let waiting = cx.update(|cx| rig.agent.store.read(cx).edit_needs_confirmation(&rig.api));
        assert_eq!(waiting, [key("s")]);
        // A saved server nobody has attached sends nothing when edited.
        let edited_docs = McpForm {
            args: vec!["--other".into()],
            ..docs()
        };
        save(cx, &rig.agent, Some(rig.docs.clone()), edited_docs);
        let more = of(&rig.agent.sent(cx), "session/resume");
        assert!(more.is_empty());
    }
}

// ---- after session/load, and servers another client attached (6.5) -------------

mod after_load {
    use gpui_kit::TestAppContext;
    use serde_json::json;

    use super::Agent;
    use super::attach_changes::{chips, of, rig_reporting, row};
    use super::attached_servers::{attach, docs, key, save};
    use super::inventory::{answer, enable};
    use crate::store::mcp_secrets::testing;
    use crate::store::mcp_session::ChipState;

    #[gpui_kit::test]
    fn session_was_already_running(cx: &mut TestAppContext) {
        testing::install_mock();
        let agent = Agent::new(cx);
        enable(cx, &agent);
        let docs_id = save(cx, &agent, None, docs());
        attach(cx, &agent, "s", &[&docs_id]);

        // The user opens a session that has `docs` attached in this app but
        // runs on the agent without it.
        let _session = agent.open(cx, "s");
        let sent = agent.sent(cx);
        let loads = of(&sent, "session/load");
        assert_eq!(loads[0]["params"]["mcpServers"][0]["name"], "docs");
        assert!(of(&sent, "session/resume").is_empty(), "after the answer");
        agent.reply(cx, &loads[0], json!({}));

        // First who else attached servers: the inventory.
        let sent = agent.sent(cx);
        assert!(of(&sent, "session/resume").is_empty(), "{sent:?}");
        let reads = of(&sent, "_querymt/session/tools");
        assert_eq!(reads.len(), 1, "{sent:?}");
        agent.reply(cx, &reads[0], answer("s", json!([])));

        let sent = agent.sent(cx);
        let resumes = of(&sent, "session/resume");
        assert_eq!(resumes.len(), 1, "the same list goes out again: {sent:?}");
        let params = resumes[0]["params"].as_object().unwrap();
        assert_eq!(params["mcpServers"][0]["name"], "docs");
        assert_eq!(
            params["mcpServers"][0]["command"],
            "/usr/local/bin/docs-mcp"
        );
        assert!(!params.contains_key("replayFrom"));
        agent.reply(cx, &resumes[0], json!({}));
        let reads = of(&agent.sent(cx), "_querymt/session/tools");
        agent.reply(
            cx,
            &reads[0],
            answer("s", json!([row("docs", "connected", 5)])),
        );
        // What the agent reports.
        let shown = cx.update(|cx| agent.store.read(cx).mcp_chips(&key("s")));
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].state, ChipState::Connected { tools: 5 });
    }

    /// The session has `docs` attached here, and another client attached
    /// `search` on the agent. Sending `docs` again would remove `search`, so
    /// the resend waits until the user agrees; keeping `search` drops it.
    #[gpui_kit::test]
    fn resend_after_load_asks_before_removing_a_shared_server(cx: &mut TestAppContext) {
        testing::install_mock();
        let agent = Agent::new(cx);
        enable(cx, &agent);
        let docs_id = save(cx, &agent, None, docs());
        attach(cx, &agent, "s", &[&docs_id]);
        let _session = agent.open(cx, "s");
        let loads = of(&agent.sent(cx), "session/load");
        agent.reply(cx, &loads[0], json!({}));
        let reads = of(&agent.sent(cx), "_querymt/session/tools");
        agent.reply(
            cx,
            &reads[0],
            answer("s", json!([row("search", "connected", 2)])),
        );

        let held = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                agent
                    .store
                    .read(cx)
                    .mcp_held(&key("s"))
                    .map(<[String]>::to_vec)
            })
        };
        assert!(of(&agent.sent(cx), "session/resume").is_empty());
        assert_eq!(held(cx), Some(vec!["search".to_string()]));

        // The user agrees: `docs` goes out, replacing `search`.
        cx.update(|cx| {
            agent
                .store
                .update(cx, |s, cx| s.confirm_held_mcp(&key("s"), cx))
        });
        cx.run_until_parked();
        let resumes = of(&agent.sent(cx), "session/resume");
        assert_eq!(resumes.len(), 1);
        assert_eq!(resumes[0]["params"]["mcpServers"][0]["name"], "docs");
        assert_eq!(held(cx), None);
    }

    #[gpui_kit::test]
    fn keeping_the_shared_server_sends_nothing(cx: &mut TestAppContext) {
        testing::install_mock();
        let agent = Agent::new(cx);
        enable(cx, &agent);
        let docs_id = save(cx, &agent, None, docs());
        attach(cx, &agent, "s", &[&docs_id]);
        let _session = agent.open(cx, "s");
        let loads = of(&agent.sent(cx), "session/load");
        agent.reply(cx, &loads[0], json!({}));
        let reads = of(&agent.sent(cx), "_querymt/session/tools");
        agent.reply(
            cx,
            &reads[0],
            answer("s", json!([row("search", "connected", 2)])),
        );

        cx.update(|cx| {
            agent
                .store
                .update(cx, |s, cx| s.drop_held_mcp(&key("s"), cx))
        });
        cx.run_until_parked();
        assert!(of(&agent.sent(cx), "session/resume").is_empty());
        assert!(cx.update(|cx| agent.store.read(cx).mcp_held(&key("s")).is_none()));
    }

    /// The inventory cannot be read after the load: who else attached
    /// servers is unknown, so nothing is sent that could remove them. It is
    /// read once more, then the servers button says why the resend waits.
    #[gpui_kit::test]
    fn failed_inventory_read_does_not_resend_after_load(cx: &mut TestAppContext) {
        testing::install_mock();
        let agent = Agent::new(cx);
        enable(cx, &agent);
        let docs_id = save(cx, &agent, None, docs());
        attach(cx, &agent, "s", &[&docs_id]);
        let _session = agent.open(cx, "s");
        let loads = of(&agent.sent(cx), "session/load");
        agent.reply(cx, &loads[0], json!({}));

        let fail = |cx: &mut TestAppContext, read: &serde_json::Value| {
            agent.rpc.handle(
                &json!({ "id": read["id"],
                         "error": { "code": -32002, "message": "session not running" } })
                .to_string(),
            );
            cx.run_until_parked();
        };
        let reads = of(&agent.sent(cx), "_querymt/session/tools");
        assert_eq!(reads.len(), 1);
        fail(cx, &reads[0]);
        let reads = of(&agent.sent(cx), "_querymt/session/tools");
        assert_eq!(reads.len(), 1, "read once more");
        fail(cx, &reads[0]);

        let sent = agent.sent(cx);
        assert!(of(&sent, "session/resume").is_empty(), "{sent:?}");
        assert!(of(&sent, "_querymt/session/tools").is_empty(), "no loop");
        let error = cx.update(|cx| agent.store.read(cx).mcp_error(&key("s")).cloned());
        assert!(
            error.is_some_and(|e| e.text.contains("Could not check which servers")),
            "the servers button says why it waits"
        );
    }

    #[gpui_kit::test]
    fn session_without_attached_servers(cx: &mut TestAppContext) {
        testing::install_mock();
        let agent = Agent::new(cx);
        enable(cx, &agent);
        let _session = agent.open(cx, "s");
        let loads = of(&agent.sent(cx), "session/load");
        agent.reply(cx, &loads[0], json!({}));

        // No resume: the inventory is read, so servers of others can show.
        let sent = agent.sent(cx);
        assert!(of(&sent, "session/resume").is_empty(), "{sent:?}");
        assert_eq!(of(&sent, "_querymt/session/tools").len(), 1);
    }

    #[gpui_kit::test]
    fn server_attached_elsewhere(cx: &mut TestAppContext) {
        let rig = rig_reporting(cx, json!([row("search", "connected", 2)]));
        // A read-only chip, and nothing sent to remove it.
        assert_eq!(chips(&rig, cx), [("search".into(), ChipState::Elsewhere)]);
        assert!(of(&rig.agent.sent(cx), "session/resume").is_empty());
        assert!(cx.update(|cx| rig.agent.store.read(cx).mcp.attached(&key("s")).is_empty()));
        let shown = cx.update(|cx| rig.agent.store.read(cx).mcp_chips(&key("s")));
        assert!(!shown[0].removable(), "no remove control");
        // The agent's own servers are not "elsewhere".
        let agent_row = json!({ "name": "linear", "origin": "agent", "status": "connected",
                                "toolCount": 1 });
        rig.agent.notify(
            cx,
            "querymt/session/toolsChanged",
            json!({ "session_id": "s" }),
        );
        let reads = of(&rig.agent.sent(cx), "_querymt/session/tools");
        rig.agent.reply(
            cx,
            &reads[0],
            answer("s", json!([agent_row, row("search", "connected", 2)])),
        );
        assert_eq!(chips(&rig, cx).len(), 1);
    }
}

/// Each mode has the model last picked in it (change `gpui-mode-models`).
mod mode_models {
    use gpui_kit::TestAppContext;
    use serde_json::{Value, json};

    use super::{Agent, launch, launch_request};
    use crate::session::SessionView;
    use crate::session::open::Delivery;

    const MODELS: [&str; 4] = ["inkling-2", "claude-opus-5", "gpt-5", "qwen3"];

    fn agent(cx: &mut TestAppContext) -> Agent {
        let agent = Agent::new(cx);
        let entries: Vec<Value> = MODELS
            .iter()
            .map(|id| json!({ "id": id, "provider": "p", "model": id }))
            .collect();
        cx.update(|cx| {
            agent.store.update(cx, |s, _| {
                crate::store::launch::add_models_for_test(s, json!(entries));
            })
        });
        agent
    }

    fn picked(cx: &mut TestAppContext, agent: &Agent, mode: &str) -> Option<String> {
        agent.store.read_with(cx, |s, _| {
            s.prefs
                .mode_picks
                .get("test-agent")
                .and_then(|m| m.get(mode))
                .cloned()
        })
    }

    /// What picks write: each mode's model and the recent list.
    fn picks(cx: &mut TestAppContext, agent: &Agent) -> (Value, Value) {
        agent.store.read_with(cx, |s, _| {
            (
                serde_json::to_value(&s.prefs.mode_picks).unwrap(),
                serde_json::to_value(&s.prefs.recent_models).unwrap(),
            )
        })
    }

    /// Answer everything the agent is asked, and return all requests.
    fn serve_all(cx: &mut TestAppContext, agent: &Agent) -> Vec<Value> {
        let mut all = Vec::new();
        loop {
            let sent = agent.sent(cx);
            if sent.is_empty() {
                return all;
            }
            for request in sent {
                match request["method"].as_str() {
                    Some("session/new") => {
                        agent.reply(cx, &request, json!({ "sessionId": "s-new" }))
                    }
                    Some("session/prompt") => {}
                    _ => agent.reply(cx, &request, json!({})),
                }
                all.push(request);
            }
        }
    }

    fn adopt(
        cx: &mut TestAppContext,
        agent: &Agent,
        mode: &str,
        model: &str,
    ) -> gpui_kit::Entity<crate::session::open::OpenSession> {
        let mut view = SessionView::new("test-agent", "s", "/w", "t");
        view.mode = Some(mode.into());
        view.model = Some(model.into());
        cx.update(|cx| agent.store.update(cx, |s, cx| s.adopt_for_test(view, cx)))
    }

    #[gpui_kit::test]
    fn pick_in_a_session_sets_the_modes_model(cx: &mut TestAppContext) {
        let agent = agent(cx);
        let session = adopt(cx, &agent, "plan", "inkling-2");
        cx.update(|cx| {
            agent.store.update(cx, |s, cx| {
                s.set_session_option(&session, "model", "claude-opus-5", cx)
            })
        });
        assert_eq!(picked(cx, &agent, "plan").as_deref(), Some("claude-opus-5"));
        assert_eq!(picked(cx, &agent, "build"), None);
        assert_eq!(picked(cx, &agent, "review"), None);
        let recent = agent
            .store
            .read_with(cx, |s, _| s.prefs.recent_models["test-agent"].clone());
        assert_eq!(recent, ["claude-opus-5"]);
    }

    #[gpui_kit::test]
    fn launch_sets_nothing(cx: &mut TestAppContext) {
        let agent = agent(cx);
        let before = picks(cx, &agent);
        let mut request = launch_request("test-agent", "/a", "hello");
        request.mode = Some("review".into());
        request.model = Some("gpt-5".into());
        let started = launch(cx, &agent, request);
        serve_all(cx, &agent);
        futures::FutureExt::now_or_never(started)
            .expect("finished")
            .expect("a session");
        assert_eq!(picked(cx, &agent, "review"), None);
        assert_eq!(picks(cx, &agent), before);
    }

    #[gpui_kit::test]
    fn session_starts_on_the_modes_model(cx: &mut TestAppContext) {
        let agent = agent(cx);
        cx.update(|cx| {
            agent.store.update(cx, |s, _| {
                s.note_pick("test-agent", Some("plan"), "claude-opus-5");
                s.note_pick("test-agent", Some("build"), "inkling-2");
            })
        });
        let mut request = launch_request("test-agent", "/a", "hello");
        request.mode = Some("plan".into());
        let started = launch(cx, &agent, request);
        let sent = serve_all(cx, &agent);
        let session = futures::FutureExt::now_or_never(started)
            .expect("finished")
            .expect("a session");
        let model: Vec<&Value> = sent
            .iter()
            .filter(|r| {
                r["method"] == "session/set_config_option" && r["params"]["configId"] == "model"
            })
            .collect();
        assert_eq!(model.len(), 1, "{sent:?}");
        assert_eq!(model[0]["params"]["value"], "claude-opus-5");
        assert_eq!(
            session.read_with(cx, |o, _| (o.view.mode.clone(), o.view.model.clone())),
            (Some("plan".into()), Some("claude-opus-5".into()))
        );
    }

    #[gpui_kit::test]
    fn prompt_sets_nothing(cx: &mut TestAppContext) {
        let agent = agent(cx);
        cx.update(|cx| {
            agent.store.update(cx, |s, _| {
                s.note_pick("test-agent", Some("build"), "inkling-2");
            })
        });
        let before = picks(cx, &agent);
        // Started by another client on `qwen3`.
        let session = adopt(cx, &agent, "build", "qwen3");
        cx.update(|cx| {
            agent.store.update(cx, |s, cx| {
                s.send_prompt(&session, "hi".into(), Vec::new(), Delivery::Prompt, cx)
            })
        });
        assert_eq!(picked(cx, &agent, "build").as_deref(), Some("inkling-2"));
        assert_eq!(picks(cx, &agent), before);
    }

    #[gpui_kit::test]
    fn opening_a_session_records_nothing(cx: &mut TestAppContext) {
        let agent = agent(cx);
        cx.update(|cx| {
            agent.store.update(cx, |s, _| {
                s.note_pick("test-agent", Some("plan"), "gpt-5");
            })
        });
        let before = picks(cx, &agent);
        // A session in Plan mode on `claude-opus-5`, opened and shown.
        let session = agent.open(cx, "s2");
        let loads: Vec<Value> = agent
            .sent(cx)
            .into_iter()
            .filter(|r| r["method"] == "session/load")
            .collect();
        for load in &loads {
            agent.reply(
                cx,
                load,
                json!({ "modes": { "currentModeId": "plan", "availableModes": [{ "id": "plan", "name": "Plan" }] },
                        "configOptions": [{ "id": "model", "name": "Model", "type": "select",
                            "currentValue": "claude-opus-5",
                            "options": [{ "value": "claude-opus-5", "name": "claude-opus-5" }] }] }),
            );
        }
        agent.flush(cx);
        // The session really was loaded and shown in Plan on `claude-opus-5`.
        assert_eq!(loads.len(), 1, "one session/load");
        session.read_with(cx, |o, _| {
            assert_eq!(o.view.mode.as_deref(), Some("plan"));
            assert_eq!(o.view.model.as_deref(), Some("claude-opus-5"));
        });
        drop(session);
        assert_eq!(picks(cx, &agent), before);
        assert_eq!(picked(cx, &agent, "plan").as_deref(), Some("gpt-5"));
    }
}

// ---- detached remote sessions (show-detached-remote-sessions) -------------

mod detached {
    use gpui_kit::{Entity, TestAppContext};
    use serde_json::{Value, json};

    use super::{Agent, transcript};
    use crate::session::open::OpenSession;

    /// The agent lists `querymt/remote/attachSession`.
    fn enable(cx: &mut TestAppContext, agent: &Agent) {
        cx.update(|cx| {
            agent.store.update(cx, |s, _| {
                s.runtime_mut_for_test("test-agent").connection.capabilities =
                    Some(json!({ "methods": ["querymt/remote/attachSession"] }));
            })
        });
    }

    /// A `session/load` response of a session whose owner did not answer.
    fn detached_load(label: Option<&str>, retry_after_ms: Option<u64>) -> Value {
        let mut attachment = json!({
            "state": "detached",
            "reason": "owner_unreachable",
            "nodeId": "12D3KooWabc",
        });
        if let Some(label) = label {
            attachment["nodeLabel"] = json!(label);
        }
        if let Some(ms) = retry_after_ms {
            attachment["retryAfterMs"] = json!(ms);
        }
        json!({ "_meta": { "querymt": { "remoteAttachment": attachment } } })
    }

    fn model_options(model: &str) -> Value {
        json!([{ "id": "model", "name": "Model", "type": "select", "currentValue": model,
            "options": [] }])
    }

    /// Open `session` on an agent that can reconnect, answering its load as
    /// detached.
    fn open(cx: &mut TestAppContext, agent: &Agent, session: &str) -> Entity<OpenSession> {
        enable(cx, agent);
        let open = agent.open(cx, session);
        let loads: Vec<Value> = agent
            .sent(cx)
            .into_iter()
            .filter(|r| r["method"] == "session/load")
            .collect();
        assert_eq!(loads.len(), 1);
        agent.reply(cx, &loads[0], detached_load(Some("nas"), None));
        assert!(is_detached(cx, &open));
        open
    }

    fn is_detached(cx: &mut TestAppContext, open: &Entity<OpenSession>) -> bool {
        open.read_with(cx, |o, _| {
            o.view
                .remote_link
                .as_ref()
                .is_some_and(|link| link.detached.is_some())
        })
    }

    #[gpui_kit::test]
    fn model_change_reconnects_the_session(cx: &mut TestAppContext) {
        let agent = Agent::new(cx);
        let open = open(cx, &agent, "s");

        open.update(cx, |o, cx| o.set_option("model", "m2", None, None, cx));
        let sent = agent.sent(cx);
        let change = sent
            .iter()
            .find(|r| r["method"] == "session/set_config_option")
            .expect("the change is sent");
        agent.reply(cx, change, json!({ "configOptions": model_options("m2") }));

        assert!(!is_detached(cx, &open), "the change connected the owner");
        assert_eq!(
            open.read_with(cx, |o, _| o.view.model.clone()).as_deref(),
            Some("m2")
        );
    }

    #[gpui_kit::test]
    fn failed_change_keeps_the_notice(cx: &mut TestAppContext) {
        let agent = Agent::new(cx);
        let open = open(cx, &agent, "s");

        open.update(cx, |o, cx| o.set_option("mode", "plan", None, None, cx));
        let sent = agent.sent(cx);
        let change = sent
            .iter()
            .find(|r| r["method"] == "session/set_config_option")
            .expect("the change is sent");
        agent.rpc.handle(
            &json!({ "id": change["id"], "error": { "code": -32000,
                "message": "remote connect failed" } })
            .to_string(),
        );
        cx.run_until_parked();

        assert!(is_detached(cx, &open), "the owner is still not connected");
        let shown = transcript(cx, &open);
        assert!(shown.contains("Could not change mode"), "{shown}");
    }

    #[gpui_kit::test]
    fn a_prompt_that_succeeds_clears_the_notice(cx: &mut TestAppContext) {
        let agent = Agent::new(cx);
        let open = open(cx, &agent, "s");

        open.update(cx, |o, cx| {
            o.start_prompt(&[json!({ "type": "text", "text": "hi" })], cx)
        });
        let sent = agent.sent(cx);
        let prompt = sent
            .iter()
            .find(|r| r["method"] == "session/prompt")
            .expect("the prompt is sent");
        agent.reply(cx, prompt, json!({ "stopReason": "end_turn" }));

        assert!(!is_detached(cx, &open));
    }

    /// The automatic gate with an injected clock: nothing sleeps.
    #[gpui_kit::test]
    fn automatic_reconnects_are_spaced_by_the_injected_clock(cx: &mut TestAppContext) {
        use crate::session::open::ReconnectOrigin::Automatic;
        use std::time::{Duration, Instant};

        let agent = Agent::new(cx);
        let open = open(cx, &agent, "s");
        let t0 = Instant::now() + Duration::from_secs(31);
        let attempts = |cx: &mut TestAppContext, at: Instant| {
            open.update(cx, |o, cx| o.reconnect_at(Automatic, at, cx));
            agent
                .sent(cx)
                .into_iter()
                .filter(|r| r["method"] == "_querymt/remote/attachSession")
                .collect::<Vec<_>>()
        };

        let first = attempts(cx, t0);
        assert_eq!(first.len(), 1, "open after 30 s");
        agent.reply(
            cx,
            &first[0],
            json!({ "attached": false, "config_options": [] }),
        );
        assert!(
            attempts(cx, t0 + Duration::from_secs(10)).is_empty(),
            "10 s later"
        );
        assert_eq!(
            attempts(cx, t0 + Duration::from_secs(30)).len(),
            1,
            "30 s later"
        );
    }
}

/// Delegates chosen on the New Session page, before there is a session.
mod launch_delegates {
    use super::super::delegates::{Route, RouteChange};
    use super::super::launch::{LaunchError, LaunchRequest, Prepared};
    use super::*;

    const LIST: &str = "_querymt/profile/agents";
    const READ: &str = "_querymt/session/delegateModels";
    const SET: &str = "_querymt/session/setDelegateModel";

    /// What the agent answers to [`LIST`].
    fn listed(profile: &str, delegates: &[&str]) -> Value {
        let ids = std::iter::once(&"primary").chain(delegates);
        let agents: Vec<Value> = ids.map(|id| json!({ "id": id, "name": id })).collect();
        json!({ "profile_id": profile, "agents": agents })
    }

    /// What the agent answers to [`READ`]; `coder` runs on `model`.
    fn routes(profile: &str, model: Option<&str>) -> Value {
        let model = model.map(|m| json!({ "model_id": m }));
        json!({ "session_id": "s-a", "profile_id": profile, "reasoning_effort_supported": true,
            "assignments": [{ "agent_id": "coder", "model": model }, { "agent_id": "tester" }] })
    }

    /// An agent with the profiles `alpha`, the active one, and `beta`, which
    /// both have a `coder`.
    fn agent(cx: &mut TestAppContext) -> Agent {
        let agent = Agent::new(cx);
        agent.store.update(cx, |s, _| {
            let alpha = listed("alpha", &["coder", "tester"]);
            s.set_launch_delegates_for_test("test-agent", "alpha", &alpha);
            s.runtime_mut_for_test("test-agent").auth_state.profiles = ["alpha", "beta"]
                .map(|id| super::super::Profile {
                    id: id.into(),
                    name: id.into(),
                    description: String::new(),
                })
                .into();
        });
        agent
    }

    fn choose(cx: &mut TestAppContext, agent: &Agent, delegate: &str, model: Option<&str>) {
        let route = model.map(|m| Route {
            model_id: m.into(),
            node_id: None,
        });
        let change = RouteChange {
            route,
            reasoning: None,
        };
        agent.store.update(cx, |s, cx| {
            let key = s.launch_delegates_key("test-agent").expect("a profile");
            s.set_delegate_route(&key, delegate, change, cx)
        });
    }

    fn profile(cx: &mut TestAppContext, agent: &Agent, id: &str) -> Vec<Value> {
        agent
            .store
            .update(cx, |s, cx| s.set_launch_profile("test-agent", id, cx));
        agent.sent(cx)
    }

    /// The model `coder` goes out with; `None`: nothing goes out.
    fn coder(cx: &mut TestAppContext, agent: &Agent) -> Option<String> {
        let routes = agent
            .store
            .read_with(cx, |s, _| s.launch_routes("test-agent"))?;
        let coder = routes.chosen.iter().find(|a| a.agent_id == "coder")?;
        coder.route.as_ref().map(|r| r.model_id.clone())
    }

    /// Two profiles share a role: each keeps its own choice, whatever answer
    /// comes when, and a machine of the mesh gets none.
    #[gpui_kit::test]
    fn choices_stay_with_their_profile_and_machine(cx: &mut TestAppContext) {
        let agent = agent(cx);
        choose(cx, &agent, "coder", Some("m-alpha"));
        let beta = profile(cx, &agent, "beta");
        assert_eq!(beta[0]["method"], LIST);
        assert_eq!(coder(cx, &agent), None, "beta's coder is another one");
        // Back before beta answered: alpha's choice is there without waiting.
        let alpha = profile(cx, &agent, "alpha");
        assert_eq!(coder(cx, &agent).as_deref(), Some("m-alpha"));
        agent.reply(cx, &beta[0], listed("beta", &["coder"]));
        assert_eq!(coder(cx, &agent).as_deref(), Some("m-alpha"));

        // The answer for alpha comes while beta is shown, then for a peer.
        profile(cx, &agent, "beta");
        choose(cx, &agent, "coder", Some("m-beta"));
        agent.reply(cx, &alpha[0], listed("alpha", &["coder"]));
        assert_eq!(coder(cx, &agent).as_deref(), Some("m-beta"));
        let target = |cx: &mut TestAppContext, node: Option<&str>| {
            let node = node.map(str::to_owned);
            agent
                .store
                .update(cx, |s, cx| s.set_launch_target("test-agent", node, cx));
            agent.sent(cx)
        };
        let sent = target(cx, Some("peer"));
        assert!(sent.iter().all(|r| r["method"] != LIST), "{sent:?}");
        assert_eq!(coder(cx, &agent), None);
        let beta = target(cx, None);
        assert_eq!(coder(cx, &agent).as_deref(), Some("m-beta"));

        // The role is gone from the profile, and the choice with it.
        agent.reply(cx, beta.last().unwrap(), listed("beta", &["writer"]));
        assert_eq!(coder(cx, &agent), None);
        // "Default profile" is alpha.
        profile(cx, &agent, super::super::DEFAULT_PROFILE);
        assert_eq!(coder(cx, &agent).as_deref(), Some("m-alpha"));
    }

    fn start(cx: &mut TestAppContext, agent: &Agent, prepared: Option<Prepared>) -> Launch {
        let delegates = agent
            .store
            .read_with(cx, |s, _| s.launch_routes("test-agent"));
        let request = LaunchRequest {
            delegates,
            prepared,
            ..launch_request("test-agent", "/a", "hi")
        };
        launch(cx, agent, request)
    }

    /// The one request sent, which has to be `method`.
    fn only(cx: &mut TestAppContext, agent: &Agent, method: &str) -> Value {
        let mut sent = agent.sent(cx);
        let got: Vec<&Value> = sent.iter().map(|r| &r["method"]).collect();
        assert_eq!(got, [&json!(method)]);
        sent.remove(0)
    }

    fn refuse(cx: &mut TestAppContext, agent: &Agent, request: &Value) {
        let error = json!({ "code": -32602, "message": "Invalid params",
            "data": { "message": "unknown model" } });
        agent
            .rpc
            .handle(&json!({ "id": request["id"], "error": error }).to_string());
        cx.run_until_parked();
    }

    fn refused(launched: Launch) -> super::super::launch::RefusedLaunch {
        match futures::FutureExt::now_or_never(launched).expect("finished") {
            Err(LaunchError::Refused(refused)) => *refused,
            Err(other) => panic!("{other}"),
            Ok(_) => panic!("started"),
        }
    }

    /// The first message waits until the delegates are set. When one is
    /// refused nothing is sent, and the next try goes on with that session:
    /// what was set and then taken back is cleared there.
    #[gpui_kit::test]
    fn the_first_message_waits_for_the_delegates(cx: &mut TestAppContext) {
        let agent = agent(cx);
        choose(cx, &agent, "coder", Some("m-one"));
        choose(cx, &agent, "tester", Some("gone"));
        let first = start(cx, &agent, None);
        let new = only(cx, &agent, "session/new");
        agent.reply(cx, &new, json!({ "sessionId": "s-a" }));
        let read = only(cx, &agent, READ);
        agent.reply(cx, &read, routes("alpha", None));
        let set = only(cx, &agent, SET);
        assert_eq!(set["params"]["agent_id"], "coder");
        assert_eq!(set["params"]["model_id"], "m-one");
        agent.reply(cx, &set, json!({}));
        let set = only(cx, &agent, SET);
        refuse(cx, &agent, &set);
        assert!(
            agent.sent(cx).is_empty(),
            "no message without the delegates"
        );
        let refused = refused(first);
        assert_eq!(refused.refusal.delegates[0].agent_id, "tester");
        assert!(refused.refusal.reason.contains("unknown model"));

        choose(cx, &agent, "coder", None);
        choose(cx, &agent, "tester", None);
        let second = start(cx, &agent, refused.prepared);
        let read = only(cx, &agent, READ);
        agent.reply(cx, &read, routes("alpha", Some("m-one")));
        let set = only(cx, &agent, SET);
        assert_eq!(set["params"]["agent_id"], "coder");
        assert_eq!(set["params"]["model_id"], Value::Null);
        agent.reply(cx, &set, json!({}));
        let sent = agent.sent(cx);
        let prompts = sent.iter().filter(|r| r["method"] == "session/prompt");
        assert_eq!(prompts.count(), 1);
        assert!(matches!(
            futures::FutureExt::now_or_never(second),
            Some(Ok(_))
        ));
    }

    /// A saved server edited after a refusal: the session created with its old
    /// settings is not the one the next try starts in. Unedited, it is.
    #[gpui_kit::test]
    fn an_edited_server_needs_another_session(cx: &mut TestAppContext) {
        use super::super::mcp_servers::McpForm;
        super::super::mcp_secrets::testing::install_mock();
        let agent = agent(cx);
        let save = |cx: &mut TestAppContext, id: Option<String>, command: &str| {
            let form = McpForm {
                name: "docs".into(),
                command: command.into(),
                ..McpForm::default()
            };
            let task = agent
                .store
                .update(cx, |s, cx| s.save_mcp_server(id, form, cx));
            cx.run_until_parked();
            futures::executor::block_on(task).expect("saved")
        };
        let id = save(cx, None, "/bin/docs-old");
        let start = |cx: &mut TestAppContext, prepared: Option<Prepared>| {
            let delegates = agent
                .store
                .read_with(cx, |s, _| s.launch_routes("test-agent"));
            let request = LaunchRequest {
                delegates,
                prepared,
                mcp: vec![id.clone()],
                ..launch_request("test-agent", "/a", "hi")
            };
            launch(cx, &agent, request)
        };
        choose(cx, &agent, "coder", Some("gone"));
        let mut prepared = None;
        for (edit, command) in [
            (None, Some("/bin/docs-old")),
            (None, None),
            (Some("/bin/docs-new"), Some("/bin/docs-new")),
        ] {
            if let Some(edit) = edit {
                save(cx, Some(id.clone()), edit);
            }
            let launched = start(cx, prepared);
            if let Some(command) = command {
                let new = only(cx, &agent, "session/new");
                assert_eq!(new["params"]["mcpServers"][0]["command"], command);
                agent.reply(cx, &new, json!({ "sessionId": "s-a" }));
            }
            let read = only(cx, &agent, READ);
            agent.reply(cx, &read, routes("alpha", None));
            let set = only(cx, &agent, SET);
            refuse(cx, &agent, &set);
            prepared = refused(launched).prepared;
        }
    }

    /// A choice never goes to a session of another profile, though it has the
    /// same role, nor to a role the profile lost. Without choices nothing is
    /// read, so the start does not wait for the profile.
    #[gpui_kit::test]
    fn a_choice_that_does_not_fit_is_refused(cx: &mut TestAppContext) {
        let agent = agent(cx);
        choose(cx, &agent, "coder", Some("m-one"));
        // The same session is tried again only where another choice can help.
        for (answer, again) in [
            (routes("beta", None), false),
            (
                json!({ "session_id": "s-a", "profile_id": "alpha", "assignments": [] }),
                true,
            ),
        ] {
            let launched = start(cx, &agent, None);
            let new = only(cx, &agent, "session/new");
            agent.reply(cx, &new, json!({ "sessionId": "s-a" }));
            let read = only(cx, &agent, READ);
            agent.reply(cx, &read, answer);
            assert!(agent.sent(cx).is_empty());
            assert_eq!(refused(launched).prepared.is_some(), again);
        }
        choose(cx, &agent, "coder", None);
        let _launched = start(cx, &agent, None);
        let new = only(cx, &agent, "session/new");
        agent.reply(cx, &new, json!({ "sessionId": "s-a" }));
        let sent = agent.sent(cx);
        assert_eq!(sent[0]["method"], "session/prompt", "{sent:?}");
    }
}
