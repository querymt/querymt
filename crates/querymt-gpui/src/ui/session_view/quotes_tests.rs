//! Quotes of agent replies (change `add-message-quotes`): what a send does
//! with the session's pending quotes, and the dock's quote pill and list.

use crate::session::SessionView;
use crate::session::open::{OpenSession, SessionKey};
use crate::store::AgentsStore;
use crate::ui::{Page, QmtApp};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext,
};
use serde_json::{Value, json};

struct Rig {
    handle: AnyWindowHandle,
    app: Entity<QmtApp>,
    store: Entity<AgentsStore>,
    session: Entity<OpenSession>,
    rpc: std::rc::Rc<crate::rpc::RpcClient>,
    requests: async_channel::Receiver<String>,
}

const RUN: &str = "r1";

/// The agent reply of [`view`].
const REPLY: &str = "Which database should I use? Postgres is a good default for this.";

/// A session view of `id` with a user message, one agent reply and the
/// `/compact` command.
fn view(id: &str, running: bool) -> SessionView {
    let mut view = SessionView::new("test-agent", id, "/w", "t");
    view.apply(
        &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
        "content": { "type": "text", "text": "Pick a database for the cache layer" } }),
    );
    view.apply(
        &json!({ "sessionUpdate": "agent_message_chunk", "messageId": "a1",
        "content": { "type": "text", "text": REPLY } }),
    );
    view.apply(&json!({ "sessionUpdate": "available_commands_update",
        "availableCommands": [{ "name": "compact", "description": "Compact" }] }));
    view.phase = if running { "model" } else { "idle" }.into();
    assert_eq!(view.running(), running, "the fixture's run state");
    view
}

