//! The stepped question card: a built-in question form of several questions
//! shows one question at a time under a segmented progress bar.

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyElement, AnyWindowHandle, AppContext as _, Bounds, Context, Entity, IntoElement,
    ParentElement as _, Pixels, Render, Styled as _, Subscription, TestAppContext,
    VisualTestContext, Window, div, px, size,
};
use serde_json::{Value, json};

use super::{RequestCards, RequestFilter};
use crate::store::AgentsStore;
use crate::store::requests::FieldDraft;
use crate::theme::palette;

/// The surface that shows the cards: the Inbox page (`page`) or the compact
/// card of a session pane.
struct Host {
    cards: Entity<RequestCards>,
    page: bool,
    _cards: Subscription,
}

impl Render for Host {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *palette(cx);
        let page = self.page;
        let keys = self.cards.read(cx).keys(&RequestFilter::All, cx);
        let cards: Vec<AnyElement> = keys
            .iter()
            .filter_map(|k| {
                self.cards
                    .update(cx, |c, cx| c.request_card(k, page, false, p, window, cx))
            })
            .collect();
        div().size_full().p_4().children(cards)
    }
}

struct Rig {
    window: AnyWindowHandle,
    cards: Entity<RequestCards>,
    store: Entity<AgentsStore>,
    sent: async_channel::Receiver<String>,
}

fn rig(cx: &mut TestAppContext, page: bool) -> Rig {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let mut store = crate::store::automations::schedule_ui_fixture();
    let (_, sent) = store.rpc_for_test("test-agent");
    let store = cx.new(|_| store);
    let for_cards = store.clone();
    let (window, host) =
        crate::ui::test_window::open(cx, Some(size(px(900.), px(1400.))), move |_, cx| {
            let cards = cx.new(|cx| RequestCards::new(for_cards, cx));
            cx.new(|cx| Host {
                _cards: cx.observe(&cards, |_, _, cx| cx.notify()),
                cards,
                page,
            })
        });
    let cards = host.read_with(cx, |h, _| h.cards.clone());
    Rig {
        window,
        cards,
        store,
        sent,
    }
}

/// The agent's `question` tool asking three questions as one form.
fn three_questions(id: &str) -> Value {
    let choices = |labels: &[&str]| -> Value {
        labels
            .iter()
            .map(|l| json!({ "const": l, "title": l }))
            .collect()
    };
    json!({
        "sessionId": "p", "mode": "form", "message": "Please answer 3 questions.",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "q0": { "type": "string", "title": "Database", "description": "Which database?",
                        "oneOf": choices(&["Postgres", "SQLite"]) },
                "q1": { "type": "array", "title": "Targets", "description": "Which targets?",
                        "items": { "anyOf": choices(&["Linux", "macOS"]) } },
                "q2": { "type": "string", "title": "Licence", "description": "Which licence?",
                        "oneOf": choices(&["MIT", "Apache-2.0"]) },
            },
            "required": ["q0", "q1", "q2"],
        },
        "_meta": { "querymt": { "elicitation_id": id, "source": "builtin:question" } }
    })
}

/// The same tool asking a single question.
fn one_question() -> Value {
    json!({
        "sessionId": "p", "mode": "form", "message": "Which database?",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "q0": { "type": "string", "title": "Database", "description": "Which database?",
                        "oneOf": [ { "const": "Postgres", "title": "Postgres" },
                                   { "const": "SQLite", "title": "SQLite" } ] },
            },
            "required": ["q0"],
        },
        "_meta": { "querymt": { "elicitation_id": "single", "source": "builtin:question" } }
    })
}

fn ask(cx: &mut TestAppContext, rig: &Rig, rpc: u64, params: Value) {
    cx.update(|cx| {
        rig.store.update(cx, |s, cx| {
            s.request_for_test("test-agent", rpc, "elicitation/create", params, cx)
        })
    });
    frame(cx, rig);
}

