use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
use serde_json::{Value, json};

use crate::rpc::RpcClient;
use crate::session::SessionView;
use crate::ui::session_pane::{SessionPane, open_pane_for_test};
use crate::ui::session_view::detached_notice_text;

struct Rig {
    handle: AnyWindowHandle,
    pane: Entity<SessionPane>,
    rpc: Rc<RpcClient>,
    requests: async_channel::Receiver<String>,
}

fn detached(label: Option<&str>) -> Value {
    let mut attachment = json!({
        "state": "detached", "reason": "owner_unreachable", "nodeId": "12D3KooWabc",
    });
    if let Some(label) = label {
        attachment["nodeLabel"] = json!(label);
    }
    attachment
}

/// A pane showing a remote session loaded with `attachment`, on an agent
/// that can reconnect it.
fn rig(cx: &mut TestAppContext, attachment: Value) -> Rig {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let mut store = crate::store::automations::schedule_ui_fixture();
    store
        .runtime_mut_for_test("test-agent")
        .connection
        .capabilities = Some(json!({ "methods": ["querymt/remote/attachSession"] }));
    let (rpc, requests) = store.rpc_for_test("test-agent");
    let mut view = SessionView::new("test-agent", "s", "/w", "t");
    view.load(json!({ "_meta": { "querymt": { "remoteAttachment": attachment } } }));
    let (handle, pane) = open_pane_for_test(cx, store, view);
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    Rig {
        handle,
        pane,
        rpc,
        requests,
    }
}

impl Rig {
    fn sent(&self, cx: &mut TestAppContext) -> Vec<Value> {
        cx.run_until_parked();
        std::iter::from_fn(|| self.requests.try_recv().ok())
            .map(|line| serde_json::from_str(&line).expect("a JSON-RPC line"))
            .collect()
    }

    fn method(&self, cx: &mut TestAppContext, method: &str) -> Vec<Value> {
        self.sent(cx)
            .into_iter()
            .filter(|request| request["method"] == method)
            .collect()
    }

