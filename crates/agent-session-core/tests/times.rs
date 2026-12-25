//! When messages were written and answers ended: the same live and loaded,
//! nothing where no input says it.

mod common;

use common::*;
use querymt_agent_session_core::SessionCore;
use querymt_agent_session_core::entry::{EntryKind, Turn};
use querymt_agent_session_core::input::SessionInput;
use serde_json::{Value, json};

/// Seconds of the test's day in ms, as the agent stores a time.
fn s(secs: i64) -> i64 {
    1_700_000_000_000 + secs * 1000
}

fn at(secs: i64, mut event: Value) -> Value {
    event["timestamp"] = json!(s(secs) / 1000);
    event
}

fn state(state: &str, run: &str, host_at: Option<i64>) -> SessionInput {
    let mut notification = json!({ "sessionId": "s1", "state": state, "runId": run });
    if let Some(at) = host_at {
        notification["atMs"] = json!(at);
    }
    // The client's clock is never used for a run.
    SessionInput::StateUpdate {
        notification,
        at_ms: 1,
    }
}

fn update(at_ms: i64, update: Value) -> SessionInput {
    SessionInput::AcpNotification {
        notification: json!({ "sessionId": "s1", "update": update }),
        replayed: false,
        at_ms,
    }
}

fn user(at_ms: i64, id: &str, client: Option<&str>) -> SessionInput {
    update(
        at_ms,
        json!({ "sessionUpdate": "user_message_chunk", "messageId": id,
            "content": { "type": "text", "text": id },
            "_meta": { "querymt": { "client_prompt_id": client } } }),
    )
}

fn text(at_ms: i64, id: &str) -> SessionInput {
    update(
        at_ms,
        json!({ "sessionUpdate": "agent_message_chunk", "messageId": id,
            "content": { "type": "text", "text": "x" } }),
    )
}

/// The cursor the agent announces once it stored the message.
fn stored(at_ms: i64, id: &str) -> SessionInput {
    update(
        at_ms,
        json!({ "sessionUpdate": "cursor_update", "cursorId": format!("m:{id}"),
            "anchor": { "type": "agent_message", "messageId": id, "position": "after" } }),
    )
}

fn input_state(at_ms: i64, id: &str, delivery: &str, state: &str, run: &str) -> SessionInput {
    let notification = json!({ "version": 1, "session_id": "s1", "input_id": id,
        "delivery": delivery, "state": state, "run_id": run });
    SessionInput::InputState {
        notification: serde_json::from_value(notification).expect("input state"),
        at_ms,
    }
}

fn applied(inputs: &[SessionInput]) -> SessionCore {
    let mut core = SessionCore::new("s1");
    let report = core.apply(inputs);
    assert!(report.errors.is_empty(), "{report:?}");
    core
}

fn turns(core: &SessionCore) -> Vec<Turn> {
    core.turns(&core.turn_ids())
}

type Times = (Option<i64>, Option<i64>);

/// Per turn: start and end, and each message's id, time and read time.
fn times(core: &SessionCore) -> Vec<(Times, Vec<(String, Times)>)> {
    turns(core)
        .into_iter()
        .map(|turn| {
            let messages = turn
                .entries
                .iter()
                .filter_map(|entry| {
                    let id = match &entry.kind {
                        EntryKind::UserMessage(m) => m.message_id.clone()?,
                        EntryKind::AssistantMessage(m) => m.message_id.clone()?,
                        _ => return None,
                    };
                    Some((id, (entry.at_ms, entry.read_at_ms)))
                })
                .collect();
            ((turn.started_at_ms, turn.ended_at_ms), messages)
        })
        .collect()
}

