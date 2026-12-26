//! When runs and messages happened: only what the host said, joined by run
//! and input id, the same whichever way the history arrives.

mod common;

use common::*;
use querymt_agent_session_core::SessionCore;
use querymt_agent_session_core::entry::EntryKind;
use querymt_agent_session_core::input::SessionInput;
use serde_json::{Value, json};

/// `secs` of the test's day in ms.
fn s(secs: i64) -> i64 {
    1_700_000_000_000 + secs * 1000
}

fn state(state: &str, run: &str, host_at: Option<i64>) -> SessionInput {
    SessionInput::StateUpdate {
        notification: json!({ "sessionId": "s1", "state": state, "runId": run, "atMs": host_at }),
        // The client's clock, an hour off.
        at_ms: s(3600),
    }
}

/// What a connection gets right before a run's first `running`.
fn runtime_changed(run: &str, started_ms: i64) -> SessionInput {
    let mut status = runtime("starting");
    status["active_run_id"] = json!(run);
    status["run_started_at_ms"] = json!(started_ms);
    SessionInput::RuntimeObserved {
        status: serde_json::from_value(status).expect("a runtime status"),
    }
}

fn message(kind: &str, id: &str) -> SessionInput {
    SessionInput::AcpNotification {
        notification: json!({ "sessionId": "s1", "update": { "sessionUpdate": kind,
            "messageId": id, "content": { "type": "text", "text": id } } }),
        replayed: false,
        at_ms: s(3600),
    }
}

fn user(id: &str) -> SessionInput {
    message("user_message_chunk", id)
}

fn text(id: &str) -> SessionInput {
    message("agent_message_chunk", id)
}

fn input_state(id: &str, delivery: &str, state: &str, run: &str) -> SessionInput {
    let notification = json!({ "version": 1, "session_id": "s1", "input_id": id,
        "delivery": delivery, "state": state, "run_id": run, "latency_ms": 500 });
    SessionInput::InputState {
        notification: serde_json::from_value(notification).expect("an input state"),
    }
}

fn applied(inputs: &[SessionInput]) -> SessionCore {
    let mut core = SessionCore::new("s1");
    let report = core.apply(inputs);
    assert!(report.errors.is_empty(), "{report:?}");
    core
}

/// `id accepted/taken` of every message and `start-end` of its run, in
/// seconds of the day; `?` for what the host did not say.
fn told(core: &SessionCore) -> Vec<String> {
    let secs = |ms: Option<i64>| ms.map_or("?".into(), |ms| ((ms - s(0)) / 1000).to_string());
    let mut lines = Vec::new();
    for id in core.turn_order() {
        let turn = core.turn_ref(id).expect("the turn");
        let run = turn.run_times().map_or("no run".into(), |run| {
            let end = if run.cancelled { "x" } else { "-" };
            format!("{}{end}{}", secs(run.started_ms), secs(run.ended_ms))
        });
        lines.push(run);
        for entry in turn.entries() {
            let id = match &entry.kind {
                EntryKind::UserMessage(m) => m.message_id.clone(),
                EntryKind::AssistantMessage(m) => m.message_id.clone(),
                _ => continue,
            };
            let times = turn.message_times(&entry.id);
            let taken = times.input.map_or(String::new(), |input| {
                let how = if input.queued { "started" } else { "read" };
                format!(" {how} {} as {}", secs(input.taken_ms), input.input_id)
            });
            lines.push(format!(
                "{} {}{taken}",
                id.expect("an id"),
                secs(times.at_ms)
            ));
        }
    }
    lines
}

