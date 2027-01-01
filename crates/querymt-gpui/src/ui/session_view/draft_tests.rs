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

#[gpui_kit::test]
fn browser_image_paste_stays_with_its_original_draft(cx: &mut TestAppContext) {
    use crate::ui::start::{BrowserImagePaste, browser_image_fits, handle_browser_image_paste};
    use gpui_kit::ImageFormat;
    use std::sync::{Arc, OnceLock};

    let rig = rig(cx, false, false);
    let one = rig
        .app
        .read_with(cx, |app, cx| app.main_session_for_test(cx))
        .expect("a session is shown");
    let two = second_session(cx, &rig);
    let pane = pane(cx, &rig);
    let capture = |cx: &mut TestAppContext| {
        let origin = Arc::new(OnceLock::new());
        pane.update(cx, |pane, cx| {
            handle_browser_image_paste(pane, &BrowserImagePaste::Capture(origin.clone()), cx);
        });
        *origin.get().expect("the composer has a draft")
    };
    let complete = |cx: &mut TestAppContext, origin| {
        pane.update(cx, |pane, cx| {
            handle_browser_image_paste(
                pane,
                &BrowserImagePaste::Ready {
                    origin,
                    images: vec![(ImageFormat::Png, None), (ImageFormat::Png, Some(vec![1]))],
                },
                cx,
            );
        });
    };
    assert!(browser_image_fits(10_485_760.0));
    assert!(!browser_image_fits(10_485_761.0));

    let delayed = capture(cx);
    show(cx, &rig, &two);
    complete(cx, delayed);
    assert_eq!(files(cx, &rig), 0);
    assert!(pane.read_with(cx, |pane, _| pane.composer.attach_error.is_none()));
    show(cx, &rig, &one);
    complete(cx, delayed);
    assert_eq!(files(cx, &rig), 0);

    let current = capture(cx);
    complete(cx, current);
    assert_eq!(files(cx, &rig), 1);
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.composer.attachments[0].name, "pasted-image-2.png");
        assert_eq!(
            pane.composer.attach_error.as_deref(),
            Some("pasted-image-1.png: attachments must be 10 MiB or smaller.")
        );
    });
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
