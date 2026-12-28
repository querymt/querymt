//! Tests of the `SessionView` that the UI reads: input wiring (tasks 5.1-5.4)
//! and the turn tables (task 6.1), over QueryMT's golden traces and small
//! hand-built runs.

use std::sync::Arc;

use crate::session::{ItemTimes, PendingInput, Stamp, Taken};
use querymt_agent_session_core::input::SessionInput;
use serde_json::{Value, json};

use super::{ItemKind, SessionView, UndoFrame, WorkEntry};

/// The batches of one of QueryMT's golden cases, generated at test time.
fn trace(name: &str) -> Vec<Vec<SessionInput>> {
    querymt_agent_session_core::testing::golden_cases()
        .into_iter()
        .find(|case| case.name == name)
        .unwrap_or_else(|| panic!("no golden case {name}"))
        .batches
}

/// The `session/load` response of a trace's first snapshot input.
fn snapshot_response(name: &str) -> Value {
    let first = trace(name).remove(0).remove(0);
    let value = serde_json::to_value(first).unwrap();
    value["data"]["response"].clone()
}

fn view() -> SessionView {
    SessionView::new("agent", "s1", "/w", "t")
}

#[test]
fn omission_and_explicit_null_have_different_effects() {
    let mut view = SessionView::new("agent", "s1", "/w", "Listed title");
    let omitted = json!({"sessionId":"s1", "update":{"sessionUpdate":"session_info_update"}});
    view.session_update(&omitted);
    assert_eq!(view.title, "Listed title");
    assert_eq!(view.effective_title(), None);
    view.load(json!({"_meta":{"title":"Persisted title"}}));
    assert_eq!(view.title, "Persisted title");
    view.session_update(
        &json!({"sessionId":"s1", "update":{"sessionUpdate":"session_info_update", "title":null}}),
    );
    let response = json!({});
    let hydrate = view
        .begin_load(response)
        .expect("empty history can hydrate");
    view.finish_load(hydrate.hydrate());
    view.session_update(&omitted);
    assert!(view.title.is_empty());
    assert_eq!(view.effective_title(), Some(None));
}

/// Text of the user and agent rows, in order.
fn texts(view: &SessionView) -> Vec<String> {
    view.items
        .iter()
        .filter_map(|i| match &i.kind {
            ItemKind::User { text, .. } | ItemKind::Agent { text, .. } => Some(text.clone()),
            ItemKind::Notice { text, .. } => Some(format!("notice: {text}")),
            _ => None,
        })
        .collect()
}

fn state(view: &mut SessionView, run: &str, state: &str) {
    view.state_update(&json!({ "sessionId": "s1", "state": state, "runId": run,
        "stopReason": "end_turn" }));
}

/// A live update of run `run`.
fn live(view: &mut SessionView, run: &str, mut update: Value) {
    update["_meta"] = json!({ "querymt": { "runId": run } });
    view.session_update(&json!({ "sessionId": "s1", "update": update }));
}

fn user(view: &mut SessionView, run: &str, id: &str, text: &str) {
    live(
        view,
        run,
        json!({ "sessionUpdate": "user_message_chunk", "messageId": id,
            "content": { "type": "text", "text": text } }),
    );
}

fn agent(view: &mut SessionView, run: &str, id: &str, text: &str) {
    live(
        view,
        run,
        json!({ "sessionUpdate": "agent_message_chunk", "messageId": id,
            "content": { "type": "text", "text": text } }),
    );
}

fn edit(view: &mut SessionView, run: &str, id: &str, path: &str, new: &str) {
    live(
        view,
        run,
        json!({ "sessionUpdate": "tool_call", "toolCallId": id, "title": "edit",
            "kind": "edit", "status": "completed",
            "content": [{ "type": "diff", "path": path, "oldText": "", "newText": new }] }),
    );
}

/// One run `run` with a prompt, a steering message and an edit and a reply
/// on each side of it.
fn steered_run(view: &mut SessionView, run: &str) {
    state(view, run, "running");
    user(view, run, &format!("{run}-u1"), "first");
    agent(view, run, &format!("{run}-a1"), "one");
    edit(view, run, &format!("{run}-t1"), "a.rs", "a\n");
    user(view, run, &format!("{run}-u2"), "steer");
    agent(view, run, &format!("{run}-a2"), "two");
    edit(view, run, &format!("{run}-t2"), "b.rs", "b\n");
    state(view, run, "idle");
}

fn closing_row(view: &SessionView, turn: usize) -> usize {
    let (_, rows) = view.turn_bounds().remove(turn);
    view.turn_ends()
        .keys()
        .copied()
        .filter(|ix| rows.contains(ix))
        .max()
        .expect("the turn has a closing row")
}

// ---- 5.1 open and load ------------------------------------------------------

#[test]
fn update_for_another_session() {
    let mut view = view();
    view.session_update(&json!({ "sessionId": "other", "update": {
        "sessionUpdate": "agent_message_chunk", "messageId": "m",
        "content": { "type": "text", "text": "elsewhere" } } }));
    assert!(view.items.is_empty());
    agent(&mut view, "r1", "m1", "here");
    view.session_update(&json!({ "sessionId": "other", "update": {
        "sessionUpdate": "agent_message_chunk", "messageId": "m2",
        "content": { "type": "text", "text": "elsewhere" } } }));
    assert_eq!(texts(&view), ["here"]);
}

#[test]
fn replayed_updates_before_the_load_response() {
    let loaded_only = {
        let mut v = view();
        v.load(snapshot_response("small_snapshot"));
        texts(&v)
    };
    assert!(loaded_only.len() > 2);
    let mut v = view();
    // An agent that replays anyway sends the first turn before the response.
    v.session_update(
        &json!({ "sessionId": "s1", "_meta": { "querymtReplay": true },
        "update": { "sessionUpdate": "user_message_chunk", "messageId": "u0",
            "content": { "type": "text", "text": "sed labore ut labore" } } }),
    );
    v.session_update(
        &json!({ "sessionId": "s1", "_meta": { "querymtReplay": true },
        "update": { "sessionUpdate": "agent_message_chunk", "messageId": "a0",
            "content": { "type": "text", "text": "partial" } } }),
    );
    v.load(snapshot_response("small_snapshot"));
    assert_eq!(texts(&v), loaded_only);
    assert_eq!(
        texts(&v)
            .iter()
            .filter(|t| *t == "sed labore ut labore")
            .count(),
        1
    );
}

