// Not `super::*`: GPUI's prelude brings its own `test` attribute.
use super::{
    DEFAULT_PROFILE, OWNER_DEFAULT_PROFILE, Value, WorktreeMode, WorktreeSupport, json,
    new_session_params, remote_session_params, session_cwd, worktree_support,
};

#[test]
fn new_session_meta_carries_profile_and_worktree() {
    assert_eq!(
        new_session_params("/w", DEFAULT_PROFILE, WorktreeMode::Local, Vec::new()),
        json!({ "cwd": "/w", "mcpServers": [] })
    );
    let p = new_session_params(
        "/w",
        "review",
        WorktreeMode::WorktreeWithChanges,
        Vec::new(),
    );
    assert_eq!(
        p.pointer("/_meta/querymt/profile_id"),
        Some(&json!("review"))
    );
    assert_eq!(
        p.pointer("/_meta/querymt/sessionWorkspace"),
        Some(&json!({ "execution": "worktree", "includeLocalChanges": true }))
    );
    let w = new_session_params("/w", DEFAULT_PROFILE, WorktreeMode::Worktree, Vec::new());
    assert_eq!(w.pointer("/_meta/querymt/profile_id"), None);
    assert_eq!(
        w.pointer("/_meta/querymt/sessionWorkspace/execution"),
        Some(&json!("worktree"))
    );
}

/// The request each launch target sends first.
fn first_launch_request(
    cx: &mut gpui_kit::TestAppContext,
    setup: impl FnOnce(&mut super::AgentsStore),
) -> Value {
    use gpui_kit::AppContext as _;
    let (sender, requests) = async_channel::unbounded();
    let store = cx.new(|_| {
        let mut store = crate::store::automations::schedule_ui_fixture();
        let rt = store.runtime.get_mut("test-agent").unwrap();
        rt.connection.rpc = Some(crate::rpc::RpcClient::new(sender));
        rt.connection.capabilities = Some(json!({ "methods": ["querymt/remote/createSession"] }));
        rt.worktrees = Some(WorktreeSupport::default());
        rt.mesh_state.mesh_nodes = vec![crate::store::MeshNode {
            id: "thor-id".into(),
            label: "thor".into(),
            active_sessions: 0,
            capabilities: Vec::new(),
            transport: "iroh".into(),
        }];
        setup(&mut store);
        store
    });
    let task = cx.update(|cx| {
        store.update(cx, |s, cx| {
            let placement = s.placement();
            s.launch(request("test-agent", "/work", "hi", placement), cx)
        })
    });
    cx.run_until_parked();
    let first = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
    drop(task);
    first
}

fn request(
    agent: &str,
    cwd: &str,
    prompt: &str,
    placement: super::Placement,
) -> super::LaunchRequest {
    super::LaunchRequest {
        agent_id: agent.into(),
        cwd: cwd.into(),
        prompt: prompt.into(),
        attachments: Vec::new(),
        placement,
        model: None,
        reasoning: None,
        mode: None,
        mcp: Vec::new(),
        delegates: None,
        prepared: None,
    }
}

#[gpui_kit::test]
fn launch_targets_a_peer_or_a_worktree(cx: &mut gpui_kit::TestAppContext) {
    let peer = first_launch_request(cx, |s| {
        assert_eq!(s.launch_targets("test-agent").len(), 2);
        s.launch.target = Some("thor-id".into());
        s.launch.remote_profile = Some("coder".into());
        s.launch.worktree = WorktreeMode::Worktree;
    });
    assert_eq!(peer["method"], "_querymt/remote/createSession");
    assert_eq!(peer["params"]["node_id"], "thor-id");
    assert_eq!(peer["params"]["profile_id"], "coder");
    // A peer never gets worktree placement.
    assert!(peer["params"].get("_meta").is_none());

    let local = first_launch_request(cx, |s| {
        s.launch.worktree = WorktreeMode::WorktreeWithChanges
    });
    assert_eq!(local["method"], "session/new");
    assert_eq!(
        local.pointer("/params/_meta/querymt/sessionWorkspace/includeLocalChanges"),
        Some(&json!(true))
    );

    // Without worktree support the choice is not sent.
    let plain = first_launch_request(cx, |s| {
        s.launch.worktree = WorktreeMode::Worktree;
        s.runtime.get_mut("test-agent").unwrap().worktrees = None;
    });
    assert!(plain["params"].get("_meta").is_none());
}