// Include a token with no break opportunities and a recognizable last statement.
fn one_line_script() -> String {
    let (start, end) = ("printf '%s' '", "'; printf 'END_OF_SCRIPT'");
    let script = format!("{start}{}{end}", "x".repeat(400 - start.len() - end.len()));
    assert_eq!(script.len(), 400);
    assert!(!script.contains('\n'));
    script
}

fn assert_approval_wraps(cx: &mut TestAppContext, page: crate::ui::Page, width: f32) {
    use crate::ui::{QmtApp, test_window};

    let mut store = crate::store::automations::schedule_ui_fixture();
    let (_, _sent) = store.rpc_for_test("test-agent");
    // Use the largest supported code font so the wrapped line needs vertical scrolling.
    store.prefs_mut().mono_font_size = Some(crate::theme::MONO_SIZE_RANGE.1);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_with(
            crate::theme::Appearance::builtin(true),
            &store.prefs().fonts(),
            cx,
        );
    });
    let store = cx.new(|cx| {
        store.install_main_for_test(
            crate::session::SessionView::new("test-agent", "p", "/w", "Review"),
            cx,
        );
        store
    });
    let (window, app) = test_window::open(cx, Some(size(px(width), px(800.))), |window, cx| {
        cx.new(|cx| QmtApp::new(store.clone(), window, cx))
    });
    app.update(cx, |app, cx| app.go(page, cx));
    let script = one_line_script();
    store.update(cx, |s, cx| {
        // Use command here so this checks wrapping independently of script formatting.
        s.request_for_test("test-agent", 1, "session/request_permission", json!({
            "sessionId": "p",
            "toolCall": {"toolCallId": "script", "title": "Review script", "kind": "execute", "rawInput": {"command": script}},
            "options": [
                {"optionId":"yes","name":"Allow","kind":"allow_once"},
                {"optionId":"no","name":"Reject","kind":"reject_once"}
            ]
        }), cx);
    });
    test_window::settle(cx, window);
    let bounds = |cx: &mut TestAppContext, selector| {
        VisualTestContext::from_window(window, cx)
            .debug_bounds(selector)
            .expect(selector)
    };
    let selector: &'static str = Box::leak(format!("approval-arguments:{script}").into_boxed_str());
    let text = bounds(cx, selector);
    let viewport = bounds(cx, "approval-viewport");
    let allow = bounds(cx, "request-action:yes:Allow");
    let reject = bounds(cx, "request-action:no:Reject");
    assert!(
        text.bottom() > viewport.bottom(),
        "the 400-character line must wrap and overflow vertically at {width}px"
    );
    assert!(viewport.bottom() <= allow.top().min(reject.top()));
    assert!(allow.bottom().max(reject.bottom()) <= px(800.));
    VisualTestContext::from_window(window, cx).simulate_event(gpui_kit::ScrollEvent {
        position: viewport.center(),
        delta: gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(-2000.), px(0.))),
        ..Default::default()
    });
    test_window::settle(cx, window);
    assert_eq!(bounds(cx, selector), text);
    test_window::scroll(cx, window, viewport.center(), 2000.);
    let end = bounds(cx, selector);
    assert!(end.top() < text.top());
    assert!((end.bottom() - viewport.bottom()).abs() <= px(1.));
    assert!(end.left() >= viewport.left() - px(1.));
    assert!(end.right() <= viewport.right() + px(1.));
    assert_eq!(bounds(cx, "request-action:yes:Allow"), allow);
    assert_eq!(bounds(cx, "request-action:no:Reject"), reject);
}

#[gpui_kit::test]
fn approval_wraps_in_session(cx: &mut TestAppContext) {
    for width in [1100., crate::ui::MIN_WINDOW_W] {
        assert_approval_wraps(cx, crate::ui::Page::Session, width);
    }
}

#[gpui_kit::test]
fn approval_wraps_in_inbox(cx: &mut TestAppContext) {
    for width in [1100., crate::ui::MIN_WINDOW_W] {
        assert_approval_wraps(cx, crate::ui::Page::Inbox, width);
    }
}

