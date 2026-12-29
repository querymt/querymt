use super::fenced;

/// Slash commands in the transcript (slash-command-transcript).
use gpui_kit::AppContext as _;
use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

use crate::session::SessionView;
use crate::ui::find;
use crate::ui::session_pane::{SessionPane, open_pane_for_test};

const TEMPLATE: &str = "The user invoked the slash command `/explain` with: closures";

fn record(name: &str, arguments: &str, source: &str, effect: &str) -> serde_json::Value {
    json!({ "querymt": { "slashCommand": {
        "name": name, "arguments": arguments, "source": source, "effect": effect } } })
}

fn explain() -> SessionView {
    let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
    view.apply(
        &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
        "content": { "type": "text", "text": TEMPLATE },
        "_meta": record("explain", "closures", "project", "prompt") }),
    );
    view
}

fn compacting(meta: Option<serde_json::Value>) -> SessionView {
    let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
    let mut update = json!({ "sessionUpdate": "compaction_update", "compactionId": "c1",
        "status": "in_progress" });
    if let Some(meta) = meta {
        update["_meta"] = meta;
    }
    view.apply(&update);
    view.apply(
        &json!({ "sessionUpdate": "compaction_summary_chunk", "compactionId": "c1",
        "content": { "type": "text", "text": "the summary" } }),
    );
    view.apply(
        &json!({ "sessionUpdate": "compaction_update", "compactionId": "c1",
        "status": "completed" }),
    );
    view
}

fn open(
    cx: &mut gpui_kit::TestAppContext,
    view: SessionView,
) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<SessionPane>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let (handle, pane) =
        open_pane_for_test(cx, crate::store::automations::schedule_ui_fixture(), view);
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    (handle, pane)
}

fn expand(
    cx: &mut gpui_kit::TestAppContext,
    handle: gpui_kit::AnyWindowHandle,
    pane: &gpui_kit::Entity<SessionPane>,
    key: String,
) {
    cx.update_window(handle, |_, window, cx| {
        pane.update(cx, |pane, cx| {
            pane.items.expanded.insert(key);
            cx.notify();
        });
        window.render_frame(cx);
    })
    .unwrap();
}

fn key_of(pane: &gpui_kit::Entity<SessionPane>, cx: &mut gpui_kit::TestAppContext) -> String {
    cx.update(|cx| {
        pane.read(cx).view(cx).expect("a session").items[0]
            .key
            .clone()
    })
}

#[gpui_kit::test]
fn prompt_command_bubble_shows_the_typed_text(cx: &mut gpui_kit::TestAppContext) {
    let (handle, pane) = open(cx, explain());
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(
        vcx.debug_bounds("user-command-name").is_some(),
        "`/explain` is drawn apart"
    );
    assert!(
        vcx.debug_bounds("user-command-expansion").is_none(),
        "the expansion is hidden by default"
    );
    drop(vcx);
    // The bubble's Markdown is what was typed after the name, never the
    // template the model received.
    let built = cx.update(|cx| pane.read(cx).transcript.md.built());
    assert_eq!(
        built,
        vec![("umd-user-u1".to_owned(), "closures".to_owned())]
    );
    let indexed: Vec<_> = cx.update(|cx| {
        pane.read(cx)
            .view(cx)
            .unwrap()
            .items
            .iter()
            .flat_map(find::views_of)
            .collect()
    });
    assert_eq!(indexed, built);
    let text = cx.update(|cx| match &pane.read(cx).view(cx).unwrap().items[0].kind {
        crate::session::ItemKind::User { text, .. } => text.clone(),
        _ => panic!("a user row"),
    });
    assert_eq!(text, "/explain closures");
}

#[gpui_kit::test]
fn expanded_prompt_on_demand(cx: &mut gpui_kit::TestAppContext) {
    let (handle, pane) = open(cx, explain());
    let key = key_of(&pane, cx);
    expand(
        cx,
        handle,
        &pane,
        crate::ui::session_view::expansion_key(&key),
    );
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(
        vcx.debug_bounds("user-command-expansion").is_some(),
        "the expanded prompt shows under the bubble"
    );
}

#[gpui_kit::test]
fn a_message_without_a_record_has_no_command_form(cx: &mut gpui_kit::TestAppContext) {
    let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
    view.apply(
        &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
        "content": { "type": "text", "text": "/tmp is full, why?" } }),
    );
    let (handle, pane) = open(cx, view);
    let key = key_of(&pane, cx);
    expand(
        cx,
        handle,
        &pane,
        crate::ui::session_view::expansion_key(&key),
    );
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("user-command-name").is_none());
    assert!(vcx.debug_bounds("user-command-expansion").is_none());
    drop(vcx);
    let built = cx.update(|cx| pane.read(cx).transcript.md.built());
    assert_eq!(
        built,
        vec![("umd-user-u1".to_owned(), "/tmp is full, why?".to_owned())]
    );
}