#[gpui_kit::test]
fn placeholder_names_the_peer_while_creating(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let store = cx.new(|_| super::peer_fixture());
    cx.update(|cx| {
        store.update(cx, |s, _| {
            s.launch.target = Some("thor-id".into());
            let placement = s.placement();
            let progress = super::LaunchProgress {
                busy: true,
                creating_on: s.creating_on("test-agent", &placement),
                ..Default::default()
            };
            assert_eq!(progress.label(), "Creating session on thor…");
            // On the agent's own machine there is no peer to name.
            assert_eq!(
                s.creating_on("test-agent", &super::Placement::local()),
                None
            );
            assert_eq!(
                super::LaunchProgress::default().label(),
                "Creating session…"
            );
        })
    });
}

#[gpui_kit::test]
fn launch_checks_the_peer_profile_still_exists(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let store = cx.new(|_| super::peer_fixture());
    let (rpc, requests) = cx.update(|cx| store.update(cx, |s, _| s.rpc_for_test("test-agent")));
    let launch = |cx: &mut gpui_kit::TestAppContext| {
        let task = cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.launch.target = Some("thor-id".into());
                s.launch.remote_profile = Some("coder".into());
                let placement = s.placement();
                s.launch(request("test-agent", "/w", "hi", placement), cx)
            })
        });
        cx.run_until_parked();
        task
    };
    let next = || -> Value { serde_json::from_str(&requests.try_recv().unwrap()).unwrap() };
    let reply = |request: &Value, profiles: Value| {
        rpc.handle(
            &json!({ "id": request["id"], "result": { "node_id": "thor-id", "profiles": profiles } })
                .to_string(),
        );
    };

    // The peer dropped the profile: no session is created.
    let task = launch(cx);
    let check = next();
    assert_eq!(check["method"], "_querymt/profiles");
    assert_eq!(check["params"]["node_id"], "thor-id");
    reply(&check, json!([{ "id": "reviewer" }]));
    cx.run_until_parked();
    assert!(requests.try_recv().is_err());
    assert!(matches!(
        futures::FutureExt::now_or_never(task),
        Some(Err(super::LaunchError::PeerProfileGone))
    ));
    store.read_with(cx, |s, _| {
        // The Start options see the fresh list.
        let listed = &s.peer_profiles("test-agent", "thor-id").unwrap().profiles;
        assert_eq!(listed[0].id, "reviewer");
    });

    // Still there: the session is created with it.
    let _task = launch(cx);
    let check = next();
    reply(&check, json!([{ "id": "coder" }]));
    cx.run_until_parked();
    let create = next();
    assert_eq!(create["method"], "_querymt/remote/createSession");
    assert_eq!(create["params"]["profile_id"], "coder");
}

/// Only a clear no makes a peer unusable; it is then listed last.
#[gpui_kit::test]
fn only_a_clear_no_denies_a_target(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let granted = |sessions: bool| {
        json!({ "status": "granted", "quotas": [], "effective": { "mode": "custom",
            "sessions": sessions, "filesystem": false, "shell": false, "providers": [] } })
    };
    let store = cx.new(|_| super::peer_fixture());
    store.update(cx, |s, _| {
        for (incoming, denied) in [
            (json!({ "status": "denied" }), true),
            (granted(false), true),
            (granted(true), false),
            (json!({ "status": "unavailable" }), false),
            (json!({ "status": "incompatible" }), false),
            (Value::Null, false),
        ] {
            super::share_for_test(s, "freya-id", incoming.clone());
            let targets = s.launch_targets("test-agent");
            let ids: Vec<_> = targets.iter().map(|t| t.node_id.as_deref()).collect();
            let order = if denied {
                [None, Some("thor-id"), Some("freya-id")]
            } else {
                [None, Some("freya-id"), Some("thor-id")]
            };
            assert_eq!(ids, order, "{incoming}");
            let freya = targets.iter().find(|t| t.label == "freya").unwrap();
            assert_eq!(freya.denied, denied, "{incoming}");
        }
    });
}

