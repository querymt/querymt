use super::*;

/// Streamed content does not re-read the session list; an update that may
/// change a listed session (a title, a new tool call) still does.
#[test]
fn streamed_updates_do_not_re_read_the_session_list() {
    let update = |kind: &str| json!({ "sessionId": "s", "update": { "sessionUpdate": kind } });
    for kind in [
        "agent_message_chunk",
        "agent_thought_chunk",
        "user_message_chunk",
        "tool_call_update",
        "usage_update",
        "plan",
        "available_commands_update",
    ] {
        assert!(is_streamed_update(&update(kind)), "{kind}");
    }
    for kind in ["tool_call", "session_info_update", "current_mode_update"] {
        assert!(!is_streamed_update(&update(kind)), "{kind}");
    }
    assert!(!is_streamed_update(&json!({ "sessionId": "s" })));
}

#[test]
fn reconnect_backs_off_like_the_web_client() {
    let ms: Vec<u128> = (0..8).map(|a| reconnect_delay(a).as_millis()).collect();
    assert_eq!(ms, [250, 500, 1000, 2000, 4000, 8000, 8000, 8000]);
}

/// An extension call answered after its connection was replaced changes
/// nothing: no error, no `then`, and the same action started on the new
/// connection stays pending.
#[gpui_kit::test]
fn ext_answer_from_an_old_connection_is_ignored(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let store = cx.new(|_| automations::schedule_ui_fixture());
    let (old_rpc, old_requests) =
        cx.update(|cx| store.update(cx, |s, _| s.rpc_for_test("test-agent")));
    cx.update(|cx| {
        store.update(cx, |s, cx| {
            s.create_invite("test-agent", "1h", None, None, cx)
        })
    });
    cx.run_until_parked();
    let old_invite: Value = serde_json::from_str(&old_requests.try_recv().unwrap()).unwrap();

    // Reconnect: the old request fails as the old client closes, and the
    // same action starts on the new connection before that failure lands.
    let (rpc, requests) = cx.update(|cx| {
        store.update(cx, |s, cx| {
            s.disconnect("test-agent", cx);
            let link = s.rpc_for_test("test-agent");
            s.runtime_mut_for_test("test-agent").connection.state = ConnState::Connected;
            s.create_invite("test-agent", "1h", None, None, cx);
            link
        })
    });
    cx.run_until_parked();
    // A late answer to the old request cannot reach the new client either.
    old_rpc.handle(&json!({ "id": old_invite["id"], "result": { "url": "old" } }).to_string());
    cx.run_until_parked();
    cx.update(|cx| {
        let rt = store.read(cx).runtime("test-agent").unwrap();
        assert_eq!(rt.action_error, None, "the old failure is not reported");
        assert!(
            rt.pending.contains("invite"),
            "the new call is still in flight"
        );
        assert_eq!(rt.mesh_state.last_invite, None);
    });

    // The current connection's answer applies as usual.
    let invite: Value = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
    assert_eq!(invite["method"], "_querymt/mesh/createInvite");
    rpc.handle(&json!({ "id": invite["id"], "result": { "url": "new" } }).to_string());
    cx.run_until_parked();
    cx.update(|cx| {
        let rt = store.read(cx).runtime("test-agent").unwrap();
        assert!(!rt.pending.contains("invite"));
        assert_eq!(rt.mesh_state.last_invite.as_deref(), Some("new"));
    });
}

/// A transport thread that panics says nothing: the end of its channel fails
/// the agent and the requests that wait for it.
#[gpui_kit::test]
fn a_connection_that_ends_without_a_reason_fails(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let links = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let opened = links.clone();
    transport::fake::install(move |_| {
        let (outgoing, requests) = async_channel::unbounded();
        let (inbound, incoming) = async_channel::unbounded();
        opened.borrow_mut().push((requests, inbound));
        Some(transport::Connection {
            outgoing,
            incoming,
            pid: None,
            exit: None,
        })
    });
    let store = cx.new(|_| automations::schedule_ui_fixture());
    cx.update(|cx| store.update(cx, |s, cx| s.connect("test-agent", cx)));
    cx.run_until_parked();
    let state =
        |cx: &mut gpui_kit::TestAppContext| cx.update(|cx| store.read(cx).state("test-agent"));
    assert_eq!(state(cx), ConnState::Connecting);
    links.borrow_mut().clear();
    cx.run_until_parked();
    assert!(matches!(state(cx), ConnState::Failed(_)), "{:?}", state(cx));
}