    fn reply(&self, cx: &mut TestAppContext, request: &Value, result: Value) {
        self.rpc
            .handle(&json!({ "id": request["id"], "result": result }).to_string());
        cx.run_until_parked();
        cx.update_window(self.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }

    fn notice(&self, cx: &mut TestAppContext) -> Option<String> {
        cx.update(|cx| {
            let link = self.pane.read(cx).view(cx)?.remote_link.clone()?;
            detached_notice_text(&link)
        })
    }

    fn has_button(&self, cx: &mut TestAppContext, label: &str) -> bool {
        cx.update_window(self.handle, |_, window, _| {
            window.try_find_by_label(label).is_some()
        })
        .unwrap()
    }

    fn drawn(&self, cx: &mut TestAppContext) -> bool {
        let mut vcx = gpui_kit::VisualTestContext::from_window(self.handle, cx);
        vcx.debug_bounds("session-detached").is_some()
    }

    fn press_reconnect(&self, cx: &mut TestAppContext) {
        cx.update_window(self.handle, |_, window, cx| {
            window.click("session-reconnect", cx)
        })
        .unwrap();
    }

    /// Move the detached time of the shown session into the past, so a
    /// gate that counts from it is open.
    fn age(&self, cx: &mut TestAppContext, by: Duration) {
        self.pane.update(cx, |pane, cx| {
            let session = pane.session().expect("a session").clone();
            session.update(cx, |open, _| {
                let detached = open
                    .view
                    .remote_link
                    .as_mut()
                    .and_then(|link| link.detached.as_mut())
                    .expect("detached");
                detached.loaded_at = Instant::now() - by;
            });
        });
    }

    /// The window becomes the active one: the pane's activation
    /// observer runs, as it does for a user returning to the app.
    fn activate(&self, cx: &mut TestAppContext) {
        cx.update_window(self.handle, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
    }

    /// The user switches to another window, so the pane's window is no
    /// longer active and a later [`Self::activate`] fires the observer
    /// again (activating the active window does not).
    fn activate_elsewhere(&self, cx: &mut TestAppContext) {
        let (other, _) = crate::ui::test_window::open(cx, None, |_, cx| cx.new(|_| Elsewhere));
        cx.update_window(other, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
    }

    fn composer_focused(&self, cx: &mut TestAppContext) -> bool {
        cx.update_window(self.handle, |_, window, cx| {
            self.pane.read(cx).composer_focused_for_test(window, cx)
        })
        .unwrap()
    }
}

/// Another window's content.
struct Elsewhere;

impl gpui_kit::Render for Elsewhere {
    fn render(
        &mut self,
        _: &mut gpui_kit::Window,
        _: &mut gpui_kit::Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        gpui_kit::div()
    }
}

fn model_options(model: &str) -> Value {
    json!([{ "id": "model", "name": "Model", "type": "select", "currentValue": model,
        "options": [] }])
}

#[gpui_kit::test]
fn session_opened_while_its_owner_is_offline(cx: &mut TestAppContext) {
    let rig = rig(cx, detached(Some("nas")));
    assert!(rig.drawn(cx), "the notice is drawn");
    assert_eq!(
        rig.notice(cx).as_deref(),
        Some("nas is unreachable \u{2014} showing the last saved copy.")
    );
    assert!(rig.has_button(cx, "Reconnect to nas"));
    let ready = cx.update(|cx| rig.pane.read(cx).readiness(None, cx));
    assert_eq!(ready, Ok(()), "the composer accepts a prompt");
}

#[gpui_kit::test]
fn attached_remote_session_shows_no_notice(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        json!({ "state": "attached", "nodeId": "12D3KooWabc", "nodeLabel": "nas" }),
    );
    assert!(!rig.drawn(cx));
    assert_eq!(rig.notice(cx), None);
}

#[gpui_kit::test]
fn notice_without_a_node_label(cx: &mut TestAppContext) {
    let rig = rig(cx, detached(None));
    assert!(
        rig.notice(cx)
            .unwrap()
            .starts_with("12D3KooWabc is unreachable")
    );
    assert!(rig.has_button(cx, "Reconnect to 12D3KooWabc"));
}

#[gpui_kit::test]
fn reconnect_after_the_owner_is_back(cx: &mut TestAppContext) {
    let rig = rig(cx, detached(Some("nas")));
    rig.press_reconnect(cx);
    let attach = rig.method(cx, "_querymt/remote/attachSession");
    assert_eq!(attach.len(), 1);
    assert_eq!(attach[0]["params"]["session_id"], "s");
    assert_eq!(attach[0]["params"]["node_id"], "12D3KooWabc");

    rig.reply(
        cx,
        &attach[0],
        json!({ "attached": true, "config_options": model_options("m2") }),
    );

    assert_eq!(rig.notice(cx), None, "the notice is removed");
    assert!(!rig.drawn(cx));
    let model = cx.update(|cx| rig.pane.read(cx).view(cx).unwrap().model.clone());
    assert_eq!(model.as_deref(), Some("m2"));
    assert_eq!(
        rig.method(cx, "session/load").len(),
        1,
        "the session is loaded again"
    );
}

#[gpui_kit::test]
fn reconnect_while_the_owner_is_still_offline(cx: &mut TestAppContext) {
    let rig = rig(cx, detached(Some("nas")));
    rig.press_reconnect(cx);
    let attach = rig.method(cx, "_querymt/remote/attachSession");
    rig.reply(
        cx,
        &attach[0],
        json!({ "attached": false, "config_options": [] }),
    );

    assert_eq!(rig.notice(cx).as_deref(), Some("nas is still unreachable."));
    assert!(rig.method(cx, "session/load").is_empty(), "no load is sent");
    assert!(rig.drawn(cx));
}

#[gpui_kit::test]
fn reconnect_pressed_twice(cx: &mut TestAppContext) {
    let rig = rig(cx, detached(Some("nas")));
    rig.press_reconnect(cx);
    rig.press_reconnect(cx);
    assert_eq!(rig.method(cx, "_querymt/remote/attachSession").len(), 1);
}

#[gpui_kit::test]
fn reconnect_by_keyboard(cx: &mut TestAppContext) {
    let rig = rig(cx, detached(Some("nas")));
    let mut focused = false;
    for _ in 0..30 {
        focused = cx
            .update_window(rig.handle, |_, window, cx| {
                window.press("tab", cx);
                window.find_by_label("Reconnect to nas").focused() == Some(true)
            })
            .unwrap();
        if focused {
            break;
        }
    }
    assert!(focused, "Tab reaches Reconnect");
    assert!(
        rig.method(cx, "_querymt/remote/attachSession").is_empty(),
        "moving the focus sends nothing"
    );
    cx.update_window(rig.handle, |_, window, cx| window.press("enter", cx))
        .unwrap();
    assert_eq!(rig.method(cx, "_querymt/remote/attachSession").len(), 1);
    // Reconnect sits right before the composer in the focus order.
    cx.update_window(rig.handle, |_, window, cx| window.press("tab", cx))
        .unwrap();
    assert!(rig.composer_focused(cx), "the composer follows Reconnect");
}

#[gpui_kit::test]
fn window_activated_after_the_owner_is_back(cx: &mut TestAppContext) {
    let rig = rig(cx, detached(Some("nas")));
    rig.age(cx, Duration::from_secs(31));
    rig.activate(cx);
    let attach = rig.method(cx, "_querymt/remote/attachSession");
    assert_eq!(attach.len(), 1);
    rig.reply(
        cx,
        &attach[0],
        json!({ "attached": true, "config_options": [] }),
    );
    assert_eq!(rig.notice(cx), None);
    assert_eq!(rig.method(cx, "session/load").len(), 1);
}

#[gpui_kit::test]
fn window_activated_again_within_30_seconds(cx: &mut TestAppContext) {
    let rig = rig(cx, detached(Some("nas")));
    rig.age(cx, Duration::from_secs(31));
    rig.activate(cx);
    let attach = rig.method(cx, "_querymt/remote/attachSession");
    rig.reply(
        cx,
        &attach[0],
        json!({ "attached": false, "config_options": [] }),
    );

    // The user leaves and comes back within 30 s: the observer runs, the
    // gate keeps it from sending.
    rig.activate_elsewhere(cx);
    rig.activate(cx);

    assert!(rig.method(cx, "_querymt/remote/attachSession").is_empty());
}

#[gpui_kit::test]
fn window_activated_during_the_agents_cooldown(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        json!({ "state": "detached", "reason": "owner_unreachable",
            "nodeId": "12D3KooWabc", "nodeLabel": "nas", "retryAfterMs": 60000 }),
    );
    rig.age(cx, Duration::from_secs(40));
    // `age` replaced the load time but kept the parsed wait.
    rig.pane.update(cx, |pane, cx| {
        let session = pane.session().unwrap().clone();
        session.update(cx, |open, _| {
            let detached = open
                .view
                .remote_link
                .as_mut()
                .unwrap()
                .detached
                .as_mut()
                .unwrap();
            detached.retry_after = Some(Duration::from_secs(60));
        });
    });
    rig.activate(cx);
    assert!(rig.method(cx, "_querymt/remote/attachSession").is_empty());
}

#[gpui_kit::test]
fn automatic_attempt_while_the_owner_is_still_offline(cx: &mut TestAppContext) {
    let rig = rig(cx, detached(Some("nas")));
    rig.age(cx, Duration::from_secs(31));
    let before = rig.notice(cx);
    rig.activate(cx);
    let attach = rig.method(cx, "_querymt/remote/attachSession");
    assert_eq!(attach.len(), 1);
    rig.reply(
        cx,
        &attach[0],
        json!({ "attached": false, "config_options": [] }),
    );

    assert_eq!(rig.notice(cx), before, "the notice text is unchanged");
    assert!(rig.method(cx, "session/load").is_empty());
}

/// The header and the details panel name the machine of a session on another
/// one, also when the list does not hold it; a click copies its peer ID.
#[gpui_kit::test]
fn the_details_name_the_machine(cx: &mut TestAppContext) {
    let attachment = json!({
        "state": "attached", "nodeId": "12D3KooWabc", "nodeLabel": "build-laptop",
    });
    for (attachment, remote) in [(attachment, true), (Value::Null, false)] {
        let rig = rig(cx, attachment);
        rig.pane
            .update(cx, |pane, _| pane.chrome.details_open = true);
        let machine = cx.update(|cx| {
            let pane = rig.pane.read(cx);
            pane.remote_machine(pane.view(cx).unwrap(), cx)
        });
        let expected = remote.then(|| ("build-laptop".to_owned(), "12D3KooWabc".to_owned()));
        assert_eq!(machine, expected);
        // The pane alone draws no title bar: draw its chrome in a window.
        let pane = rig.pane.clone();
        let (handle, _) = crate::ui::test_window::open(cx, None, |_, cx| cx.new(|_| Chrome(pane)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("details-machine").is_some());
        assert_eq!(vcx.debug_bounds("title-machine").is_some(), remote);
        let peer = vcx.debug_bounds("details-peer");
        assert_eq!(peer.is_some(), remote);
        if let Some(peer) = peer {
            vcx.simulate_click(peer.center(), gpui_kit::Modifiers::none());
            let copied = cx.read_from_clipboard().and_then(|c| c.text());
            assert_eq!(copied.as_deref(), Some("12D3KooWabc"));
        }
    }
}

/// The count and the label stay clear of the token ring around them, at
/// every text size and for long counts.
#[gpui_kit::test]
fn token_ring_text_stays_inside_the_ring(cx: &mut TestAppContext) {
    use crate::usage::{Breakdown, TokenKey, TokenUsage};
    let rig = rig(cx, Value::Null);
    let pane = rig.pane.clone();
    let (handle, _) = crate::ui::test_window::open(cx, None, |_, cx| cx.new(|_| Chrome(pane)));
    let usage = |read, output| TokenUsage {
        input: Some(420),
        cache_read: Some(read),
        cache_write: Some(280),
        output: Some(output),
        reasoning: Some(0),
    };
    let (short, long) = (usage(69_300, 399), usage(123_456_789, 112_345_678));
    for (counts, partial, pinned) in [
        (short, false, None),
        (long, false, None),
        (long, false, Some(TokenKey::CacheRead)),
        (short, true, None),
    ] {
        rig.pane.update(cx, |pane, cx| {
            pane.chrome.details_open = true;
            pane.chrome.usage_totals = true;
            pane.chrome.usage_pinned = pinned;
            let session = pane.session().expect("a session").clone();
            session.update(cx, |open, _| {
                open.view.breakdown = Some(Breakdown {
                    latest: None,
                    totals: Some(counts),
                    partial,
                });
            });
        });
        for rem in [16., 20., 24., 28.] {
            cx.update(|cx| {
                gpui_kit::component::Theme::update(cx, |t| t.font_size = gpui_kit::px(rem));
            });
            cx.update_window(handle, |_, window, cx| {
                window.refresh();
                window.render_frame(cx);
            })
            .unwrap();
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            for (ring_id, texts) in [
                (
                    "usage-ring-Input",
                    ["usage-count-Input", "usage-label-Input"],
                ),
                (
                    "usage-ring-Output",
                    ["usage-count-Output", "usage-label-Output"],
                ),
            ] {
                let ring = vcx.debug_bounds(ring_id).expect("a ring");
                // 8 of the ring's 76 px are its stroke.
                let inner = f32::from(ring.size.width) * (0.5 - 8. / 76.);
                for id in texts {
                    let text = vcx.debug_bounds(id).expect("a text");
                    let x = f32::from(text.size.width) / 2.;
                    let y = f32::from(text.center().y - ring.center().y);
                    assert!(
                        x.hypot(y) < inner,
                        "{id} at {rem} px, partial {partial}, pinned {pinned:?}: \
                         {x} x {y} in a ring of {inner}"
                    );
                }
            }
        }
    }
}

/// The title bar's part of a pane.
struct Chrome(Entity<SessionPane>);

impl gpui_kit::Render for Chrome {
    fn render(
        &mut self,
        _: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        use gpui_kit::{ParentElement as _, Styled as _};
        let p = *crate::theme::palette(cx);
        let chrome = self.0.update(cx, |pane, cx| pane.session_chrome(&p, cx));
        let (title, actions) = chrome.expect("a session");
        gpui_kit::div()
            .flex()
            .w_full()
            .justify_between()
            .child(title)
            .children(actions)
    }
}