/// The peer's refusal comes after it was chosen (its sharing is unknown):
/// the choice stays, and both the options and a launch say it in words.
#[gpui_kit::test]
fn a_refusal_after_choosing_is_said_in_words(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let store = cx.new(|_| super::peer_fixture());
    let (rpc, requests) = cx.update(|cx| store.update(cx, |s, _| s.rpc_for_test("test-agent")));
    let refuse = |cx: &mut gpui_kit::TestAppContext| {
        let request: Value = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
        let error = json!({ "code": -32000, "message": "mesh access denied",
            "data": { "code": "mesh_access_denied" } });
        rpc.handle(&json!({ "id": request["id"], "error": error }).to_string());
        cx.run_until_parked();
        request["method"].as_str().unwrap().to_owned()
    };
    let words = super::LaunchError::SessionsNotShared("thor".into());
    assert!(!words.to_string().contains("denied"));

    let task = cx.update(|cx| {
        store.update(cx, |s, cx| {
            s.launch.target = Some("thor-id".into());
            let placement = s.placement();
            s.launch(request("test-agent", "/w", "hi", placement), cx)
        })
    });
    cx.run_until_parked();
    assert_eq!(refuse(cx), "_querymt/remote/createSession");
    let launched = futures::FutureExt::now_or_never(task).expect("the launch ended");
    assert_eq!(launched.err(), Some(words.clone()));

    store.update(cx, |s, cx| {
        assert_eq!(s.launch_target_denied("test-agent"), None);
        s.set_launch_target("test-agent", Some("thor-id".into()), cx);
    });
    cx.run_until_parked();
    assert_eq!(refuse(cx), "_querymt/profiles");
    store.read_with(cx, |s, _| {
        assert_eq!(s.launch_target_denied("test-agent"), Some(words));
        assert_eq!(s.launch.target.as_deref(), Some("thor-id"));
    });
}

