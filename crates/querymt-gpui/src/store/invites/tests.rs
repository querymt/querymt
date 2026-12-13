use super::*;

/// `Create invite` asks for a single-use invite named after this machine,
/// and the link can be shown again from its pending row.
#[gpui_kit::test]
fn creating_an_invite_sends_name_ttl_and_one_use(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let mut store = automations::schedule_ui_fixture();
    let (rpc, requests) = store.rpc_for_test("test-agent");
    store.runtime_mut_for_test("test-agent").mesh_state.mesh = Some(MeshStatus {
        enabled: true,
        hostname: Some("studio.local".into()),
        ..Default::default()
    });
    let store = cx.new(|_| store);
    store.update(cx, |s, cx| s.create_invite_here("test-agent", "24h", cx));
    cx.run_until_parked();
    let request = next_request(&requests);
    assert_eq!(request["method"], "_querymt/mesh/createInvite");
    assert_eq!(
        request["params"],
        json!({ "ttl": "24h", "max_uses": 1, "mesh_name": "studio.local" })
    );
    rpc.handle(
        &json!({ "id": request["id"], "result": { "url": "qmt://mesh/join/T", "invite_id": "i1" } })
            .to_string(),
    );
    cx.run_until_parked();
    store.update(cx, |s, cx| {
        let rt = s.runtime("test-agent").unwrap();
        assert_eq!(
            rt.mesh_state.last_invite.as_deref(),
            Some("qmt://mesh/join/T")
        );
        s.dismiss_invite("test-agent", cx);
        assert!(s.show_invite_link("test-agent", "i1", cx));
        assert!(!s.show_invite_link("test-agent", "older", cx));
        assert_eq!(
            s.runtime("test-agent")
                .unwrap()
                .mesh_state
                .last_invite
                .as_deref(),
            Some("qmt://mesh/join/T")
        );
    });
}

/// The Invite dialog was closed while an invite was being created: its
/// answers (a link or a failure) do not show in the next dialog, which
/// starts on its form, but the created invite's link can be shown again.
#[gpui_kit::test]
fn a_closed_invite_dialogs_answer_stays_out_of_the_next(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let mut store = automations::schedule_ui_fixture();
    let (rpc, requests) = store.rpc_for_test("test-agent");
    let store = cx.new(|_| store);
    for answer in [
        json!({ "result": { "url": "qmt://mesh/join/T", "invite_id": "i1" } }),
        json!({ "error": { "code": -32000, "message": "mesh is full" } }),
    ] {
        store.update(cx, |s, cx| s.create_invite_here("test-agent", "24h", cx));
        cx.run_until_parked();
        // Past the re-read that followed the created invite.
        let request = std::iter::from_fn(|| requests.try_recv().ok())
            .map(|m| serde_json::from_str::<Value>(&m).unwrap())
            .find(|m| m["method"] == "_querymt/mesh/createInvite")
            .expect("the create request");
        // Closed, then opened again before the answer.
        store.update(cx, |s, cx| s.dismiss_invite("test-agent", cx));
        let mut reply = answer.clone();
        reply["id"] = request["id"].clone();
        rpc.handle(&reply.to_string());
        cx.run_until_parked();
        store.read_with(cx, |s, _| {
            let rt = s.runtime("test-agent").unwrap();
            assert_eq!(rt.mesh_state.last_invite, None);
            assert_eq!(rt.mesh_state.invite_error, None);
            assert!(!s.is_pending("test-agent", "invite"));
        });
    }
    assert!(store.update(cx, |s, cx| s.show_invite_link("test-agent", "i1", cx)));
}

/// A refused invite is reported to the dialog, not the page, and the
/// request is not pending any more.
#[gpui_kit::test]
fn a_failed_invite_keeps_the_choices(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let mut store = automations::schedule_ui_fixture();
    let (rpc, requests) = store.rpc_for_test("test-agent");
    let store = cx.new(|_| store);
    store.update(cx, |s, cx| s.create_invite_here("test-agent", "168h", cx));
    cx.run_until_parked();
    assert!(store.read_with(cx, |s, _| s.is_pending("test-agent", "invite")));
    let request = next_request(&requests);
    rpc.handle(
        &json!({ "id": request["id"], "error": { "code": -32000, "message": "mesh is full" } })
            .to_string(),
    );
    cx.run_until_parked();
    store.read_with(cx, |s, _| {
        let rt = s.runtime("test-agent").unwrap();
        assert_eq!(rt.mesh_state.invite_error.as_deref(), Some("mesh is full"));
        assert_eq!(rt.action_error, None, "not on the page banner");
        assert_eq!(rt.mesh_state.last_invite, None);
        assert!(!s.is_pending("test-agent", "invite"));
    });
    // Trying again clears the old reason while it runs.
    store.update(cx, |s, cx| s.create_invite_here("test-agent", "168h", cx));
    assert_eq!(
        store.read_with(cx, |s, _| s
            .runtime("test-agent")
            .unwrap()
            .mesh_state
            .invite_error
            .clone()),
        None
    );
}
