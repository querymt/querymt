//! Turns are runs, identity from the agent, run state from state updates
//! (spec: Turns are agent runs, Identity from the agent, Optimistic prompts,
//! Client-local prompts, Run state).
#![cfg(feature = "test-support")]

mod common;

use common::{prompt, reply};
use querymt_agent_protocol_types::events::AgentEventKind;
use querymt_agent_protocol_types::protocol::{ContentBlock, StopReason, TextContent};
use querymt_agent_session_core::SessionCore;
use querymt_agent_session_core::entry::{EntryKind, PromptStatus};
use querymt_agent_session_core::input::SessionInput;
use querymt_agent_session_core::testing::{event, live, snapshot_response};
use querymt_agent_session_core::view::RunState;
use serde_json::json;

fn user(message_id: &str, run: Option<&str>) -> SessionInput {
    let mut update = json!({
        "sessionUpdate": "user_message_chunk", "messageId": message_id,
        "content": { "type": "text", "text": message_id }
    });
    if let Some(run) = run {
        update["_meta"] = json!({ "querymt": { "runId": run } });
    }
    live(update)
}

fn assistant(message_id: &str, run: Option<&str>) -> SessionInput {
    let mut update = json!({
        "sessionUpdate": "agent_message_chunk", "messageId": message_id,
        "content": { "type": "text", "text": "text" }
    });
    if let Some(run) = run {
        update["_meta"] = json!({ "querymt": { "runId": run } });
    }
    live(update)
}

fn state(state: &str, run: &str) -> SessionInput {
    SessionInput::StateUpdate {
        notification: json!({ "sessionId": "s1", "state": state, "runId": run }),
        at_ms: 0,
    }
}

fn idle(run: &str, stop: &str) -> SessionInput {
    SessionInput::StateUpdate {
        notification: json!({
            "sessionId": "s1", "state": "idle", "runId": run, "stopReason": stop
        }),
        at_ms: 0,
    }
}

fn entry_ids(core: &SessionCore, turn: &str) -> Vec<String> {
    core.turn(turn)
        .expect("turn")
        .entries
        .into_iter()
        .map(|entry| entry.id)
        .collect()
}

fn optimistic(id: &str) -> SessionInput {
    SessionInput::PromptOptimistic {
        client_prompt_id: id.into(),
        blocks: vec![ContentBlock::Text(TextContent::new("hi"))],
        at_ms: 5,
    }
}

fn runtime(phase: &str) -> SessionInput {
    SessionInput::RuntimeObserved {
        status: serde_json::from_value(common::runtime(phase)).expect("runtime status"),
    }
}

// ── Turns are runs ─────────────────────────────────────────────────────────

#[test]
fn steering_stays_in_the_running_turn() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        user("u1", Some("r1")),
        assistant("a1", Some("r1")),
        user("steer", Some("r1")),
        assistant("a2", Some("r1")),
    ]);
    assert_eq!(core.turn_ids(), ["run-r1"]);
    assert_eq!(
        entry_ids(&core, "run-r1"),
        ["user-u1", "assistant-a1", "user-steer", "assistant-a2"]
    );
}

#[test]
fn compaction_during_a_run_stays_in_the_turn() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        user("u1", Some("r1")),
        live(json!({
            "sessionUpdate": "compaction_update", "compactionId": "c1", "status": "in_progress",
            "_meta": { "querymt": { "runId": "r1" } }
        })),
    ]);
    assert_eq!(core.turn_ids(), ["run-r1"]);
    assert_eq!(entry_ids(&core, "run-r1"), ["user-u1", "compaction-c1"]);
}

#[test]
fn run_without_a_prompt_is_its_own_turn() {
    let mut core = SessionCore::new("s1");
    core.apply(&[user("u1", Some("r1")), assistant("a1", Some("r1"))]);
    // A scheduled run: the state reports it, its output carries no run id.
    core.apply(&[state("running", "r2"), assistant("a2", None)]);
    assert_eq!(core.turn_ids(), ["run-r1", "run-r2"]);
    assert_eq!(entry_ids(&core, "run-r2"), ["assistant-a2"]);
}