/// One run with a text in the middle and a steer, then a queued message's run.
fn journal() -> Vec<Value> {
    let mut seq = 0;
    let mut e = |secs: i64, kind: &str, data: Value| {
        seq += 1;
        at(secs, event(seq, kind, data))
    };
    vec![
        e(10, "run_started", json!({ "run_id": "r1", "origin": "x" })),
        // A hook held the prompt back.
        e(
            14,
            "prompt_received",
            json!({ "content": "u1", "message_id": "u1" }),
        ),
        e(
            30,
            "assistant_message_stored",
            json!({ "content": "x", "message_id": "a1" }),
        ),
        e(
            40,
            "steering_accepted",
            json!({ "run_id": "r1", "input_id": "i1", "position": 1,
            "accepted_at_ms": s(40) + 700 }),
        ),
        e(
            50,
            "input_queued",
            json!({ "input_id": "i2", "position": 1,
            "accepted_at_ms": s(50) + 20 }),
        ),
        e(
            100,
            "prompt_received",
            json!({ "content": "u2", "message_id": "u2" }),
        ),
        e(
            100,
            "steering_applied",
            json!({ "run_id": "r1", "input_id": "i1",
            "boundary": "step", "latency_ms": 59_500 }),
        ),
        e(
            120,
            "assistant_message_stored",
            json!({ "content": "x", "message_id": "a2" }),
        ),
        e(
            121,
            "run_completed",
            json!({ "run_id": "r1", "outcome": "completed" }),
        ),
        e(122, "run_started", json!({ "run_id": "r2", "origin": "x" })),
        e(
            122,
            "queued_input_started",
            json!({ "input_id": "i2", "run_id": "r2" }),
        ),
        e(
            122,
            "prompt_received",
            json!({ "content": "u3", "message_id": "u3" }),
        ),
        e(
            130,
            "assistant_message_stored",
            json!({ "content": "x", "message_id": "a3" }),
        ),
        e(
            130,
            "run_completed",
            json!({ "run_id": "r2", "outcome": "cancelled" }),
        ),
    ]
}

fn expected() -> Vec<(Times, Vec<(String, Times)>)> {
    let m = |id: &str, at: i64, read: Option<i64>| (id.to_owned(), (Some(s(at)), read.map(s)));
    vec![
        (
            (Some(s(10)), Some(s(121))),
            vec![
                m("u1", 10, None),
                m("a1", 30, None),
                m("u2", 40, Some(100)),
                m("a2", 120, None),
            ],
        ),
        (
            (Some(s(122)), Some(s(130))),
            vec![m("u3", 50, Some(122)), m("a3", 130, None)],
        ),
    ]
}

#[test]
fn a_loaded_session_has_the_times_of_its_events() {
    let core = applied(&[loaded(load_response(journal(), json!({})))]);
    assert_eq!(times(&core), expected());
}

/// The same session live, on a client whose clock runs within the second.
fn live() -> Vec<SessionInput> {
    let blocks = serde_json::from_value(json!([{ "type": "text", "text": "u1" }]));
    vec![
        SessionInput::PromptOptimistic {
            client_prompt_id: "c1".into(),
            blocks: blocks.expect("blocks"),
            at_ms: s(9) + 990,
        },
        state("running", "r1", Some(s(10))),
        user(s(14) + 5, "u1", Some("c1")),
        // The text is complete once the agent stored it, not with its last
        // piece: the arguments of a tool call follow it.
        text(s(21), "a1"),
        stored(s(30) + 9, "a1"),
        input_state(s(40) + 710, "i1", "steer", "accepted", "r1"),
        input_state(s(50) + 30, "i2", "queue", "queued", "r1"),
        // A permission does not start the run again.
        state("requires_action", "r1", Some(s(60))),
        state("running", "r1", Some(s(70))),
        user(s(100) + 1, "u2", Some("other")),
        input_state(s(100) + 2, "i1", "steer", "applied", "r1"),
        text(s(120), "a2"),
        stored(s(120) + 3, "a2"),
        state("idle", "r1", Some(s(121))),
        state("running", "r2", Some(s(122))),
        input_state(s(122) + 4, "i2", "queue", "started", "r2"),
        user(s(122) + 6, "u3", None),
        text(s(130), "a3"),
        state("idle", "r2", Some(s(130))),
    ]
}

#[test]
fn a_live_session_has_the_times_a_load_gives() {
    assert_eq!(times(&applied(&live())), expected());
}