#[gpui_kit::test]
fn approval_arguments_in_both_layouts(cx: &mut TestAppContext) {
    let script = one_line_script();
    let expected_script = format!("script: {script}");
    for page in [true, false] {
        let rig = rig(cx, page);
        for (rpc, kind, input, expected) in [
            (
                1,
                "execute",
                json!({"command":"git","args":["reset","--hard"]}),
                "git reset --hard",
            ),
            (
                2,
                "execute",
                json!({"command":"sh","args":["-c","echo one\necho two", "a b"],"cwd":"/tmp"}),
                "command: sh -c 'echo one\necho two' 'a b'\ncwd: /tmp",
            ),
            (
                3,
                "edit",
                json!({"content":"first\nsecond","path":"file"}),
                "content: first\nsecond\npath: file",
            ),
            (
                4,
                "execute",
                json!({"script": script}),
                expected_script.as_str(),
            ),
            (
                5,
                "execute",
                json!({"script": "printf one\n\n  printf two"}),
                "script: printf one\n\n  printf two",
            ),
        ] {
            let params = json!({
                "sessionId": "p",
                "toolCall": {"toolCallId": rpc.to_string(), "title": "Review",
                    "kind": kind, "rawInput": input},
                "options": [{"optionId":"yes","name":"Allow","kind":"allow_once"}]
            });
            rig.store.update(cx, |s, cx| {
                s.request_for_test("test-agent", rpc, "session/request_permission", params, cx)
            });
            frame(cx, &rig);
            assert!(
                shown(cx, &rig, format!("approval-arguments:{expected}")),
                "page={page}: {expected}"
            );
        }
    }
}

fn frame(cx: &mut TestAppContext, rig: &Rig) {
    cx.run_until_parked();
    cx.update_window(rig.window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

fn bounds(cx: &mut TestAppContext, rig: &Rig, selector: String) -> Option<Bounds<Pixels>> {
    // `debug_bounds` takes a static selector; tests may leak a few.
    let selector: &'static str = Box::leak(selector.into_boxed_str());
    VisualTestContext::from_window(rig.window, cx).debug_bounds(selector)
}

fn shown(cx: &mut TestAppContext, rig: &Rig, selector: impl Into<String>) -> bool {
    bounds(cx, rig, selector.into()).is_some()
}

fn click(cx: &mut TestAppContext, rig: &Rig, selector: impl Into<String>) {
    let selector = selector.into();
    let at = bounds(cx, rig, selector.clone())
        .unwrap_or_else(|| panic!("`{selector}` is on screen"))
        .center();
    VisualTestContext::from_window(rig.window, cx).simulate_click(at, gpui_kit::Modifiers::none());
    frame(cx, rig);
}

/// The fields (question indices) the card shows.
fn fields_shown(cx: &mut TestAppContext, rig: &Rig, n: usize) -> Vec<usize> {
    (0..n)
        .filter(|i| shown(cx, rig, format!("request-field:{i}")))
        .collect()
}

/// The state each section of the progress bar is drawn in.
fn sections(cx: &mut TestAppContext, rig: &Rig, n: usize) -> Vec<&'static str> {
    (0..n)
        .map(|i| {
            ["done", "current", "pending"]
                .into_iter()
                .find(|s| shown(cx, rig, format!("request-step:{i}:{s}")))
                .unwrap_or("missing")
        })
        .collect()
}

/// Every answer the app sent to the agent so far.
fn answers(rig: &Rig) -> Vec<Value> {
    std::iter::from_fn(|| rig.sent.try_recv().ok())
        .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|message| message.get("result").is_some())
        .collect()
}

#[gpui_kit::test]
fn three_questions_show_the_bar_and_only_the_first_question(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    ask(cx, &rig, 1, three_questions("form-1"));
    assert!(shown(cx, &rig, "request-steps"), "the progress bar");
    assert_eq!(sections(cx, &rig, 3), ["current", "pending", "pending"]);
    assert!(
        !shown(cx, &rig, "request-step:3:pending"),
        "one section per question"
    );
    assert_eq!(fields_shown(cx, &rig, 3), [0]);
    assert!(shown(cx, &rig, "request-option:0:Postgres:false"));
    assert!(shown(cx, &rig, "request-action:next:Next"));
    assert!(!shown(cx, &rig, "request-action:accept:Submit"));
    assert!(shown(cx, &rig, "request-action:decline:Decline"));
}

