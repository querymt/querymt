use super::user_words;
use crate::clock::tests::{ms, zone};
use crate::clock::{Clock, TestClock};
use crate::session::{ItemTimes, SessionView, Stamp, Taken};
use crate::ui::session_pane::{SessionPane, open_pane_with_density_for_test};
use crate::ui::session_view::Density;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, point,
    px,
};
use serde_json::{Value, json};

const NOW: &str = "2026-12-17T13:40:00Z";

fn clock(now: &str) -> Clock {
    Clock::at(ms(now), zone())
}

/// A finished run: a message, a text in the middle, a tool call, a steered
/// message and the answer; `timed` as the agent stores it, else without.
fn session(timed: bool) -> SessionView {
    let mut seq = 0;
    let mut event = |utc: &str, kind: &str, data: Value| {
        seq += 1;
        let mut event = json!({ "seq": seq, "session_seq": seq, "session_id": "s",
            "origin": "local", "kind": { "type": kind, "data": data } });
        if timed {
            event["timestamp"] = json!(ms(utc) / 1000);
        }
        event
    };
    let events = vec![
        event(
            "2026-12-14T17:05:12Z",
            "run_started",
            json!({ "run_id": "r", "origin": "x" }),
        ),
        event(
            "2026-12-14T17:05:12Z",
            "prompt_received",
            json!({ "content": "make it faster", "message_id": "u1" }),
        ),
        event(
            "2026-12-14T17:20:00Z",
            "assistant_message_stored",
            json!({ "content": "I look at the reader first.", "message_id": "a1" }),
        ),
        event(
            "2026-12-14T17:20:01Z",
            "tool_call_start",
            json!({ "tool_call_id": "t1", "tool_name": "shell", "arguments": "{}" }),
        ),
        event(
            "2026-12-14T17:20:09Z",
            "tool_call_end",
            json!({ "tool_call_id": "t1", "tool_name": "shell", "is_error": false, "result": "ok" }),
        ),
        event(
            "2026-12-14T17:21:00Z",
            "steering_accepted",
            json!({ "run_id": "r", "input_id": "i", "position": 1 }),
        ),
        event(
            "2026-12-14T17:22:00Z",
            "prompt_received",
            json!({ "content": "keep the tests", "message_id": "u2" }),
        ),
        event(
            "2026-12-14T17:22:00Z",
            "steering_applied",
            json!({ "run_id": "r", "input_id": "i", "boundary": "step", "latency_ms": 60_000 }),
        ),
        event(
            "2026-12-14T17:52:30Z",
            "assistant_message_stored",
            json!({ "content": "It is faster now.", "message_id": "a2" }),
        ),
        event(
            "2026-12-14T17:52:40Z",
            "run_completed",
            json!({ "run_id": "r", "outcome": "completed" }),
        ),
    ];
    let scope = json!({ "knownSubtotalUsd": 0.0, "completeTotalUsd": 0.0, "complete": true,
        "billing": "metered", "reasons": [], "pricedAttempts": 0, "excludedAttempts": 0,
        "unresolvedAttempts": 0, "incompleteAttempts": 0, "unaccountedGenerations": 0 });
    let mut view = SessionView::new("test-agent", "s", "/w", "times");
    view.load(json!({ "_meta": { "querymt/sessionLoadSnapshot.v1": {
        "runtimeStatus": { "phase": "idle", "active_run_id": null, "steerable": false,
            "pending_steering_count": 0, "queued_input_count": 0, "run_started_at_ms": null,
            "observation": { "availability": "live" } },
        "audit": { "events": events },
        "accounting": { "version": 1, "session": scope, "cycle": null },
    } } }));
    assert_eq!(view.items.len(), 5, "{:?}", view.items);
    view
}

fn open(
    cx: &mut TestAppContext,
    view: SessionView,
    density: Density,
) -> (AnyWindowHandle, Entity<SessionPane>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        cx.set_global(TestClock(clock(NOW)));
    });
    let store = crate::store::automations::schedule_ui_fixture();
    let opened = open_pane_with_density_for_test(cx, store, view, density);
    draw(cx, opened.0);
    opened
}

