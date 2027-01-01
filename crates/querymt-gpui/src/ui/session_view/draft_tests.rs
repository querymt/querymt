//! One draft for each session: text and files stay with the session they
//! were written for.

use gpui_kit::{AppContext as _, Entity, TestAppContext};
use serde_json::{Value, json};

use super::split_send_tests::{Rig, choose, keys, render, rig, text, type_text, window};
use crate::session::SessionView;
use crate::session::open::{OpenSession, SessionKey, SessionRef};
use crate::ui::session_pane::SessionPane;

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

fn enable_side_questions(cx: &mut TestAppContext, rig: &Rig) -> Entity<crate::store::AgentsStore> {
    let store = rig.app.read_with(cx, |app, _| app.store.clone());
    store.update(cx, |store, _| {
        let capabilities = store
            .runtime_mut_for_test("test-agent")
            .connection
            .capabilities
            .as_mut()
            .unwrap();
        capabilities["methods"].as_array_mut().unwrap().extend([
            json!("querymt/session/btw"),
            json!("querymt/session/btwCancel"),
        ]);
    });
    store
}

fn find_request(rig: &Rig, method: &str) -> Value {
    std::iter::from_fn(|| rig.requests.try_recv().ok())
        .map(|wire| serde_json::from_str::<Value>(&wire).unwrap())
        .find(|request| request["method"] == method)
        .expect(method)
}

#[gpui_kit::test]
fn explain_a_session_owned_elsewhere(cx: &mut TestAppContext) {
    let rig = rig(cx, false, false);
    enable_side_questions(cx, &rig);
    let session = rig
        .app
        .read_with(cx, |app, cx| app.main_session_for_test(cx))
        .unwrap();
    session.update(cx, |s, cx| {
        s.view.remote_link = Some(crate::session::RemoteLink {
            node_id: "other-owner".into(),
            node_label: None,
            detached: None,
        });
        cx.notify();
    });
    type_text(cx, &rig, "/btw Check the owner");
    attach(cx, &rig);
    keys(cx, &rig, "enter");
    assert!(rig.requests.try_recv().is_err());
    pane(cx, &rig).read_with(cx, |pane, cx| {
        let blocked = pane
            .readiness(Some(&crate::ui::slash::btw_command()), cx)
            .unwrap_err();
        assert_eq!(blocked.reason(), crate::store::btw::ELSEWHERE);
    });
    assert_eq!(files(cx, &rig), 1);
    assert_eq!(text(cx, &rig), "/btw Check the owner");
    session.update(cx, |s, cx| {
        s.view.remote_link = None;
        cx.notify();
    });
    render(cx, &rig);
    keys(cx, &rig, "enter");
    assert_eq!(
        find_request(&rig, "_querymt/session/btw")["params"]["sessionId"],
        "s1"
    );
}

#[gpui_kit::test]
fn switch_and_dismiss(cx: &mut TestAppContext) {
    let rig = rig(cx, true, false);
    let store = enable_side_questions(cx, &rig);
    let key = SessionKey::new("test-agent", "s1");
    let open = |cx: &mut TestAppContext, session| {
        pane(cx, &rig).update(cx, |pane, cx| {
            pane.open(
                SessionRef {
                    key: SessionKey::new("test-agent", session),
                    cwd: "/w".into(),
                    title: "t".into(),
                },
                cx,
            )
        });
        render(cx, &rig);
        for wire in std::iter::from_fn(|| rig.requests.try_recv().ok()) {
            let request: Value = serde_json::from_str(&wire).unwrap();
            if request["method"] == "session/load" {
                rig.rpc
                    .handle(&json!({"id":request["id"],"result":{}}).to_string());
            }
        }
        render(cx, &rig);
    };
    let row = |cx: &mut TestAppContext| {
        gpui_kit::VisualTestContext::from_window(rig.handle, cx).debug_bounds("btw-answer")
    };
    type_text(cx, &rig, "/btw Just here");
    keys(cx, &rig, "enter");
    let ask = find_request(&rig, "_querymt/session/btw");
    let id = ask["params"]["requestId"].clone();
    rig.rpc
        .handle(&json!({"id":ask["id"],"result":{"requestId":id}}).to_string());
    render(cx, &rig);
    let notify = |cx: &mut TestAppContext, update: Value| {
        store.update(cx, |s, cx| {
            s.notify_for_test(
                "test-agent",
                "_querymt/session/btwUpdate",
                json!({
                    "sessionId":"s1", "requestId":id, "update":update
                }),
                cx,
            )
        });
        render(cx, &rig);
    };
    open(cx, "s2");
    notify(cx, answer_chunk("Only in A"));
    assert!(row(cx).is_none());
    open(cx, "s1");
    assert!(row(cx).is_some());
    store.read_with(cx, |s, _| {
        assert_eq!(s.btw_visible(&key).unwrap().text, "Only in A")
    });
    open(cx, "s2");
    notify(cx, answer_finished());
    assert!(row(cx).is_none());
    open(cx, "s1");
    let bounds = row(cx).unwrap();
    let mut view = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
    let point = gpui_kit::point(
        bounds.right() - gpui_kit::px(21.),
        bounds.origin.y + gpui_kit::px(17.),
    );
    view.simulate_click(point, gpui_kit::Modifiers::none());
    render(cx, &rig);
    assert!(row(cx).is_none());
    store.read_with(cx, |s, _| assert!(s.btw_visible(&key).is_none()));
}