#[gpui_kit::test]
fn next_back_and_submit_send_every_answer_at_once(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    ask(cx, &rig, 7, three_questions("form-1"));

    // Question 1: pick SQLite, then Next.
    click(cx, &rig, "request-option:0:SQLite:false");
    assert!(shown(cx, &rig, "request-option:0:SQLite:true"));
    assert_eq!(sections(cx, &rig, 3), ["current", "pending", "pending"]);
    click(cx, &rig, "request-action:next:Next");
    assert_eq!(fields_shown(cx, &rig, 3), [1]);
    assert_eq!(sections(cx, &rig, 3), ["done", "current", "pending"]);

    // Question 2 (several choices): Linux, then Next to the last question.
    click(cx, &rig, "request-option:1:Linux:false");
    click(cx, &rig, "request-action:next:Next");
    assert_eq!(fields_shown(cx, &rig, 3), [2]);
    assert_eq!(sections(cx, &rig, 3), ["done", "done", "current"]);
    assert!(shown(cx, &rig, "request-action:accept:Submit"));
    assert!(!shown(cx, &rig, "request-action:next:Next"));
    click(cx, &rig, "request-option:2:MIT:false");
    assert!(answers(&rig).is_empty(), "nothing is sent before Submit");

    // Back to the first question through its section: the answer is kept.
    click(cx, &rig, "request-step:0:done");
    assert_eq!(fields_shown(cx, &rig, 3), [0]);
    assert_eq!(sections(cx, &rig, 3), ["current", "done", "done"]);
    assert!(shown(cx, &rig, "request-option:0:SQLite:true"));
    assert!(shown(cx, &rig, "request-action:next:Next"));
    // Change it, and go forward to the last question through its section.
    click(cx, &rig, "request-option:0:Postgres:false");
    assert!(shown(cx, &rig, "request-option:0:Postgres:true"));
    click(cx, &rig, "request-step:2:done");
    assert_eq!(fields_shown(cx, &rig, 3), [2]);
    assert!(shown(cx, &rig, "request-option:2:MIT:true"));

    click(cx, &rig, "request-action:accept:Submit");
    let sent = answers(&rig);
    assert_eq!(sent.len(), 1, "one answer for the whole form: {sent:?}");
    assert_eq!(sent[0]["id"], 7);
    assert_eq!(
        sent[0]["result"],
        json!({ "action": "accept",
                "content": { "q0": "Postgres", "q1": ["Linux"], "q2": "MIT" } })
    );

    // The submitted card shows every question with its answer, no bar.
    assert!(!shown(cx, &rig, "request-steps"));
    assert_eq!(fields_shown(cx, &rig, 3), [0, 1, 2]);
    assert!(shown(cx, &rig, "request-option:0:Postgres:true"));
    assert!(shown(cx, &rig, "request-option:1:Linux:true"));
    assert!(shown(cx, &rig, "request-option:2:MIT:true"));
    assert!(!shown(cx, &rig, "request-option:0:SQLite:false"));
}