/// The Session page of session `s1` on an agent that steers and queues, with
/// the composer focused.
fn rig(cx: &mut TestAppContext, running: bool) -> Rig {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        crate::ui::bind_keys(cx);
    });
    let mut store = crate::store::launch::peer_fixture();
    let (rpc, requests) = store.rpc_for_test("test-agent");
    store
        .runtime_mut_for_test("test-agent")
        .connection
        .capabilities = Some(json!({
        "features": { "steering": true },
        "methods": ["querymt/session/steer", "querymt/session/queue",
                    "querymt/session/runtimeState"],
    }));
    let mut session = None;
    let store = cx.update(|cx| {
        cx.new(|cx| {
            let mut store = store;
            session = Some(store.install_main_for_test(view("s1", running), cx));
            store
        })
    });
    let store2 = store.clone();
    let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
        cx.new(|cx| QmtApp::new(store2, window, cx))
    });
    cx.update_window(handle, |_, window, cx| {
        window.activate_window();
        app.update(cx, |app, cx| {
            app.go(Page::Session, cx);
            app.pane
                .update(cx, |pane, cx| pane.focus_composer(window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();
    Rig {
        handle,
        app,
        store,
        session: session.expect("the session"),
        rpc,
        requests,
    }
}

fn render(cx: &mut TestAppContext, rig: &Rig) {
    cx.run_until_parked();
    cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

fn type_text(cx: &mut TestAppContext, rig: &Rig, text: &str) {
    VisualTestContext::from_window(rig.handle, cx).simulate_input(text);
    render(cx, rig);
}

fn keys(cx: &mut TestAppContext, rig: &Rig, keys: &str) {
    VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes(keys);
    render(cx, rig);
}

/// `debug_bounds` takes a `'static` selector; ids make some of them here.
fn leak(selector: &str) -> &'static str {
    Box::leak(selector.to_owned().into_boxed_str())
}

fn click(cx: &mut TestAppContext, rig: &Rig, selector: &str) {
    let mut vcx = VisualTestContext::from_window(rig.handle, cx);
    let bounds = vcx.debug_bounds(leak(selector)).expect(selector);
    vcx.simulate_click(bounds.center(), Modifiers::none());
    render(cx, rig);
}

fn shown(cx: &mut TestAppContext, rig: &Rig, selector: &str) -> bool {
    VisualTestContext::from_window(rig.handle, cx)
        .debug_bounds(leak(selector))
        .is_some()
}

fn key(rig: &Rig, cx: &mut TestAppContext) -> SessionKey {
    rig.session.read_with(cx, |s, _| s.key.clone())
}

/// Add a pending quote to the shown session; its id.
fn quote(cx: &mut TestAppContext, rig: &Rig, text: &str, comment: &str) -> u64 {
    let key = key(rig, cx);
    let id = rig.store.update(cx, |s, cx| {
        let id = s.add_quote(&key, text.into(), cx);
        s.set_quote_comment(&key, id, comment.into(), cx);
        id
    });
    render(cx, rig);
    id
}

fn pending(cx: &mut TestAppContext, rig: &Rig) -> Vec<(String, String)> {
    let key = key(rig, cx);
    rig.store.read_with(cx, |s, _| {
        s.quotes(&key)
            .iter()
            .map(|q| (q.text.clone(), q.comment.clone()))
            .collect()
    })
}

fn composer_text(cx: &mut TestAppContext, rig: &Rig) -> String {
    rig.app.read_with(cx, |app, cx| {
        app.pane
            .read(cx)
            .composer
            .prompt
            .read(cx)
            .value()
            .to_string()
    })
}

/// What was sent: (`prompt` | `steer` | `queue`, the prompt's content). The
/// run lookup a steer makes first is answered with run [`RUN`].
fn sent(cx: &mut TestAppContext, rig: &Rig) -> Vec<(String, Vec<Value>)> {
    let mut out = Vec::new();
    loop {
        let requests: Vec<Value> = std::iter::from_fn(|| rig.requests.try_recv().ok())
            .map(|line| serde_json::from_str(&line).expect("a JSON-RPC line"))
            .collect();
        if requests.is_empty() {
            return out;
        }
        for r in requests {
            let content = r["params"]["prompt"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            match r["method"].as_str().unwrap_or_default() {
                "_querymt/session/runtimeState" => {
                    let runtime =
                        json!({ "phase": "model", "steerable": true, "active_run_id": RUN });
                    rig.rpc
                        .handle(&json!({ "id": r["id"], "result": runtime }).to_string());
                }
                "_querymt/session/steer" => out.push(("steer".into(), content)),
                "_querymt/session/queue" => out.push(("queue".into(), content)),
                "session/prompt" => out.push(("prompt".into(), content)),
                _ => {}
            }
        }
        cx.run_until_parked();
    }
}

/// The text of each sent message.
fn sent_texts(cx: &mut TestAppContext, rig: &Rig) -> Vec<(String, String)> {
    sent(cx, rig)
        .into_iter()
        .map(|(how, content)| {
            let text = content[0]["text"].as_str().unwrap_or_default().to_owned();
            (how, text)
        })
        .collect()
}

fn prompt(text: &str) -> (String, String) {
    ("prompt".into(), text.into())
}

// ---- sending (tasks 2.1, 2.2) ----------------------------------------------

#[gpui_kit::test]
fn typed_text_with_a_plain_and_a_commented_quote_is_sent(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    quote(cx, &rig, "Use SQLite?", "No, Postgres");
    quote(cx, &rig, "Step 2\nStep 3", "");
    type_text(cx, &rig, "See below");
    keys(cx, &rig, "enter");
    assert_eq!(
        sent_texts(cx, &rig),
        [prompt(
            "See below\n\n> Use SQLite?\n\nNo, Postgres\n\n> Step 2\n> Step 3"
        )]
    );
}

#[gpui_kit::test]
fn attachments_go_with_quotes(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    quote(cx, &rig, "A", "");
    rig.app.update(cx, |app, cx| {
        app.pane.update(cx, |pane, _| {
            pane.composer
                .attachments
                .push(crate::store::Attachment::from_bytes(
                    "f1".into(),
                    "notes.txt".into(),
                    "text/plain".into(),
                    b"hello",
                ));
        });
    });
    render(cx, &rig);
    keys(cx, &rig, "enter");
    let sent = sent(cx, &rig);
    assert_eq!(sent.len(), 1);
    let content = &sent[0].1;
    assert_eq!(content[0]["text"], "> A");
    assert_eq!(
        content.len(),
        2,
        "the quote's text block and the attachment"
    );
}

#[gpui_kit::test]
fn send_only_quotes_from_the_composer(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    // Empty: the send button does nothing.
    click(cx, &rig, "composer-send");
    assert!(sent(cx, &rig).is_empty());
    quote(cx, &rig, "Why?", "Explain");
    click(cx, &rig, "composer-send");
    assert_eq!(sent_texts(cx, &rig), [prompt("> Why?\n\nExplain")]);
    // The send keys too (the first prompt's turn runs, so this one steers).
    quote(cx, &rig, "Why?", "Explain");
    keys(cx, &rig, "enter");
    let texts: Vec<_> = sent_texts(cx, &rig).into_iter().map(|(_, t)| t).collect();
    assert_eq!(texts, ["> Why?\n\nExplain"]);
}

#[gpui_kit::test]
fn quotes_cleared_after_sending(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    quote(cx, &rig, "A", "");
    quote(cx, &rig, "B", "");
    assert!(shown(cx, &rig, "quotes-bubble"));
    type_text(cx, &rig, "hi");
    keys(cx, &rig, "enter");
    assert_eq!(sent_texts(cx, &rig).len(), 1);
    assert!(pending(cx, &rig).is_empty());
    assert!(!shown(cx, &rig, "quotes-bubble"));
    assert!(composer_text(cx, &rig).is_empty());
}

#[gpui_kit::test]
fn refused_send_keeps_quotes(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    quote(cx, &rig, "A", "");
    rig.store.update(cx, |s, cx| {
        s.runtime_mut_for_test("test-agent").connection.state =
            crate::store::runtime::ConnState::Idle;
        cx.notify();
    });
    render(cx, &rig);
    keys(cx, &rig, "enter");
    assert!(sent(cx, &rig).is_empty());
    assert_eq!(pending(cx, &rig), [("A".to_string(), String::new())]);
}

#[gpui_kit::test]
fn command_sent_without_quotes(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    quote(cx, &rig, "A", "");
    type_text(cx, &rig, "/compact");
    // Enter picks the command in the list, the next one sends it.
    keys(cx, &rig, "escape");
    keys(cx, &rig, "enter");
    assert_eq!(sent_texts(cx, &rig), [prompt("/compact")]);
    assert_eq!(pending(cx, &rig).len(), 1, "the quote waits");
}

#[gpui_kit::test]
fn steer_with_quotes(cx: &mut TestAppContext) {
    let rig = rig(cx, true);
    quote(cx, &rig, "Step 3", "");
    type_text(cx, &rig, "Stop here");
    keys(cx, &rig, "enter");
    assert_eq!(
        sent_texts(cx, &rig),
        [("steer".to_string(), "Stop here\n\n> Step 3".to_string())]
    );
    assert!(pending(cx, &rig).is_empty());
    let waiting = rig.session.read_with(cx, |s, _| {
        s.view
            .pending_inputs
            .iter()
            .map(|i| i.text.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(waiting, ["Stop here\n\n> Step 3"]);
}

#[gpui_kit::test]
fn switching_sessions_keeps_quotes_with_their_session(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    quote(cx, &rig, "A", "");
    let b = rig
        .store
        .update(cx, |s, cx| s.adopt_for_test(view("s2", false), cx));
    rig.app.update(cx, |app, cx| {
        app.pane.update(cx, |pane, cx| pane.show(b.clone(), cx));
    });
    render(cx, &rig);
    assert!(!shown(cx, &rig, "quotes-bubble"), "B has no quotes");
    type_text(cx, &rig, "hello");
    keys(cx, &rig, "enter");
    assert_eq!(sent_texts(cx, &rig), [prompt("hello")]);
    let a = rig.session.clone();
    rig.app.update(cx, |app, cx| {
        app.pane.update(cx, |pane, cx| pane.show(a, cx));
    });
    render(cx, &rig);
    assert_eq!(pending(cx, &rig).len(), 1);
    assert!(shown(cx, &rig, "quotes-bubble"));
}

// ---- the count pill and the list (tasks 3.1, 3.2) ---------------------------

fn bounds(
    cx: &mut TestAppContext,
    rig: &Rig,
    selector: &str,
) -> gpui_kit::Bounds<gpui_kit::Pixels> {
    VisualTestContext::from_window(rig.handle, cx)
        .debug_bounds(leak(selector))
        .expect(selector)
}

fn chrome(cx: &mut TestAppContext, rig: &Rig) -> (bool, bool) {
    rig.app.read_with(cx, |app, cx| {
        let chrome = &app.pane.read(cx).chrome;
        (chrome.quotes_open, chrome.waiting_open)
    })
}

#[gpui_kit::test]
fn count_of_pending_quotes(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    quote(cx, &rig, "A", "");
    quote(cx, &rig, "B", "");
    assert!(shown(cx, &rig, "quotes-bubble"));
    assert!(shown(cx, &rig, "quotes-count-2"));
}

#[gpui_kit::test]
fn no_pending_quotes_no_pill(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    assert!(!shown(cx, &rig, "quotes-bubble"));
}

#[gpui_kit::test]
fn list_rows_in_the_order_added(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    let a = quote(cx, &rig, "A", "");
    let b = quote(cx, &rig, "B", "");
    assert!(!shown(cx, &rig, "quotes-panel"));
    click(cx, &rig, "quotes-bubble");
    assert!(shown(cx, &rig, "quotes-panel"));
    let (ra, rb) = (
        bounds(cx, &rig, &format!("quote-row-{a}")),
        bounds(cx, &rig, &format!("quote-row-{b}")),
    );
    assert!(ra.origin.y < rb.origin.y, "A above B");
    for id in [a, b] {
        assert!(shown(cx, &rig, &format!("quote-copy-{id}")));
        assert!(shown(cx, &rig, &format!("quote-rm-{id}")));
        assert!(shown(cx, &rig, &format!("quote-comment-{id}")));
    }
    // The pill closes it again.
    click(cx, &rig, "quotes-bubble");
    assert!(!shown(cx, &rig, "quotes-panel"));
}

#[gpui_kit::test]
fn copy_a_pending_quote(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    let a = quote(cx, &rig, "A", "Yes");
    click(cx, &rig, "quotes-bubble");
    click(cx, &rig, &format!("quote-copy-{a}"));
    let copied = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some("> A\n\nYes"));
}

#[gpui_kit::test]
fn remove_a_pending_quote(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    let a = quote(cx, &rig, "A", "");
    quote(cx, &rig, "B", "");
    click(cx, &rig, "quotes-bubble");
    click(cx, &rig, &format!("quote-rm-{a}"));
    assert_eq!(pending(cx, &rig), [("B".to_string(), String::new())]);
    assert!(shown(cx, &rig, "quotes-count-1"));
}

#[gpui_kit::test]
fn removing_the_last_quote_closes_the_list(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    let a = quote(cx, &rig, "A", "");
    click(cx, &rig, "quotes-bubble");
    click(cx, &rig, &format!("quote-rm-{a}"));
    assert!(!shown(cx, &rig, "quotes-panel"));
    assert!(!shown(cx, &rig, "quotes-bubble"));
    // Quoting again does not reopen it by itself.
    quote(cx, &rig, "B", "");
    assert!(!shown(cx, &rig, "quotes-panel"));
}

#[gpui_kit::test]
fn one_dock_list_at_a_time(cx: &mut TestAppContext) {
    let rig = rig(cx, true);
    type_text(cx, &rig, "wait");
    keys(cx, &rig, "enter");
    let _ = sent(cx, &rig);
    quote(cx, &rig, "A", "");
    rig.app.update(cx, |app, cx| {
        app.pane
            .update(cx, |pane, _| pane.chrome.waiting_open = true);
    });
    render(cx, &rig);
    assert_eq!(chrome(cx, &rig), (false, true));
    click(cx, &rig, "quotes-bubble");
    assert_eq!(chrome(cx, &rig), (true, false));
    assert!(shown(cx, &rig, "quotes-panel"));
    // Escape closes the quotes list first.
    rig.app.update(cx, |app, cx| {
        assert!(app.pane.update(cx, |pane, _| pane.close_popover()));
    });
    assert_eq!(chrome(cx, &rig), (false, false));
}

#[gpui_kit::test]
fn typing_a_comment_leaves_the_draft_alone(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    type_text(cx, &rig, "Thanks");
    let a = quote(cx, &rig, "A", "");
    click(cx, &rig, "quotes-bubble");
    click(cx, &rig, &format!("quote-comment-{a}"));
    type_text(cx, &rig, "Use Postgres");
    assert_eq!(
        pending(cx, &rig),
        [("A".to_string(), "Use Postgres".to_string())]
    );
    assert_eq!(composer_text(cx, &rig), "Thanks");
    // Escape leaves the comment for the composer and closes the list.
    keys(cx, &rig, "escape");
    assert!(!shown(cx, &rig, "quotes-panel"));
    type_text(cx, &rig, "!");
    assert_eq!(composer_text(cx, &rig), "Thanks!");
    assert_eq!(pending(cx, &rig)[0].1, "Use Postgres");
}

// ---- the floating Quote pill (tasks 4.1–4.3) --------------------------------

/// Window bounds of the Markdown view whose id starts with `prefix`
/// (`md-` an agent reply, `umd-` a user message).
fn md_bounds(
    cx: &mut TestAppContext,
    rig: &Rig,
    prefix: &str,
) -> gpui_kit::Bounds<gpui_kit::Pixels> {
    let id = rig.app.read_with(cx, |app, cx| {
        app.pane
            .read(cx)
            .transcript
            .md
            .built()
            .into_iter()
            .map(|(id, _)| id)
            .find(|id| id.starts_with(prefix))
            .expect(prefix)
    });
    bounds(cx, rig, &format!("md-{id}"))
}

/// Press the left button at `from` and move to `to`; `release` ends the drag.
fn drag(
    cx: &mut TestAppContext,
    rig: &Rig,
    from: gpui_kit::Point<gpui_kit::Pixels>,
    to: gpui_kit::Point<gpui_kit::Pixels>,
    release: bool,
) {
    use gpui_kit::MouseButton;
    // A frame between the events, as a real pointer gives: the drag hit-tests
    // what the last frame painted.
    let step = |cx: &mut TestAppContext, f: &dyn Fn(&mut VisualTestContext)| {
        f(&mut VisualTestContext::from_window(rig.handle, cx));
        render(cx, rig);
    };
    step(cx, &|v| {
        v.simulate_mouse_move(from, None, Modifiers::none())
    });
    step(cx, &|v| {
        v.simulate_mouse_down(from, MouseButton::Left, Modifiers::none())
    });
    step(cx, &|v| {
        v.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none())
    });
    if release {
        step(cx, &|v| {
            v.simulate_mouse_up(to, MouseButton::Left, Modifiers::none())
        });
    }
    render(cx, rig);
}

/// Points on the first line of the view starting with `prefix`: a little
/// in from its start, and `width` further right.
fn line(
    cx: &mut TestAppContext,
    rig: &Rig,
    prefix: &str,
    width: f32,
) -> (
    gpui_kit::Point<gpui_kit::Pixels>,
    gpui_kit::Point<gpui_kit::Pixels>,
) {
    let b = md_bounds(cx, rig, prefix);
    let y = b.center().y;
    let x = b.origin.x + gpui_kit::px(2.);
    (
        gpui_kit::point(x, y),
        gpui_kit::point(x + gpui_kit::px(width), y),
    )
}

fn selected(cx: &mut TestAppContext, rig: &Rig) -> String {
    cx.update_window(rig.handle, |_, window, cx| {
        gpui_kit::base::TextSelection::selected_text(window, cx)
    })
    .unwrap()
}

fn focused_comment(cx: &mut TestAppContext, rig: &Rig, id: u64) -> bool {
    cx.update_window(rig.handle, |_, window, cx| {
        let pane = rig.app.read(cx).pane.read(cx);
        pane.composer
            .quote_comments
            .get(&id)
            .is_some_and(|c| c.is_focused(window, cx))
    })
    .unwrap()
}

fn focused(cx: &mut TestAppContext, rig: &Rig) -> Option<gpui_kit::FocusHandle> {
    cx.update_window(rig.handle, |_, window, cx| window.focused(cx))
        .unwrap()
}

#[gpui_kit::test]
fn selecting_part_of_a_reply_shows_the_quote_button(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    assert!(!shown(cx, &rig, "quote-pill"));
    let (from, to) = line(cx, &rig, "md-", 120.);
    drag(cx, &rig, from, to, true);
    assert!(!selected(cx, &rig).trim().is_empty(), "a selection");
    assert!(shown(cx, &rig, "quote-pill"));
    let pill = bounds(cx, &rig, "quote-pill");
    assert!(pill.origin.y > from.y, "below the selection's line");
}

#[gpui_kit::test]
fn no_quote_button_while_dragging(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    let (from, to) = line(cx, &rig, "md-", 120.);
    drag(cx, &rig, from, to, false);
    assert!(!shown(cx, &rig, "quote-pill"));
}

#[gpui_kit::test]
fn no_quote_button_for_a_user_message(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    let (from, to) = line(cx, &rig, "umd-", 120.);
    drag(cx, &rig, from, to, true);
    assert!(!selected(cx, &rig).trim().is_empty(), "a selection");
    assert!(!shown(cx, &rig, "quote-pill"));
}

#[gpui_kit::test]
fn quote_button_goes_with_the_selection(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    let (from, to) = line(cx, &rig, "md-", 120.);
    drag(cx, &rig, from, to, true);
    assert!(shown(cx, &rig, "quote-pill"));
    // A click elsewhere in the transcript clears the selection.
    let (elsewhere, _) = line(cx, &rig, "umd-", 0.);
    VisualTestContext::from_window(rig.handle, cx).simulate_click(elsewhere, Modifiers::none());
    render(cx, &rig);
    render(cx, &rig);
    assert!(selected(cx, &rig).trim().is_empty());
    assert!(!shown(cx, &rig, "quote-pill"));
}

#[gpui_kit::test]
fn a_selection_ending_outside_a_reply_shows_no_quote_button(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    // From the reply up into the user message above it: the selection ends
    // outside an agent reply.
    let (from, _) = line(cx, &rig, "md-", 0.);
    let (_, to) = line(cx, &rig, "umd-", 60.);
    drag(cx, &rig, from, to, true);
    assert!(!selected(cx, &rig).trim().is_empty(), "a selection");
    assert!(!shown(cx, &rig, "quote-pill"));
}

#[gpui_kit::test]
fn click_on_the_quote_button(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    let (from, to) = line(cx, &rig, "md-", 120.);
    drag(cx, &rig, from, to, true);
    let text = selected(cx, &rig).trim().to_string();
    assert!(REPLY.starts_with(&text) && !text.is_empty(), "{text:?}");
    click(cx, &rig, "quote-pill");
    let quotes = pending(cx, &rig);
    assert_eq!(quotes, [(text, String::new())]);
    assert!(shown(cx, &rig, "quotes-panel"), "the list opens");
    let id = rig
        .store
        .read_with(cx, |s, cx| s.quotes(&rig.session.read(cx).key)[0].id);
    assert!(focused_comment(cx, &rig, id), "on the new quote's comment");
    assert!(selected(cx, &rig).is_empty(), "the selection is cleared");
    assert!(!shown(cx, &rig, "quote-pill"));
}

#[gpui_kit::test]
fn alt_click_on_the_quote_button(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    let (from, to) = line(cx, &rig, "md-", 120.);
    drag(cx, &rig, from, to, true);
    let pill = bounds(cx, &rig, "quote-pill");
    let before = focused(cx, &rig);
    VisualTestContext::from_window(rig.handle, cx).simulate_click(
        pill.center(),
        Modifiers {
            alt: true,
            ..Modifiers::none()
        },
    );
    render(cx, &rig);
    assert_eq!(pending(cx, &rig).len(), 1);
    assert!(pending(cx, &rig)[0].1.is_empty(), "no comment");
    assert!(shown(cx, &rig, "quotes-count-1"));
    assert!(!shown(cx, &rig, "quotes-panel"), "the list stays closed");
    assert_eq!(focused(cx, &rig), before, "the focus stays");
    assert!(selected(cx, &rig).is_empty());
}

#[gpui_kit::test]
fn read_only_session_offers_no_quote_pill(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    rig.session.update(cx, |s, _| {
        s.view.access = Some(crate::session::SessionAccess {
            reason: Some("archived".into()),
            owner_session_id: None,
        });
    });
    render(cx, &rig);
    let (from, to) = line(cx, &rig, "md-", 120.);
    drag(cx, &rig, from, to, true);
    assert!(!selected(cx, &rig).trim().is_empty(), "a selection");
    assert!(!shown(cx, &rig, "quote-pill"));
}

#[test]
fn the_tooltip_hint_is_alt_alone() {
    let stroke = gpui_kit::Keystroke::parse("alt").expect("alt parses");
    let hint = gpui_kit::component::kbd::Kbd::format(&stroke);
    if cfg!(target_os = "macos") {
        assert_eq!(hint, "⌥");
    } else {
        assert_eq!(hint, "Alt");
    }
}

// ---- the context menu (task 5.1) --------------------------------------------

fn right_click(cx: &mut TestAppContext, rig: &Rig, at: gpui_kit::Point<gpui_kit::Pixels>) {
    use gpui_kit::MouseButton;
    let mut vcx = VisualTestContext::from_window(rig.handle, cx);
    vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    drop(vcx);
    render(cx, rig);
    render(cx, rig);
}

/// Choose the open menu's `n`th entry (from 1) with the keyboard.
fn pick(cx: &mut TestAppContext, rig: &Rig, n: usize) {
    keys(cx, rig, &format!("{} enter", vec!["down"; n].join(" ")));
    render(cx, rig);
}

/// Select part of the first line of the view starting with `prefix` and
/// open the menu on the selection; the text selected.
fn menu_on_selection(cx: &mut TestAppContext, rig: &Rig, prefix: &str) -> String {
    let (from, to) = line(cx, rig, prefix, 120.);
    drag(cx, rig, from, to, true);
    let text = selected(cx, rig);
    assert!(!text.trim().is_empty(), "a selection");
    right_click(cx, rig, gpui_kit::point((from.x + to.x) / 2., from.y));
    assert!(shown(cx, rig, "text-menu"));
    text
}

#[gpui_kit::test]
fn context_menu_on_a_selected_reply(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    // 1: Copy.
    let text = menu_on_selection(cx, &rig, "md-");
    pick(cx, &rig, 1);
    assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()), Some(text));
    // 4: Select all, after the two Quote items.
    menu_on_selection(cx, &rig, "md-");
    pick(cx, &rig, 4);
    assert_eq!(selected(cx, &rig).trim(), REPLY);
    assert!(pending(cx, &rig).is_empty(), "neither quotes");
}

#[gpui_kit::test]
fn quote_from_the_context_menu(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    let text = menu_on_selection(cx, &rig, "md-");
    pick(cx, &rig, 2);
    assert_eq!(
        pending(cx, &rig),
        [(text.trim().to_string(), String::new())]
    );
    assert!(!shown(cx, &rig, "quotes-panel"), "the list stays closed");
    assert!(selected(cx, &rig).is_empty());
}

#[gpui_kit::test]
fn quote_with_comment_from_the_context_menu(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    let text = menu_on_selection(cx, &rig, "md-");
    pick(cx, &rig, 3);
    assert_eq!(
        pending(cx, &rig),
        [(text.trim().to_string(), String::new())]
    );
    assert!(shown(cx, &rig, "quotes-panel"), "the list opens");
    let id = rig
        .store
        .read_with(cx, |s, cx| s.quotes(&rig.session.read(cx).key)[0].id);
    assert!(focused_comment(cx, &rig, id));
}

#[gpui_kit::test]
fn context_menu_without_a_reply_selection(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    // A selection in a user message: Copy, then Select all.
    menu_on_selection(cx, &rig, "umd-");
    pick(cx, &rig, 2);
    assert!(pending(cx, &rig).is_empty());
    assert_eq!(
        selected(cx, &rig).trim(),
        "Pick a database for the cache layer"
    );
    // No selection on a reply: only Select all.
    cx.update_window(rig.handle, |_, window, cx| {
        gpui_kit::base::TextSelection::clear(window, cx)
    })
    .unwrap();
    render(cx, &rig);
    let (at, _) = line(cx, &rig, "md-", 0.);
    right_click(cx, &rig, at);
    pick(cx, &rig, 1);
    assert!(pending(cx, &rig).is_empty());
    assert_eq!(selected(cx, &rig).trim(), REPLY);
}

#[gpui_kit::test]
fn read_only_session_menu_has_no_quote_items(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    rig.session.update(cx, |s, _| {
        s.view.access = Some(crate::session::SessionAccess {
            reason: Some("archived".into()),
            owner_session_id: None,
        });
    });
    render(cx, &rig);
    menu_on_selection(cx, &rig, "md-");
    // Copy, then Select all.
    pick(cx, &rig, 2);
    assert!(pending(cx, &rig).is_empty());
    assert_eq!(selected(cx, &rig).trim(), REPLY);
}

// ---- the user's own message (task 6.1) --------------------------------------

#[gpui_kit::test]
fn own_message_with_a_quote(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    quote(cx, &rig, "Use SQLite?", "No");
    type_text(cx, &rig, "See below");
    keys(cx, &rig, "enter");
    let _ = sent(cx, &rig);
    render(cx, &rig);
    // The newest user message renders the sent Markdown: the quote is a
    // blockquote (its `>` is markup, not text), the comment a paragraph.
    let shown = rig.app.read_with(cx, |app, cx| {
        let md = &app.pane.read(cx).transcript.md;
        md.built()
            .into_iter()
            .filter(|(id, text)| id.starts_with("umd-") && text.contains("See below"))
            .filter_map(|(id, _)| md.rendered(&id, cx))
            .next()
            .expect("the sent message is shown")
    });
    assert!(shown.contains("See below"), "{shown:?}");
    assert!(shown.contains("Use SQLite?"), "{shown:?}");
    assert!(shown.contains("No"), "{shown:?}");
    assert!(!shown.contains('>'), "the quote is a blockquote: {shown:?}");
}