#[test]
fn older_agent_without_run_ids() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        user("u1", None),
        assistant("a1", None),
        user("u2", None),
        assistant("a2", None),
    ]);
    assert_eq!(core.turn_ids(), ["turn-u1", "turn-u2"]);
    assert_eq!(entry_ids(&core, "turn-u2"), ["user-u2", "assistant-a2"]);
}

#[test]
fn snapshot_events_between_run_start_and_end_belong_to_that_run() {
    let started = |seq, run: &str| {
        event(
            seq,
            AgentEventKind::RunStarted {
                run_id: run.into(),
                origin: "interactive".into(),
            },
        )
    };
    let completed = |seq, run: &str| {
        event(
            seq,
            AgentEventKind::RunCompleted {
                run_id: run.into(),
                outcome: "completed".into(),
                stop_type: None,
                reason: None,
            },
        )
    };
    let events = vec![
        started(1, "r1"),
        prompt(2, "u1", "first"),
        // A steering prompt of the same run.
        prompt(3, "steer", "also"),
        reply(4, "a1", "done"),
        completed(5, "r1"),
        // A run with no prompt.
        started(6, "r2"),
        reply(7, "a2", "scheduled"),
        completed(8, "r2"),
    ];
    let mut core = SessionCore::new("s1");
    let report = core.apply(&[SessionInput::SnapshotLoaded {
        response: snapshot_response(&events, json!({})),
    }]);
    assert!(report.errors.is_empty(), "{report:?}");
    assert_eq!(core.turn_ids(), ["run-r1", "run-r2"]);
    assert_eq!(
        entry_ids(&core, "run-r1"),
        ["user-u1", "user-steer", "assistant-a1"]
    );
    assert_eq!(entry_ids(&core, "run-r2"), ["assistant-a2"]);
}

// ── Identity from the agent ────────────────────────────────────────────────

#[test]
fn prompt_response_links_the_prompt() {
    let mut core = SessionCore::new("s1");
    core.apply(&[optimistic("c1")]);
    assert_eq!(core.turn_ids(), ["pending-c1"]);
    // The agent's message arrives without the client prompt id.
    core.apply(&[user("m1", None)]);
    assert_eq!(core.turn_ids(), ["turn-m1", "pending-c1"]);
    core.apply(&[SessionInput::PromptCompleted {
        client_prompt_id: Some("c1".into()),
        message_id: Some("m1".into()),
        stop_reason: StopReason::EndTurn,
        at_ms: 9,
    }]);
    assert_eq!(core.turn_ids(), ["turn-m1"], "the pending prompt is gone");
}

#[test]
fn snapshot_keeps_client_local_prompts() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        optimistic("pending"),
        optimistic("failed"),
        SessionInput::PromptFailed {
            client_prompt_id: "failed".into(),
            message: "offline".into(),
        },
    ]);
    let events = vec![prompt(1, "u1", "q"), reply(2, "a1", "r")];
    core.apply(&[SessionInput::SnapshotLoaded {
        response: snapshot_response(&events, json!({})),
    }]);
    // The snapshot's turn first, then both client-local prompts.
    assert_eq!(
        core.turn_ids(),
        ["turn-u1", "pending-pending", "pending-failed"]
    );
    let status_of = |turn: &str| match &core.turn(turn).expect("turn").entries[0].kind {
        EntryKind::UserMessage(user) => (user.status, user.error.clone()),
        other => panic!("expected a user message, got {other:?}"),
    };
    assert_eq!(status_of("pending-pending").0, PromptStatus::Pending);
    assert_eq!(
        status_of("pending-failed"),
        (PromptStatus::Failed, Some("offline".into()))
    );
}