#[gpui_kit::test]
fn keep_edits_across_a_delayed_reply(cx: &mut TestAppContext) {
    let rig = rig(cx, true, false);
    let store = enable_side_questions(cx, &rig);
    let key = SessionKey::new("test-agent", "s1");
    let quote = store.update(cx, |s, cx| s.add_quote(&key, "Synthetic quote".into(), cx));
    type_text(cx, &rig, "/btw Original draft");
    keys(cx, &rig, "enter");
    let ask = find_request(&rig, "_querymt/session/btw");
    type_text(cx, &rig, " with newer text");
    attach(cx, &rig);
    store.update(cx, |s, cx| {
        s.set_quote_comment(&key, quote, "New comment".into(), cx)
    });
    let two = second_session(cx, &rig);
    show(cx, &rig, &two);
    let id = &ask["params"]["requestId"];
    rig.rpc
        .handle(&json!({"id":ask["id"],"result":{"requestId":id}}).to_string());
    render(cx, &rig);
    assert_eq!(text(cx, &rig), "");
    pane(cx, &rig).update(cx, |pane, cx| {
        pane.open(
            SessionRef {
                key: key.clone(),
                cwd: "/w".into(),
                title: "t".into(),
            },
            cx,
        )
    });
    render(cx, &rig);
    assert_eq!(text(cx, &rig), "/btw Original draft with newer text");
    assert_eq!(files(cx, &rig), 1);
    store.read_with(cx, |s, _| {
        assert_eq!(s.quotes(&key)[0].comment, "New comment");
        assert_eq!(s.btw_visible(&key).unwrap().question, "Original draft");
    });
}

