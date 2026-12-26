//! The split send button and the delivery keys of a running session's
//! composer: Steer by default, the chevron's menu changes the choice without
//! sending, Alt (Option) shows and sends the other delivery once (Steer <->
//! Queue) with the send keys or a click, and the keys follow the Keybindings
//! setting.

use crate::session::SessionView;
use crate::store::AgentsStore;
use crate::store::prefs::SendShortcut;
use crate::ui::{Page, QmtApp};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext,
};
use serde_json::{Value, json};

use super::Delivery;

pub(super) struct Rig {
    pub(super) handle: AnyWindowHandle,
    pub(super) app: Entity<QmtApp>,
    /// The agent's side: answers the run lookup a steer makes first.
    pub(super) rpc: std::rc::Rc<crate::rpc::RpcClient>,
    pub(super) requests: async_channel::Receiver<String>,
}

/// The active run the agent reports, which a steer must name.
const RUN: &str = "r1";

/// The Session page of a session that is running (or idle) on an agent that
/// steers and queues, with the app's key bindings and the composer focused.
pub(super) fn rig(cx: &mut TestAppContext, running: bool, loading: bool) -> Rig {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        crate::ui::bind_keys(cx);
    });
    let mut view = SessionView::new("test-agent", "s1", "/w", "t");
    if running {
        view.phase = "model".into();
    }
    view.loading = loading;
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
    let store = cx.update(|cx| {
        cx.new(|cx| {
            let mut store = store;
            store.install_main_for_test(view, cx);
            store
        })
    });
    window(cx, store, rpc, requests)
}

/// A window on `store` showing the session, with the composer focused.
pub(super) fn window(
    cx: &mut TestAppContext,
    store: Entity<AgentsStore>,
    rpc: std::rc::Rc<crate::rpc::RpcClient>,
    requests: async_channel::Receiver<String>,
) -> Rig {
    let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
        cx.new(|cx| QmtApp::new(store, window, cx))
    });
    cx.update_window(handle, |_, window, cx| {
        // The window has the keyboard, as when the user types in it.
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
        rpc,
        requests,
    }
}

