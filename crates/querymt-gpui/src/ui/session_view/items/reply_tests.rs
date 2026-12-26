//! A reply that leads with an agent-message header (the YAML another agent
//! puts before its answer): what the transcript, find and copy show.

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, Pixels, SharedString, TestAppContext, px,
};
use serde_json::{Value, json};

use crate::session::{ItemKind, SessionView};
use crate::ui::find::{FindIndex, views_of};
use crate::ui::session_pane::{SessionPane, open_pane_with_density_for_test};
use crate::ui::session_view::Density;

const YAML: &str = r#"type: agent_message
kind: "answer"
from: "operator-a"
from_session: "11111111-1111-4111-8111-111111111111"
to: "coordinator"
to_session: "22222222-2222-4222-8222-222222222222"
sent_at: "2026-12-20T09:12:34Z"
message_id: "33333333-3333-4333-8333-333333333333"
in_reply_to: "44444444-4444-4444-8444-444444444444""#;

const BODY: &str =
    "The local build passed. **No tasks changed.**\n\n> Sent by an AI agent, not a human.";

fn header() -> String {
    format!("---\n{YAML}\n---\n")
}

fn reply() -> String {
    format!("{}\n{BODY}", header())
}

/// A session fed the way the app feeds it: `session/update` notifications.
struct Chat {
    view: SessionView,
    run: &'static str,
}

impl Chat {
    fn new() -> Self {
        let view = SessionView::new("test-agent", "s", "/w", "reply");
        let mut chat = Self { view, run: "" };
        chat.start("r1");
        chat
    }

    /// Run `run` begins with a prompt.
    fn start(&mut self, run: &'static str) {
        self.run = run;
        self.state("running");
        self.user(&format!("{run}-u"), "Did the build pass?");
    }

    fn state(&mut self, state: &str) {
        let params = json!({ "sessionId": "s", "state": state, "runId": self.run,
            "stopReason": "end_turn" });
        self.view.state_update(&params);
    }

    fn update(&mut self, mut update: Value) {
        update["_meta"] = json!({ "querymt": { "runId": self.run } });
        self.view
            .session_update(&json!({ "sessionId": "s", "update": update }));
    }

    fn chunk(&mut self, kind: &str, id: &str, text: &str) {
        self.update(json!({ "sessionUpdate": kind, "messageId": id,
            "content": { "type": "text", "text": text } }));
    }

    fn user(&mut self, id: &str, text: &str) {
        self.chunk("user_message_chunk", id, text);
    }

    fn text(&mut self, id: &str, text: &str) {
        self.chunk("agent_message_chunk", id, text);
    }

    fn thought(&mut self, id: &str) {
        self.chunk("agent_thought_chunk", id, "Let me look.");
    }

    /// Reasoning and two tool calls: one work group.
    fn tools(&mut self, id: &str) {
        self.thought(&format!("{id}-m"));
        for n in 0..2 {
            self.update(json!({ "sessionUpdate": "tool_call",
                "toolCallId": format!("{id}-{n}"), "title": "Run shell",
                "kind": "execute", "status": "completed" }));
        }
    }

    /// The finished conversation.
    fn done(mut self) -> SessionView {
        self.state("idle");
        self.view
    }
}

/// What the reply rows show, in order.
fn shown(view: &SessionView) -> Vec<String> {
    view.items
        .iter()
        .filter(|i| matches!(i.kind, ItemKind::Agent { .. }))
        .flat_map(views_of)
        .map(|(_, source)| source)
        .collect()
}

