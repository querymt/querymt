//! Older history pages (spec: Older history pages).

mod common;

use common::*;
use querymt_agent_session_core::SessionCore;
use querymt_agent_session_core::entry::EntryKind;
use querymt_agent_session_core::input::SessionInput;
use querymt_agent_session_core::testing::live;
use serde_json::{Value, json};

fn page(
    events: Vec<Value>,
    complete: bool,
    before: Option<&str>,
    prompts: Option<Value>,
) -> SessionInput {
    let mut response = json!({
        "events": events,
        "history": { "complete": complete, "before": before },
        "truncated": []
    });
    if let Some(p) = prompts {
        response["userPrompts"] = p;
    }
    SessionInput::HistoryPage { response }
}

fn windowed(events: Vec<Value>) -> SessionInput {
    loaded(load_response(
        events,
        json!({ "history": { "complete": false, "before": "t1" } }),
    ))
}

#[test]
fn older_page_is_prepended() {
    let mut core = SessionCore::new("s1");
    core.apply(&[windowed(vec![
        prompt(20, "u20", "x"),
        reply(21, "a20", "y"),
    ])]);
    let existing = core.turn_ids();
    let older: Vec<_> = (0..10)
        .flat_map(|n| {
            let s = 1 + n * 2;
            vec![
                prompt(s, &format!("u{s}"), "q"),
                reply(s + 1, &format!("a{s}"), "r"),
            ]
        })
        .collect();
    let report = core.apply(&[page(older, true, None, None)]);
    let ids = core.turn_ids();
    assert_eq!(ids.len(), 11);
    assert_eq!(&ids[10..], existing.as_slice());
    assert_eq!(report.added.len(), 10);
    assert!(report.updated.is_empty());
    assert!(!core.header().history.has_older);
}

#[test]
fn prepending_during_a_streaming_turn_keeps_live_state() {
    let mut core = SessionCore::new("s1");
    core.apply(&[windowed(vec![prompt(20, "u20", "x")])]);
    let live = |t: &str| SessionInput::AcpNotification {
        notification: json!({ "sessionId": "s1", "update": { "sessionUpdate": "agent_message_chunk",
            "messageId": "live", "content": { "type": "text", "text": t } } }),
        replayed: false,
        at_ms: 0,
    };
    core.apply(&[live("ab")]);
    core.apply(&[page(
        vec![prompt(1, "u1", "q"), reply(2, "a1", "r")],
        true,
        None,
        None,
    )]);
    core.apply(&[live("cd")]);
    let last = core.turn_ids().pop().expect("turn");
    let text = core
        .turn(&last)
        .expect("turn")
        .entries
        .into_iter()
        .find_map(|e| match e.kind {
            EntryKind::AssistantMessage(m) => Some(m.text),
            _ => None,
        });
    assert_eq!(text.as_deref(), Some("abcd"));
    assert_eq!(core.turn_ids().len(), 2);
}

#[test]
fn overlapping_page_events_are_not_duplicated() {
    let mut core = SessionCore::new("s1");
    core.apply(&[windowed(vec![prompt(5, "u5", "x"), reply(6, "a5", "y")])]);
    core.apply(&[page(
        vec![
            prompt(3, "u3", "q"),
            prompt(5, "u5", "x"),
            reply(6, "a5", "y"),
        ],
        true,
        None,
        None,
    )]);
    assert_eq!(core.turn_ids(), vec!["turn-u3", "turn-u5"]);
    let users = core
        .turns(&core.turn_ids())
        .iter()
        .flat_map(|t| t.entries.clone())
        .filter(|e| matches!(e.kind, EntryKind::UserMessage(_)))
        .count();
    assert_eq!(users, 2);
}

#[test]
fn older_page_restores_prompt_attachments() {
    let mut core = SessionCore::new("s1");
    core.apply(&[windowed(vec![prompt(20, "u20", "x")])]);
    let prompts = json!([{ "messageId": "u1", "messageOrder": 0, "timestamp": 1, "blocks": [
        { "type": "text", "text": "look" },
        { "type": "image", "data": "AAAA", "mimeType": "image/png" } ] }]);
    core.apply(&[page(
        vec![prompt(1, "u1", "look")],
        true,
        None,
        Some(prompts),
    )]);
    let first = core.turn_ids().remove(0);
    let blocks = core
        .turn(&first)
        .expect("turn")
        .entries
        .into_iter()
        .find_map(|e| match e.kind {
            EntryKind::UserMessage(u) => Some(u.blocks),
            _ => None,
        })
        .expect("user");
    assert_eq!(blocks.len(), 2);
}

fn older_page_with_tool(tool_call_id: &str) -> SessionInput {
    page(
        vec![
            prompt(1, "u1", "q"),
            tool_start(2, tool_call_id),
            tool_end(3, tool_call_id, "ok"),
        ],
        true,
        None,
        None,
    )
}

fn windowed_with(extra: Value) -> SessionInput {
    let mut extra = extra;
    extra["history"] = json!({ "complete": false, "before": "t1" });
    loaded(load_response(
        vec![prompt(20, "u20", "x"), reply(21, "a20", "y")],
        extra,
    ))
}

#[test]
fn older_page_links_a_delegate_tool_call() {
    let mut core = SessionCore::new("s1");
    core.apply(&[windowed_with(json!({
        "summary": summary_with_children(&[("c1", "t1")])
    }))]);
    assert!(tool_call(&core, "t1").is_none(), "t1 is outside the window");

    let report = core.apply(&[older_page_with_tool("t1")]);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let call = tool_call(&core, "t1").expect("t1 after the page");
    assert_eq!(call.child_session_id.as_deref(), Some("c1"));
}