#[test]
fn reload_keeps_turn_and_entry_ids() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        optimistic("c1"),
        state("running", "r1"),
        live(json!({
            "sessionUpdate": "user_message_chunk", "messageId": "m1",
            "content": { "type": "text", "text": "hi" },
            "_meta": { "querymt": { "client_prompt_id": "c1", "runId": "r1" } }
        })),
        live(json!({
            "sessionUpdate": "agent_message_chunk", "messageId": "a1",
            "content": { "type": "text", "text": "ok" },
            "_meta": { "querymt": { "runId": "r1" } }
        })),
        idle("r1", "end_turn"),
    ]);
    let ids = core.turn_ids();
    let before = core.turns(&ids);
    assert_eq!(ids, ["run-r1"]);

    let events = vec![
        event(
            1,
            AgentEventKind::RunStarted {
                run_id: "r1".into(),
                origin: "interactive".into(),
            },
        ),
        prompt(2, "m1", "hi"),
        reply(3, "a1", "ok"),
        event(
            4,
            AgentEventKind::RunCompleted {
                run_id: "r1".into(),
                outcome: "completed".into(),
                stop_type: None,
                reason: None,
            },
        ),
    ];
    let load = SessionInput::SnapshotLoaded {
        response: snapshot_response(&events, json!({})),
    };
    // The live inputs above carry no times; the load brings them.
    let report = core.apply(std::slice::from_ref(&load));
    assert_eq!(report.updated, ids);
    assert_eq!(core.turn_ids(), ids);
    let after = core.turns(&ids);
    for (old, new) in before.iter().zip(&after) {
        let old_ids: Vec<_> = old.entries.iter().map(|e| &e.id).collect();
        let new_ids: Vec<_> = new.entries.iter().map(|e| &e.id).collect();
        assert_eq!(old_ids, new_ids);
        // Same content: the client's cached revisions stay valid.
        assert_eq!(old.revision, new.revision);
        for (old, new) in old.entries.iter().zip(&new.entries) {
            assert_eq!((old.revision, &old.kind), (new.revision, &new.kind));
        }
    }
    let report = core.apply(&[load]);
    assert!(
        report.added.is_empty() && report.updated.is_empty() && report.removed.is_empty(),
        "no turn whose content is unchanged is reported: {report:?}"
    );
}

#[test]
fn same_id_on_different_entity_types() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        assistant("x", Some("r1")),
        live(json!({
            "sessionUpdate": "agent_thought_chunk", "messageId": "x",
            "content": { "type": "text", "text": "hm" },
            "_meta": { "querymt": { "runId": "r1", "reasoning_part_id": "p0" } }
        })),
    ]);
    let entries = core.turn("run-r1").expect("turn").entries;
    assert_eq!(entries.len(), 2);
    let ids: Vec<_> = entries.iter().map(|e| e.id.as_str()).collect();
    assert!(ids.contains(&"assistant-x"), "{ids:?}");
    assert!(ids.contains(&"reasoning-x-p0"), "{ids:?}");
}

// ── Run state ──────────────────────────────────────────────────────────────

#[test]
fn state_update_starts_and_ends_a_run() {
    let mut core = SessionCore::new("s1");
    core.apply(&[state("running", "r1")]);
    assert_eq!(core.header().run_state, RunState::Thinking);
    assert_eq!(core.header().active_run_id.as_deref(), Some("r1"));

    core.apply(&[idle("r1", "end_turn")]);
    assert_eq!(core.header().run_state, RunState::Idle);
    assert_eq!(core.header().active_run_id, None);
    assert_eq!(core.header().last_stop_reason.as_deref(), Some("end_turn"));

    core.apply(&[state("running", "r2"), idle("r2", "cancelled")]);
    assert_eq!(core.header().run_state, RunState::Cancelled);
}

#[test]
fn run_started_elsewhere_is_shown() {
    let mut core = SessionCore::new("s1");
    // Nothing was prompted from this client.
    core.apply(&[state("running", "scheduled-1")]);
    assert_ne!(core.header().run_state, RunState::Idle);
    assert_eq!(core.header().active_run_id.as_deref(), Some("scheduled-1"));
}

#[test]
fn waiting_for_the_user() {
    let mut core = SessionCore::new("s1");
    core.apply(&[state("running", "r1"), state("requires_action", "r1")]);
    assert_eq!(core.header().run_state, RunState::WaitingForUser);
    // A session update does not leave the wait; the agent's `running` does.
    core.apply(&[assistant("a1", Some("r1"))]);
    assert_eq!(core.header().run_state, RunState::WaitingForUser);
    core.apply(&[state("running", "r1")]);
    assert_ne!(core.header().run_state, RunState::WaitingForUser);
    assert_ne!(core.header().run_state, RunState::Idle);
}