/// A first prompt (by launch) and a later one (by send) both go through
/// `start_prompt`: each carries its `client_prompt_id` and each turn ends
/// in `finish_prompt`, which clears `prompting`.
#[gpui_kit::test]
fn launch_and_send_start_prompts_the_same_way(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;

    use crate::session::open::Delivery;

    let store = cx.new(|_| crate::store::automations::schedule_ui_fixture());
    let (rpc, requests) = cx.update(|cx| store.update(cx, |s, _| s.rpc_for_test("test-agent")));

    // Answer everything but `session/prompt`, which is returned to the
    // test (its reply ends the turn).
    let pump = |cx: &mut gpui_kit::TestAppContext| -> Vec<Value> {
        let mut prompts = Vec::new();
        loop {
            cx.run_until_parked();
            let Ok(text) = requests.try_recv() else { break };
            let request: Value = serde_json::from_str(&text).unwrap();
            match request["method"].as_str() {
                Some("session/prompt") => prompts.push(request),
                Some("session/new") => {
                    let reply = json!({ "id": request["id"], "result": { "sessionId": "s1" } });
                    rpc.handle(&reply.to_string());
                }
                _ => {
                    let reply = json!({ "id": request["id"], "result": {} });
                    rpc.handle(&reply.to_string());
                }
            }
        }
        prompts
    };
    let shown: std::rc::Rc<
        std::cell::RefCell<Option<gpui_kit::Entity<crate::session::open::OpenSession>>>,
    > = Default::default();
    let prompting = |cx: &mut gpui_kit::TestAppContext| {
        shown
            .borrow()
            .as_ref()
            .map(|session| session.read_with(cx, |o, _| o.view.prompting))
    };
    let prompt_id = |request: &Value| {
        let params = &request["params"];
        assert_eq!(params["sessionId"], "s1");
        params
            .pointer("/_meta/querymt/client_prompt_id")
            .and_then(Value::as_str)
            .expect("client_prompt_id")
            .to_owned()
    };
    let finish = |cx: &mut gpui_kit::TestAppContext, request: &Value| {
        let reply = json!({ "id": request["id"], "result": { "stopReason": "end_turn" } });
        rpc.handle(&reply.to_string());
        cx.run_until_parked();
    };

    let launched = cx.update(|cx| {
        store.update(cx, |s, cx| {
            s.launch(
                request("test-agent", "/w", "first", super::Placement::local()),
                cx,
            )
        })
    });
    let first = pump(cx);
    // The caller gets the session and shows it.
    let session = futures::FutureExt::now_or_never(launched)
        .expect("launch finished")
        .expect("session");
    *shown.borrow_mut() = Some(session);
    assert_eq!(first.len(), 1);
    let first_id = prompt_id(&first[0]);
    assert_eq!(prompting(cx), Some(true));
    finish(cx, &first[0]);
    assert_eq!(prompting(cx), Some(false));

    cx.update(|cx| {
        let session = shown.borrow().clone().expect("shown");
        store.update(cx, |s, cx| {
            s.send_prompt(&session, "second".into(), Vec::new(), Delivery::Steer, cx)
        })
    });
    let second = pump(cx);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0]["method"], "session/prompt");
    let second_id = prompt_id(&second[0]);
    assert_ne!(first_id, second_id);
    assert_eq!(prompting(cx), Some(true));
    finish(cx, &second[0]);
    assert_eq!(prompting(cx), Some(false));
}

#[test]
fn peer_detail_hides_unknown_transport() {
    assert_eq!(super::peer_detail("unknown", 16), "16 active sessions");
    assert_eq!(super::peer_detail("", 0), "No active sessions");
    assert_eq!(super::peer_detail("iroh", 1), "1 active session · iroh");
}

#[test]
fn remote_session_omits_owner_default_profile() {
    let p = remote_session_params("n1", "/srv", None);
    assert_eq!(p, json!({ "node_id": "n1", "cwd": "/srv", "attach": true }));
    let p = remote_session_params("n1", "/srv", Some(OWNER_DEFAULT_PROFILE));
    assert!(p.get("profile_id").is_none());
    let p = remote_session_params("n1", "/srv", Some("coder"));
    assert_eq!(p["profile_id"], "coder");
}

#[test]
fn reads_worktree_support_and_session_cwd() {
    let parse = |s: &str| serde_json::from_str::<Value>(s).unwrap();
    let init = parse(
        r#"{"agentCapabilities":{"_meta":{"querymt":{"workspace":{"supported":true,"handoff":true}}}}}"#,
    );
    assert_eq!(
        worktree_support(&init),
        Some(WorktreeSupport {
            handoff: true,
            ..Default::default()
        })
    );
    assert_eq!(worktree_support(&json!({})), None);
    let created = parse(r#"{"_meta":{"querymt":{"sessionWorkspace":{"sessionCwd":"/wt/a"}}}}"#);
    assert_eq!(session_cwd(&created).as_deref(), Some("/wt/a"));
}

#[test]
fn new_session_params_send_only_non_default_profiles() {
    let plain = new_session_params("/w", DEFAULT_PROFILE, WorktreeMode::Local, Vec::new());
    assert_eq!(plain, json!({ "cwd": "/w", "mcpServers": [] }));
    let bound = new_session_params("/w", "review", WorktreeMode::Local, Vec::new());
    assert_eq!(
        bound.pointer("/_meta/querymt/profile_id"),
        Some(&json!("review"))
    );
}