#[test]
fn older_page_restores_a_pending_stage() {
    let mut core = SessionCore::new("s1");
    core.apply(&[windowed_with(json!({
        "delegateToolCallUpdates": [stage_update("t2", "queued")]
    }))]);
    assert!(tool_call(&core, "t2").is_none(), "t2 is outside the window");

    core.apply(&[older_page_with_tool("t2")]);
    let call = tool_call(&core, "t2").expect("t2 after the page");
    assert_eq!(call.delegation_stage.as_deref(), Some("queued"));
    assert_eq!(call.child_session_id, None);
}

/// How many tool calls `tool_call_id` the view holds.
fn tool_calls_named(core: &SessionCore, tool_call_id: &str) -> usize {
    core.turn_ids()
        .iter()
        .flat_map(|id| core.turn(id).expect("turn").entries)
        .filter(|entry| {
            matches!(&entry.kind, EntryKind::ToolCall(call) if call.tool_call_id == tool_call_id)
        })
        .count()
}

/// A live update as the agent sends it: with the run id stamped in
/// `_meta.querymt` next to whatever the update carries there.
fn live_with_run(mut update: Value) -> SessionInput {
    update["_meta"]["querymt"]["runId"] = json!("r20");
    live(update)
}

// session-view-state / Live stage for a tool call outside the window
#[test]
fn live_stage_for_a_tool_call_outside_the_window() {
    let mut core = SessionCore::new("s1");
    core.apply(&[windowed_with(json!({
        "delegateToolCallUpdates": [stage_update("t2", "queued")]
    }))]);

    core.apply(&[live_with_run(stage_update("t2", "executing"))]);
    assert_eq!(
        tool_calls_named(&core, "t2"),
        0,
        "the live update adds no tool call"
    );

    core.apply(&[older_page_with_tool("t2")]);
    assert_eq!(tool_calls_named(&core, "t2"), 1);
    let call = tool_call(&core, "t2").expect("t2 after the page");
    assert_eq!(call.delegation_stage.as_deref(), Some("executing"));
    assert_eq!(call.status, "completed", "the page's state of the call");
}

// session-view-state / Live child link for a tool call outside the window
#[test]
fn live_child_link_for_a_tool_call_outside_the_window() {
    let mut core = SessionCore::new("s1");
    core.apply(&[windowed_with(json!({}))]);

    core.apply(&[live_with_run(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "t1",
        "content": [{ "type": "session", "sessionId": "c1" }]
    }))]);
    assert_eq!(
        tool_calls_named(&core, "t1"),
        0,
        "the live update adds no tool call"
    );

    core.apply(&[older_page_with_tool("t1")]);
    assert_eq!(tool_calls_named(&core, "t1"), 1);
    let call = tool_call(&core, "t1").expect("t1 after the page");
    assert_eq!(call.child_session_id.as_deref(), Some("c1"));
    assert_eq!(call.delegation_stage, None);
}

#[test]
fn live_null_stage_drops_the_kept_stage() {
    let mut core = SessionCore::new("s1");
    core.apply(&[windowed_with(json!({
        "delegateToolCallUpdates": [stage_update("t2", "queued")]
    }))]);
    core.apply(&[live(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "t2",
        "_meta": { "querymt": { "delegation": { "delegationId": "d1", "stage": null } } }
    }))]);

    core.apply(&[older_page_with_tool("t2")]);
    assert_eq!(tool_call(&core, "t2").expect("t2").delegation_stage, None);
}

#[test]
fn kept_stage_applies_when_the_tool_call_starts_later() {
    let mut core = SessionCore::new("s1");
    core.apply(&[live(stage_update("t3", "queued"))]);
    assert_eq!(tool_calls_named(&core, "t3"), 0);

    core.apply(&[live(json!({
        "sessionUpdate": "tool_call", "toolCallId": "t3", "title": "delegate",
        "status": "completed"
    }))]);
    assert_eq!(
        tool_call(&core, "t3")
            .expect("t3")
            .delegation_stage
            .as_deref(),
        Some("queued")
    );
}

#[test]
fn kept_stage_is_dropped_when_the_tool_call_starts_failed() {
    let mut core = SessionCore::new("s1");
    core.apply(&[live(stage_update("t3", "queued"))]);

    core.apply(&[live(json!({
        "sessionUpdate": "tool_call", "toolCallId": "t3", "title": "delegate",
        "status": "failed"
    }))]);
    assert_eq!(tool_call(&core, "t3").expect("t3").delegation_stage, None);
}

#[test]
fn update_with_other_fields_still_creates_the_tool_call() {
    let mut core = SessionCore::new("s1");
    core.apply(&[live(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "t4", "status": "in_progress",
        "_meta": { "querymt": { "delegation": { "delegationId": "d1", "stage": "queued" } } }
    }))]);
    let call = tool_call(&core, "t4").expect("a late update is not lost");
    assert_eq!(call.delegation_stage.as_deref(), Some("queued"));
}

#[test]
fn an_applied_link_is_not_applied_again() {
    let mut core = SessionCore::new("s1");
    core.apply(&[windowed_with(json!({
        "summary": summary_with_children(&[("c1", "t1")])
    }))]);
    core.apply(&[older_page_with_tool("t1")]);
    let revision = core.turn_ids().len();
    // A second page without `t1` leaves the link as it is.
    core.apply(&[page(vec![prompt(0, "u0", "q")], true, None, None)]);
    assert_eq!(
        tool_call(&core, "t1")
            .expect("t1")
            .child_session_id
            .as_deref(),
        Some("c1")
    );
    assert!(core.turn_ids().len() > revision);
}