#[test]
fn session_updates_only_refine_an_active_run() {
    let mut core = SessionCore::new("s1");
    core.apply(&[state("running", "r1"), idle("r1", "end_turn")]);
    // Late output after the run ended must not make the session busy.
    core.apply(&[assistant("a1", Some("r1"))]);
    assert_eq!(core.header().run_state, RunState::Idle);

    core.apply(&[state("running", "r2"), assistant("a2", Some("r2"))]);
    assert_eq!(core.header().run_state, RunState::Streaming);
}

#[test]
fn state_updates_take_the_decision_from_prompt_outcomes_and_runtime() {
    let mut core = SessionCore::new("s1");
    core.apply(&[state("running", "r1")]);
    core.apply(&[SessionInput::PromptCompleted {
        client_prompt_id: None,
        message_id: None,
        stop_reason: StopReason::EndTurn,
        at_ms: 1,
    }]);
    assert_ne!(
        core.header().run_state,
        RunState::Idle,
        "the response does not end a run the agent still reports"
    );
    core.apply(&[runtime("idle")]);
    assert_ne!(core.header().run_state, RunState::Idle);
    assert_eq!(core.header().active_run_id.as_deref(), Some("r1"));
}

fn completed_without_message(client_prompt_id: &str) -> SessionInput {
    SessionInput::PromptCompleted {
        client_prompt_id: Some(client_prompt_id.into()),
        message_id: None,
        stop_reason: StopReason::EndTurn,
        at_ms: 9,
    }
}

fn prompt_status(core: &SessionCore, turn: &str) -> PromptStatus {
    match &core.turn(turn).expect("turn").entries[0].kind {
        EntryKind::UserMessage(user) => user.status,
        other => panic!("expected a user message, got {other:?}"),
    }
}

/// A native command (`/worktree ...`) answers without a run: no echo, no
/// state update, no message id. The response alone settles the prompt.
#[test]
fn prompt_answered_without_a_run_settles_after_earlier_runs() {
    let mut core = SessionCore::new("s1");
    // An earlier turn made the agent's state updates authoritative.
    core.apply(&[state("running", "r1"), idle("r1", "end_turn")]);
    core.apply(&[optimistic("c1")]);
    assert_eq!(core.header().run_state, RunState::Submitting);

    core.apply(&[
        live(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "{\"session_id\":\"child\"}" }
        })),
        completed_without_message("c1"),
    ]);

    assert_eq!(core.header().run_state, RunState::Idle);
    assert_eq!(prompt_status(&core, "pending-c1"), PromptStatus::Sent);
}

#[test]
fn prompt_answered_without_a_run_settles_in_a_fresh_session() {
    let mut core = SessionCore::new("s1");
    core.apply(&[optimistic("c1"), completed_without_message("c1")]);
    assert_eq!(core.header().run_state, RunState::Idle);
    assert_eq!(prompt_status(&core, "pending-c1"), PromptStatus::Sent);
}

/// The response of an echoed prompt does not end the submission of a newer
/// prompt the agent has not started yet.
#[test]
fn echoed_prompt_response_leaves_a_newer_submission_open() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        optimistic("c1"),
        state("running", "r1"),
        live(json!({
            "sessionUpdate": "user_message_chunk", "messageId": "m1",
            "content": { "type": "text", "text": "hi" },
            "_meta": { "querymt": { "client_prompt_id": "c1", "runId": "r1" } }
        })),
        idle("r1", "end_turn"),
        optimistic("c2"),
        completed_without_message("c1"),
    ]);
    assert_eq!(
        core.header().run_state,
        RunState::Submitting,
        "turns: {:?}",
        core.turn_ids()
    );
    assert_eq!(prompt_status(&core, "pending-c2"), PromptStatus::Pending);
}

/// A prompt settled without a run is not in the agent's history: a reload
/// drops it, while unsent prompts stay.
#[test]
fn reload_drops_prompts_settled_without_a_run() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        optimistic("native"),
        completed_without_message("native"),
        optimistic("pending"),
    ]);
    let events = vec![prompt(1, "u1", "q"), reply(2, "a1", "r")];
    core.apply(&[SessionInput::SnapshotLoaded {
        response: snapshot_response(&events, json!({})),
    }]);
    assert_eq!(core.turn_ids(), ["turn-u1", "pending-pending"]);
}