#[gpui_kit::test]
fn submit_with_an_open_question_shows_that_question(cx: &mut TestAppContext) {
    let rig = rig(cx, true);
    ask(cx, &rig, 3, three_questions("form-1"));
    click(cx, &rig, "request-option:0:SQLite:false");
    // Skip the second question, answer the third, Submit.
    click(cx, &rig, "request-step:2:pending");
    click(cx, &rig, "request-option:2:MIT:false");
    assert_eq!(sections(cx, &rig, 3), ["done", "pending", "current"]);
    click(cx, &rig, "request-action:accept:Submit");
    assert!(answers(&rig).is_empty(), "an incomplete form is not sent");
    assert_eq!(fields_shown(cx, &rig, 3), [1]);
    assert_eq!(sections(cx, &rig, 3), ["done", "current", "done"]);
    let error = rig
        .store
        .read_with(cx, |s, _| s.requests()[0].error.clone());
    assert_eq!(error.as_deref(), Some("Please complete Targets."));
    // A typed answer completes it; Next from here goes to the last question.
    let key = rig.store.read_with(cx, |s, _| s.requests()[0].key.clone());
    cx.update(|cx| {
        rig.store.update(cx, |s, cx| {
            s.set_draft(
                &key,
                1,
                FieldDraft {
                    value: json!([]),
                    custom: Some("FreeBSD".into()),
                },
                cx,
            )
        })
    });
    frame(cx, &rig);
    assert_eq!(sections(cx, &rig, 3), ["done", "current", "done"]);
    click(cx, &rig, "request-action:next:Next");
    click(cx, &rig, "request-action:accept:Submit");
    let sent = answers(&rig);
    assert_eq!(
        sent[0]["result"]["content"],
        json!({ "q0": "SQLite", "q1": ["FreeBSD"], "q2": "MIT" })
    );
}

#[gpui_kit::test]
fn a_single_question_card_has_no_bar(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    ask(cx, &rig, 1, one_question());
    assert!(!shown(cx, &rig, "request-steps"));
    assert!(!shown(cx, &rig, "request-step:0:current"));
    assert_eq!(fields_shown(cx, &rig, 1), [0]);
    assert!(shown(cx, &rig, "request-action:accept:Submit"));
    assert!(!shown(cx, &rig, "request-action:next:Next"));
    click(cx, &rig, "request-option:0:SQLite:false");
    click(cx, &rig, "request-action:accept:Submit");
    let sent = answers(&rig);
    assert_eq!(
        sent[0]["result"],
        json!({ "action": "accept", "content": { "q0": "SQLite" } })
    );
}

#[gpui_kit::test]
fn the_question_on_screen_survives_a_redelivery_and_resets_for_a_new_request(
    cx: &mut TestAppContext,
) {
    let rig = rig(cx, false);
    ask(cx, &rig, 1, three_questions("form-1"));
    click(cx, &rig, "request-step:1:pending");
    assert_eq!(fields_shown(cx, &rig, 3), [1]);

    // The connection drops: the card waits offline, showing every question.
    cx.update(|cx| {
        rig.store
            .update(cx, |s, cx| s.retire_requests_for_test("test-agent", cx))
    });
    frame(cx, &rig);
    assert!(!shown(cx, &rig, "request-steps"));
    assert_eq!(fields_shown(cx, &rig, 3), [0, 1, 2]);

    // The agent re-delivers the same question: back where the user was.
    ask(cx, &rig, 2, three_questions("form-1"));
    assert_eq!(fields_shown(cx, &rig, 3), [1]);
    assert_eq!(sections(cx, &rig, 3), ["pending", "current", "pending"]);

    // The question ends for good: cancelled, and the agent confirms it.
    let first = rig.store.read_with(cx, |s, _| s.requests()[0].key.clone());
    cx.update(|cx| {
        rig.store.update(cx, |s, cx| {
            s.answer_elicitation(&first, "cancel", cx);
            s.elicitation_notification_for_test(
                "test-agent",
                "_querymt/elicitation/completed",
                &json!({ "elicitation_id": "form-1", "outcome": "cancel" }),
                cx,
            );
        })
    });
    frame(cx, &rig);
    assert!(
        !shown(cx, &rig, "request-steps"),
        "the answered card stacks"
    );

    // A new request under the same key (same elicitation id, new delivery)
    // starts at its first question, though the card kept its key.
    ask(cx, &rig, 3, three_questions("form-1"));
    let (key, step) = rig.cards.read_with(cx, |cards, cx| {
        let store = rig.store.read(cx);
        let req = &store.requests()[0];
        (req.key.clone(), cards.step(req))
    });
    assert_eq!(key, first, "the same card key");
    assert_eq!(step, 0);
    assert_eq!(fields_shown(cx, &rig, 3), [0]);
    assert_eq!(sections(cx, &rig, 3), ["current", "pending", "pending"]);

    // A request under another key starts at its first question too.
    ask(cx, &rig, 4, three_questions("form-2"));
    let step = rig.cards.read_with(cx, |cards, cx| {
        let store = rig.store.read(cx);
        let req = store
            .requests()
            .iter()
            .find(|r| r.key.ends_with("form-2"))
            .unwrap();
        cards.step(req)
    });
    assert_eq!(step, 0);
}

