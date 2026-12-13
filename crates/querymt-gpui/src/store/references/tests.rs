use super::*;

fn lookup(entries: Value) -> querymt_agent_session_core::reference::LookupResponse {
    serde_json::from_value(json!({ "sessions": entries })).unwrap()
}

#[test]
fn an_invalidated_glance_is_forgotten_and_a_read_in_flight_goes_stale() {
    use querymt_agent_session_core::reference::SessionGlance;
    let mut refs = DelegateReferences::default();
    let first = refs.begin_glance("s").unwrap();
    assert!(refs.begin_glance("s").is_none(), "one read at a time");
    refs.invalidate_glance("s");
    // The read that began before the invalidation ends: its answer is dropped.
    assert!(
        refs.finish_glance("s", first, Some(SessionGlance::default()), true, 0.)
            .is_none()
    );
    assert!(refs.cached_glance("s", 0.).is_none());

    let second = refs.begin_glance("s").unwrap();
    assert_eq!(second, first + 1);
    assert!(
        refs.finish_glance("s", second, Some(SessionGlance::default()), true, 10.)
            .is_some()
    );
    assert!(refs.cached_glance("s", 10.).is_some());
    refs.invalidate_glance("s");
    assert!(refs.cached_glance("s", 11.).is_none());
}

#[test]
fn a_local_glance_expires_and_a_remote_one_is_not_cached() {
    use querymt_agent_session_core::reference::SessionGlance;
    let mut refs = DelegateReferences::default();
    let local = refs.begin_glance("local").unwrap();
    refs.finish_glance("local", local, Some(SessionGlance::default()), true, 100.);
    assert!(
        refs.cached_glance("local", 100. + REFERENCE_TTL_MS - 1.)
            .is_some()
    );
    assert!(
        refs.cached_glance("local", 100. + REFERENCE_TTL_MS)
            .is_none()
    );

    // A remote glance is returned but never kept: its owner decides each time.
    let remote = refs.begin_glance("remote").unwrap();
    let glance = refs.finish_glance(
        "remote",
        remote,
        Some(SessionGlance::default()),
        false,
        100.,
    );
    assert!(glance.is_some() && refs.cached_glance("remote", 100.).is_none());
    // The read ended, so the next one may begin.
    assert!(refs.begin_glance("remote").is_some());
}

#[test]
fn a_session_deleted_during_a_glance_read_is_not_cached() {
    use querymt_agent_session_core::reference::SessionGlance;
    let mut refs = DelegateReferences::default();
    let revision = refs.begin_glance("abc").unwrap();
    refs.deleted.insert("abc".into());
    assert!(
        refs.finish_glance("abc", revision, Some(SessionGlance::default()), true, 0.)
            .is_none()
    );
    assert!(refs.glances.is_empty());
}

#[test]
fn a_lookup_miss_is_remembered_until_it_expires() {
    let mut refs = DelegateReferences::default();
    assert!(refs.wants("x", 0.));
    assert!(refs.want(vec!["x".into()]), "the first want starts a scan");
    assert!(!refs.want(vec!["y".into()]), "a scan is running");
    assert!(!refs.wants("x", 0.), "already queued");

    let batch = refs.next_batch(10).unwrap();
    assert_eq!(batch.len(), 2);
    // The agent answers without `x` (and `y`): both are misses for a while.
    assert!(refs.apply_lookup("a", &batch, Some(lookup(json!([]))), 100.));
    assert!(!refs.wants("x", 100.));
    assert!(refs.wants("x", 100. + REFERENCE_TTL_MS));
    // Nothing queued: the scan ends and the next want starts one again.
    assert!(refs.next_batch(10).is_none());
    assert!(refs.want(vec!["z".into()]));

    // No answer at all (the request failed) is no news for the views.
    let batch = refs.next_batch(10).unwrap();
    assert!(!refs.apply_lookup("a", &batch, None, 200.));
}

#[test]
fn a_found_reference_replaces_an_ambiguous_one() {
    let mut refs = DelegateReferences::default();
    let batch = vec!["s1".to_string()];
    refs.apply_lookup(
        "a",
        &batch,
        Some(lookup(
            json!([{ "sessionId": "s1", "status": "ambiguous" }]),
        )),
        0.,
    );
    assert!(refs.ambiguous.contains("s1") && refs.sessions.is_empty());

    refs.apply_lookup(
        "a",
        &batch,
        Some(lookup(
            json!([{ "sessionId": "s1", "status": "found", "location": "local",
            "title": "Delegate", "cwd": "/work", "forkOrigin": "delegation" }]),
        )),
        1.,
    );
    assert!(!refs.ambiguous.contains("s1"));
    let found = &refs.sessions["s1"];
    assert_eq!(
        (
            found.cwd.as_str(),
            found.title.as_str(),
            found.agent_id.as_str()
        ),
        ("/work", "Delegate", "a")
    );

    // An id that was not asked for, or was deleted, is ignored.
    refs.deleted.insert("s2".into());
    refs.apply_lookup(
        "a",
        &["s2".to_string()],
        Some(lookup(
            json!([{ "sessionId": "s2", "status": "found", "location": "local" },
                           { "sessionId": "s3", "status": "found", "location": "local" }]),
        )),
        2.,
    );
    assert!(!refs.sessions.contains_key("s2") && !refs.sessions.contains_key("s3"));
}

