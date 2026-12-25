//! Waiting messages (queued, or steering the run accepted) that lead with an
//! agent-message header: what the panel shows, copies and offers.

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, Pixels, SharedString, TestAppContext,
    VisualTestContext, px,
};
use serde_json::{Value, json};

use crate::session::{PendingInput, SessionView};
use crate::ui::session_pane::{SessionPane, open_pane_with_density_for_test};
use crate::ui::session_view::Density;
use crate::ui::session_view::test_support::big_session;

const BODY: &str = "    cargo build\n    cargo test\n\nBoth passed. No tasks changed.";

fn yaml(id: &str) -> String {
    format!(
        "type: agent_message\nkind: \"answer\"\nfrom: \"operator-a\"\n\
         to: \"coordinator\"\nmessage_id: \"{id}\"\nin_reply_to: null"
    )
}

fn message(id: &str) -> String {
    format!("---\n{}\n---\n\n{BODY}", yaml(id))
}

fn input(id: &str, steer: bool, text: &str) -> PendingInput {
    let (delivery, state) = if steer {
        ("steer", "accepted")
    } else {
        ("queue", "queued")
    };
    PendingInput {
        input_id: id.into(),
        delivery: delivery.into(),
        state: state.into(),
        text: text.into(),
        attachments: 0,
        discard_pending: false,
        at: None,
    }
}

struct Panel {
    handle: AnyWindowHandle,
    pane: Entity<SessionPane>,
    requests: async_channel::Receiver<String>,
    _rpc: std::rc::Rc<crate::rpc::RpcClient>,
}

impl Panel {
    /// The open waiting panel of a session, on an agent that removes queued
    /// messages and withdraws steering.
    fn open(cx: &mut TestAppContext, view: SessionView, density: Density) -> Self {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        store
            .runtime_mut_for_test("test-agent")
            .connection
            .capabilities = Some(json!({
            "features": { "steering": true, "steering_discard": true },
            "methods": ["querymt/session/steer", "querymt/session/queue",
                        "querymt/session/runtimeState", "querymt/session/discardQueuedInput"],
        }));
        let (handle, pane) = open_pane_with_density_for_test(cx, store, view, density);
        pane.update(cx, |pane, _| pane.chrome.waiting_open = true);
        let panel = Self {
            handle,
            pane,
            requests,
            _rpc: rpc,
        };
        panel.render(cx);
        panel
    }

    fn with(cx: &mut TestAppContext, inputs: Vec<PendingInput>) -> Self {
        let mut view = big_session(1);
        for input in inputs {
            view.add_pending_input(input);
        }
        Self::open(cx, view, Density::Comfortable)
    }

    fn render(&self, cx: &mut TestAppContext) {
        for _ in 0..2 {
            cx.run_until_parked();
            cx.update_window(self.handle, |_, window, cx| {
                window.refresh();
                window.render_frame(cx);
            })
            .unwrap();
        }
    }

    fn developer(&self, cx: &mut TestAppContext) {
        let store = self.pane.read_with(cx, |p, _| p.store.clone());
        store.update(cx, |s, cx| s.set_developer_mode(true, cx));
        self.render(cx);
    }