#[gpui_kit::test]
fn back_shows_the_previous_question_with_its_answer(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    ask(cx, &rig, 1, three_questions("form-1"));
    assert!(
        !shown(cx, &rig, "request-action:back:Back"),
        "none on the first"
    );
    click(cx, &rig, "request-option:0:SQLite:false");
    click(cx, &rig, "request-action:next:Next");
    click(cx, &rig, "request-option:1:Linux:false");
    click(cx, &rig, "request-action:next:Next");
    assert_eq!(fields_shown(cx, &rig, 3), [2]);

    click(cx, &rig, "request-action:back:Back");
    assert_eq!(fields_shown(cx, &rig, 3), [1]);
    assert!(shown(cx, &rig, "request-option:1:Linux:true"));
    click(cx, &rig, "request-action:back:Back");
    assert_eq!(fields_shown(cx, &rig, 3), [0]);
    assert!(shown(cx, &rig, "request-option:0:SQLite:true"));
    assert!(!shown(cx, &rig, "request-action:back:Back"));
    assert!(answers(&rig).is_empty(), "Back sends nothing");
}

#[gpui_kit::test]
fn enter_in_a_typed_answer_goes_to_the_next_question(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    ask(cx, &rig, 1, three_questions("form-1"));
    // A typed answer to the first question, then Enter in its input.
    let key = rig.store.read_with(cx, |s, _| s.requests()[0].key.clone());
    cx.update(|cx| {
        rig.store.update(cx, |s, cx| {
            s.set_draft(
                &key,
                0,
                FieldDraft {
                    value: json!(""),
                    custom: Some("CockroachDB".into()),
                },
                cx,
            )
        })
    });
    frame(cx, &rig);
    let input = rig.cards.read_with(cx, |cards, _| {
        cards
            .form_inputs
            .get(&(key.clone(), 0, true))
            .map(|(input, _)| input.clone())
            .expect("the typed answer's input")
    });
    cx.update_window(rig.window, |_, window, cx| {
        input.update(cx, |s, cx| s.focus(window, cx));
    })
    .unwrap();
    frame(cx, &rig);
    VisualTestContext::from_window(rig.window, cx).simulate_keystrokes("enter");
    frame(cx, &rig);
    assert_eq!(fields_shown(cx, &rig, 3), [1]);
    assert!(
        answers(&rig).is_empty(),
        "Enter before the last question is Next"
    );
    assert_eq!(sections(cx, &rig, 3), ["done", "current", "pending"]);
}

#[gpui_kit::test]
fn a_stepped_card_heads_each_step_with_its_question(cx: &mut TestAppContext) {
    for page in [false, true] {
        let rig = rig(cx, page);
        ask(cx, &rig, 1, three_questions("form-1"));
        // The question on screen is the header's line, as on a single
        // question card, and is not repeated under the options.
        assert!(shown(cx, &rig, "request-detail:Which database?"));
        assert!(!shown(
            cx,
            &rig,
            "request-detail:Please answer 3 questions."
        ));
        assert!(!shown(cx, &rig, "request-description:0"));

        click(cx, &rig, "request-action:next:Next");
        assert!(shown(cx, &rig, "request-detail:Which targets?"));
        assert!(!shown(cx, &rig, "request-detail:Which database?"));
        assert!(!shown(cx, &rig, "request-description:1"));

        click(cx, &rig, "request-step:2:pending");
        assert!(shown(cx, &rig, "request-detail:Which licence?"));
        assert!(!shown(cx, &rig, "request-description:2"));

        // Copy still copies the whole form: every question and its options.
        let text = rig.store.read_with(cx, |s, _| {
            crate::store::request_help::request_text(&s.requests()[0]).unwrap()
        });
        for part in [
            "Please answer 3 questions.",
            "Which database?",
            "- Postgres",
            "- SQLite",
            "Which targets?",
            "- Linux",
            "- macOS",
            "Which licence?",
            "- MIT",
            "- Apache-2.0",
        ] {
            assert!(text.contains(part), "`{part}` in the copy: {text}");
        }
    }
}