#[gpui_kit::test]
fn rendered_messages_share_exact_discovery(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let agent = "test-agent";
    let id = "01a17a64-9b92-7769-9277-2cebc12467da";
    let other = "01a17a64-9b92-7769-9277-2cebc12467db";
    let store = cx.new(|_| automations::schedule_ui_fixture());
    let (rpc, requests) = cx.update(|cx| {
        store.update(cx, |s, _| {
            let pair = s.rpc_for_test(agent);
            s.runtime.get_mut(agent).unwrap().connection.capabilities =
                Some(json!({"methods": ["querymt/session/lookup"]}));
            pair
        })
    });
    let discover = |cx: &mut gpui_kit::TestAppContext, ids: &[&str]| {
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.discover_delegate_references(
                    agent,
                    &ids.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
                    cx,
                )
            })
        });
        cx.run_until_parked();
    };
    discover(cx, &[id]);
    discover(cx, &[id, other]);
    cx.executor().advance_clock(Duration::from_millis(16));
    cx.run_until_parked();
    let req: Value = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
    assert_eq!(req["method"], "_querymt/session/lookup");
    let ids = req["params"]["sessionIds"].as_array().unwrap();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&json!(id)) && ids.contains(&json!(other)));
    assert!(req["params"].get("includeLastTurn").is_none());
    discover(cx, &[other]);
    assert!(requests.is_empty());
    rpc.handle(&json!({"id": req["id"], "result": {"sessions": [
        {"sessionId": id, "status": "found", "location": "local", "title": "Delegate", "cwd": "/work", "forkOrigin": "delegation"},
        {"sessionId": other, "status": "notFound"}
    ]}}).to_string());
    cx.run_until_parked();
    cx.update(|cx| {
        let store = store.read(cx);
        assert_eq!(store.session_reference(agent, id).unwrap().cwd, "/work");
        assert!(store.session_reference(agent, other).is_none());
        assert!(store.all_sessions().is_empty());
    });
    discover(cx, &[id, other]);
    assert!(requests.is_empty());
}

#[gpui_kit::test]
fn a_local_glance_is_reused_until_invalidated(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let agent = "test-agent";
    let id = "01a17a64-9b92-7769-9277-2cebc12467da";
    let store = cx.new(|_| automations::schedule_ui_fixture());
    let (rpc, requests) = cx.update(|cx| {
        store.update(cx, |s, _| {
            let pair = s.rpc_for_test(agent);
            s.runtime_mut_for_test(agent).connection.capabilities =
                Some(json!({"methods": ["querymt/session/lookup"]}));
            pair
        })
    });
    let summary = SessionSummary::from_list_entry(agent, &json!({"sessionId": id}));
    let request = |cx: &mut gpui_kit::TestAppContext| {
        cx.update(|cx| store.update(cx, |s, cx| s.load_reference_glance(&summary, cx).unwrap()))
    };
    let mut first = request(cx);
    cx.run_until_parked();
    let req: Value = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
    rpc.handle(&json!({"id": req["id"], "result": {"sessions": [{"sessionId": id, "status": "found", "location": "local", "title": null, "cwd": null, "lastTurn": {"completedAt": "2026-01-01T00:00:00Z", "replyExcerpt": "done"}}]}}).to_string());
    cx.run_until_parked();
    assert!(
        first
            .try_recv()
            .unwrap()
            .unwrap()
            .unwrap()
            .last_turn
            .is_some()
    );
    let mut cached = request(cx);
    assert!(
        cached
            .try_recv()
            .unwrap()
            .unwrap()
            .unwrap()
            .last_turn
            .is_some()
    );
    assert!(requests.is_empty());
    cx.update(|cx| {
        store.update(cx, |s, _| {
            s.invalidate_reference_glance(&SessionKey::new(agent, id))
        })
    });
    let _fresh = request(cx);
    cx.run_until_parked();
    assert!(
        requests.try_recv().is_ok(),
        "a rewritten session must be read again"
    );
}

#[gpui_kit::test]
fn an_older_agent_keeps_known_references_usable(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    let agent = "test-agent";
    let known = "01a17a64-9b92-7769-9277-2cebc12467da";
    let unknown = "01a17a64-9b92-7769-9277-2cebc12467db";
    let store = cx.new(|_| automations::schedule_ui_fixture());
    let (_rpc, requests) = cx.update(|cx| {
        store.update(cx, |s, cx| {
            let pair = s.rpc_for_test(agent);
            s.runtime.get_mut(agent).unwrap().catalog.sessions.push(
                SessionSummary::from_list_entry(agent, &json!({"sessionId": known})),
            );
            s.discover_delegate_references(agent, &[known.into(), unknown.into()], cx);
            pair
        })
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    cx.update(|cx| {
        let s = store.read(cx);
        assert!(s.session_reference(agent, known).is_some());
        assert!(s.session_reference(agent, unknown).is_none());
    });
    assert!(requests.is_empty());
}

#[test]
fn owning_connection_wins_without_guessing_across_connections() {
    let id = "01a17a64-9b92-7769-9277-2cebc12467da";
    let mut store = automations::schedule_ui_fixture();
    let listed = |agent| AgentRuntime {
        connection: Connection {
            state: ConnState::Connected,
            ..Default::default()
        },
        catalog: Catalog {
            sessions: vec![SessionSummary::from_list_entry(
                agent,
                &json!({"sessionId": id}),
            )],
            ..Default::default()
        },
        ..AgentRuntime::default()
    };
    store.runtime.insert("a".into(), listed("a"));
    assert_eq!(
        store.session_reference("test-agent", id).unwrap().agent_id,
        "a"
    );
    store.runtime.insert("b".into(), listed("b"));
    assert!(store.session_reference("test-agent", id).is_none());
    assert_eq!(
        store
            .session_reference("b", &id.to_ascii_uppercase())
            .unwrap()
            .agent_id,
        "b"
    );
}