pub(super) fn render(cx: &mut TestAppContext, rig: &Rig) {
    cx.run_until_parked();
    cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

pub(super) fn type_text(cx: &mut TestAppContext, rig: &Rig, text: &str) {
    VisualTestContext::from_window(rig.handle, cx).simulate_input(text);
    render(cx, rig);
}

pub(super) fn keys(cx: &mut TestAppContext, rig: &Rig, keys: &str) {
    VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes(keys);
    render(cx, rig);
}

fn click(cx: &mut TestAppContext, rig: &Rig, selector: &'static str) {
    let mut vcx = VisualTestContext::from_window(rig.handle, cx);
    let bounds = vcx.debug_bounds(selector).expect(selector);
    vcx.simulate_click(bounds.center(), Modifiers::none());
    render(cx, rig);
}

fn shown(cx: &mut TestAppContext, rig: &Rig, selector: &'static str) -> bool {
    VisualTestContext::from_window(rig.handle, cx)
        .debug_bounds(selector)
        .is_some()
}

pub(super) fn text(cx: &mut TestAppContext, rig: &Rig) -> String {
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

fn composer_focused(cx: &mut TestAppContext, rig: &Rig) -> bool {
    cx.update_window(rig.handle, |_, window, cx| {
        let prompt = rig.app.read(cx).pane.read(cx).composer.prompt.clone();
        gpui_kit::Focusable::focus_handle(&prompt, cx).is_focused(window)
    })
    .unwrap()
}

fn delivery(cx: &mut TestAppContext, rig: &Rig) -> Delivery {
    rig.app
        .read_with(cx, |app, cx| app.pane.read(cx).delivery(cx))
}

fn set_send_shortcut(cx: &mut TestAppContext, rig: &Rig, shortcut: SendShortcut) {
    cx.update(|cx| {
        let store = rig.app.read(cx).store.clone();
        store.update(cx, |s, cx| {
            s.update_prefs(|p| p.send_shortcut = shortcut, cx)
        });
    });
    render(cx, rig);
}

/// What the composer sent: `steer`, `queue` or `prompt`, each with its full
/// text. A steer first reads the active run: the lookup is answered with a
/// steerable run [`RUN`] and is not counted; the `steer` request that
/// follows is, and must name that run.
fn sent(cx: &mut TestAppContext, rig: &Rig) -> Vec<(String, String)> {
    let mut out = Vec::new();
    loop {
        let requests: Vec<Value> = std::iter::from_fn(|| rig.requests.try_recv().ok())
            .map(|line| serde_json::from_str(&line).expect("a JSON-RPC line"))
            .collect();
        if requests.is_empty() {
            return out;
        }
        for r in requests {
            let text = r["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            match r["method"].as_str().unwrap_or_default() {
                "_querymt/session/runtimeState" => {
                    let runtime =
                        json!({ "phase": "model", "steerable": true, "active_run_id": RUN });
                    rig.rpc
                        .handle(&json!({ "id": r["id"], "result": runtime }).to_string());
                }
                "_querymt/session/steer" => {
                    assert_eq!(r["params"]["expected_run_id"], RUN, "{r}");
                    out.push(("steer".into(), text));
                }
                "_querymt/session/queue" => {
                    assert!(r["params"].get("expected_run_id").is_none(), "{r}");
                    out.push(("queue".into(), text));
                }
                "session/prompt" => out.push(("prompt".into(), text)),
                _ => {}
            }
        }
        // The lookup's answer sends the steer.
        cx.run_until_parked();
    }
}

fn steer(text: &str) -> (String, String) {
    ("steer".into(), text.into())
}

fn queue(text: &str) -> (String, String) {
    ("queue".into(), text.into())
}

fn alt(cx: &mut TestAppContext, rig: &Rig, down: bool) {
    VisualTestContext::from_window(rig.handle, cx).simulate_modifiers_change(Modifiers {
        alt: down,
        ..Modifiers::none()
    });
    render(cx, rig);
}

/// What the split's main part names now: "steer" or "queue".
fn main_label(cx: &mut TestAppContext, rig: &Rig) -> &'static str {
    match (
        shown(cx, rig, "send-turn-steer"),
        shown(cx, rig, "send-turn-queue"),
    ) {
        (true, false) => "steer",
        (false, true) => "queue",
        other => panic!("one label at a time: {other:?}"),
    }
}

fn main_bounds(cx: &mut TestAppContext, rig: &Rig) -> gpui_kit::Bounds<gpui_kit::Pixels> {
    VisualTestContext::from_window(rig.handle, cx)
        .debug_bounds("send-turn")
        .expect("the main part")
}

fn alt_click(cx: &mut TestAppContext, rig: &Rig) {
    alt_click_on(cx, rig, "send-turn");
}

/// Click `selector` with Alt held.
fn alt_click_on(cx: &mut TestAppContext, rig: &Rig, selector: &'static str) {
    let mut vcx = VisualTestContext::from_window(rig.handle, cx);
    let bounds = vcx.debug_bounds(selector).expect(selector);
    vcx.simulate_click(
        bounds.center(),
        Modifiers {
            alt: true,
            ..Modifiers::none()
        },
    );
    render(cx, rig);
}

/// Choose `queue` in the chevron's menu (its keyboard: Down to Steer, Down
/// to Queue, Enter), or Steer.
pub(super) fn choose(cx: &mut TestAppContext, rig: &Rig, queue: bool) {
    click(cx, rig, "send-delivery");
    keys(
        cx,
        rig,
        if queue {
            "down down enter"
        } else {
            "down enter"
        },
    );
}

/// While the agent works with a draft: Stop, then one split control whose
/// main part is Steer (the default) and whose chevron opens the menu.
/// Without a draft only Stop; idle, the plain Send.
#[gpui_kit::test]
fn the_split_button_shows_only_with_a_draft_while_running(cx: &mut TestAppContext) {
    let rig = rig(cx, true, false);
    assert!(shown(cx, &rig, "stop-primary"));
    assert!(!shown(cx, &rig, "composer-split"), "no draft: Stop only");
    type_text(cx, &rig, "look at the tests");
    assert!(shown(cx, &rig, "composer-split"));
    assert!(shown(cx, &rig, "send-turn") && shown(cx, &rig, "send-delivery"));
    assert_eq!(delivery(cx, &rig), Delivery::Steer, "Steer by default");
    // Both parts are one height, side by side.
    let mut vcx = VisualTestContext::from_window(rig.handle, cx);
    let (main, menu) = (
        vcx.debug_bounds("send-turn").unwrap(),
        vcx.debug_bounds("send-delivery").unwrap(),
    );
    assert_eq!(main.size.height, menu.size.height);
    assert!(menu.origin.x > main.origin.x);
    drop(vcx);

    let idle = self::rig(cx, false, false);
    type_text(cx, &idle, "hello");
    assert!(!shown(cx, &idle, "composer-split"), "idle: plain Send");
}

/// Enter uses the selection (Steer); Alt+Enter sends the other way (queue)
/// once and leaves the selection on Steer, so the next Enter steers again.
#[gpui_kit::test]
fn enter_steers_and_alt_enter_queues_once(cx: &mut TestAppContext) {
    let rig = rig(cx, true, false);
    type_text(cx, &rig, "first");
    keys(cx, &rig, "enter");
    assert_eq!(sent(cx, &rig), [steer("first")]);
    assert!(text(cx, &rig).is_empty(), "sent");

    type_text(cx, &rig, "after this");
    keys(cx, &rig, "alt-enter");
    assert_eq!(sent(cx, &rig), [queue("after this")]);
    assert_eq!(delivery(cx, &rig), Delivery::Steer, "the selection stays");

    type_text(cx, &rig, "again");
    keys(cx, &rig, "enter");
    assert_eq!(sent(cx, &rig), [steer("again")]);
    // Shift+Enter breaks the line.
    type_text(cx, &rig, "a");
    keys(cx, &rig, "shift-enter");
    type_text(cx, &rig, "b");
    assert_eq!(text(cx, &rig), "a\nb");
    assert!(sent(cx, &rig).is_empty());
}

/// Choosing Queue in the chevron's menu changes the selection and the
/// label, sends nothing and keeps the draft and the focus; the main part and
/// Enter then queue.
#[gpui_kit::test]
fn choosing_a_delivery_does_not_send(cx: &mut TestAppContext) {
    let rig = rig(cx, true, false);
    type_text(cx, &rig, "keep me");
    choose(cx, &rig, true);
    assert_eq!(delivery(cx, &rig), Delivery::Queue);
    assert!(sent(cx, &rig).is_empty(), "choosing sends nothing");
    assert_eq!(text(cx, &rig), "keep me", "the draft stays");
    assert!(
        composer_focused(cx, &rig),
        "the focus is back in the composer"
    );

    click(cx, &rig, "send-turn");
    assert_eq!(sent(cx, &rig), [queue("keep me")]);
    type_text(cx, &rig, "next");
    keys(cx, &rig, "enter");
    assert_eq!(sent(cx, &rig), [queue("next")]);
}

/// The choice is the app's, not one window's: another window shows it at
/// once, sending the other way once leaves it, and the next start has it.
#[gpui_kit::test]
fn the_choice_is_remembered(cx: &mut TestAppContext) {
    let first = rig(cx, true, false);
    let store = first.app.read_with(cx, |app, _| app.store.clone());
    let second = window(cx, store.clone(), first.rpc.clone(), first.requests.clone());
    let session = first
        .app
        .read_with(cx, |app, cx| app.pane.read(cx).session().cloned());
    cx.update_window(second.handle, |_, window, cx| {
        second.app.read(cx).pane.clone().update(cx, |pane, cx| {
            pane.show(session.expect("the session"), cx);
            pane.focus_composer(window, cx);
        })
    })
    .unwrap();
    render(cx, &second);
    type_text(cx, &first, "a");
    render(cx, &second);
    assert_eq!(main_label(cx, &second), "steer");

    choose(cx, &first, true);
    render(cx, &second);
    assert_eq!(main_label(cx, &second), "queue", "the other window follows");
    alt_click(cx, &first);
    assert_eq!(sent(cx, &first), [steer("a")]);

    // What the app saved, read back by the next start.
    let saved = store.read_with(cx, |s, _| serde_json::to_string(s.prefs()).unwrap());
    let next = rig(cx, true, false);
    let store = next.app.read_with(cx, |app, _| app.store.clone());
    store.update(cx, |s, cx| {
        s.update_prefs(|p| *p = serde_json::from_str(&saved).unwrap(), cx)
    });
    type_text(cx, &next, "c");
    assert_eq!(main_label(cx, &next), "queue", "after a restart");
}

/// Holding Alt turns the main part into the other delivery, in both
/// directions, at the same place and width, and back on release, without
/// sending or changing the selection.
#[gpui_kit::test]
fn alt_shows_the_other_delivery_while_held(cx: &mut TestAppContext) {
    let rig = rig(cx, true, false);
    type_text(cx, &rig, "draft");
    let at_rest = main_bounds(cx, &rig);
    for (queue, rest, held) in [(false, "steer", "queue"), (true, "queue", "steer")] {
        choose(cx, &rig, queue);
        assert_eq!(main_label(cx, &rig), rest);
        alt(cx, &rig, true);
        assert_eq!(main_label(cx, &rig), held, "Alt down");
        assert_eq!(main_bounds(cx, &rig), at_rest, "nothing moves");
        alt(cx, &rig, false);
        assert_eq!(main_label(cx, &rig), rest, "Alt up");
        assert_eq!(main_bounds(cx, &rig), at_rest);
    }
    assert!(sent(cx, &rig).is_empty(), "holding Alt sends nothing");
    assert_eq!(delivery(cx, &rig), Delivery::Queue, "the selection stays");
    assert_eq!(text(cx, &rig), "draft");
}

/// The window losing the keyboard while Alt is held does not leave the
/// other delivery showing.
#[gpui_kit::test]
fn alt_does_not_stick_when_the_window_loses_focus(cx: &mut TestAppContext) {
    let rig = rig(cx, true, false);
    type_text(cx, &rig, "draft");
    alt(cx, &rig, true);
    assert_eq!(main_label(cx, &rig), "queue");
    VisualTestContext::from_window(rig.handle, cx).deactivate_window();
    render(cx, &rig);
    assert_eq!(main_label(cx, &rig), "steer");
}

/// Alt with a click on the main part, and Alt with the send keys, send the
/// other delivery once in both directions; a plain click and the plain keys
/// then send the selection again.
#[gpui_kit::test]
fn alt_click_and_alt_keys_send_the_other_way_once(cx: &mut TestAppContext) {
    let rig = rig(cx, true, false);
    // Selected Steer: Alt sends Queue.
    type_text(cx, &rig, "one");
    alt_click(cx, &rig);
    assert_eq!(sent(cx, &rig), [queue("one")]);
    type_text(cx, &rig, "two");
    click(cx, &rig, "send-turn");
    assert_eq!(sent(cx, &rig), [steer("two")]);

    // Selected Queue: Alt sends Steer.
    type_text(cx, &rig, "three");
    choose(cx, &rig, true);
    alt_click(cx, &rig);
    assert_eq!(sent(cx, &rig), [steer("three")]);
    type_text(cx, &rig, "four");
    keys(cx, &rig, "alt-enter");
    assert_eq!(sent(cx, &rig), [steer("four")]);
    type_text(cx, &rig, "five");
    keys(cx, &rig, "enter");
    assert_eq!(sent(cx, &rig), [queue("five")]);
    type_text(cx, &rig, "six");
    click(cx, &rig, "send-turn");
    assert_eq!(sent(cx, &rig), [queue("six")]);
    assert_eq!(delivery(cx, &rig), Delivery::Queue, "no stale change");
}

/// The keys follow Settings > Keybindings: with Shift+Enter (or Ctrl/Cmd+
/// Enter) as the send keys, Enter breaks the line, the chosen keys send, and
/// Alt with exactly them sends the other way; Alt+Enter alone does nothing.
/// With Queue selected, the same Alt keys steer.
#[gpui_kit::test]
fn the_keys_follow_the_send_setting(cx: &mut TestAppContext) {
    let rig = rig(cx, true, false);
    set_send_shortcut(cx, &rig, SendShortcut::ShiftEnter);
    type_text(cx, &rig, "a");
    keys(cx, &rig, "enter");
    assert_eq!(text(cx, &rig), "a\n", "Enter breaks the line");
    keys(cx, &rig, "alt-enter");
    assert!(sent(cx, &rig).is_empty(), "not the send keys");
    keys(cx, &rig, "alt-shift-enter");
    assert_eq!(sent(cx, &rig), [queue("a")]);
    type_text(cx, &rig, "b");
    keys(cx, &rig, "shift-enter");
    assert_eq!(sent(cx, &rig), [steer("b")]);

    set_send_shortcut(cx, &rig, SendShortcut::SecondaryEnter);
    let (send, alt_keys) = if cfg!(target_os = "macos") {
        ("cmd-enter", "alt-cmd-enter")
    } else {
        ("ctrl-enter", "alt-ctrl-enter")
    };
    type_text(cx, &rig, "c");
    keys(cx, &rig, "alt-enter");
    keys(cx, &rig, "alt-shift-enter");
    assert!(sent(cx, &rig).is_empty());
    keys(cx, &rig, alt_keys);
    assert_eq!(sent(cx, &rig), [queue("c")]);
    type_text(cx, &rig, "d");
    keys(cx, &rig, send);
    assert_eq!(sent(cx, &rig), [steer("d")]);

    // Queue selected: the same Alt keys steer, the plain keys queue.
    type_text(cx, &rig, "e");
    choose(cx, &rig, true);
    keys(cx, &rig, alt_keys);
    assert_eq!(sent(cx, &rig), [steer("e")]);
    type_text(cx, &rig, "f");
    keys(cx, &rig, send);
    assert_eq!(sent(cx, &rig), [queue("f")]);
}

/// A session that cannot take input now (here still loading) keeps the
/// draft: neither part of the split sends, and neither do the keys.
#[gpui_kit::test]
fn a_blocked_session_sends_nothing(cx: &mut TestAppContext) {
    let rig = rig(cx, true, true);
    type_text(cx, &rig, "wait");
    if shown(cx, &rig, "send-turn") {
        click(cx, &rig, "send-turn");
    }
    keys(cx, &rig, "enter");
    keys(cx, &rig, "alt-enter");
    if shown(cx, &rig, "send-turn") {
        alt_click(cx, &rig);
    }
    assert!(sent(cx, &rig).is_empty());
    assert_eq!(text(cx, &rig), "wait");
}

/// Idle, Alt+Enter and Alt with a click are ordinary sends, and Alt changes
/// nothing on the plain Send button.
#[gpui_kit::test]
fn alt_enter_sends_when_idle(cx: &mut TestAppContext) {
    let rig = rig(cx, false, false);
    type_text(cx, &rig, "hello");
    alt(cx, &rig, true);
    assert!(!shown(cx, &rig, "composer-split"));
    keys(cx, &rig, "alt-enter");
    assert_eq!(
        sent(cx, &rig),
        [("prompt".to_string(), "hello".to_string())]
    );
    let rig = self::rig(cx, false, false);
    type_text(cx, &rig, "again");
    // The plain Send button.
    alt_click_on(cx, &rig, "composer-send");
    assert_eq!(
        sent(cx, &rig),
        [("prompt".to_string(), "again".to_string())]
    );
}

/// A compact composer keeps its own keys (Enter sends, Shift+Enter breaks
/// the line, Cmd/Ctrl+Enter opens the main window), so its Alt keys are
/// Alt+Enter whatever the main window's setting.
#[gpui_kit::test]
fn a_compact_composer_queues_with_alt_enter(cx: &mut TestAppContext) {
    use crate::ui::session_pane::open_pane_with_density_for_test;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    for (density, expected) in [
        (super::Density::Compact, SendShortcut::Enter),
        (super::Density::Comfortable, SendShortcut::SecondaryEnter),
    ] {
        let (_, pane) = open_pane_with_density_for_test(
            cx,
            crate::store::automations::schedule_ui_fixture(),
            SessionView::new("test-agent", "s", "/w", "t"),
            density,
        );
        cx.update(|cx| {
            let store = pane.read(cx).store.clone();
            store.update(cx, |s, cx| {
                s.update_prefs(|p| p.send_shortcut = SendShortcut::SecondaryEnter, cx)
            });
        });
        let shortcut = pane.read_with(cx, |pane, cx| pane.send_shortcut(cx));
        assert_eq!(shortcut, expected, "{density:?}");
    }
}

/// The hints and the behaviour come from one place: send, newline and
/// alternate keys differ for every setting, and the alternate keys are Alt
/// plus exactly the combination `is_exactly` accepts.
#[test]
fn hints_match_the_keys_for_every_setting() {
    for mac in [false, true] {
        for send in [
            SendShortcut::Enter,
            SendShortcut::ShiftEnter,
            SendShortcut::SecondaryEnter,
        ] {
            let (keys, newline, other) = (
                send.keys(mac),
                send.newline_keys(),
                send.alternate_keys(mac),
            );
            assert_ne!(keys, newline, "{send:?}");
            assert_eq!(other[0], if mac { "Option" } else { "Alt" });
            assert_eq!(other[1..], keys[..], "{send:?}: Alt plus the send keys");
            let shift = keys.contains(&"Shift");
            let secondary = keys.contains(&"Cmd") || keys.contains(&"Ctrl");
            assert!(send.is_exactly(shift, secondary), "{send:?}");
            assert!(!send.is_exactly(!shift, secondary), "{send:?}");
            assert!(!send.is_exactly(shift, !secondary), "{send:?}");
        }
    }
}