#[gpui_kit::test]
fn a_stacked_card_keeps_the_message_and_every_question(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    ask(cx, &rig, 1, three_questions("form-1"));
    // Offline, the card stacks every question under the form's message.
    cx.update(|cx| {
        rig.store
            .update(cx, |s, cx| s.retire_requests_for_test("test-agent", cx))
    });
    frame(cx, &rig);
    assert!(shown(cx, &rig, "request-detail:Please answer 3 questions."));
    for fix in 0..3 {
        assert!(shown(cx, &rig, format!("request-description:{fix}")));
    }
}

#[gpui_kit::test]
fn a_single_question_is_headed_by_the_question_alone(cx: &mut TestAppContext) {
    for page in [false, true] {
        let rig = rig(cx, page);
        ask(cx, &rig, 1, one_question());
        assert!(shown(cx, &rig, "request-detail:Which database?"));
        assert!(!shown(cx, &rig, "request-description:0"));
        // The question sits on the row of Copy, as on a stepped card.
        let question = bounds(cx, &rig, "request-detail:Which database?".into()).unwrap();
        let copy = bounds(cx, &rig, "request-copy".into()).expect("Copy");
        assert!(question.top() < copy.bottom() && copy.top() < question.bottom());
    }
}

#[gpui_kit::test]
fn a_form_that_is_not_a_question_keeps_its_title(cx: &mut TestAppContext) {
    let rig = rig(cx, false);
    let mut form = three_questions("form-1");
    form["_meta"]["querymt"]["source"] = json!("mcp:server");
    ask(cx, &rig, 1, form);
    assert!(shown(cx, &rig, "request-title"));
    assert!(shown(cx, &rig, "request-detail:Please answer 3 questions."));
    assert!(!shown(cx, &rig, "request-steps"));
}

#[gpui_kit::test]
fn the_progress_bar_sits_above_the_question_text(cx: &mut TestAppContext) {
    let long = "Which database should the cache use, given that the service already \
                talks to a shared Postgres server, runs on small machines with little \
                memory, and has to keep working while the network is down for minutes?";
    for page in [false, true] {
        let rig = rig(cx, page);
        let mut form = three_questions("form-1");
        form["requestedSchema"]["properties"]["q0"]["description"] = json!(long);
        ask(cx, &rig, 1, form);
        let bar = bounds(cx, &rig, "request-steps".into()).expect("the bar");
        let copy = bounds(cx, &rig, "request-copy".into()).expect("Copy");
        let question = bounds(cx, &rig, format!("request-detail:{long}")).unwrap();
        assert!(question.size.height > px(30.), "{question:?} wraps");
        let card = bounds(cx, &rig, "request-card".into()).expect("the card");
        // A strip along the card's top edge, the card's full width (inside
        // the session pane card's 1 px border; the Inbox card has none),
        // above the question text and the icons.
        let border = px(if page { 0. } else { 1. });
        assert_eq!(bar.top(), card.top() + border, "{bar:?} on top of {card:?}");
        assert_eq!(bar.left(), card.left() + border, "{bar:?} in {card:?}");
        assert_eq!(bar.right(), card.right() - border, "{bar:?} in {card:?}");
        assert_eq!(bar.size.height, px(super::STEP_BAR));
        assert!(bar.bottom() < question.top(), "{bar:?} above {question:?}");
        assert!(bar.bottom() < copy.top(), "{bar:?} above {copy:?}");
    }
}
