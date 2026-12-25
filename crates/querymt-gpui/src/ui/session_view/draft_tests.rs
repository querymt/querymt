//! One draft for each session: text and files stay with the session they
//! were written for.

use gpui_kit::{Entity, TestAppContext};
use serde_json::{Value, json};

use super::split_send_tests::{Rig, choose, keys, render, rig, text, type_text, window};
use crate::session::SessionView;
use crate::session::open::{OpenSession, SessionKey, SessionRef};

/// Session `s2` beside the rig's `s1`, held open.
fn second_session(cx: &mut TestAppContext, rig: &Rig) -> Entity<OpenSession> {
    let store = rig.app.read_with(cx, |app, _| app.store.clone());
    store.update(cx, |s, cx| {
        s.install_main_for_test(SessionView::new("test-agent", "s2", "/w", "t"), cx)
    })
}

fn show(cx: &mut TestAppContext, rig: &Rig, session: &Entity<OpenSession>) {
    rig.app.update(cx, |app, cx| {
        app.pane
            .update(cx, |pane, cx| pane.show(session.clone(), cx))
    });
    render(cx, rig);
}

/// Paste a picture into the composer.
fn attach(cx: &mut TestAppContext, rig: &Rig) {
    rig.app.update(cx, |app, cx| {
        app.pane.update(cx, |pane, cx| {
            let picture = (vec![1, 2, 3], "image/png", "png");
            crate::ui::start::attach_images(pane, vec![picture], cx)
        })
    });
    render(cx, rig);
}

fn files(cx: &mut TestAppContext, rig: &Rig) -> usize {
    rig.app
        .read_with(cx, |app, cx| app.pane.read(cx).composer.attachments.len())
}

/// Text and files wait where they were written, in every window; sending
/// empties the draft of that session only, and undo stays inside it.
#[gpui_kit::test]
fn a_draft_stays_with_its_session(cx: &mut TestAppContext) {
    let rig = rig(cx, false, false);
    let one = rig
        .app
        .read_with(cx, |app, cx| app.main_session_for_test(cx))
        .expect("a session is shown");
    let two = second_session(cx, &rig);
    type_text(cx, &rig, "for one");
    attach(cx, &rig);

    show(cx, &rig, &two);
    assert_eq!((text(cx, &rig).as_str(), files(cx, &rig)), ("", 0));
    type_text(cx, &rig, "for two");

    show(cx, &rig, &one);
    assert_eq!((text(cx, &rig).as_str(), files(cx, &rig)), ("for one", 1));
    type_text(cx, &rig, "!");
    assert_eq!(text(cx, &rig), "for one!", "typing goes on at the end");
    keys(cx, &rig, "ctrl-z ctrl-z");
    assert_eq!(text(cx, &rig), "for one", "undo keeps to this draft");

    keys(cx, &rig, "enter");
    assert_eq!((text(cx, &rig).as_str(), files(cx, &rig)), ("", 0));
    show(cx, &rig, &two);
    assert_eq!(text(cx, &rig), "for two");

    let store = rig.app.read_with(cx, |app, _| app.store.clone());
    let other = window(cx, store, rig.rpc.clone(), rig.requests.clone());
    show(cx, &other, &two);
    assert_eq!(text(cx, &other), "for two", "the draft is the session's");
}

/// A message the agent refused comes back to its session, before what was
/// typed since, although the user looks at another session by then.
#[gpui_kit::test]
fn an_undelivered_message_comes_back(cx: &mut TestAppContext) {
    let rig = rig(cx, true, false);
    type_text(cx, &rig, "keep me");
    choose(cx, &rig, true);
    attach(cx, &rig);
    keys(cx, &rig, "enter");
    let request = std::iter::from_fn(|| rig.requests.try_recv().ok())
        .map(|line| serde_json::from_str::<Value>(&line).unwrap())
        .find(|r| r["method"] == "_querymt/session/queue")
        .expect("the message was queued");
    type_text(cx, &rig, "and this");
    let two = second_session(cx, &rig);
    show(cx, &rig, &two);

    let refused = json!({ "id": request["id"], "error": { "code": -32000, "message": "no" } });
    rig.rpc.handle(&refused.to_string());
    render(cx, &rig);
    assert_eq!((text(cx, &rig).as_str(), files(cx, &rig)), ("", 0));
    rig.app.update(cx, |app, cx| {
        let one = SessionRef {
            key: SessionKey::new("test-agent", "s1"),
            cwd: "/w".into(),
            title: "t".into(),
        };
        app.pane.update(cx, |pane, cx| pane.open(one, cx))
    });
    render(cx, &rig);
    assert_eq!(text(cx, &rig), "keep me\n\nand this");
    assert_eq!(files(cx, &rig), 1);
}