// ---- 5.2 run state ----------------------------------------------------------

#[test]
fn run_started_from_another_client() {
    let mut v = view();
    state(&mut v, "r9", "running");
    assert!(v.running());
    assert_eq!(v.run_id.as_deref(), Some("r9"));
    assert!(v.active_started_at.is_some(), "the work timer runs");
}

#[test]
fn run_ends() {
    let mut v = view();
    state(&mut v, "r9", "running");
    state(&mut v, "r9", "idle");
    assert!(!v.running());
    assert_eq!(v.run_id, None);
    assert_eq!(v.active_started_at, None, "the work timer stops");
}

#[test]
fn active_time_is_the_cores() {
    let mut v = view();
    v.load(snapshot_response("active_time"));
    // The golden case loads during a run: 120 s of ended runs, the run
    // started at host time 50 s.
    assert_eq!(v.active_work_ms, 120_000.);
    assert_eq!(v.active_started_at, Some(50_000.), "the host's start");
    v.state_update(
        &json!({ "sessionId": "s1", "state": "idle", "runId": "r-live",
        "stopReason": "end_turn", "atMs": 65_000 }),
    );
    assert_eq!(v.active_work_ms, 135_000., "the ended run is added");
    assert_eq!(v.active_started_at, None);
}

// ---- 5.3 prompting ----------------------------------------------------------

fn echo(view: &mut SessionView, id: &str, client_id: &str, text: &str) {
    view.session_update(&json!({ "sessionId": "s1", "update": {
        "sessionUpdate": "user_message_chunk", "messageId": id,
        "content": { "type": "text", "text": text },
        "_meta": { "querymt": { "client_prompt_id": client_id } } } }));
}

fn text_block(text: &str) -> Vec<Value> {
    vec![json!({ "type": "text", "text": text })]
}

#[test]
fn prompt_replaced_by_its_echo() {
    let mut v = view();
    let blocks = vec![
        json!({ "type": "text", "text": "look" }),
        json!({ "type": "image", "data": "aGk=", "mimeType": "image/png",
            "_meta": { "querymt": { "filename": "a.png" } } }),
    ];
    v.prompt_optimistic("c1", &blocks);
    let ItemKind::User {
        local, attachments, ..
    } = &v.items[0].kind
    else {
        panic!("a pending prompt row");
    };
    assert!(*local);
    assert_eq!(attachments.len(), 1, "the image shows at once");
    v.session_update(&json!({ "sessionId": "s1", "update": {
        "sessionUpdate": "user_message_chunk", "messageId": "u1",
        "content": blocks[0],
        "_meta": { "querymt": { "client_prompt_id": "c1" } } } }));
    let users: Vec<_> = v
        .items
        .iter()
        .filter(|i| matches!(i.kind, ItemKind::User { .. }))
        .collect();
    assert_eq!(users.len(), 1, "the prompt shows once");
    assert_eq!(users[0].key, "user-u1");
    assert!(matches!(users[0].kind, ItemKind::User { local: false, .. }));
}

#[test]
fn two_identical_prompts() {
    let mut v = view();
    v.prompt_optimistic("c1", &text_block("again"));
    v.prompt_optimistic("c2", &text_block("again"));
    assert_eq!(texts(&v), ["again", "again"]);
    echo(&mut v, "u1", "c1", "again");
    // Only the first is confirmed; the second is still pending.
    let local: Vec<bool> = v
        .items
        .iter()
        .filter_map(|i| match &i.kind {
            ItemKind::User { local, .. } => Some(*local),
            _ => None,
        })
        .collect();
    assert_eq!(local, [false, true]);
    echo(&mut v, "u2", "c2", "again");
    assert_eq!(texts(&v), ["again", "again"]);
    assert!(
        v.items
            .iter()
            .all(|i| !matches!(i.kind, ItemKind::User { local: true, .. }))
    );
}

#[test]
fn failed_prompt() {
    let mut v = view();
    v.prompt_optimistic("c1", &text_block("hello"));
    v.prompt_failed("c1", "boom");
    assert_eq!(texts(&v), ["hello", "notice: boom"]);
    assert!(matches!(
        v.items[1].kind,
        ItemKind::Notice { error: true, .. }
    ));
}

// A prompt that failed here: one card with why, not a notice; dismissed,
// nothing.
#[test]
fn a_failure_recorded_here_is_its_card() {
    let mut v = view();
    v.prompt_optimistic("c1", &text_block("hello"));
    let raw = serde_json::json!({ "code": -32010, "message": "Provider request failed",
        "data": { "category": "provider", "kind": "rate_limited",
                  "message": "Too many requests.", "provider": "openai", "retryable": true } });
    let failure = crate::session::failure::PromptFailure::of(
        "Provider request failed",
        Some(&raw),
        text_block("hello"),
    );
    let summary = failure.summary();
    v.record_failure("c1", failure);
    v.prompt_failed("c1", &summary);
    assert_eq!(v.items.len(), 2);
    let ItemKind::Failure {
        client_prompt_id,
        failure,
    } = &v.items[1].kind
    else {
        panic!("a failure card: {:?}", v.items[1].kind);
    };
    assert_eq!(client_prompt_id, "c1");
    assert_eq!(failure.summary(), "OpenAI: Too many requests.");
    assert_eq!(
        v.failure("c1").map(|f| f.prompt.clone()),
        Some(text_block("hello"))
    );
    assert!(v.dismiss_failure("c1"));
    assert_eq!(v.items.len(), 1, "no row once dismissed");
    assert_eq!(texts(&v), ["hello"]);
    assert!(!v.dismiss_failure("c1"));
}