/// One run with a text in the middle and a steer, then a queued message's
/// run, which is cancelled.
fn journal() -> Vec<Value> {
    let mut seq = 0;
    let mut e = |secs: i64, kind: &str, data: Value| {
        seq += 1;
        let mut event = event(seq, kind, data);
        event["timestamp"] = json!(s(secs) / 1000);
        event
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
            json!({ "content": "a1", "message_id": "a1" }),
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
        // The intent is updated in between.
        e(
            103,
            "steering_applied",
            json!({ "run_id": "r1", "input_id": "i1",
            "boundary": "step", "latency_ms": 62_300 }),
        ),
        e(
            120,
            "assistant_message_stored",
            json!({ "content": "a2", "message_id": "a2" }),
        ),
        e(
            121,
            "run_completed",
            json!({ "run_id": "r1", "outcome": "completed" }),
        ),
        e(122, "run_started", json!({ "run_id": "r2", "origin": "x" })),
        e(
            123,
            "queued_input_started",
            json!({ "input_id": "i2", "run_id": "r2" }),
        ),
        e(
            125,
            "prompt_received",
            json!({ "content": "u3", "message_id": "u3" }),
        ),
        e(
            130,
            "assistant_message_stored",
            json!({ "content": "a3", "message_id": "a3" }),
        ),
        e(
            131,
            "run_completed",
            json!({ "run_id": "r2", "outcome": "cancelled" }),
        ),
    ]
}

const LOADED: [&str; 8] = [
    "10-121",
    "u1 10",
    "a1 30",
    "u2 40 read 103 as i1",
    "a2 120",
    "122x131",
    "u3 50 started 122 as i2",
    "a3 130",
];

fn load(events: Vec<Value>) -> SessionInput {
    loaded(load_response(events, json!({})))
}

/// The same session as the connection of a client delivers it.
fn live() -> Vec<SessionInput> {
    vec![
        runtime_changed("r1", s(9) + 990),
        state("running", "r1", Some(s(10))),
        user("u1"),
        text("a1"),
        input_state("i1", "steer", "accepted", "r1"),
        input_state("i2", "queue", "queued", "r1"),
        state("requires_action", "r1", Some(s(60))),
        state("running", "r1", Some(s(70))),
        user("u2"),
        input_state("i1", "steer", "applied", "r1"),
        text("a2"),
        state("idle", "r1", Some(s(121))),
        runtime_changed("r2", s(121) + 990),
        state("running", "r2", Some(s(122))),
        input_state("i2", "queue", "started", "r2"),
        user("u3"),
        text("a3"),
        SessionInput::StateUpdate {
            notification: json!({ "sessionId": "s1", "state": "idle", "runId": "r2",
                "stopReason": "cancelled", "atMs": s(131) }),
            at_ms: s(3600),
        },
    ]
}

#[test]
fn a_load_has_the_times_of_the_journal() {
    assert_eq!(told(&applied(&[load(journal())])), LOADED);
}

/// The host times only the runs live. The rest is not said rather than
/// guessed, and a load adds it without changing what was said.
#[test]
fn live_has_the_hosts_run_times_and_a_load_adds_the_rest() {
    let mut core = applied(&live());
    assert_eq!(
        told(&core),
        [
            "10-121",
            "u1 10",
            "a1 ?",
            "u2 ? read ? as i1",
            "a2 ?",
            "122x131",
            "u3 ? started 122 as i2",
            "a3 ?",
        ]
    );
    let ids = core.turn_ids();
    let before = core.turns(&ids);
    let report = core.apply(&[load(journal())]);
    assert_eq!(told(&core), LOADED);
    assert_eq!((report.updated, core.turns(&ids)), (ids, before));
}

/// The start is the first word of a run, or stays unknown: a resume after a
/// wait and the sync after a load are none.
#[test]
fn only_the_first_running_of_a_run_is_its_start() {
    let seen = |first: SessionInput| {
        let resumed = state("running", "r1", Some(s(70)));
        let end = state("idle", "r1", Some(s(90)));
        told(&applied(&[first, resumed, user("u9"), end]))[0].clone()
    };
    assert_eq!(seen(state("requires_action", "r1", Some(s(60)))), "?-90");
    assert_eq!(seen(state("running", "r1", None)), "?-90");
    // Loaded in the middle of the run: its start is in the journal.
    let mut status = runtime("waiting");
    status["active_run_id"] = json!("r1");
    let mut events = journal();
    events.truncate(3);
    let response = load_response(events, json!({ "runtimeStatus": status }));
    assert_eq!(seen(loaded(response)), "10-90");
}