fn draw(cx: &mut TestAppContext, handle: AnyWindowHandle) {
    cx.update_window(handle, |_, window, cx| {
        for _ in 0..3 {
            window.refresh();
            window.render_frame(cx);
        }
    })
    .unwrap();
    cx.run_until_parked();
}

const MIDDLE: &str = "time:assistant-a1";

#[test]
fn a_message_that_waited_says_when_the_agent_took_it() {
    let at = |utc| Some(Stamp::seen(ms(utc)));
    let taken = |how| Some((how, Stamp::seen(ms("2026-12-17T13:28:00Z"))));
    let words = |times| {
        let said = user_words(times, &clock(NOW)).into_iter().flatten();
        said.map(|(_, words, _)| words).collect::<Vec<_>>()
    };
    let wrote = at("2026-12-17T13:26:00Z");
    let (read, started) = (taken(Taken::Read), taken(Taken::Started));
    let said = |at, taken| words(ItemTimes { at, taken });
    assert_eq!(said(wrote, None), ["14:26"]);
    assert_eq!(said(wrote, read), ["14:26", "read 14:28"]);
    assert_eq!(said(wrote, started), ["14:26", "started 14:28"]);
    // Written the evening before it was read.
    let evening = at("2026-12-16T20:00:00Z");
    assert_eq!(said(evening, read), ["yesterday 21:00", "read 14:28"]);
    // Nothing is made up for a time the agent did not send.
    assert_eq!(said(None, read), ["read 14:28"]);
    assert!(said(None, None).is_empty());
}

#[gpui_kit::test]
fn times_stand_under_messages_and_beside_the_icons(cx: &mut TestAppContext) {
    for density in [Density::Comfortable, Density::Compact] {
        let (handle, _pane) = open(cx, session(true), density);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        for shown in [
            "time:user-u1",
            "time:user-u2",
            "time:user-u2#taken",
            "time:assistant-a2#end",
        ] {
            assert!(vcx.debug_bounds(shown).is_some(), "{shown} {density:?}");
        }
        assert!(vcx.debug_bounds(MIDDLE).is_none(), "only with the pointer");
        // The answer's own time is its end, not a second one on the text.
        assert!(vcx.debug_bounds("time:assistant-a2").is_none());
    }
}

#[gpui_kit::test]
fn a_text_in_the_middle_shows_its_time_under_the_pointer(cx: &mut TestAppContext) {
    let (handle, pane) = open(cx, session(true), Density::Comfortable);
    let rows = |cx: &TestAppContext| {
        pane.read_with(cx, |pane, _| {
            let list = &pane.transcript.list;
            (0..list.item_count())
                .map(|ix| list.bounds_for_item(ix))
                .collect::<Vec<_>>()
        })
    };
    let before = rows(cx);
    let mut vcx = VisualTestContext::from_window(handle, cx);
    // The text follows the first message, whose time is its last line.
    let above = vcx.debug_bounds("time:user-u1").expect("a time");
    let text = point(above.left(), above.bottom() + px(24.));
    vcx.simulate_mouse_move(text, None, Modifiers::none());
    vcx.update(|window, cx| window.render_frame(cx));
    let time = vcx.debug_bounds(MIDDLE).expect("its time");
    assert!((time.center().y - text.y).abs() < px(12.), "on its line");
    assert_eq!(rows(cx), before, "nothing moved");
}

#[gpui_kit::test]
fn a_click_copies_the_time_and_says_so(cx: &mut TestAppContext) {
    let (handle, pane) = open(cx, session(true), Density::Comfortable);
    let mut vcx = VisualTestContext::from_window(handle, cx);
    let time = vcx.debug_bounds("time:user-u1").expect("the time");
    vcx.simulate_click(time.center(), Modifiers::none());
    let copied = vcx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("2026-12-14 18:05:12"));
    let flash = |cx: &TestAppContext| pane.read_with(cx, |pane, _| pane.items.copied.clone());
    assert_eq!(flash(cx).as_deref(), Some("time:user-u1"));
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(1300));
    cx.run_until_parked();
    assert_eq!(flash(cx), None);
}