#[gpui_kit::test]
fn copy_copies_the_typed_text(cx: &mut gpui_kit::TestAppContext) {
    let (handle, _pane) = open(cx, explain());
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    // The actions show while the pointer is over the message.
    let name = vcx.debug_bounds("user-command-name").expect("the bubble");
    vcx.simulate_mouse_move(name.center(), None, gpui_kit::Modifiers::none());
    vcx.update(|window, cx| window.render_frame(cx));
    let copy = vcx
        .debug_bounds("user-copy")
        .expect("the copy button shows on hover");
    vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
    let copied = vcx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("/explain closures"));
}

#[gpui_kit::test]
fn manual_compaction_names_the_command_and_shows_instructions(cx: &mut gpui_kit::TestAppContext) {
    let meta = record("compact", "keep the API decisions", "builtin", "action");
    let (handle, pane) = open(cx, compacting(Some(meta)));
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("compaction-command").is_some());
    assert!(vcx.debug_bounds("compaction-request").is_some());
    assert!(vcx.debug_bounds("compaction-instructions").is_none());
    drop(vcx);
    let (key, requested) = cx.update(|cx| {
        let row = &pane.read(cx).view(cx).unwrap().items[0];
        match &row.kind {
            crate::session::ItemKind::Compaction(c) => (row.key.clone(), c.requested.clone()),
            _ => panic!("a compaction row"),
        }
    });
    assert_eq!(requested.as_deref(), Some("keep the API decisions"));
    // The full instructions are in the details.
    expand(cx, handle, &pane, key);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("compaction-instructions").is_some());
}

#[gpui_kit::test]
fn manual_compaction_without_instructions_names_only_the_command(
    cx: &mut gpui_kit::TestAppContext,
) {
    let meta = record("compact", "", "builtin", "action");
    let (handle, _pane) = open(cx, compacting(Some(meta)));
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("compaction-command").is_some());
    assert!(vcx.debug_bounds("compaction-request").is_none());
}

#[gpui_kit::test]
fn automatic_compaction_row_is_unchanged(cx: &mut gpui_kit::TestAppContext) {
    let (handle, pane) = open(cx, compacting(None));
    let key = key_of(&pane, cx);
    expand(cx, handle, &pane, key);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("compaction-command").is_none());
    assert!(vcx.debug_bounds("compaction-request").is_none());
    assert!(vcx.debug_bounds("compaction-instructions").is_none());
}

const WORKTREE_ACTION: &str = r#"{ "sessionUpdate": "available_commands_update",
    "availableCommands": [{ "name": "worktree", "description": "",
        "_meta": { "querymt": { "source": "builtin", "effect": "action" } } }] }"#;

fn worktree_reply(text: &str, code: Option<&str>) -> serde_json::Value {
    let mut querymt = json!({ "slashCommand": {
        "name": "worktree", "arguments": "list", "source": "builtin", "effect": "action" } });
    if let Some(code) = code {
        querymt["slashCommandError"] = json!(code);
    }
    json!({ "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": text },
        "_meta": { "querymt": querymt } })
}

fn replying(text: &str, code: Option<&str>) -> SessionView {
    let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
    view.apply(&worktree_reply(text, code));
    view
}

fn sending() -> SessionView {
    let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
    view.apply(&serde_json::from_str(WORKTREE_ACTION).unwrap());
    view.prompt_optimistic("c1", &[json!({ "type": "text", "text": "/worktree list" })]);
    view
}

#[gpui_kit::test]
fn command_row_is_not_a_prompt_bubble(cx: &mut gpui_kit::TestAppContext) {
    let (handle, _pane) = open(cx, replying("[]", None));
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("command-row").is_some());
    assert!(vcx.debug_bounds("command-icon").is_some());
    assert!(vcx.debug_bounds("command-name").is_some());
    assert!(vcx.debug_bounds("command-arguments").is_some());
    // None of the prompt bubble's parts, and no state mark when done.
    assert!(vcx.debug_bounds("user-command-name").is_none());
    assert!(vcx.debug_bounds("user-copy").is_none());
    assert!(vcx.debug_bounds("command-running").is_none());
    assert!(vcx.debug_bounds("command-failed").is_none());
    // The reply is output under the row, not an assistant reply.
    assert!(vcx.debug_bounds("command-output").is_some());
}

#[gpui_kit::test]
fn failed_command_shows_the_alert_and_its_message(cx: &mut gpui_kit::TestAppContext) {
    let (handle, pane) = open(cx, replying("The owner is busy.", Some("owner_active")));
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("command-failed").is_some());
    assert!(vcx.debug_bounds("command-running").is_none());
    assert!(vcx.debug_bounds("command-output").is_some());
    drop(vcx);
    let output = cx.update(|cx| match &pane.read(cx).view(cx).unwrap().items[0].kind {
        crate::session::ItemKind::Command { output, .. } => output.clone(),
        _ => panic!("a command row"),
    });
    assert_eq!(output, "The owner is busy.");
}