#[test]
fn pending_and_failed_prompts_survive_a_reload() {
    let mut v = view();
    v.load(snapshot_response("small_snapshot"));
    let loaded = texts(&v);
    v.prompt_optimistic("c1", &text_block("failed one"));
    v.prompt_failed("c1", "no connection");
    v.prompt_optimistic("c2", &text_block("pending one"));
    v.load(snapshot_response("small_snapshot"));
    let after = texts(&v);
    assert_eq!(after[..loaded.len()], loaded[..]);
    assert_eq!(
        after[loaded.len()..],
        ["failed one", "notice: no connection", "pending one"]
    );
}

// ---- 5.4 history, undo stack ------------------------------------------------

#[test]
fn older_page_keeps_the_view_stable() {
    let mut batches = trace("history_page");
    let page = batches.remove(1);
    let load = batches.remove(0);
    let mut v = view();
    v.feed(&load);
    let before: Vec<_> = v
        .items
        .iter()
        .map(|i| (i.key.clone(), i.rev, tool_ptrs(&i.kind)))
        .collect();
    assert!(v.history_more);
    v.feed(&page);
    let after: Vec<_> = v
        .items
        .iter()
        .map(|i| (i.key.clone(), i.rev, tool_ptrs(&i.kind)))
        .collect();
    assert!(after.len() > before.len(), "the page adds rows above");
    assert_eq!(
        after[after.len() - before.len()..],
        before[..],
        "rows already shown keep their key, revision and tool calls"
    );
    assert!(!v.history_more);
}

/// A fork asked by turn and message still finds that turn after an older
/// page moved every row down.
#[test]
fn fork_target_of_survives_an_older_page() {
    let mut batches = trace("history_page");
    let page = batches.remove(1);
    let load = batches.remove(0);
    let mut v = view();
    v.feed(&load);
    let end = *v
        .turn_ends()
        .keys()
        .filter(|ix| v.fork_point(**ix).is_some())
        .min()
        .expect("a forkable turn");
    let turn = v.turn_key(end).unwrap().to_owned();
    let message = v.fork_point(end).unwrap().to_owned();
    let before = v.fork_target(end).unwrap();
    v.feed(&page);
    assert_eq!(v.fork_target_of(&turn, &message), Some(before));
    assert_ne!(
        v.fork_target(end).map(|t| t.message_id),
        Some(message.clone()),
        "the old row now holds another turn"
    );
    assert_eq!(v.fork_target_of(&turn, "other"), None);
}