/// The reply rows' text as the agent sent it.
fn stored(view: &SessionView) -> Vec<String> {
    view.items
        .iter()
        .filter_map(|i| match &i.kind {
            ItemKind::Agent { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn answered() -> SessionView {
    let mut chat = Chat::new();
    chat.tools("t");
    chat.text("a", &reply());
    chat.done()
}

fn matches(view: &SessionView, query: &str) -> usize {
    let mut index = FindIndex::new();
    index.set_query(query, &view.items, 0);
    index.total()
}

#[test]
fn a_header_after_tool_calls_is_not_part_of_the_answer() {
    let view = answered();
    assert_eq!(shown(&view), [BODY]);
    assert_eq!(stored(&view), [reply()], "the text itself is untouched");
    let end = view.items.len() - 1;
    assert_eq!(view.turn_text(end), BODY, "Copy response");
    assert_eq!(view.fork_target(end).unwrap().response, BODY);
    assert_eq!(matches(&view, "operator-a"), 0);
    assert_eq!(matches(&view, "33333333"), 0);
    assert_eq!(matches(&view, "no tasks changed"), 1);
}

#[test]
fn only_the_first_text_after_a_tool_group_can_carry_a_header() {
    type Script = fn(&mut Chat);
    let whole = reply();
    let later = format!("The log:\n\n{whole}");
    let cases: [(&str, Script, Vec<&str>); 10] = [
        (
            "text before the tools does not use the chance up",
            |c| {
                c.text("a", "I will look.");
                c.tools("t");
                c.text("b", &reply());
            },
            vec!["I will look.", BODY],
        ),
        (
            "every tool group gives a new chance",
            |c| {
                c.tools("t");
                c.text("a", &reply());
                c.tools("t2");
                c.text("b", &reply());
            },
            vec![BODY, BODY],
        ),
        (
            "reasoning between the tools and the text",
            |c| {
                c.tools("t");
                c.thought("b");
                c.text("b", &reply());
            },
            vec![BODY],
        ),
        (
            "ordinary text uses it up",
            |c| {
                c.tools("t");
                c.text("a", "It passed.");
                c.text("b", &reply());
            },
            vec!["It passed.", &whole],
        ),
        (
            "also with reasoning before the second text",
            |c| {
                c.tools("t");
                c.text("a", "It passed.");
                c.thought("b");
                c.text("b", &reply());
            },
            vec!["It passed.", &whole],
        ),
        (
            "a header further down the same text",
            |c| {
                c.tools("t");
                c.text("a", &format!("The log:\n\n{}", reply()));
            },
            vec![&later],
        ),
        (
            "reasoning alone is not a tool group",
            |c| {
                c.thought("a");
                c.text("a", &reply());
            },
            vec![&whole],
        ),
        ("no tools", |c| c.text("a", &reply()), vec![&whole]),
        (
            "tools of another run",
            |c| {
                c.tools("t");
                c.state("idle");
                c.start("r2");
                c.text("a", &reply());
            },
            vec![&whole],
        ),
        (
            "a message of the user in between",
            |c| {
                c.tools("t");
                c.user("steer", "And the tests?");
                c.text("a", &reply());
            },
            vec![&whole],
        ),
    ];
    for (name, script, expected) in cases {
        let mut chat = Chat::new();
        script(&mut chat);
        assert_eq!(shown(&chat.done()), expected, "{name}");
    }
}

#[test]
fn other_leading_yaml_stays_in_the_answer() {
    let quoted = format!("> {}", reply().replace('\n', "\n> "));
    let fenced = format!("```yaml\n{}```\n", header());
    for text in [
        "---\ntitle: Release notes\n---\n\nText.",
        "---\n\nA rule, then text.\n\n---\n\nMore.",
        &quoted,
        &fenced,
        &format!("\n{}", reply()),
    ] {
        let mut chat = Chat::new();
        chat.tools("t");
        chat.text("a", text);
        assert_eq!(shown(&chat.done()), [text]);
    }
}

#[test]
fn a_streamed_header_never_shows() {
    let mut chat = Chat::new();
    chat.tools("t");
    let text = reply();
    let body_at = text.len() - BODY.len();
    for (at, c) in text.char_indices() {
        chat.text("a", c.encode_utf8(&mut [0; 4]));
        let end = at + c.len_utf8();
        let expected = text.get(body_at..end).unwrap_or_default();
        assert_eq!(shown(&chat.view), [expected], "after {end} bytes");
    }
    assert_eq!(shown(&chat.done()), [BODY]);
}

#[test]
fn a_prompt_waiting_to_be_sent_does_not_end_the_stream() {
    let mut chat = Chat::new();
    chat.tools("t");
    chat.text("a", "---\ntype: agent_message\nkind: ");
    chat.view
        .prompt_optimistic("p1", &[json!({ "type": "text", "text": "Thanks" })]);
    chat.text("a", "answer");
    assert_eq!(shown(&chat.view), [""]);
}

#[test]
fn an_unfinished_or_broken_header_shows_in_full() {
    let open = format!("---\n{YAML}");
    let broken = format!("---\n{YAML}\n----\n\n{BODY}");
    // Nothing but the header: it is all there is to read.
    let alone = header();
    for text in [&open, &broken, &alone] {
        let mut chat = Chat::new();
        chat.tools("t");
        chat.text("a", text);
        assert_eq!(shown(&chat.done()), [text.as_str()]);
    }
    // Ended by a failure instead of a reply.
    let mut chat = Chat::new();
    chat.tools("t");
    chat.text("a", &open);
    chat.view.prompt_failed("p1", "connection lost");
    chat.state("idle");
    assert_eq!(shown(&chat.view), [open.as_str()]);
    // A broken header shows while the reply still streams.
    let mut chat = Chat::new();
    chat.tools("t");
    chat.text("a", "---\ntype: agent_message\nJust a sentence.\n");
    assert_eq!(
        shown(&chat.view),
        ["---\ntype: agent_message\nJust a sentence.\n"]
    );
    // So does one the agent left for more tools.
    let mut chat = Chat::new();
    chat.tools("t");
    chat.text("a", &open);
    chat.tools("t2");
    assert_eq!(shown(&chat.view), [open.as_str()]);
}

/// A body may start with an indented line (a code block): Copy response and
/// the fork preview keep it. Other replies are trimmed and joined as before.
#[test]
fn copies_keep_the_indentation_of_the_first_line() {
    const CODE: &str = "    first()\n    second()";
    let coded = format!("{}\n{CODE}\n\n", header());
    let read = |script: &dyn Fn(&mut Chat)| {
        let mut chat = Chat::new();
        script(&mut chat);
        let view = chat.done();
        let end = view.items.len() - 1;
        (view.turn_text(end), view.fork_target(end).unwrap().response)
    };
    let alone = read(&|c| {
        c.tools("t");
        c.text("a", &coded);
    });
    assert_eq!(alone, (CODE.to_owned(), CODE.to_owned()));
    let after_text = read(&|c| {
        c.text("a", "\n  Look:\n");
        c.tools("t");
        c.text("b", &coded);
    });
    assert_eq!(
        after_text,
        (format!("Look:\n\n{CODE}"), format!("Look:\n{CODE}"))
    );
    // Blank text before the tools adds nothing.
    let after_blank = read(&|c| {
        c.text("a", "\n \n");
        c.tools("t");
        c.text("b", &coded);
    });
    assert_eq!(after_blank, (CODE.to_owned(), CODE.to_owned()));
    let plain = read(&|c| {
        c.tools("t");
        c.text("a", "\n  one\n");
        c.tools("t2");
        c.text("b", "  two \n");
    });
    assert_eq!(
        plain,
        ("one\n\ntwo".to_owned(), "one\n  two".to_owned()),
        "no header, no change"
    );
}

/// A template nobody filled in is no header, streaming or not.
#[test]
fn a_header_with_a_null_field_stays_in_the_answer() {
    for null in ["null", "Null", "NULL", "~"] {
        let text = reply().replace("\"33333333-3333-4333-8333-333333333333\"", null);
        assert_ne!(text, reply());
        let mut chat = Chat::new();
        chat.tools("t");
        chat.text("a", &text);
        assert_eq!(shown(&chat.view), [text.as_str()]);
        assert_eq!(shown(&chat.done()), [text.as_str()]);
    }
}

fn event(seq: i64, kind: &str, data: Value) -> Value {
    json!({ "seq": seq, "session_seq": seq, "timestamp": 1000 + seq, "session_id": "s",
            "origin": "local", "kind": { "type": kind, "data": data } })
}

fn load(view: &mut SessionView, events: &[Value], history: Value) {
    view.load(json!({ "_meta": { "querymt/sessionLoadSnapshot.v1": {
        "runtimeStatus": { "phase": "idle", "active_run_id": null, "steerable": false,
            "pending_steering_count": 0, "queued_input_count": 0, "run_started_at_ms": null,
            "observation": { "availability": "live" } },
        "audit": { "session_id": "s", "events": events, "tasks": [], "intent_snapshots": [],
            "decisions": [], "progress_entries": [], "artifacts": [], "delegations": [],
            "generated_at": "2026-01-01T00:00:00Z" },
        "cursor": { "local_seq": 0, "remote_seq_by_source": {} },
        "accounting": { "version": 1, "session": { "knownSubtotalUsd": 0.0,
            "completeTotalUsd": 0.0, "complete": true, "billing": "empty", "reasons": [],
            "pricedAttempts": 0, "excludedAttempts": 0, "unresolvedAttempts": 0,
            "incompleteAttempts": 0, "unaccountedGenerations": 0 }, "cycle": null },
        "subagentUpdates": [], "history": history } } }));
}

fn stored_events() -> Vec<Value> {
    vec![
        event(
            1,
            "prompt_received",
            json!({ "message_id": "u1", "content": "Did the build pass?" }),
        ),
        event(
            2,
            "tool_call_start",
            json!({ "tool_call_id": "t1", "tool_name": "shell", "arguments": "{}" }),
        ),
        event(
            3,
            "tool_call_end",
            json!({ "tool_call_id": "t1", "tool_name": "shell", "is_error": false, "result": "ok" }),
        ),
        event(
            4,
            "assistant_message_stored",
            json!({ "message_id": "a1", "content": reply() }),
        ),
    ]
}

#[test]
fn a_reloaded_reply_reads_like_the_streamed_one() {
    let mut view = SessionView::new("test-agent", "s", "/w", "reply");
    load(
        &mut view,
        &stored_events(),
        json!({ "complete": true, "before": null }),
    );
    assert_eq!(shown(&view), [BODY]);
    assert_eq!(stored(&view), [reply()]);
}

/// A run too long for one page of history starts at the reply. Nothing says
/// that the tools of the older page belong to it, so the text stays whole.
#[test]
fn a_reply_cut_off_from_its_tools_keeps_its_header() {
    let events = stored_events();
    let mut view = SessionView::new("test-agent", "s", "/w", "reply");
    load(
        &mut view,
        &events[3..],
        json!({ "complete": false, "before": "t1" }),
    );
    assert_eq!(shown(&view), [reply()]);
    view.history_page(&json!({ "events": events[..3],
        "history": { "complete": true, "before": null }, "truncated": [] }));
    assert_eq!(shown(&view), [reply()]);
}

// ---- the pane ---------------------------------------------------------------

fn open(
    cx: &mut TestAppContext,
    view: SessionView,
    density: Density,
) -> (AnyWindowHandle, Entity<SessionPane>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let store = crate::store::automations::schedule_ui_fixture();
    let (handle, pane) = open_pane_with_density_for_test(cx, store, view, density);
    render(cx, handle);
    (handle, pane)
}

fn render(cx: &mut TestAppContext, handle: AnyWindowHandle) {
    for _ in 0..2 {
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }
}

fn click(cx: &mut TestAppContext, handle: AnyWindowHandle, id: String) {
    cx.update_window(handle, |_, window, cx| {
        window.click(SharedString::from(id), cx)
    })
    .unwrap();
    render(cx, handle);
}

/// Kept Markdown of the pane that is not the user's.
fn built(cx: &mut TestAppContext, pane: &Entity<SessionPane>) -> Vec<(String, String)> {
    let mut built = pane.read_with(cx, |p, _| p.transcript.md.built());
    built.retain(|(id, _)| !id.starts_with("umd-"));
    built
}

#[gpui_kit::test]
fn the_row_draws_the_answer_without_its_header(cx: &mut TestAppContext) {
    for density in [Density::Comfortable, Density::Compact] {
        let (handle, pane) = open(cx, answered(), density);
        assert_eq!(
            built(cx, &pane),
            [("md-assistant-a".to_owned(), BODY.to_owned())]
        );
        let toggle = cx
            .update_window(handle, |_, window, _| {
                window.try_find("ufm-assistant-a").is_some()
            })
            .unwrap();
        assert!(!toggle, "the header is a developer tool");
        // The quick panel shows the actions while the pointer is on the turn.
        let row = pane.read_with(cx, |p, _| {
            let row = p.transcript.row_of_item("assistant-a").unwrap();
            p.transcript.list.bounds_for_item(row).unwrap()
        });
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        vcx.simulate_mouse_move(row.center(), None, gpui_kit::Modifiers::none());
        render(cx, handle);
        click(cx, handle, "copy-assistant-a".into());
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some(BODY));
    }
}

/// The button copies what `turn_text` gives, indentation included.
#[gpui_kit::test]
fn copy_response_keeps_an_indented_first_line(cx: &mut TestAppContext) {
    let mut chat = Chat::new();
    chat.tools("t");
    chat.text("a", &format!("{}\n    first()\n    second()\n", header()));
    let (handle, _pane) = open(cx, chat.done(), Density::Comfortable);
    click(cx, handle, "copy-assistant-a".into());
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("    first()\n    second()"));
}

fn set_developer(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    pane: &Entity<SessionPane>,
    on: bool,
) {
    let store = pane.read_with(cx, |p, _| p.store.clone());
    store.update(cx, |s, cx| s.set_developer_mode(on, cx));
    pane.update(cx, |_, cx| cx.notify());
    render(cx, handle);
}

/// Where the words beside the braces are drawn, if they are.
fn label(cx: &mut TestAppContext, handle: AnyWindowHandle) -> Option<Bounds<Pixels>> {
    gpui_kit::VisualTestContext::from_window(handle, cx).debug_bounds("reply-header-label")
}

/// The words stand to the right of the braces, inside the one button, whether
/// the header is open or not, also in the quick panel and with large text.
#[gpui_kit::test]
fn a_label_beside_the_braces_names_the_attached_header(cx: &mut TestAppContext) {
    for density in [Density::Comfortable, Density::Compact] {
        for rem in [16., 32.] {
            let (handle, pane) = open(cx, answered(), density);
            cx.update(|cx| gpui_kit::component::Theme::update(cx, |t| t.font_size = px(rem)));
            cx.update_window(handle, |_, window, _| window.refresh())
                .unwrap();
            render(cx, handle);
            assert!(label(cx, handle).is_none(), "normal mode");
            set_developer(cx, handle, &pane, true);
            for (open, tip) in [(false, "Show metadata"), (true, "Hide metadata")] {
                let toggle = cx
                    .update_window(handle, |_, window, _| window.find("ufm-assistant-a"))
                    .unwrap();
                assert_eq!(toggle.label(), Some("Front matter attached"));
                assert_eq!(toggle.description(), Some(tip));
                assert_eq!(toggle.expanded(), Some(open));
                let yaml = cx
                    .update_window(handle, |_, window, _| window.try_find("copy").is_some())
                    .unwrap();
                assert_eq!(yaml, open, "the YAML and its copy button");
                let (button, words) = (toggle.bounds(), label(cx, handle).unwrap());
                // An icon button of this size is as wide as it is high.
                assert!(words.left() >= button.left() + button.size.height * 0.75);
                assert!(words.right() <= button.right());
                assert!(words.top() >= button.top() && words.bottom() <= button.bottom());
                assert_eq!(button.size.height, px(rem * 1.25), "one line");
                // The middle of the button is on the words.
                assert!(words.contains(&button.center()));
                click(cx, handle, "ufm-assistant-a".into());
            }
            let (expanded, yaml_copy) = cx
                .update_window(handle, |_, window, _| {
                    let toggle = window.find("ufm-assistant-a");
                    (toggle.expanded(), window.try_find("copy").is_some())
                })
                .unwrap();
            assert_eq!((expanded, yaml_copy), (Some(false), false), "closed again");
            set_developer(cx, handle, &pane, false);
            assert!(label(cx, handle).is_none());
        }
    }
}

#[gpui_kit::test]
fn no_label_without_a_recognized_header(cx: &mut TestAppContext) {
    let held = format!("---\n{YAML}");
    let closed = header();
    let example = format!("For example:\n\n{}", reply());
    let whole = reply();
    let cases = [
        ("an example after prose", true, true, &example),
        ("no tools", false, true, &whole),
        ("other text", true, true, &BODY.to_owned()),
        ("never closed", true, true, &held),
        ("still streaming", true, false, &held),
        ("streaming, closed but without a body", true, false, &closed),
    ];
    for (name, tools, done, text) in cases {
        let mut chat = Chat::new();
        if tools {
            chat.tools("t");
        }
        chat.text("a", text);
        let view = if done { chat.done() } else { chat.view };
        let (handle, pane) = open(cx, view, Density::Comfortable);
        set_developer(cx, handle, &pane, true);
        let toggle = cx
            .update_window(handle, |_, window, _| window.try_find("ufm-assistant-a"))
            .unwrap();
        assert!(toggle.is_none(), "{name}");
        assert!(label(cx, handle).is_none(), "{name}");
    }
}

/// The toggle of a user message stays the plain icon button.
#[gpui_kit::test]
fn the_toggle_of_a_user_message_has_no_label(cx: &mut TestAppContext) {
    let mut chat = Chat::new();
    chat.user("note", &reply());
    let view = chat.done();
    let key = view.items.last().unwrap().key.clone();
    let (handle, pane) = open(cx, view, Density::Comfortable);
    set_developer(cx, handle, &pane, true);
    let toggle = cx
        .update_window(handle, |_, window, _| {
            window.find(SharedString::from(format!("ufm-{key}")))
        })
        .unwrap();
    assert_eq!(toggle.label(), Some("Show metadata"));
    assert_eq!(toggle.bounds().size.width, toggle.bounds().size.height);
    assert!(label(cx, handle).is_none());
}

#[gpui_kit::test]
fn developer_mode_shows_the_header_on_demand(cx: &mut TestAppContext) {
    let (handle, pane) = open(cx, answered(), Density::Comfortable);
    set_developer(cx, handle, &pane, true);
    let answer = ("md-assistant-a".to_owned(), BODY.to_owned());
    assert_eq!(built(cx, &pane), std::slice::from_ref(&answer));
    click(cx, handle, "ufm-assistant-a".into());
    let panel = (
        "ufm-md-assistant-a".to_owned(),
        format!("```yaml\n{YAML}\n```"),
    );
    assert_eq!(built(cx, &pane), [answer, panel]);
    click(cx, handle, "copy".into());
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(YAML), "the header alone");
    click(cx, handle, "copy-assistant-a".into());
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(BODY), "the answer alone");
    click(cx, handle, "ufm-assistant-a".into());
    let open = pane.read_with(cx, |p, _| {
        p.items
            .expanded
            .contains(&super::front_matter_key("assistant-a"))
    });
    assert!(!open);
}

/// A text held back while it streams is the same text once the run ends, so
/// the row, its kept Markdown and the find index must notice the difference.
#[gpui_kit::test]
fn a_held_back_text_shows_when_the_run_ends(cx: &mut TestAppContext) {
    let open_header = format!("---\n{YAML}");
    let mut chat = Chat::new();
    chat.tools("t");
    chat.text("a", &open_header);
    let mut index = FindIndex::new();
    index.set_query("operator-a", &chat.view.items, 0);
    assert_eq!(index.total(), 0);
    let (handle, pane) = open(cx, chat.view, Density::Comfortable);
    let text = |cx: &mut TestAppContext| built(cx, &pane).remove(0).1;
    assert_eq!(text(cx), "");
    let session = pane.read_with(cx, |p, _| p.session.clone()).unwrap();
    session.update(cx, |s, cx| {
        s.view.state_update(
            &json!({ "sessionId": "s", "state": "idle", "runId": "r1", "stopReason": "end_turn" }),
        );
        cx.notify();
        index.sync(&s.view.items);
    });
    render(cx, handle);
    assert_eq!(index.total(), 1);
    assert!(text(cx).starts_with("---\ntype: agent_message\n"));
}