#[gpui_kit::test]
fn copied_text_has_no_time(cx: &mut TestAppContext) {
    let (handle, pane) = open(cx, session(true), Density::Comfortable);
    let mut vcx = VisualTestContext::from_window(handle, cx);
    // From inside the first message to the time under the answer.
    let first = vcx.debug_bounds("time:user-u1").expect("the first time");
    let last = vcx.debug_bounds("time:assistant-a2#end").expect("the end");
    let start = point(first.right() - px(70.), first.top() - px(24.));
    let left = gpui_kit::MouseButton::Left;
    vcx.simulate_mouse_down(start, left, Modifiers::none());
    for to in [first.center(), last.center(), last.bottom_right()] {
        vcx.simulate_mouse_move(to, left, Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
    }
    vcx.simulate_mouse_up(last.bottom_right(), left, Modifiers::none());
    let selected = vcx.update(gpui_kit::base::TextSelection::selected_text);
    assert!(selected.contains("faster\n"), "{selected:?}");
    assert!(selected.contains("It is faster now."), "{selected:?}");
    let no_time = |text: &str| assert!(!text.contains(':'), "{text:?}");
    no_time(&selected);
    drop(vcx);
    cx.update(|cx| pane.update(cx, |pane, cx| pane.copy_turn(4, "k".into(), cx)));
    let answer = cx.read_from_clipboard().and_then(|item| item.text());
    let answer = answer.expect("the answer");
    assert!(answer.contains("I look at the reader first."), "{answer:?}");
    no_time(&answer);
}

#[gpui_kit::test]
fn without_times_the_rows_are_as_before(cx: &mut TestAppContext) {
    let mut heights = Vec::new();
    for density in [Density::Comfortable, Density::Compact] {
        for timed in [false, true] {
            let (handle, pane) = open(cx, session(timed), density);
            for size in [16., 28., 32.] {
                cx.update(|cx| gpui_kit::component::Theme::update(cx, |t| t.font_size = px(size)));
                draw(cx, handle);
                let mut vcx = VisualTestContext::from_window(handle, cx);
                let shown = vcx.debug_bounds("time:user-u1").is_some();
                assert_eq!(shown, timed, "a missing time shows nothing");
                drop(vcx);
                heights.push(pane.read_with(cx, |pane, _| {
                    let list = &pane.transcript.list;
                    let height = |ix| list.bounds_for_item(ix).map(|b| f32::from(b.size.height));
                    (0..list.item_count()).map(height).collect::<Vec<_>>()
                }));
            }
        }
        let timed = heights.split_off(3);
        assert_eq!(heights, timed, "{density:?}: a time makes no row taller");
        heights.clear();
    }
}

#[gpui_kit::test]
fn a_new_day_draws_once_and_measures_nothing(cx: &mut TestAppContext) {
    let (handle, pane) = open(cx, session(true), Density::Comfortable);
    let signatures = |cx: &TestAppContext| pane.read_with(cx, |p, _| p.transcript.sigs.clone());
    let before = signatures(cx);
    let drawn = std::rc::Rc::new(std::cell::Cell::new(0));
    let _watch = cx.update(|cx| {
        let drawn = drawn.clone();
        cx.observe(&pane, move |_, _| drawn.set(drawn.get() + 1))
    });
    let minute = std::time::Duration::from_secs(60);
    cx.executor().advance_clock(minute);
    cx.run_until_parked();
    assert_eq!(drawn.get(), 0, "the same day");
    cx.update(|cx| cx.set_global(TestClock(clock("2026-12-17T23:00:00Z"))));
    cx.executor().advance_clock(minute);
    cx.run_until_parked();
    assert_eq!(drawn.get(), 1);
    draw(cx, handle);
    assert_eq!(signatures(cx), before);
}
