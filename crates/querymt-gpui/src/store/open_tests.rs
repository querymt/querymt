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
            s.runtime_mut_for_test("test-agent").state = ConnState::Connected;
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

/// A mesh host that refuses the prompt for a used-up usage limit: the
/// session explains which limit, on which machine, instead of the raw error.
#[gpui_kit::test]
fn a_used_up_mesh_limit_explains_itself(cx: &mut TestAppContext) {
    let agent = Agent::new(cx);
    cx.update(|cx| {
        agent.store.update(cx, |s, _| {
            s.runtime_mut_for_test("test-agent").sessions = vec![super::SessionSummary {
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

    use super::{Agent, launch, launch_request, serve_launches};
    use crate::session::open::SessionKey;
    use crate::store::mcp_secrets::{SecretError, testing};
    use crate::store::mcp_servers::{McpForm, McpKind, McpServers};
    use crate::store::{Persisted, RemoteOwner, SessionSummary};

    fn docs() -> McpForm {
        McpForm {
            name: "docs".into(),
            command: "/usr/local/bin/docs-mcp".into(),
            args: vec!["--stdio".into()],
            ..McpForm::default()
        }
    }

    fn api() -> McpForm {
        McpForm {
            name: "api".into(),
            kind: McpKind::Url,
            url: "https://mcp.example.com/mcp?key=abc123".into(),
            headers: vec![("Authorization".into(), "Bearer token123".into())],
            ..McpForm::default()
        }
    }

    fn key(session: &str) -> SessionKey {
        SessionKey::new("test-agent", session)
    }

    /// Save `form`, as the dialog does; the id of the saved server.
    fn save(cx: &mut TestAppContext, agent: &Agent, id: Option<String>, form: McpForm) -> String {
        let task = cx.update(|cx| {
            agent
                .store
                .update(cx, |s, cx| s.save_mcp_server(id, form, cx))
        });
        cx.run_until_parked();
        futures::executor::block_on(task).expect("saved")
    }

    fn attach(cx: &mut TestAppContext, agent: &Agent, session: &str, ids: &[&String]) {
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
                rt.can_fork_sessions = true;
                rt.sessions = vec![source.clone()];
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
                agent.store.read(cx).launch_mcp(),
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
        let docs_id = save(cx, &agent, None, docs());
        let api_id = save(cx, &agent, None, api());
        cx.update(|cx| {
            agent.store.update(cx, |s, cx| {
                s.toggle_launch_mcp(&docs_id, cx);
                s.toggle_launch_mcp(&api_id, cx);
                s.toggle_launch_mcp(&api_id, cx); // unchecked again
                assert_eq!(s.launch_mcp(), std::slice::from_ref(&docs_id));
            })
        });
        let mut request = launch_request("test-agent", "/a", "hi");
        request.mcp = cx.update(|cx| agent.store.read(cx).launch_mcp().to_vec());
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
        serve_launches(cx, &agent);
        futures::FutureExt::now_or_never(task)
            .expect("finished")
            .expect("a session");

        cx.update(|cx| {
            let store = agent.store.read(cx);
            assert_eq!(
                store.mcp.attached(&key("s-a")),
                std::slice::from_ref(&docs_id)
            );
            assert!(store.launch_mcp().is_empty(), "the choice is used up");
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
                s.runtime_mut_for_test("test-agent").sessions = vec![SessionSummary {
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
                s.runtime_mut_for_test("test-agent").capabilities = Some(json!({
                    "features": { "session_mcp_replace": true },
                    "methods": ["querymt/session/tools"],
                }));
            })
        });
        assert_eq!(caps(cx, &agent, "both"), (true, true));
        cx.update(|cx| {
            agent.store.update(cx, |s, _| {
                s.runtime_mut_for_test("test-agent").capabilities = Some(json!({
                    "features": { "session_mcp_replace": false },
                    "methods": ["querymt/session/tools"],
                }));
            })
        });
        assert_eq!(caps(cx, &agent, "inventory"), (false, true));
    }
}