/// Paged in, the times are those of a full load, and a newer turn an older
/// page completes is reported.
#[test]
fn older_pages_complete_newer_messages() {
    let mut core = applied(&[load(journal().split_off(9))]);
    assert_eq!(told(&core)[1], "u3 ? started 122 as i2");
    let mut older = journal();
    older.truncate(9);
    let page = json!({ "events": older, "history": { "complete": true } });
    let report = core.apply(&[SessionInput::HistoryPage { response: page }]);
    assert_eq!(told(&core), LOADED);
    assert_eq!(report.added, ["run-r1"]);
    assert_eq!(report.updated, ["run-r2"]);
}

/// Input for an idle agent starts at once: nothing says it was queued.
#[test]
fn input_that_never_waited_only_says_when_it_started() {
    let mut events = journal().split_off(9);
    events.truncate(4);
    let core = applied(&[load(events)]);
    assert_eq!(told(&core), ["122-?", "u3 ? started 122 as i2", "a3 130"]);
}

/// A time nobody can read, a steer without its acceptance or its message:
/// each costs nothing but that time.
#[test]
fn missing_evidence_leaves_a_gap() {
    let untimed = [
        "?-?",
        "u1 ?",
        "a1 ?",
        "u2 ? read ? as i1",
        "a2 ?",
        "?x?",
        "u3 ? started ? as i2",
        "a3 ?",
    ];
    for bad in [
        json!(null),
        json!(0),
        json!(1.5),
        json!("soon"),
        json!(i64::MAX),
    ] {
        let mut events = journal();
        for event in &mut events {
            event["timestamp"] = bad.clone();
            let data = event["kind"]["data"].as_object_mut().expect("data");
            data.remove("accepted_at_ms");
        }
        assert_eq!(told(&applied(&[load(events)])), untimed, "{bad}");
    }
    let without = |at: usize| {
        let mut events = journal();
        events.remove(at);
        told(&applied(&[load(events)]))
    };
    assert_eq!(without(3)[3], "u2 ? read 103 as i1");
    // No other message takes the times of a steer whose message is missing.
    assert_eq!(without(5)[..4], ["10-121", "u1 10", "a1 30", "a2 120"]);
}

#[test]
fn an_interrupted_run_has_no_end() {
    // The agent closes it when it opens the session again, a day later.
    let mut events = journal();
    events.truncate(3);
    let interrupted = json!({ "run_id": "r1", "outcome": "interrupted" });
    let mut closed = event(4, "run_completed", interrupted);
    closed["timestamp"] = json!(s(86_400) / 1000);
    events.push(closed);
    assert_eq!(told(&applied(&[load(events)]))[0], "10-?");
}

/// A fork copies the messages with their times, not the runs.
#[test]
fn a_turn_without_a_run_only_has_its_messages_times() {
    let events = vec![journal().remove(1), journal().remove(2)];
    let core = applied(&[load(events)]);
    assert_eq!(told(&core), ["no run", "u1 14", "a1 30"]);
}

/// An input that still waits at the load keeps its acceptance time when the
/// agent takes it later.
#[test]
fn a_pending_input_of_the_summary_keeps_its_time() {
    let mut summary = summary_with_children(&[]);
    summary["pendingInputs"] = json!([{ "inputId": "i2", "delivery": "queue",
        "state": "queued", "position": 1, "blocks": [], "createdAt": s(50) }]);
    let mut inputs = vec![loaded(load_response(
        Vec::new(),
        json!({ "summary": summary }),
    ))];
    inputs.extend(live().into_iter().skip(12));
    assert_eq!(told(&applied(&inputs))[1], "u3 50 started 122 as i2");
}