#[test]
fn a_reload_that_only_moves_times_keeps_the_revisions() {
    let mut inputs = live();
    // This client's clock is an hour ahead of the host's.
    for input in &mut inputs {
        match input {
            SessionInput::AcpNotification { at_ms, .. }
            | SessionInput::InputState { at_ms, .. } => *at_ms += 3_600_000,
            _ => {}
        }
    }
    let mut core = applied(&inputs);
    let revisions = |core: &SessionCore| -> Vec<u64> {
        let entries = turns(core).into_iter().flat_map(|t| t.entries);
        entries.map(|e| e.revision).collect()
    };
    let before = revisions(&core);
    // Its own prompt goes: a client-local prompt is only a time here.
    let report = core.apply(&[loaded(load_response(journal(), json!({})))]);
    assert_eq!(report.updated, ["run-r1", "run-r2"]);
    assert_eq!(revisions(&core), before);
    assert_eq!(times(&core), expected());
    let again = core.apply(&[loaded(load_response(journal(), json!({})))]);
    assert_eq!(again.updated, Vec::<String>::new());
}

#[test]
fn the_end_of_a_run_updates_its_turn() {
    let mut core = applied(&[state("running", "r1", Some(s(1))), text(s(2), "a1")]);
    let report = core.apply(&[state("idle", "r1", Some(s(3)))]);
    assert_eq!(report.updated, ["run-r1"]);
}

#[test]
fn a_sent_prompt_shows_when_it_was_sent() {
    let core = applied(&live()[..1]);
    assert_eq!(turns(&core)[0].entries[0].at_ms, Some(s(9)));
}

#[test]
fn a_waiting_message_knows_when_it_was_written() {
    let core = applied(&live()[..7]);
    let written: Vec<i64> = core
        .header()
        .pending_inputs
        .iter()
        .map(|i| i.created_at)
        .collect();
    assert_eq!(written, [s(40), s(50)]);
}

#[test]
fn a_missing_time_stays_missing() {
    // Events without a timestamp.
    let mut events = journal();
    for event in &mut events {
        let event = event.as_object_mut().expect("an event");
        event.remove("timestamp");
        let data = event["kind"]["data"].as_object_mut().expect("data");
        data.remove("accepted_at_ms");
    }
    let loaded_view = applied(&[loaded(load_response(events, json!({})))]);
    // Replayed notifications: they arrive now, they happened some time ago.
    let replayed = applied(&[SessionInput::AcpNotification {
        notification: json!({ "sessionId": "s1", "update": { "sessionUpdate": "agent_message_chunk",
            "messageId": "a1", "content": { "type": "text", "text": "x" } } }),
        replayed: true,
        at_ms: s(5),
    }]);
    // A state update without the host's time.
    let old_agent = applied(&[
        state("running", "r1", None),
        text(0, "a1"),
        state("idle", "r1", None),
    ]);
    for core in [loaded_view, replayed, old_agent] {
        for ((start, end), messages) in times(&core) {
            assert_eq!((start, end), (None, None));
            assert!(messages.iter().all(|(_, times)| *times == (None, None)));
        }
    }
}

#[test]
fn an_interrupted_run_has_no_end() {
    // The agent closes it when it starts again, here a day later.
    let mut events = journal();
    events.truncate(3);
    events.push(at(
        86_400,
        event(
            4,
            "run_completed",
            json!({ "run_id": "r1", "outcome": "interrupted" }),
        ),
    ));
    let core = applied(&[loaded(load_response(events, json!({})))]);
    let turn = &turns(&core)[0];
    assert_eq!((turn.started_at_ms, turn.ended_at_ms), (Some(s(10)), None));
}

#[test]
fn messages_copied_into_a_fork_keep_their_times() {
    // Only the messages are copied, not the runs.
    let events = vec![at(10, prompt(1, "u1", "q")), at(70, reply(2, "a1", "x"))];
    let core = applied(&[loaded(load_response(events, json!({})))]);
    let turn = &turns(&core)[0];
    assert_eq!(
        (turn.started_at_ms, turn.ended_at_ms),
        (Some(s(10)), Some(s(70)))
    );
}

#[test]
fn a_message_queued_before_the_loaded_window_only_says_when_it_was_read() {
    let mut events = journal();
    let window = events.split_off(9);
    let mut core = applied(&[loaded(load_response(window, json!({})))]);
    assert_eq!(times(&core)[0].1[0].1, (None, Some(s(122))));
    // The older page brings its own runs with it.
    let page = json!({ "events": events, "history": { "complete": true } });
    core.apply(&[SessionInput::HistoryPage { response: page }]);
    assert_eq!(times(&core)[0], expected()[0]);
}