#[gpui_kit::test]
fn running_command_shows_the_spinner_and_no_output(cx: &mut gpui_kit::TestAppContext) {
    let (handle, _pane) = open(cx, sending());
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("command-running").is_some());
    assert!(vcx.debug_bounds("command-failed").is_none());
    assert!(vcx.debug_bounds("command-output").is_none(), "no block");
    assert!(vcx.debug_bounds("user-copy").is_none(), "no prompt bubble");
}

#[gpui_kit::test]
fn long_output_is_clipped_with_more(cx: &mut gpui_kit::TestAppContext) {
    let long = (1..=120)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (handle, _pane) = open(cx, replying(&long, None));
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("command-more").is_some());
    drop(vcx);
    let (handle, _pane) = open(cx, replying("one\ntwo", None));
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("command-more").is_none());
}

#[gpui_kit::test]
fn copy_copies_the_shown_output(cx: &mut gpui_kit::TestAppContext) {
    let (handle, _pane) = open(cx, replying(r#"{"a":1}"#, None));
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let name = vcx.debug_bounds("command-name").expect("the row");
    vcx.simulate_mouse_move(name.center(), None, gpui_kit::Modifiers::none());
    vcx.update(|window, cx| window.render_frame(cx));
    let copy = vcx
        .debug_bounds("command-copy")
        .expect("the copy button shows on hover");
    vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
    let copied = vcx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("{\n  \"a\": 1\n}"));
}

#[test]
fn a_running_command_row_reads_running_the_command() {
    assert_eq!(
        crate::ui::session_view::activity(&sending(), None).0,
        "Running /worktree…"
    );
    assert_ne!(
        crate::ui::session_view::activity(&replying("[]", None), None).0,
        "Running /worktree…"
    );
}

#[test]
fn an_active_compaction_still_reads_compacting_context() {
    let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
    view.apply(
        &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
        "content": { "type": "text", "text": "hi" } }),
    );
    view.apply(
        &json!({ "sessionUpdate": "compaction_update", "compactionId": "c1",
        "status": "in_progress" }),
    );
    assert_eq!(
        crate::ui::session_view::activity(&view, None).0,
        crate::session::COMPACTING_LABEL
    );
}

#[test]
fn a_local_compact_prompt_reads_sending_until_the_compaction_starts() {
    let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
    view.prompt_optimistic(
        "c1",
        &[json!({ "type": "text", "text": "/compact keep X" })],
    );
    assert_eq!(
        crate::ui::session_view::activity(&view, None).0,
        "Sending prompt…"
    );
}

#[test]
fn fences_outrun_backticks_in_the_code() {
    assert_eq!(fenced("yaml", "a: 1"), "```yaml\na: 1\n```");
    assert_eq!(
        fenced("yaml", "cmd: \"````x````\""),
        "`````yaml\ncmd: \"````x````\"\n`````"
    );
}

mod find_tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    use crate::session::SessionView;
    use crate::ui::find;
    use crate::ui::session_pane::{SessionPane, open_pane_for_test};

    /// A user message with front matter, then a reply.
    fn conversation() -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "find");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text",
                "text": "---\nsource: cron\n---\n\n  check the **token**  \n" } }),
        );
        view.apply(
            &json!({ "sessionUpdate": "agent_message_chunk", "messageId": "a1",
            "content": { "type": "text", "text": "the token is *fine*" } }),
        );
        view
    }

    fn open(
        cx: &mut gpui_kit::TestAppContext,
        view: SessionView,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<SessionPane>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, pane) =
            open_pane_for_test(cx, crate::store::automations::schedule_ui_fixture(), view);
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        (handle, pane)
    }

    // add-session-find: the index reads what the renderers build.
    #[gpui_kit::test]
    fn views_of_matches_what_the_rows_build(cx: &mut gpui_kit::TestAppContext) {
        let (_handle, pane) = open(cx, conversation());
        let (mut built, mut expected) = cx.update(|cx| {
            let pane = pane.read(cx);
            let items = &pane.view(cx).expect("a session").items;
            let expected: Vec<(String, String)> = items.iter().flat_map(find::views_of).collect();
            (pane.transcript.md.built(), expected)
        });
        built.sort();
        expected.sort();
        assert_eq!(expected.len(), 2, "a user message and a reply");
        assert_eq!(built, expected);
        let user = expected.iter().find(|(id, _)| id == "umd-user-u1").unwrap();
        assert_eq!(user.1, "check the **token**", "front matter is split off");
    }
}