fn tool_ptrs(kind: &ItemKind) -> Vec<usize> {
    match kind {
        ItemKind::Work(entries) => entries
            .iter()
            .filter_map(|e| match e {
                WorkEntry::Tool(c) => Some(Arc::as_ptr(c) as usize),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[test]
fn the_undo_stack_replaces_the_header_stack() {
    let mut v = view();
    v.set_undo_stack(&UndoFrame::parse_stack(&json!({ "undo_stack": [
        { "message_id": "u1", "restore_failed": false },
        { "message_id": "u2", "restore_failed": true },
    ] })));
    assert_eq!(v.undo_stack.len(), 2);
    assert!(v.undo_stack[1].restore_failed);
    v.set_undo_stack(&[]);
    assert!(v.undo_stack.is_empty());
}

// ---- 6.1 turn actions on runs -----------------------------------------------

fn frame(id: &str) -> UndoFrame {
    UndoFrame {
        message_id: id.into(),
        restore_failed: false,
    }
}

#[test]
fn a_steered_turn_is_one_turn() {
    let mut v = view();
    steered_run(&mut v, "r1");
    assert_eq!(v.turn_bounds().len(), 1);
    assert_eq!(v.turn_users().values().collect::<Vec<_>>(), ["r1-u1"]);
}

#[test]
fn undo_a_steered_turn() {
    let mut v = view();
    steered_run(&mut v, "r1");
    // The first prompt is the target; the whole run, steering included, goes.
    assert_eq!(v.undo_target().as_deref(), Some("r1-u1"));
    assert_eq!(v.undo_affected_turns("r1-u1"), Some(1));
    assert_eq!(
        v.undo_affected_turns("r1-u2"),
        None,
        "steering is not a target"
    );
    v.set_undo_stack(&[frame("r1-u1")]);
    assert_eq!(v.reverted_from(), Some(0));
    assert_eq!(v.undo_target(), None);
    assert_eq!(v.undo_affected_turns("r1-u1"), None);
}

#[test]
fn pending_prompt_is_not_an_undo_target() {
    let mut v = view();
    steered_run(&mut v, "r1");
    steered_run(&mut v, "r2");
    v.prompt_optimistic("c1", &text_block("next"));
    assert_eq!(v.undo_target().as_deref(), Some("r2-u1"));
    assert_eq!(v.turn_bounds().len(), 3);
    assert!(
        !v.undoable().contains("c1") && v.undoable().len() == 2,
        "the pending turn is not undoable"
    );
}

#[test]
fn redo_restores_the_turn() {
    let mut v = view();
    steered_run(&mut v, "r1");
    steered_run(&mut v, "r2");
    v.set_undo_stack(&[frame("r2-u1")]);
    assert_eq!(v.redo_target(), Some("r2-u1"));
    assert_eq!(v.reverted_from(), Some(v.turn_bounds()[1].1.start));
    assert_eq!(v.undo_target().as_deref(), Some("r1-u1"));
    v.set_undo_stack(&[]);
    assert_eq!(v.reverted_from(), None);
    assert_eq!(v.redo_target(), None);
}

#[test]
fn fork_after_a_reply() {
    let mut v = view();
    steered_run(&mut v, "r1");
    let end = closing_row(&v, 0);
    let target = v.fork_target(end).expect("a settled turn forks");
    assert_eq!(target.message_id, "r1-a2", "after the turn's last reply");
    assert_eq!(target.prompt, "first");
    assert_eq!(target.response, "onetwo");
    assert!(target.includes_response);
}

#[test]
fn turn_still_streaming_without_ids() {
    let mut v = view();
    v.prompt_optimistic("c1", &text_block("hello"));
    assert_eq!(v.fork_point(0), None);
    assert!(v.fork_target(0).is_none());
}

#[test]
fn diff_of_a_steered_turn() {
    let mut v = view();
    steered_run(&mut v, "r1");
    let rows = v.turn_range(v.turn_key(0).unwrap()).unwrap();
    let patch = v.turn_patch(rows);
    let paths: Vec<_> = patch.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        ["a.rs", "b.rs"],
        "edits on both sides of the steering"
    );
}

#[test]
fn copy_a_steered_turn() {
    let mut v = view();
    steered_run(&mut v, "r1");
    assert_eq!(v.turn_text(0), "one\n\ntwo");
}

#[test]
fn a_fork_branches_after_the_turns_last_reply() {
    let mut v = view();
    steered_run(&mut v, "r1");
    steered_run(&mut v, "r2");
    let first = v.fork_target(closing_row(&v, 0)).unwrap();
    let second = v.fork_target(closing_row(&v, 1)).unwrap();
    assert_eq!(first.message_id, "r1-a2");
    assert_eq!(second.message_id, "r2-a2");
}

#[test]
fn undo_targets_the_latest_turn_before_the_undo_frontier() {
    let mut v = view();
    for run in ["r1", "r2", "r3"] {
        steered_run(&mut v, run);
    }
    assert_eq!(v.undo_target().as_deref(), Some("r3-u1"));
    v.set_undo_stack(&[frame("r3-u1")]);
    assert_eq!(v.undo_target().as_deref(), Some("r2-u1"));
    assert_eq!(v.undo_affected_turns("r2-u1"), Some(1));
    v.set_undo_stack(&[frame("r3-u1"), frame("r2-u1")]);
    assert_eq!(v.undo_target().as_deref(), Some("r1-u1"));
    assert_eq!(v.undo_affected_turns("r1-u1"), Some(1));
}

// ---- 5.5 batching and background hydration ----------------------------------

#[test]
fn inputs_during_background_hydration_keep_their_order() {
    // The same inputs on a view that loads inline, for comparison.
    let inline = {
        let mut v = view();
        v.load(snapshot_response("small_snapshot"));
        agent(&mut v, "live", "m-live-1", "first live chunk");
        agent(&mut v, "live", "m-live-2", "second live chunk");
        v.prompt_optimistic("c1", &text_block("typed while loading"));
        texts(&v)
    };

    let mut v = view();
    let job = v
        .begin_load(snapshot_response("small_snapshot"))
        .unwrap_or_else(|_| panic!("a view with no turns hydrates"));
    assert!(v.hydrating());
    // Live notifications and a prompt arrive while the snapshot decodes.
    v.queue_session_update(&json!({ "sessionId": "s1", "update": {
        "sessionUpdate": "agent_message_chunk", "messageId": "m-live-1",
        "content": { "type": "text", "text": "first live chunk" },
        "_meta": { "querymt": { "runId": "live" } } } }));
    agent(&mut v, "live", "m-live-2", "second live chunk");
    v.prompt_optimistic("c1", &text_block("typed while loading"));
    assert!(v.items.is_empty(), "nothing is applied before the load");
    assert!(v.has_queued());

    // Decoded elsewhere, then handed back.
    let hydrated = std::thread::spawn(move || job.hydrate()).join().unwrap();
    v.finish_load(hydrated);
    assert!(!v.hydrating());
    assert!(!v.has_queued());
    assert_eq!(texts(&v), inline, "the inputs follow the load, in order");
}

fn advertise(v: &mut SessionView, names: &[&str]) {
    let list: Vec<Value> = names
        .iter()
        .map(|n| json!({ "name": n, "description": format!("{n} command") }))
        .collect();
    v.queue_session_update(&commands_update("s1", json!(list)));
}

/// Regression: a large load is decoded into a core of its own, which used to
/// replace the view's core and with it the commands advertised before the
/// response (the agent sends them first on a websocket, and right after the
/// response on stdio, ahead of the load task's turn).
#[test]
fn background_load_keeps_the_commands_advertised_before_it() {
    let mut inline = view();
    advertise(&mut inline, &["compact", "worktree"]);
    inline.load(snapshot_response("small_snapshot"));
    assert_eq!(command_names(&inline), ["compact", "worktree"]);

    let mut v = view();
    advertise(&mut v, &["compact", "worktree"]);
    let job = v
        .begin_load(snapshot_response("small_snapshot"))
        .unwrap_or_else(|_| panic!("a view with no turns hydrates"));
    let hydrated = std::thread::spawn(move || job.hydrate()).join().unwrap();
    v.finish_load(hydrated);
    assert_eq!(command_names(&v), ["compact", "worktree"]);
    assert_eq!(texts(&v), texts(&inline), "the snapshot was applied");
}

#[test]
fn background_load_applies_a_later_advertisement_on_top() {
    let mut v = view();
    advertise(&mut v, &["compact", "worktree"]);
    let job = v
        .begin_load(snapshot_response("small_snapshot"))
        .unwrap_or_else(|_| panic!("a view with no turns hydrates"));
    // The agent advertises again while the snapshot decodes: it replaces the
    // list once the load is in.
    advertise(&mut v, &["compact"]);
    let hydrated = std::thread::spawn(move || job.hydrate()).join().unwrap();
    v.finish_load(hydrated);
    assert_eq!(command_names(&v), ["compact"]);
}

#[test]
fn a_burst_of_chunks_is_one_batch() {
    let mut v = view();
    state(&mut v, "r1", "running");
    for i in 0..50 {
        v.queue_session_update(&json!({ "sessionId": "s1", "update": {
            "sessionUpdate": "agent_message_chunk", "messageId": "m1",
            "content": { "type": "text", "text": format!("{i} ") },
            "_meta": { "querymt": { "runId": "r1" } } } }));
    }
    assert!(v.items.is_empty(), "queued, not applied");
    let report = v.flush();
    assert_eq!(
        report.updated.len() + report.added.len(),
        1,
        "one turn, one report"
    );
    assert_eq!(v.items.len(), 1);
    assert!(!v.has_queued());
}

/// A load response of `turns` runs (prompt, reasoning, reply, two tool calls
/// each), on the shape of the golden `small_snapshot` trace.
fn long_snapshot(turns: usize) -> Value {
    let mut response = snapshot_response("small_snapshot");
    let mut events = Vec::new();
    let mut seq = 0u64;
    let mut push = |kind: &str, data: Value| {
        seq += 1;
        events.push(
            json!({ "seq": seq, "session_seq": seq, "timestamp": 1_000_000 + seq,
            "session_id": "s1", "origin": "local", "kind": { "type": kind, "data": data } }),
        );
    };
    for t in 0..turns {
        let run = format!("r{t}");
        push(
            "run_started",
            json!({ "run_id": run, "origin": "interactive" }),
        );
        push(
            "prompt_received",
            json!({ "content": format!("prompt {t}"), "message_id": format!("u{t}") }),
        );
        push(
            "assistant_message_stored",
            json!({
            "content": format!("reply {t} {}", "lorem ipsum ".repeat(40)),
            "reasoning_parts": [{ "id": format!("a{t}:summary:0"), "text": "thinking about it" }],
            "message_id": format!("a{t}") }),
        );
        for k in 0..2 {
            let id = format!("t{t}-{k}");
            push(
                "tool_call_start",
                json!({ "tool_call_id": id, "tool_name": "shell",
                "arguments": "{\"cmd\":\"ls\"}" }),
            );
            push(
                "tool_call_end",
                json!({ "tool_call_id": id, "tool_name": "shell",
                "is_error": false, "result": "file_a\nfile_b\n".repeat(20) }),
            );
        }
        push(
            "run_completed",
            json!({ "run_id": run, "outcome": "completed" }),
        );
    }
    response["_meta"]["querymt/sessionLoadSnapshot.v1"]["audit"]["events"] = json!(events);
    response
}

#[test]
fn a_long_snapshot_loads_into_one_turn_per_run() {
    let mut v = view();
    v.load(long_snapshot(200));
    assert_eq!(v.turn_bounds().len(), 200);
}

/// `session.apply_ms` of a 200-turn load with the session core and its
/// projection (run by hand:
/// `cargo nextest run --bins --run-ignored only -E 'test(/apply_ms/)' --no-capture`).
/// The old reducer measured 23.3-23.8 ms on this snapshot in the same debug
/// build, before it was removed (task 5.5).
#[test]
#[ignore = "timing measurement, run by hand"]
fn apply_ms_of_a_200_turn_load() {
    let response = long_snapshot(200);
    // The response is moved into the load, as the store does: clones are made
    // before the clock starts.
    let mut responses: Vec<Value> = (0..5).map(|_| response.clone()).collect();
    let new = (0..5)
        .map(|_| {
            let response = responses.pop().unwrap();
            let start = std::time::Instant::now();
            let mut v = view();
            v.load(response);
            start.elapsed().as_secs_f64() * 1000.
        })
        .fold(f64::MAX, f64::min);
    eprintln!("session.apply_ms, 200 turns: core + projection {new:.1} ms");
}

#[test]
fn a_turn_diff_groups_changes_by_file() {
    let mut v = view();
    state(&mut v, "r1", "running");
    user(&mut v, "r1", "u1", "change things");
    for (id, path, new) in [
        ("t1", "./src/a.rs", "a\nB\n"),
        ("t2", "src/b.rs", "x\ny\n"),
        ("t3", "src/a.rs", "a\nB\nc\n"),
    ] {
        edit(&mut v, "r1", id, path, new);
    }
    state(&mut v, "r1", "idle");
    state(&mut v, "r2", "running");
    user(&mut v, "r2", "u2", "next");
    edit(&mut v, "r2", "t4", "src/c.rs", "z\n");
    state(&mut v, "r2", "idle");
    let first = v.turn_bounds()[0].1.clone();
    let patch = v.turn_patch(first);
    let summary: Vec<_> = patch
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.sections.len()))
        .collect();
    // First-touched order, `./` dropped; the next turn's edit isn't included.
    // The second edit of a.rs says its old text is empty, which is not the
    // file after the first: they don't compose, each stays a section.
    assert_eq!(summary, [("src/a.rs", 2), ("src/b.rs", 1)]);
}

// ---- slash commands (slash-commands / Advertised commands follow the agent) ----

/// An `available_commands_update` for `session`.
fn commands_update(session: &str, commands: Value) -> Value {
    json!({ "sessionId": session, "update": {
        "sessionUpdate": "available_commands_update", "availableCommands": commands } })
}

fn command_names(view: &SessionView) -> Vec<&str> {
    view.slash_commands
        .iter()
        .map(|c| c.name.as_str())
        .collect()
}

#[test]
fn commands_follow_the_latest_update() {
    let mut v = view();
    v.session_update(&commands_update(
        "s1",
        json!([
            { "name": "compact", "description": "Compact",
              "input": { "hint": "[instructions]" } },
            { "name": "/worktree", "description": "Worktrees" },
        ]),
    ));
    // Spec-style and slash-prefixed names both end up bare.
    assert_eq!(command_names(&v), ["compact", "worktree"]);
    assert_eq!(
        v.slash_commands[0].input_hint.as_deref(),
        Some("[instructions]")
    );
    assert_eq!(v.slash_commands[1].input_hint, None);
    v.session_update(&commands_update(
        "s1",
        json!([{ "name": "compact", "description": "Compact" }]),
    ));
    assert_eq!(
        command_names(&v),
        ["compact"],
        "an update replaces the list"
    );
}

#[test]
fn empty_update_clears_commands() {
    let mut v = view();
    v.session_update(&commands_update(
        "s1",
        json!([{ "name": "compact", "description": "Compact" }]),
    ));
    assert_eq!(command_names(&v), ["compact"]);
    v.session_update(&commands_update("s1", json!([])));
    assert!(v.slash_commands.is_empty());
}

#[test]
fn commands_of_another_session_are_ignored() {
    let mut v = view();
    v.session_update(&commands_update(
        "s1",
        json!([{ "name": "compact", "description": "Compact" }]),
    ));
    v.session_update(&commands_update(
        "other",
        json!([{ "name": "intruder", "description": "Not ours" }]),
    ));
    assert_eq!(command_names(&v), ["compact"]);
    // An empty update for another session does not clear them either.
    v.session_update(&commands_update("other", json!([])));
    assert_eq!(command_names(&v), ["compact"]);
}

// ---- context indicator across a model change (design D10) -----------------

/// A load response whose summary measured `used` at `context_position` and
/// names a model selected at `model_position` with context size `limit`.
fn usage_load(
    used: Option<u64>,
    context_position: i64,
    model_position: i64,
    limit: Option<u64>,
) -> Value {
    let events = querymt_agent_session_core::testing::generate(
        querymt_agent_session_core::testing::TraceSpec::small(1),
    )
    .events;
    let mut provider = json!({ "provider": "p", "model": "m2", "position": model_position });
    if let Some(limit) = limit {
        provider["contextLimit"] = json!(limit);
    }
    querymt_agent_session_core::testing::snapshot_response(
        &events,
        json!({ "summary": {
            "usage": { "latestRequest": null, "sessionTotals": null, "partial": false,
                       "requestCount": 1, "contextTokens": used,
                       "contextPosition": used.map(|_| context_position),
                       // `ScopeTotals` of the summary (snake case).
                       "accounting": {
                           "known_subtotal_usd": 0.0, "budget_known_subtotal_usd": 0.0,
                           "components": { "input_usd": 0.0, "output_usd": 0.0,
                               "cache_read_usd": 0.0, "cache_write_usd": 0.0,
                               "cache_write_1h_usd": 0.0 },
                           "priced_attempts": 0, "excluded_attempts": 0,
                           "unresolved_attempts": 0, "incomplete_attempts": 0,
                           "budget_incomplete_attempts": 0,
                           "settled_reasons": [] } },
            "provider": provider,
            "pendingInputs": [],
            "childSessions": []
        } }),
    )
}

fn usage_update(v: &mut SessionView, used: u64, size: u64) {
    v.session_update(&json!({ "sessionId": "s1", "update": {
        "sessionUpdate": "usage_update", "used": used, "size": size } }));
}

/// The agent's model-change signal (`model_changed_update`).
fn model_changed(v: &mut SessionView, limit: u64) {
    v.session_update(&json!({ "sessionId": "s1", "update": {
        "sessionUpdate": "session_info_update",
        "_meta": { "querymt": { "contextInvalidated": true,
            "model": { "provider": "p2", "model": "m2", "contextLimit": limit } } } } }));
}

#[test]
fn model_switch_keeps_the_last_usage() {
    let mut v = view();
    usage_update(&mut v, 12_000, 200_000);
    assert_eq!(v.usage, Some((12_000, 200_000)));
    // The conversation is the same; only the size is the new model's.
    model_changed(&mut v, 1_000_000);
    assert_eq!(v.usage, Some((12_000, 1_000_000)));
    // The next request reports its own measurement.
    usage_update(&mut v, 15_000, 1_000_000);
    assert_eq!(v.usage, Some((15_000, 1_000_000)));
    assert_eq!(v.last_used, Some(15_000));
}

#[test]
fn reopen_after_a_model_switch_keeps_the_last_usage() {
    // The measurement (position 3) predates the model change (position 7):
    // the core drops it, the reopened view shows it against the new size.
    let mut inline = view();
    inline.load(usage_load(Some(12_000), 3, 7, Some(1_000_000)));
    assert_eq!(inline.usage, Some((12_000, 1_000_000)));

    // The same through the background load.
    let mut v = view();
    let job = v
        .begin_load(usage_load(Some(12_000), 3, 7, Some(1_000_000)))
        .unwrap_or_else(|_| panic!("a view with no turns hydrates"));
    let hydrated = std::thread::spawn(move || job.hydrate()).join().unwrap();
    v.finish_load(hydrated);
    assert_eq!(v.usage, Some((12_000, 1_000_000)));
    assert_eq!(
        v.shallow().usage,
        Some((12_000, 1_000_000)),
        "the title bar's copy"
    );

    // A measurement after the model change is the core's own.
    let mut fresh = view();
    fresh.load(usage_load(Some(12_000), 8, 7, Some(1_000_000)));
    assert_eq!(fresh.usage, Some((12_000, 1_000_000)));
    usage_update(&mut fresh, 20_000, 1_000_000);
    assert_eq!(fresh.usage, Some((20_000, 1_000_000)));
}

#[test]
fn no_usage_without_a_measurement() {
    // A size alone is no usage.
    let mut v = view();
    v.load(usage_load(None, 0, 7, Some(200_000)));
    assert_eq!(v.usage, None);
    assert_eq!(v.last_used, None);
    model_changed(&mut v, 1_000_000);
    assert_eq!(v.usage, None);

    // No size from the agent: the view keeps the last `used` for the title
    // bar, which takes the size from its model list.
    let mut v = view();
    v.load(usage_load(Some(12_000), 3, 7, None));
    assert_eq!(v.usage, None);
    assert_eq!(v.last_used, Some(12_000));
}

/// A detached remote session without recorded options answers with an empty
/// list; the controls keep what they show.
#[test]
fn reload_of_a_detached_session_keeps_the_controls() {
    let mut v = view();
    let mut first = snapshot_response("small_snapshot");
    first["configOptions"] = json!([
        { "id": "mode", "name": "Mode", "type": "select", "currentValue": "plan", "options": [] },
        { "id": "model", "name": "Model", "type": "select", "currentValue": "m1", "options": [] },
    ]);
    v.load(first);
    assert_eq!(v.mode.as_deref(), Some("plan"));
    assert_eq!(v.model.as_deref(), Some("m1"));

    let mut again = snapshot_response("small_snapshot");
    again["configOptions"] = json!([]);
    again["_meta"] = json!({ "querymt": { "remoteAttachment": {
        "state": "detached", "reason": "owner_unreachable", "nodeId": "n", "nodeLabel": "nas",
    } } });
    v.load(again);

    assert_eq!(v.mode.as_deref(), Some("plan"));
    assert_eq!(v.model.as_deref(), Some("m1"));
    assert!(
        v.remote_link
            .as_ref()
            .is_some_and(|link| link.detached.is_some()),
        "the load's attachment is held"
    );
    assert!(
        v.options
            .iter()
            .any(|option| option.get("id").and_then(Value::as_str) == Some("model")),
        "the option list keeps its entries"
    );
}

/// A host time, `secs` into the test's day.
fn host(secs: i64) -> Option<Stamp> {
    Stamp::host(Some(1_790_000_000_000 + secs * 1000))
}

/// What the desktop's connection brings, all in one flush per call.
fn arrive(v: &mut SessionView, what: &str, params: Value) {
    match what {
        "update" => v.queue_session_update(&json!({ "sessionId": "s1", "update": params })),
        "state" => v.queue_state_update(&params),
        "runtime" => v.queue_runtime(&params),
        _ => {
            v.queue_input_state(&params);
            let text = |key: &str| params[key].as_str().unwrap_or_default();
            v.note_input_state(text("input_id"), text("delivery"), text("state"));
        }
    }
    v.flush();
}

fn chunk(v: &mut SessionView, kind: &str, id: &str) {
    let text = json!({ "type": "text", "text": id });
    arrive(
        v,
        "update",
        json!({ "sessionUpdate": kind, "messageId": id, "content": text }),
    );
}

/// A new run as every connection hears of it: the runtime change first.
fn run_opens(v: &mut SessionView, run: &str, secs: i64) {
    let at = host(secs).map(|at| at.ms);
    arrive(
        v,
        "runtime",
        json!({ "phase": "starting", "active_run_id": run,
        "steerable": true, "pending_steering_count": 0, "queued_input_count": 0,
        "run_started_at_ms": at, "observation": { "availability": "live" } }),
    );
    arrive(
        v,
        "state",
        json!({ "sessionId": "s1", "state": "running", "runId": run, "atMs": at }),
    );
}

fn run_closes(v: &mut SessionView, run: &str, reason: &str, secs: i64) {
    let at = host(secs).map(|at| at.ms);
    arrive(
        v,
        "state",
        json!({ "sessionId": "s1", "state": "idle", "runId": run,
        "stopReason": reason, "atMs": at }),
    );
}

fn input_is(v: &mut SessionView, id: &str, delivery: &str, state: &str, run: &str) {
    arrive(
        v,
        "input",
        json!({ "version": 1, "session_id": "s1", "input_id": id,
        "delivery": delivery, "state": state, "run_id": run }),
    );
}

fn times_of(v: &SessionView, key: &str) -> ItemTimes {
    v.items
        .iter()
        .find(|i| i.key == key)
        .expect("the row")
        .times
}

/// `(what, seconds it took)` of every turn that says when it ended.
fn ends(v: &SessionView) -> Vec<(&'static str, Option<i64>)> {
    let mut ends: Vec<_> = v.turn_ends().into_iter().collect();
    ends.sort_by_key(|(ix, _)| *ix);
    let ended = ends.iter().filter_map(|(_, end)| end.finished);
    ended
        .map(|f| (f.what, f.took.map(|ms| ms / 1000)))
        .collect()
}

fn loaded(events: Value) -> Value {
    let scope = json!({ "knownSubtotalUsd": 0.0, "completeTotalUsd": 0.0, "complete": true,
        "billing": "metered", "reasons": [], "pricedAttempts": 0, "excludedAttempts": 0,
        "unresolvedAttempts": 0, "incompleteAttempts": 0, "unaccountedGenerations": 0 });
    let mut events = events;
    for (seq, event) in events
        .as_array_mut()
        .expect("events")
        .iter_mut()
        .enumerate()
    {
        let (secs, kind, data) = (event[0].as_i64(), event[1].clone(), event[2].clone());
        let at = host(secs.expect("seconds")).map(|at| at.ms / 1000);
        *event = json!({ "seq": seq + 1, "session_seq": seq + 1, "session_id": "s1",
            "origin": "local", "timestamp": at, "kind": { "type": kind, "data": data } });
    }
    json!({ "_meta": { "querymt/sessionLoadSnapshot.v1": {
        "runtimeStatus": { "phase": "idle", "active_run_id": null, "steerable": false,
            "pending_steering_count": 0, "queued_input_count": 0, "run_started_at_ms": null,
            "observation": { "availability": "live" } },
        "audit": { "events": events },
        "accounting": { "version": 1, "session": scope, "cycle": null },
    } } })
}

/// A session another client works in: a hook holds the prompt for 4 s, a
/// text is stored long after its last piece, a steer is read, a queued
/// message is cancelled. The runs are the agent's times at once; what the
/// agent does not say is this device's until the load.
#[test]
fn live_times_are_the_agents_or_marked_and_a_load_settles_them() {
    let mut v = view();
    run_opens(&mut v, "r1", 10);
    chunk(&mut v, "user_message_chunk", "u1");
    chunk(&mut v, "agent_message_chunk", "a1");
    input_is(&mut v, "i1", "steer", "accepted", "r1");
    input_is(&mut v, "i2", "queue", "queued", "r1");
    let waiting: Vec<_> = v
        .pending_inputs
        .iter()
        .map(|i| i.at.map(|at| at.seen))
        .collect();
    assert_eq!(waiting, [Some(true), Some(true)]);
    chunk(&mut v, "user_message_chunk", "u2");
    input_is(&mut v, "i1", "steer", "applied", "r1");
    chunk(&mut v, "agent_message_chunk", "a2");
    run_closes(&mut v, "r1", "end_turn", 121);
    run_opens(&mut v, "r2", 122);
    input_is(&mut v, "i2", "queue", "started", "r2");
    chunk(&mut v, "user_message_chunk", "u3");
    chunk(&mut v, "agent_message_chunk", "a3");
    run_closes(&mut v, "r2", "cancelled", 131);

    let untaken = |at| ItemTimes { at, taken: None };
    assert_eq!(times_of(&v, "user-u1"), untaken(host(10)));
    assert!(times_of(&v, "assistant-a1").at.is_some_and(|at| at.seen));
    let steer = times_of(&v, "user-u2");
    assert!(steer.at.is_some_and(|at| at.seen));
    assert!(matches!(steer.taken, Some((Taken::Read, at)) if at.seen));
    let queued = times_of(&v, "user-u3");
    assert!(queued.at.is_some_and(|at| at.seen));
    let started = host(122).map(|at| (Taken::Started, at));
    assert_eq!(queued.taken, started);
    let ended = [("Run ended", Some(111)), ("Run cancelled", Some(9))];
    assert_eq!(ends(&v), ended);

    let accepted = |secs| host(secs).map(|at| at.ms);
    v.load(loaded(json!([
        [10, "run_started", { "run_id": "r1", "origin": "x" }],
        [14, "prompt_received", { "content": "u1", "message_id": "u1" }],
        [30, "assistant_message_stored", { "content": "a1", "message_id": "a1" }],
        [40, "steering_accepted", { "run_id": "r1", "input_id": "i1", "position": 1,
            "accepted_at_ms": accepted(40) }],
        [50, "input_queued", { "input_id": "i2", "position": 1, "accepted_at_ms": accepted(50) }],
        [100, "prompt_received", { "content": "u2", "message_id": "u2" }],
        [101, "steering_applied", { "run_id": "r1", "input_id": "i1", "boundary": "step",
            "latency_ms": 61_000 }],
        [120, "assistant_message_stored", { "content": "a2", "message_id": "a2" }],
        [121, "run_completed", { "run_id": "r1", "outcome": "completed" }],
        [122, "run_started", { "run_id": "r2", "origin": "x" }],
        [122, "queued_input_started", { "input_id": "i2", "run_id": "r2" }],
        [123, "prompt_received", { "content": "u3", "message_id": "u3" }],
        [130, "assistant_message_stored", { "content": "a3", "message_id": "a3" }],
        [131, "run_completed", { "run_id": "r2", "outcome": "cancelled" }],
    ])));
    let read = host(101).map(|at| (Taken::Read, at));
    assert_eq!(times_of(&v, "user-u1"), untaken(host(10)));
    assert_eq!(times_of(&v, "assistant-a1"), untaken(host(30)));
    assert_eq!(
        times_of(&v, "user-u2"),
        ItemTimes {
            at: host(40),
            taken: read
        }
    );
    assert_eq!(
        times_of(&v, "user-u3"),
        ItemTimes {
            at: host(50),
            taken: started
        }
    );
    assert_eq!(ends(&v), ended);
}

/// A text the agent stored before midnight reaches this device after it: the
/// day it shows is marked as this device's, and right after a load.
#[test]
fn a_late_message_moves_to_its_own_day_after_a_load() {
    use crate::clock::tests::{ms, zone};
    let midnight = ms("2026-12-16T23:00:00Z");
    let mut v = view();
    run_opens(&mut v, "r1", 0);
    chunk(&mut v, "agent_message_chunk", "a1");
    // It arrived ten seconds into the new day.
    v.proj.overlay.seen.insert("a1".into(), midnight + 10_000);
    chunk(&mut v, "user_message_chunk", "u2");
    let clock = crate::clock::Clock::at(midnight + 60_000, zone());
    let words = |v: &SessionView| {
        let at = times_of(v, "assistant-a1").at.expect("a time");
        (at.seen, clock.short(at.ms))
    };
    assert_eq!(words(&v), (true, "00:00".into()));
    let before = (midnight - 2_000 - 1_790_000_000_000) / 1000;
    v.load(loaded(json!([
        [0, "run_started", { "run_id": "r1", "origin": "x" }],
        [before, "assistant_message_stored", { "content": "a1", "message_id": "a1" }],
    ])));
    assert_eq!(words(&v), (false, "yesterday 23:59".into()));
}

/// An agent without snapshots replays the conversation while the load is
/// open: when that arrives is not when it was said.
#[test]
fn a_conversation_replayed_by_a_load_has_no_times() {
    let mut v = view();
    v.loading = true;
    chunk(&mut v, "agent_message_chunk", "old");
    v.load(json!({}));
    v.loading = false;
    chunk(&mut v, "agent_message_chunk", "new");
    assert_eq!(times_of(&v, "assistant-old").at, None);
    assert!(times_of(&v, "assistant-new").at.is_some_and(|at| at.seen));
}

/// A message sent here keeps the moment it was sent under the agent's id.
#[test]
fn a_waiting_message_keeps_when_it_was_sent() {
    let mut v = view();
    run_opens(&mut v, "r1", 10);
    v.add_pending_input(PendingInput {
        input_id: "mine".into(),
        state: "sending".into(),
        at: Some(Stamp::seen(7_000)),
        ..Default::default()
    });
    input_is(&mut v, "i1", "queue", "queued", "r1");
    v.rekey_input("mine", "i1");
    assert_eq!(v.pending_inputs.len(), 1);
    assert_eq!(v.pending_inputs[0].at, Some(Stamp::seen(7_000)));
}

/// A fork has the messages, not the runs: no end and no length.
#[test]
fn a_forked_answer_only_says_when_it_was_written() {
    let mut v = view();
    v.load(loaded(json!([
        [14, "prompt_received", { "content": "u1", "message_id": "u1" }],
        [30, "assistant_message_stored", { "content": "a1", "message_id": "a1" }],
    ])));
    assert_eq!(ends(&v), [("Written", None)]);
}