    /// Distance from the top of row `id` to the top of the next one.
    fn height(&self, cx: &mut TestAppContext, [id, next]: [&'static str; 2]) -> Pixels {
        let mut vcx = VisualTestContext::from_window(self.handle, cx);
        vcx.debug_bounds(next).unwrap().top() - vcx.debug_bounds(id).unwrap().top()
    }

    /// Click what `selector` names, if it is there.
    fn press(&self, cx: &mut TestAppContext, selector: &'static str) -> Option<()> {
        let mut vcx = VisualTestContext::from_window(self.handle, cx);
        let at = vcx.debug_bounds(selector)?.center();
        vcx.simulate_click(at, gpui_kit::Modifiers::none());
        self.render(cx);
        Some(())
    }

    /// What "Copy message" of the row puts on the clipboard.
    fn copied(&self, cx: &mut TestAppContext, button: &'static str) -> Option<String> {
        self.press(cx, button)?;
        cx.read_from_clipboard().and_then(|item| item.text())
    }

    /// The open state of the row's metadata toggle, if it has one.
    fn toggle(&self, cx: &mut TestAppContext, id: &str) -> Option<bool> {
        cx.update_window(self.handle, |_, window, _| {
            let toggle = window.try_find(SharedString::from(format!("ufm-waiting-{id}")))?;
            assert_eq!(toggle.label(), Some("Front matter attached"));
            toggle.expanded()
        })
        .unwrap()
    }

    fn click(&self, cx: &mut TestAppContext, id: &str) {
        cx.update_window(self.handle, |_, window, cx| {
            window.click(SharedString::from(id.to_owned()), cx)
        })
        .unwrap();
        self.render(cx);
    }

    /// The metadata blocks drawn, by the Markdown they show.
    fn metadata(&self, cx: &mut TestAppContext) -> Vec<(String, String)> {
        let mut built = self.pane.read_with(cx, |p, _| p.transcript.md.built());
        built.retain(|(id, _)| id.starts_with("ufm-md-waiting-"));
        built
    }

    fn texts(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.pane.read_with(cx, |p, cx| {
            let view = p.view(cx).unwrap();
            view.pending_inputs.iter().map(|i| i.text.clone()).collect()
        })
    }
}

#[gpui_kit::test]
fn a_waiting_message_shows_and_copies_its_body(cx: &mut TestAppContext) {
    let raw = message("m-1");
    let panel = Panel::with(
        cx,
        vec![
            input("q", false, &raw),
            input("s", true, &raw),
            input("plain", false, BODY),
            input("end", false, "end"),
        ],
    );
    let plain = panel.height(cx, ["waiting-copy-plain", "waiting-copy-end"]);
    for row in [
        ["waiting-copy-q", "waiting-copy-s"],
        ["waiting-copy-s", "waiting-copy-plain"],
    ] {
        assert_eq!(panel.height(cx, row), plain, "{row:?}: as high as the body");
    }
    for button in ["waiting-copy-q", "waiting-copy-s"] {
        assert_eq!(panel.copied(cx, button).as_deref(), Some(BODY));
    }
    assert_eq!(panel.toggle(cx, "q"), None, "a developer tool");
    assert_eq!(panel.texts(cx)[..2], [raw.clone(), raw], "kept as sent");
}

/// The quick panel draws the same rows.
#[gpui_kit::test]
fn the_quick_panel_shows_the_body_too(cx: &mut TestAppContext) {
    let mut view = big_session(1);
    view.add_pending_input(input("q", false, &message("m-1")));
    let panel = Panel::open(cx, view, Density::Compact);
    assert_eq!(panel.copied(cx, "waiting-copy-q").as_deref(), Some(BODY));
    panel.developer(cx);
    panel.click(cx, "ufm-waiting-q");
    assert_eq!(panel.toggle(cx, "q"), Some(true));
}

/// Inputs the agent reports on a load, not only the ones sent from here.
#[gpui_kit::test]
fn a_restored_waiting_message_shows_its_body(cx: &mut TestAppContext) {
    let raw = message("m-1");
    let events = querymt_agent_session_core::testing::generate(
        querymt_agent_session_core::testing::TraceSpec::small(1),
    )
    .events;
    let usd = json!({ "input_usd": 0.0, "output_usd": 0.0, "cache_read_usd": 0.0,
        "cache_write_usd": 0.0, "cache_write_1h_usd": 0.0 });
    let accounting = json!({ "known_subtotal_usd": 0.0, "budget_known_subtotal_usd": 0.0,
        "components": usd, "priced_attempts": 0, "excluded_attempts": 0,
        "unresolved_attempts": 0, "incomplete_attempts": 0,
        "budget_incomplete_attempts": 0, "settled_reasons": [] });
    let pending = |id: &str, delivery: &str, state: &str| {
        json!({ "inputId": id, "delivery": delivery, "state": state, "createdAt": 1,
            "blocks": [{ "type": "text", "text": raw }] })
    };
    let response = querymt_agent_session_core::testing::snapshot_response(
        &events,
        json!({ "summary": {
            "usage": { "latestRequest": null, "sessionTotals": null, "partial": false,
                "requestCount": 0, "contextTokens": null, "contextPosition": null,
                "accounting": accounting },
            "provider": null, "childSessions": [],
            "pendingInputs": [pending("q", "queue", "queued"), pending("s", "steer", "accepted")]
        } }),
    );
    let mut view = SessionView::new("test-agent", "s1", "/w", "restored");
    view.load(response);
    let panel = Panel::open(cx, view, Density::Comfortable);
    assert_eq!(panel.texts(cx), [raw.clone(), raw]);
    for button in ["waiting-copy-q", "waiting-copy-s"] {
        assert_eq!(panel.copied(cx, button).as_deref(), Some(BODY));
    }
}

#[gpui_kit::test]
fn any_other_waiting_text_stays_whole(cx: &mut TestAppContext) {
    let raw = message("m-1");
    let header = raw.strip_suffix(BODY).unwrap().to_owned();
    let unfilled = raw.replace("\"m-1\"", "null");
    let quoted = format!("> {}", raw.replace('\n', "\n> "));
    let fenced = format!("```yaml\n{header}```\nSee above.");
    for text in [
        "---\ntitle: Notes\n---\n\nText.",
        &header,
        &unfilled,
        &quoted,
        &fenced,
        &format!("---\n{}\n\n{BODY}", yaml("m-1")),
        &format!("For example:\n\n{raw}"),
        &format!("\n{raw}"),
    ] {
        let panel = Panel::with(cx, vec![input("q", false, text)]);
        panel.developer(cx);
        assert_eq!(panel.copied(cx, "waiting-copy-q").as_deref(), Some(text));
        assert_eq!(panel.toggle(cx, "q"), None, "{text}");
    }
    // Only the first header is one.
    let twice = format!("{header}{raw}");
    let panel = Panel::with(cx, vec![input("q", false, &twice)]);
    assert_eq!(panel.copied(cx, "waiting-copy-q"), Some(raw));
}

#[gpui_kit::test]
fn each_waiting_message_opens_its_own_metadata(cx: &mut TestAppContext) {
    let panel = Panel::with(
        cx,
        vec![
            input("q", false, &message("m-1")),
            input("s", true, &message("m-2")),
            input("end", false, "end"),
        ],
    );
    let following = |cx: &mut TestAppContext| {
        panel
            .pane
            .read_with(cx, |p, _| p.transcript.list.is_following_tail())
    };
    let normal = panel.height(cx, ["waiting-copy-q", "waiting-copy-s"]);
    panel.developer(cx);
    let closed = panel.height(cx, ["waiting-copy-q", "waiting-copy-s"]);
    assert!(closed <= normal + px(24.), "one short line: {closed}");
    let follows = following(cx);
    panel.click(cx, "ufm-waiting-q");
    assert_eq!(panel.toggle(cx, "q"), Some(true));
    assert_eq!(panel.toggle(cx, "s"), Some(false), "the other row");
    let block = |id: &str, message: &str| {
        (
            format!("ufm-md-waiting-{id}"),
            format!("```yaml\n{}\n```", yaml(message)),
        )
    };
    assert_eq!(panel.metadata(cx), [block("q", "m-1")]);
    assert_eq!(following(cx), follows, "the transcript is not touched");
    // The header and the message are copied apart.
    panel.click(cx, "copy");
    let yaml_copy = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(yaml_copy, Some(yaml("m-1")));
    assert_eq!(panel.copied(cx, "waiting-copy-q").as_deref(), Some(BODY));
    // The open row leaves: the next one keeps its own state.
    let session = panel.pane.read_with(cx, |p, _| p.session.clone()).unwrap();
    session.update(cx, |s, cx| {
        s.view.set_input_state("q", "queue", "discarded");
        cx.notify();
    });
    panel.render(cx);
    assert_eq!(panel.toggle(cx, "q"), None);
    assert_eq!(panel.toggle(cx, "s"), Some(false));
    panel.click(cx, "ufm-waiting-s");
    assert_eq!(panel.toggle(cx, "s"), Some(true));
    panel.click(cx, "ufm-waiting-s");
    assert_eq!(panel.toggle(cx, "s"), Some(false));
}

/// Remove and withdraw name the input as before.
#[gpui_kit::test]
fn a_waiting_message_with_a_header_is_removed_by_its_id(cx: &mut TestAppContext) {
    let panel = Panel::with(
        cx,
        vec![
            input("q", false, &message("m-1")),
            input("s", true, &message("m-2")),
        ],
    );
    for (id, button) in [("q", "waiting-rm-q"), ("s", "waiting-rm-s")] {
        panel.press(cx, button).unwrap();
        let sent: Vec<Value> = std::iter::from_fn(|| panel.requests.try_recv().ok())
            .map(|line| serde_json::from_str(&line).unwrap())
            .filter(|r: &Value| r["method"] == "_querymt/session/discardQueuedInput")
            .collect();
        assert_eq!(sent.len(), 1, "{id}");
        assert_eq!(sent[0]["params"]["input_id"], id);
    }
}

/// A message without text still names its attachments; one with a header and
/// attachments shows its body.
#[gpui_kit::test]
fn attachments_do_not_change_the_text(cx: &mut TestAppContext) {
    let image = |id: &str, text: &str| PendingInput {
        attachments: 1,
        ..input(id, false, text)
    };
    let panel = Panel::with(cx, vec![image("img", ""), image("both", &message("m-1"))]);
    assert_eq!(panel.copied(cx, "waiting-copy-img"), None);
    assert_eq!(panel.copied(cx, "waiting-copy-both").as_deref(), Some(BODY));
}
