use super::*;
use gpui_kit::AppContext as _;

fn adopt(
    store: &Entity<AgentsStore>,
    cx: &mut gpui_kit::TestAppContext,
    agent: &str,
    id: &str,
) -> Entity<OpenSession> {
    cx.update(|cx| {
        store.update(cx, |s, cx| {
            s.adopt(SessionView::new(agent, id, "/w", "title"), cx)
        })
    })
}

#[gpui_kit::test]
fn a_dropped_session_is_pruned_with_its_subscription(cx: &mut gpui_kit::TestAppContext) {
    let store = cx.new(|_| automations::schedule_ui_fixture());
    let key = SessionKey::new("a", "s1");
    let session = adopt(&store, cx, "a", "s1");
    cx.update(|cx| {
        store.update(cx, |s, _| {
            assert_eq!(s.live_session(&key), Some(session.clone()));
            assert_eq!(s.open_sessions.len(), (1, 1));
        })
    });

    // Nobody shows the session any more: the weak entry is stale until
    // someone asks for it, and then it goes, subscription included.
    drop(session);
    cx.run_until_parked();
    cx.update(|cx| {
        store.update(cx, |s, _| {
            assert_eq!(s.open_sessions.len(), (1, 1), "still indexed");
            assert!(s.open_sessions.get(&key).is_none());
            assert!(s.open_sessions.live_keys().is_empty());
            assert!(s.live_session(&key).is_none());
            assert_eq!(s.open_sessions.len(), (0, 0), "pruned");
        })
    });
}

#[gpui_kit::test]
fn adopting_the_same_key_again_points_the_index_at_the_new_entity(
    cx: &mut gpui_kit::TestAppContext,
) {
    let store = cx.new(|_| automations::schedule_ui_fixture());
    let key = SessionKey::new("a", "s1");
    let first = adopt(&store, cx, "a", "s1");
    let second = adopt(&store, cx, "a", "s1");
    assert_ne!(first.entity_id(), second.entity_id());
    cx.update(|cx| {
        store.update(cx, |s, _| {
            assert_eq!(s.open_sessions.len(), (1, 1));
            assert_eq!(s.live_session(&key), Some(second.clone()));
        })
    });
}

#[gpui_kit::test]
fn open_sessions_are_found_by_key_and_by_agent(cx: &mut gpui_kit::TestAppContext) {
    let store = cx.new(|_| automations::schedule_ui_fixture());
    let _held = [
        adopt(&store, cx, "a", "s1"),
        adopt(&store, cx, "a", "s2"),
        adopt(&store, cx, "b", "s3"),
    ];
    cx.update(|cx| {
        let s = store.read(cx);
        assert_eq!(s.open_sessions.all().count(), 3);
        assert_eq!(s.open_sessions.live_keys().len(), 3);
        assert_eq!(s.open_session_count("a", cx), 2);
        assert_eq!(s.open_session_count("b", cx), 1);
        assert_eq!(s.open_session_count("c", cx), 0);
        assert!(
            s.with_session(&SessionKey::new("b", "s3"), cx, |v| v.session_id.clone())
                == Some("s3".to_string())
        );
        assert!(
            s.with_session(&SessionKey::new("b", "s1"), cx, |_| ())
                .is_none()
        );
    });
}