#[test]
fn busy_runtime_observation_is_an_active_run() {
    for phase in [
        "starting",
        "model",
        "tools",
        "waiting",
        "closing",
        "cancel_requested",
    ] {
        let mut core = SessionCore::new("s1");
        core.apply(&[runtime(phase)]);
        assert_ne!(
            core.header().run_state,
            RunState::Idle,
            "phase {phase} is an active run"
        );
    }
}

#[test]
fn a_state_update_for_another_session_or_without_a_run_is_not_applied() {
    let mut core = SessionCore::new("s1");
    let report = core.apply(&[
        SessionInput::StateUpdate {
            notification: json!({ "sessionId": "other", "state": "running", "runId": "r9" }),
            at_ms: 0,
        },
        SessionInput::StateUpdate {
            notification: json!({ "sessionId": "s1", "state": "running" }),
            at_ms: 0,
        },
    ]);
    assert_eq!(report.ignored, 1);
    assert_eq!(report.errors.len(), 1, "{report:?}");
    assert_eq!(core.header().run_state, RunState::Idle);
}

#[test]
fn echo_of_a_failed_prompt_replaces_it() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        optimistic("c1"),
        SessionInput::PromptFailed {
            client_prompt_id: "c1".into(),
            message: "timeout".into(),
        },
        state("running", "r1"),
        live(json!({
            "sessionUpdate": "user_message_chunk", "messageId": "m1",
            "content": { "type": "text", "text": "hi" },
            "_meta": { "querymt": { "client_prompt_id": "c1", "runId": "r1" } }
        })),
    ]);
    assert_eq!(
        core.turn_ids(),
        ["run-r1"],
        "no failed prompt is left behind"
    );
    let turn = core.turn("run-r1").expect("turn");
    let EntryKind::UserMessage(user) = &turn.entries[0].kind else {
        panic!("expected a user message");
    };
    assert_eq!(user.status, PromptStatus::Sent);
    assert_eq!(user.blocks.len(), 1);
}

/// A prompt the agent echoed, then failed (the provider refused it): the
/// echo replaced the pending prompt without the client's id, and the failure
/// gives it back, so the client can find what it sent.
#[test]
fn a_prompt_failed_after_its_echo_carries_its_id_again() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        optimistic("c1"),
        state("running", "r1"),
        live(json!({
            "sessionUpdate": "user_message_chunk", "messageId": "m1",
            "content": { "type": "text", "text": "hi" },
            "_meta": { "querymt": { "client_prompt_id": "c1", "runId": "r1" } }
        })),
    ]);
    let user = |core: &SessionCore| match &core.turn("run-r1").expect("turn").entries[0].kind {
        EntryKind::UserMessage(user) => user.clone(),
        other => panic!("expected a user message, got {other:?}"),
    };
    assert_eq!(user(&core).client_prompt_id, None, "the echo carries none");
    core.apply(&[SessionInput::PromptFailed {
        client_prompt_id: "c1".into(),
        message: "rate limited".into(),
    }]);
    let failed = user(&core);
    assert_eq!(failed.status, PromptStatus::Failed);
    assert_eq!(failed.error.as_deref(), Some("rate limited"));
    assert_eq!(failed.client_prompt_id.as_deref(), Some("c1"));
    assert_eq!(core.turn_ids(), ["run-r1"], "still the one echoed prompt");
}

#[test]
fn idle_of_an_older_run_does_not_end_the_current_one() {
    let mut core = SessionCore::new("s1");
    core.apply(&[state("running", "r2")]);
    let report = core.apply(&[idle("r1", "end_turn")]);
    assert_eq!(report.ignored, 1);
    assert_eq!(core.header().active_run_id.as_deref(), Some("r2"));
    assert_ne!(core.header().run_state, RunState::Idle);
    core.apply(&[idle("r2", "end_turn")]);
    assert_eq!(core.header().active_run_id, None);
    assert_eq!(core.header().run_state, RunState::Idle);
}

// ── Command replies ────────────────────────────────────────────────────────