#[gpui_kit::test]
fn reject_the_mixed_draft_locally(cx: &mut TestAppContext) {
    let rig = rig(cx, false, false);
    let store = rig.app.read_with(cx, |app, _| app.store.clone());
    let key = SessionKey::new("test-agent", "s1");
    store.update(cx, |s, cx| {
        s.runtime_mut_for_test("test-agent").connection.capabilities =
            Some(json!({"methods": ["querymt/session/btw", "querymt/session/btwCancel"]}));
        s.edit_draft(
            &key,
            |draft| {
                for (id, mime) in [("json", "application/json"), ("zip", "application/zip")] {
                    draft.attachments.push(crate::store::Attachment::from_bytes(
                        id.into(),
                        id.into(),
                        mime.into(),
                        b"synthetic",
                    ));
                }
            },
            cx,
        );
    });
    render(cx, &rig);
    type_text(cx, &rig, "/btw Is this an archive?");
    keys(cx, &rig, "enter");
    assert!(rig.requests.try_recv().is_err());
    assert_eq!(files(cx, &rig), 2);
    assert_eq!(text(cx, &rig), "/btw Is this an archive?");
    store.read_with(cx, |s, _| assert_eq!(s.btw_error(&key), Some("Only pictures, PDFs and text files can go with /btw. Remove the other files and try again.")));
    store.update(cx, |s, cx| {
        s.edit_draft(
            &key,
            |draft| draft.attachments.retain(|file| file.id != "zip"),
            cx,
        );
    });
    render(cx, &rig);
    assert_eq!(files(cx, &rig), 1);
    assert_eq!(text(cx, &rig), "/btw Is this an archive?");
    store.read_with(cx, |s, _| assert_eq!(s.btw_error(&key), None));
    assert!(rig.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn disconnect_keeps_visible_answers_and_restores_unanswered_input(cx: &mut TestAppContext) {
    use crate::store::btw::Terminal;
    for (delta, done) in [
        ("", false),
        ("**Partial** answer", false),
        ("Finished", true),
    ] {
        let rig = rig(cx, false, false);
        let store = enable_side_questions(cx, &rig);
        let key = SessionKey::new("test-agent", "s1");
        let quote = store.update(cx, |s, cx| s.add_quote(&key, "Context".into(), cx));
        type_text(cx, &rig, "/btw Check this");
        attach(cx, &rig);
        keys(cx, &rig, "enter");
        let ask = find_request(&rig, "_querymt/session/btw");
        let id = ask["params"]["requestId"].clone();
        rig.rpc
            .handle(&json!({"id":ask["id"],"result":{"requestId":id}}).to_string());
        render(cx, &rig);
        type_text(cx, &rig, "New draft");
        store.update(cx, |s, cx| {
            for update in std::iter::once(answer_chunk(delta)).chain(done.then(answer_finished)) {
                s.notify_for_test(
                    "test-agent",
                    "_querymt/session/btwUpdate",
                    json!({
                        "sessionId":"s1", "requestId":id, "update":update
                    }),
                    cx,
                );
            }
        });
        render(cx, &rig);
        if delta.starts_with("**") {
            pane(cx, &rig).read_with(cx, |pane, cx| {
                assert_eq!(
                    pane.transcript
                        .md
                        .rendered(&format!("btw-markdown:{}", id.as_str().unwrap()), cx)
                        .as_deref()
                        .map(str::trim),
                    Some("Partial answer")
                );
            });
        }
        store.update(cx, |s, cx| {
            s.disconnect("test-agent", cx);
            s.disconnect("test-agent", cx);
        });
        store.read_with(cx, |s, _| {
            let answer = s.btw_visible(&key).unwrap();
            assert_eq!(answer.text, delta);
            assert!(matches!(
                (&answer.terminal, done),
                (Some(Terminal::Done), true) | (Some(Terminal::Interrupted), false)
            ));
            let draft = s.draft(&key).unwrap();
            if delta.is_empty() {
                assert_eq!(draft.text, "/btw Check this\n\nNew draft");
                assert_eq!(draft.attachments.len(), 1);
                assert_eq!(
                    s.quotes(&key).iter().map(|q| q.id).collect::<Vec<_>>(),
                    [quote]
                );
            } else {
                assert_eq!(draft.text, "New draft");
                assert!(draft.attachments.is_empty() && s.quotes(&key).is_empty());
            }
        });
    }
}

#[gpui_kit::test]
fn restore_a_refused_question(cx: &mut TestAppContext) {
    let rig = rig(cx, true, false);
    let store = rig.app.read_with(cx, |app, _| app.store.clone());
    let key = SessionKey::new("test-agent", "s1");
    let quote = store.update(cx, |s, cx| {
        let runtime = s.runtime_mut_for_test("test-agent");
        runtime.connection.capabilities =
            Some(json!({"methods": ["querymt/session/btw", "querymt/session/btwCancel"]}));
        let quote = s.add_quote(&key, "Synthetic quote".into(), cx);
        s.set_quote_comment(&key, quote, "Synthetic comment".into(), cx);
        s.edit_draft(
            &key,
            |draft| {
                draft.attachments.push(crate::store::Attachment::from_bytes(
                    "pdf".into(),
                    "test.pdf".into(),
                    "application/pdf".into(),
                    b"%PDF-1.7",
                ));
            },
            cx,
        );
        quote
    });
    render(cx, &rig);
    type_text(cx, &rig, "/btw What happened?");
    keys(cx, &rig, "enter");
    let sent: Vec<Value> = std::iter::from_fn(|| rig.requests.try_recv().ok())
        .map(|line| serde_json::from_str(&line).unwrap())
        .collect();
    let request = sent
        .iter()
        .find(|r| r["method"] == "_querymt/session/btw")
        .expect("side send during a run");
    assert!(
        sent.iter()
            .all(|r| r["method"] != "session/prompt" && r["method"] != "_querymt/session/queue")
    );
    let content = &request["params"]["prompt"];
    assert_eq!(
        content[0]["text"],
        "> Synthetic quote\n\nSynthetic comment\n\n---\n\nWhat happened?"
    );
    assert_eq!(content[1]["resource"]["mimeType"], "application/pdf");
    assert_eq!(text(cx, &rig), "/btw What happened?");
    assert_eq!(store.read_with(cx, |s, _| s.quotes(&key)[0].id), quote);
    let id = &request["params"]["requestId"];
    rig.rpc
        .handle(&json!({"id":request["id"], "result":{"requestId": id}}).to_string());
    render(cx, &rig);
    assert_eq!(text(cx, &rig), "");
    type_text(cx, &rig, "intervening draft");
    attach(cx, &rig);
    store.update(cx, |s, cx| {
        for update in [
            answer_chunk(" \n"),
            answer_failed("PDF not supported by this adapter"),
        ] {
            let params = json!({"sessionId":"s1", "requestId":id, "update":update});
            s.notify_for_test("test-agent", "_querymt/session/btwUpdate", params, cx);
        }
    });
    render(cx, &rig);
    assert_eq!(text(cx, &rig), "/btw What happened?\n\nintervening draft");
    assert_eq!(files(cx, &rig), 2);
    store.read_with(cx, |s, _| {
        assert_eq!(s.quotes(&key)[0].comment, "Synthetic comment");
        assert!(matches!(s.btw_visible(&key).unwrap().terminal.as_ref(), Some(crate::store::btw::Terminal::Failed(reason)) if reason == "PDF not supported by this adapter"));
    });
    assert!(
        rig.requests.try_recv().is_err(),
        "restoring never resubmits"
    );

    keys(cx, &rig, "enter");
    let ask = find_request(&rig, "_querymt/session/btw");
    let id = ask["params"]["requestId"].clone();
    rig.rpc
        .handle(&json!({"id":ask["id"],"result":{"requestId":id}}).to_string());
    render(cx, &rig);
    type_text(cx, &rig, "new ordinary draft");
    store.update(cx, |s, cx| {
        for update in [
            answer_chunk("Visible response"),
            answer_failed("Interrupted"),
        ] {
            let params = json!({"sessionId":"s1", "requestId":id, "update":update});
            s.notify_for_test("test-agent", "_querymt/session/btwUpdate", params, cx);
        }
    });
    render(cx, &rig);
    assert_eq!(text(cx, &rig), "new ordinary draft");
    assert_eq!(files(cx, &rig), 0);
    store.read_with(cx, |s, _| {
        assert!(s.quotes(&key).is_empty());
        assert_eq!(s.btw_visible(&key).unwrap().text, "Visible response");
    });
    assert!(rig.requests.try_recv().is_err());
}

fn answer_chunk(text: &str) -> Value {
    json!({"sessionUpdate":"agent_message_chunk", "messageId":"fixture-answer", "content":{"type":"text", "text":text}})
}

fn answer_finished() -> Value {
    json!({"sessionUpdate":"state_update", "state":"idle", "stopReason":"end_turn"})
}

fn answer_failed(message: &str) -> Value {
    json!({"sessionUpdate":"state_update", "state":"idle", "stopReason":"error", "error":{"code":-32603, "message":message}})
}

fn pane(cx: &mut TestAppContext, rig: &Rig) -> Entity<SessionPane> {
    rig.app.read_with(cx, |app, _| app.pane.clone())
}

/// Show the chat that has not started yet, as the quick panel does.
fn show_none(cx: &mut TestAppContext, rig: &Rig) {
    let pane = pane(cx, rig);
    cx.update_window(rig.handle, |_, window, cx| {
        pane.update(cx, |pane, cx| {
            pane.clear(cx);
            pane.sync_draft(window, cx);
        })
    })
    .unwrap();
}

/// Open the file chooser from the composer of `rig`.
fn open_chooser(cx: &mut TestAppContext, rig: &Rig) {
    pane(cx, rig).update(cx, crate::ui::start::attach_files);
}

/// Choose a file in the chooser that is open.
fn choose_file(cx: &mut TestAppContext, rig: &Rig) {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    cx.simulate_path_prompt_response(|_| Some(vec![file.into()]));
    render(cx, rig);
}

/// A chosen file goes to the draft whose composer asked for it, also when
/// that shows another session by then or is closed. It is dropped
/// when its session was deleted.
#[gpui_kit::test]
fn a_file_goes_to_the_draft_that_asked(cx: &mut TestAppContext) {
    let rig = rig(cx, false, false);
    let one = rig
        .app
        .read_with(cx, |app, cx| app.main_session_for_test(cx))
        .expect("a session is shown");
    let two = second_session(cx, &rig);
    let kept = |cx: &mut TestAppContext, session: &Entity<OpenSession>| {
        let key = session.read_with(cx, |o, _| o.key.clone());
        let store = rig.app.read_with(cx, |app, _| app.store.clone());
        store.read_with(cx, |s, _| s.draft(&key).map_or(0, |d| d.attachments.len()))
    };

    open_chooser(cx, &rig);
    show(cx, &rig, &two);
    choose_file(cx, &rig);
    assert_eq!((kept(cx, &one), kept(cx, &two)), (1, 0));
    assert_eq!(files(cx, &rig), 0);

    // The chat that has not started yet.
    show_none(cx, &rig);
    open_chooser(cx, &rig);
    show(cx, &rig, &two);
    choose_file(cx, &rig);
    assert_eq!((kept(cx, &two), files(cx, &rig)), (0, 0));
    show_none(cx, &rig);
    assert_eq!(files(cx, &rig), 1);

    // The quick panel closes, and its composer goes, when the chooser opens.
    let store = rig.app.read_with(cx, |app, _| app.store.clone());
    let (panel, composer) = crate::ui::test_window::open(cx, None, |window, cx| {
        cx.new(|cx| SessionPane::new(store.clone(), Default::default(), window, cx))
    });
    cx.update_window(panel, |_, window, cx| {
        composer.update(cx, |pane, cx| {
            pane.show(two.clone(), cx);
            pane.sync_draft(window, cx);
            crate::ui::start::attach_files(pane, cx);
        });
        window.remove_window();
        drop(composer);
    })
    .unwrap();
    choose_file(cx, &rig);
    assert_eq!(kept(cx, &two), 1);

    show(cx, &rig, &one);
    open_chooser(cx, &rig);
    store.update(cx, |s, cx| {
        let rt = s.runtime_mut_for_test("test-agent");
        rt.catalog.can_delete_sessions = true;
        s.delete_session("test-agent", "s1", cx);
    });
    cx.run_until_parked();
    let request = std::iter::from_fn(|| rig.requests.try_recv().ok())
        .map(|line| serde_json::from_str::<Value>(&line).unwrap())
        .find(|r| r["method"] == "session/delete")
        .expect("the session is deleted");
    rig.rpc
        .handle(&json!({ "id": request["id"], "result": {} }).to_string());
    render(cx, &rig);
    choose_file(cx, &rig);
    show_none(cx, &rig);
    assert_eq!(kept(cx, &one), 0);
    assert_eq!(files(cx, &rig), 1, "the next chat has only its own file");
}

/// Two windows add a file each before either is drawn again: both files stay.
#[gpui_kit::test]
fn files_of_two_windows_add_up(cx: &mut TestAppContext) {
    let rig = rig(cx, false, false);
    let (store, one) = rig.app.read_with(cx, |app, cx| {
        (app.store.clone(), app.main_session_for_test(cx))
    });
    let other = window(cx, store, rig.rpc.clone(), rig.requests.clone());
    show(cx, &other, &one.expect("a session is shown"));
    let panes = [pane(cx, &other), pane(cx, &rig)];
    cx.update(|cx| {
        for pane in panes {
            pane.update(cx, |pane, cx| {
                let picture = (vec![1, 2, 3], "image/png", "png");
                crate::ui::start::attach_images(pane, vec![picture], cx)
            });
        }
    });
    render(cx, &rig);
    render(cx, &other);
    assert_eq!((files(cx, &rig), files(cx, &other)), (2, 2));
}

/// Returned files come before newer ones, with or without a text.
#[test]
fn returned_files_come_first() {
    let file = |name: &str| {
        crate::store::Attachment::from_bytes(name.into(), name.into(), "text/plain".into(), b"x")
    };
    for text in ["", "returned"] {
        let mut draft = crate::store::drafts::Draft {
            text: "typed".into(),
            attachments: vec![file("newer")],
            edit: 0,
        };
        draft.put_back(text.into(), vec![file("first"), file("second")]);
        let names: Vec<&str> = draft.attachments.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["first", "second", "newer"], "{text:?}");
        assert!(draft.text.starts_with(text) && draft.text.ends_with("typed"));
    }
}