fn command_reply(prompt_id: Option<&str>, run: Option<&str>) -> SessionInput {
    let mut querymt = json!({ "slashCommand": {
        "name": "worktree", "arguments": "list", "source": "builtin", "effect": "action"
    } });
    if let Some(id) = prompt_id {
        querymt["slashCommand"]["clientPromptId"] = json!(id);
    }
    if let Some(run) = run {
        querymt["runId"] = json!(run);
    }
    live(json!({
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": "[]" },
        "_meta": { "querymt": querymt }
    }))
}

fn compaction_with(
    id: &str,
    status: &str,
    prompt_id: Option<&str>,
    run: Option<&str>,
) -> SessionInput {
    let mut update = json!({
        "sessionUpdate": "compaction_update", "compactionId": id, "status": status
    });
    let mut querymt = json!({});
    if let Some(prompt_id) = prompt_id {
        querymt["slashCommand"] = json!({
            "name": "compact", "arguments": "", "source": "builtin", "effect": "action",
            "clientPromptId": prompt_id
        });
    }
    if let Some(run) = run {
        querymt["runId"] = json!(run);
    }
    if querymt != json!({}) {
        update["_meta"] = json!({ "querymt": querymt });
    }
    live(update)
}

fn kinds(core: &SessionCore) -> Vec<String> {
    core.turn_ids()
        .iter()
        .flat_map(|id| core.turn(id).expect("turn").entries)
        .map(|entry| match entry.kind {
            EntryKind::UserMessage(user) => format!("user:{:?}", user.status),
            EntryKind::CommandReply(_) => "command_reply".into(),
            EntryKind::Compaction(_) => "compaction".into(),
            EntryKind::AssistantMessage(_) => "assistant".into(),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn command_reply_outside_a_run_starts_a_turn() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        user("m1", Some("r1")),
        assistant("a1", Some("r1")),
        user("m2", Some("r2")),
        assistant("a2", Some("r2")),
        command_reply(None, None),
    ]);
    let ids = core.turn_ids();
    assert_eq!(ids.len(), 3, "turns: {ids:?}");
    let last = core.turn(&ids[2]).expect("turn");
    assert_eq!(last.entries.len(), 1);
    assert!(matches!(last.entries[0].kind, EntryKind::CommandReply(_)));
}

#[test]
fn command_reply_during_a_run_joins_the_running_turn() {
    let mut core = SessionCore::new("s1");
    core.apply(&[state("running", "r1"), command_reply(None, None)]);
    assert_eq!(core.turn_ids(), ["run-r1"]);
    let turn = core.turn("run-r1").expect("turn");
    assert!(matches!(turn.entries[0].kind, EntryKind::CommandReply(_)));
}

#[test]
fn command_reply_replaces_the_pending_prompt() {
    let mut core = SessionCore::new("s1");
    core.apply(&[optimistic("c1"), command_reply(Some("c1"), None)]);
    assert_eq!(kinds(&core), ["command_reply"]);
    assert!(core.turn("pending-c1").is_none());
}

#[test]
fn manual_compaction_replaces_the_pending_prompt() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        optimistic("c1"),
        compaction_with("k1", "in_progress", Some("c1"), None),
    ]);
    assert_eq!(kinds(&core), ["compaction"]);
    assert!(core.turn("pending-c1").is_none());
}

#[test]
fn compaction_that_receives_its_record_later_replaces_the_pending_prompt() {
    let mut core = SessionCore::new("s1");
    core.apply(&[
        optimistic("c1"),
        live(json!({
            "sessionUpdate": "compaction_summary_chunk", "compactionId": "k1",
            "content": { "type": "text", "text": "summary" }
        })),
    ]);
    assert_eq!(kinds(&core), ["compaction", "user:Pending"]);
    core.apply(&[compaction_with("k1", "completed", Some("c1"), None)]);
    assert_eq!(kinds(&core), ["compaction"]);
}

#[test]
fn run_state_returns_to_idle_after_a_command_answered_without_a_run() {
    let mut core = SessionCore::new("s1");
    core.apply(&[state("running", "r1"), idle("r1", "end_turn")]);
    core.apply(&[
        optimistic("c1"),
        command_reply(Some("c1"), None),
        completed_without_message("c1"),
    ]);
    assert_eq!(core.header().run_state, RunState::Idle);
    assert_eq!(kinds(&core), ["command_reply"]);
}
