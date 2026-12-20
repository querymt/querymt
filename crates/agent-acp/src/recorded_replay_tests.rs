//! The recorded-journal guard for the ACP event projection (design D11).
//!
//! `tests/fixtures/replay/journal.json` is a scripted session's journal: the
//! envelopes of every event kind the translator in `acp/shared.rs` matches,
//! with fixed ids, sequence numbers and timestamps. `updates.json` next to it
//! is what the projection made of that journal when the fixture was recorded:
//!
//! - `live`: per event, the state update and the notifications a connection
//!   that negotiated every preview capability forwards;
//! - `replay`: the `session/update`s of a history replay of the parent
//!   session;
//! - `replay_events`: the stateless projection of each event on its own.
//!
//! `recorded_session_replays_to_the_same_updates` replays the stored journal
//! and compares with the stored updates, so moving the projection to another
//! package cannot change what a client receives. Both files come from the
//! `#[ignore]`d `record_the_replay_fixture`; run it only when the projection
//! is meant to change:
//!
//! ```text
//! cargo t-kernel --run-ignored only -E 'test(/record_the_replay_fixture/)'
//! ```

use crate::shared::{
    AcpLiveEventTranslator, AcpSessionUpdateCapabilities, replay_agent_events_materialized,
    translate_replay_event_to_updates,
};
use querymt_agent_core::events::{
    AgentEvent, AgentEventKind, Durability, DurableEvent, EphemeralEvent, EventEnvelope,
    EventOrigin, classify_durability,
};
use querymt_agent_kernel::session::domain::{Delegation, DelegationStatus};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use time::OffsetDateTime;

const PARENT: &str = "s-1";
const BASE_TIME: i64 = 1_700_000_000;

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/replay")
}

/// Every preview capability, as querymt-gpui negotiates them.
fn capabilities() -> AcpSessionUpdateCapabilities {
    AcpSessionUpdateCapabilities {
        plan_operations: true,
        notices: true,
        compaction: true,
        cursors: true,
        subagents: true,
    }
}

/// An event kind from its wire form.
fn kind(tag: &str, data: Value) -> AgentEventKind {
    let mut wire = json!({"type": tag});
    wire["data"] = data;
    serde_json::from_value(wire).unwrap_or_else(|error| panic!("{tag} does not decode: {error}"))
}

fn unit(tag: &str) -> AgentEventKind {
    serde_json::from_value(json!({"type": tag}))
        .unwrap_or_else(|error| panic!("{tag} does not decode: {error}"))
}

fn delegation(public_id: &str, objective: &str) -> Delegation {
    Delegation {
        isolation: Default::default(),
        id: 0,
        public_id: public_id.into(),
        session_id: 0,
        task_id: None,
        target_agent_id: "coder".into(),
        objective: objective.into(),
        objective_hash: querymt_agent_core::hash::RapidHash::default(),
        context: None,
        constraints: None,
        expected_output: None,
        verification_spec: None,
        planning_summary: None,
        status: DelegationStatus::Requested,
        retry_count: 0,
        created_at: OffsetDateTime::UNIX_EPOCH,
        completed_at: None,
    }
}

fn fork(child: &str, delegation_id: &str) -> AgentEventKind {
    kind(
        "session_forked",
        json!({
            "parent_session_id": PARENT,
            "child_session_id": child,
            "target_agent_id": "coder",
            "origin": "delegation",
            "fork_point_type": "progress_entry",
            "fork_point_ref": delegation_id,
            "instructions": null,
            "selected_model_id": "provider/model-a",
        }),
    )
}

fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

/// The scripted session: one parent session that runs a prompt, a tool, a
/// compaction, steering and queued input, permission and elicitation waits,
/// two delegations (one fails, one is cancelled) and a configuration change,
/// plus one event of every other kind the translator matches.
fn script() -> Vec<(&'static str, AgentEventKind)> {
    use querymt_agent_core::accounting::samples::{sample_settlement, sample_start};
    let mut start = sample_start();
    start.attempt.attempt_id = "attempt-1".into();
    start.attempt.session_id = PARENT.into();
    start.attempt.cycle_id = "cycle-1".into();
    let mut settlement = sample_settlement();
    settlement.attempt = start.attempt.clone();

    vec![
        (
            PARENT,
            kind(
                "provider_changed",
                json!({
                    "provider": "provider",
                    "model": "model-a",
                    "config_id": 1,
                    "context_limit": 200000,
                }),
            ),
        ),
        (
            PARENT,
            kind("session_mode_changed", json!({"mode": "plan"})),
        ),
        (
            PARENT,
            kind(
                "session_config_changed",
                json!({"mode": "build", "reasoning_effort": "high"}),
            ),
        ),
        (
            PARENT,
            kind(
                "session_metadata_updated",
                json!({"title": "Recorded session", "updated_at": "2024-01-02T03:04:05Z"}),
            ),
        ),
        (
            PARENT,
            kind(
                "slash_commands_changed",
                json!({"commands": [{"name": "compact", "description": "Compact the context"}]}),
            ),
        ),
        (
            PARENT,
            kind(
                "skill_problems_changed",
                json!({"problems": [{
                    "path": "/skills/broken/SKILL.md",
                    "source": "/skills",
                    "kind": "invalid_definition",
                    "message": "missing name",
                }]}),
            ),
        ),
        (PARENT, unit("tools_changed")),
        (
            PARENT,
            kind(
                "runtime_changed",
                json!({"runtime": {
                    "phase": "idle",
                    "active_run_id": null,
                    "steerable": false,
                    "pending_steering_count": 0,
                    "queued_input_count": 0,
                    "run_started_at_ms": null,
                    "observation": {"availability": "live", "epoch": "epoch-1", "revision": 1},
                    "delegation_activity": [],
                }}),
            ),
        ),
        (
            PARENT,
            kind("delegate_models_changed", json!({"revision": 3})),
        ),
        (
            PARENT,
            kind(
                "mcp_server_auth_required",
                json!({
                    "server_name": "docs",
                    "provider_id": "docs-oauth",
                    "error": "token expired",
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "prompt_received",
                json!({"content": "fix the build", "message_id": "user-1"}),
            ),
        ),
        (
            PARENT,
            kind(
                "user_prompt_block",
                json!({
                    "message_id": "user-2",
                    "client_prompt_id": "client-1",
                    "block": text("and run the tests"),
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "prompt_received",
                json!({"content": "and run the tests", "message_id": "user-2"}),
            ),
        ),
        (
            PARENT,
            kind("run_started", json!({"run_id": "run-1", "origin": "user"})),
        ),
        (
            PARENT,
            kind(
                "input_queued",
                json!({
                    "input_id": "input-1",
                    "position": 1,
                    "blocks": [text("then lint")],
                    "accepted_at_ms": 1_700_000_001_000u64,
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "steering_accepted",
                json!({
                    "run_id": "run-1",
                    "input_id": "steer-1",
                    "position": 1,
                    "blocks": [text("use cargo check")],
                    "accepted_at_ms": 1_700_000_002_000u64,
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "steering_applied",
                json!({
                    "run_id": "run-1",
                    "input_id": "steer-1",
                    "boundary": "tool_result",
                    "latency_ms": 40,
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "steering_accepted",
                json!({
                    "run_id": "run-1",
                    "input_id": "steer-2",
                    "position": 1,
                    "blocks": [text("never mind")],
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "steering_discarded",
                json!({
                    "run_id": "run-1",
                    "input_id": "steer-2",
                    "reason": "run_ended",
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "input_queued",
                json!({
                    "input_id": "input-2",
                    "position": 2,
                    "blocks": [text("drop me")],
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "queued_input_discarded",
                json!({
                    "input_id": "input-2",
                    "reason": "cleared",
                }),
            ),
        ),
        (PARENT, AgentEventKind::LlmAttemptStarted { start }),
        (
            PARENT,
            kind("llm_request_start", json!({"message_count": 2})),
        ),
        (
            PARENT,
            kind(
                "assistant_content_delta",
                json!({"content": "Looking at ", "message_id": "asst-1"}),
            ),
        ),
        (
            PARENT,
            kind(
                "assistant_content_delta",
                json!({"content": "the build.", "message_id": "asst-1"}),
            ),
        ),
        (
            PARENT,
            kind(
                "assistant_message_stored",
                json!({"content": "Looking at the build.", "message_id": "asst-1"}),
            ),
        ),
        (PARENT, AgentEventKind::LlmAttemptSettled { settlement }),
        (
            PARENT,
            kind(
                "llm_request_end",
                json!({
                    "usage": null,
                    "tool_calls": 2,
                    "finish_reason": null,
                    "cost_usd": null,
                    "cumulative_cost_usd": 0.01,
                    "context_tokens": 4200,
                    "metrics": {"steps": 1, "turns": 1},
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "tool_call_start",
                json!({
                    "tool_call_id": "call-todo",
                    "tool_name": "todowrite",
                    "arguments": json!({"todos": [
                        {"content": "fix the build", "status": "in_progress", "priority": "high"},
                        {"content": "run the tests", "status": "pending", "priority": "medium"},
                    ]}).to_string(),
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "tool_call_end",
                json!({
                    "tool_call_id": "call-todo",
                    "tool_name": "todowrite",
                    "is_error": false,
                    "result": "ok",
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "tool_call_start",
                json!({
                    "tool_call_id": "call-shell",
                    "tool_name": "shell",
                    "arguments": json!({"command": "cargo check"}).to_string(),
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "tool_call_progress",
                json!({
                    "tool_call_id": "call-shell",
                    "tool_name": "shell",
                    "progress": 1.0,
                    "total": 2.0,
                    "message": "compiling",
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "permission_requested",
                json!({
                    "permission_id": "perm-1",
                    "task_id": null,
                    "tool_name": "shell",
                    "reason": "run a command",
                    "tool_call_id": "call-shell",
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "permission_granted",
                json!({"permission_id": "perm-1", "granted": true}),
            ),
        ),
        (
            PARENT,
            kind(
                "tool_call_end",
                json!({
                    "tool_call_id": "call-shell",
                    "tool_name": "shell",
                    "is_error": false,
                    "result": "Finished dev",
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "elicitation_requested",
                json!({
                    "elicitation_id": "elicit-1",
                    "session_id": PARENT,
                    "message": "Which target?",
                    "requested_schema": {"type": "object", "properties": {"target": {"type": "string"}}},
                    "source": "mcp:docs",
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "elicitation_resolved",
                json!({
                    "elicitation_id": "elicit-1",
                    "session_id": PARENT,
                    "outcome": "accepted",
                    "selection": ["debug"],
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "todo_plan_restored",
                json!({"entries": [
                    {"content": "fix the build", "priority": "high", "status": "completed"},
                    {"content": "run the tests", "priority": "medium", "status": "in_progress"},
                ]}),
            ),
        ),
        (
            PARENT,
            kind(
                "hook_notice",
                json!({"event_name": "post_tool", "message": "formatted 2 files", "is_error": false}),
            ),
        ),
        (
            PARENT,
            kind(
                "output_limit_recovery",
                json!({
                    "turn": 1,
                    "attempt": 1,
                    "action": "escalate",
                    "from_max_tokens": 8192,
                    "to_max_tokens": 64000,
                    "thinking_only": false,
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "compaction_start",
                json!({"token_estimate": 150000, "compaction_id": "compaction-1"}),
            ),
        ),
        (
            PARENT,
            kind(
                "compaction_summary_chunk",
                json!({"compaction_id": "compaction-1", "content": "The build was fixed."}),
            ),
        ),
        (
            PARENT,
            kind(
                "compaction_end",
                json!({
                    "summary": "The build was fixed.",
                    "summary_len": 20,
                    "compaction_id": "compaction-1",
                    "context_tokens": 900,
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "compaction_start",
                json!({"token_estimate": 160000, "compaction_id": "compaction-2"}),
            ),
        ),
        (
            PARENT,
            kind(
                "compaction_failed",
                json!({"compaction_id": "compaction-2", "reason": "provider error", "cancelled": false}),
            ),
        ),
        // First delegation: forked, runs, fails.
        (
            PARENT,
            kind(
                "tool_call_start",
                json!({
                    "tool_call_id": "call-delegate-1",
                    "tool_name": "delegate",
                    "arguments": json!({"target_agent_id": "coder", "objective": "fix the lint"}).to_string(),
                }),
            ),
        ),
        (
            PARENT,
            AgentEventKind::DelegationRequested {
                delegation: delegation("delegation-1", "fix the lint"),
                batch_id: None,
                tool_call_id: Some("call-delegate-1".into()),
                cycle_id: None,
                handoff_from: None,
            },
        ),
        (
            PARENT,
            kind(
                "delegation_stage_changed",
                json!({
                    "delegation_id": "delegation-1",
                    "stage": "queued",
                    "source_epoch": "workflow-1",
                }),
            ),
        ),
        (PARENT, fork("c-1", "delegation-1")),
        (
            "c-1",
            kind(
                "assistant_content_delta",
                json!({"content": "working on it", "message_id": "child-msg-1"}),
            ),
        ),
        (
            PARENT,
            kind(
                "delegation_failed",
                json!({"delegation_id": "delegation-1", "error": "lint still fails"}),
            ),
        ),
        // Second delegation: forked, cancelled.
        (
            PARENT,
            kind(
                "tool_call_start",
                json!({
                    "tool_call_id": "call-delegate-2",
                    "tool_name": "delegate",
                    "arguments": json!({"target_agent_id": "coder", "objective": "update the docs"}).to_string(),
                }),
            ),
        ),
        (
            PARENT,
            AgentEventKind::DelegationRequested {
                delegation: delegation("delegation-2", "update the docs"),
                batch_id: None,
                tool_call_id: Some("call-delegate-2".into()),
                cycle_id: None,
                handoff_from: None,
            },
        ),
        (PARENT, fork("c-2", "delegation-2")),
        (
            PARENT,
            kind(
                "delegation_cancelled",
                json!({"delegation_id": "delegation-2", "reason": "not needed"}),
            ),
        ),
        // Third delegation: forked, completes.
        (
            PARENT,
            AgentEventKind::DelegationRequested {
                delegation: delegation("delegation-3", "review the change"),
                batch_id: None,
                tool_call_id: None,
                cycle_id: None,
                handoff_from: None,
            },
        ),
        (PARENT, fork("c-3", "delegation-3")),
        (
            PARENT,
            kind(
                "delegation_completed",
                json!({"delegation_id": "delegation-3", "result": "looks good"}),
            ),
        ),
        // Kinds the stateless replay projection maps.
        (
            PARENT,
            kind(
                "assistant_thinking_delta",
                json!({"content": "weighing options", "message_id": "asst-2", "part_id": "rs_1:summary:0"}),
            ),
        ),
        (
            PARENT,
            kind(
                "slash_command_reply",
                json!({
                    "slash_command": {
                        "name": "status",
                        "arguments": "",
                        "source": "builtin",
                        "effect": "action",
                    },
                    "text": "all good",
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "worktree_command_output",
                json!({"text": "created worktree", "code": "worktree_created"}),
            ),
        ),
        (
            PARENT,
            kind(
                "worktree_command_completed",
                json!({
                    "id": "wt-cmd-1",
                    "command": "new",
                    "code": "worktree_created",
                    "text": "worktree ready",
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "worktree_ownership_transferred",
                json!({
                    "workspace_id": "ws-1",
                    "successor_session_id": "s-2",
                    "summary_seeded": true,
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "worktree_archived",
                json!({"workspace_id": "ws-1", "by_session_id": PARENT}),
            ),
        ),
        (
            PARENT,
            kind(
                "middleware_stopped",
                json!({
                    "stop_type": "step_limit",
                    "reason": "step limit of 50 reached",
                    "metrics": {"steps": 50, "turns": 3},
                }),
            ),
        ),
        (
            PARENT,
            kind(
                "queued_input_started",
                json!({"input_id": "input-1", "run_id": "run-2"}),
            ),
        ),
        (
            PARENT,
            kind(
                "run_completed",
                json!({
                    "run_id": "run-1",
                    "outcome": "stopped",
                    "stop_type": "step_limit",
                    "reason": "step limit of 50 reached",
                }),
            ),
        ),
    ]
}

/// The script as stored journal envelopes: fixed event ids, sequence numbers
/// and timestamps; streamed-only kinds are ephemeral, as they are live.
fn journal() -> Vec<EventEnvelope> {
    script()
        .into_iter()
        .enumerate()
        .map(|(index, (session_id, kind))| {
            let seq = index as i64 + 1;
            match classify_durability(&kind) {
                Durability::Durable => EventEnvelope::Durable(DurableEvent {
                    event_id: format!("evt-{seq}"),
                    stream_seq: seq,
                    session_seq: seq,
                    session_id: session_id.to_owned(),
                    timestamp: BASE_TIME + seq,
                    origin: EventOrigin::Local,
                    source_node: None,
                    kind,
                }),
                Durability::Ephemeral => EventEnvelope::Ephemeral(EphemeralEvent {
                    session_id: session_id.to_owned(),
                    session_seq: seq,
                    timestamp: BASE_TIME + seq,
                    origin: EventOrigin::Local,
                    source_node: None,
                    kind,
                }),
            }
        })
        .collect()
}

fn to_value<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("a projection serializes")
}

/// What the projection makes of `journal`.
fn project(journal: &[EventEnvelope]) -> Value {
    let mut translator = AcpLiveEventTranslator::new();
    translator.set_capabilities(capabilities());
    let live: Vec<Value> = journal
        .iter()
        .map(|event| {
            let state = translator.translate_state_update(event);
            let notifications = translator.translate_notifications(event);
            json!({
                "seq": event.session_seq(),
                "kind": event.kind().tag(),
                "state": state.as_ref().map(to_value),
                "notifications": notifications,
            })
        })
        .collect();

    let parent_events: Vec<AgentEvent> = journal
        .iter()
        .filter(|event| event.session_id() == PARENT)
        .filter_map(|event| event.as_durable().cloned())
        .map(AgentEvent::from)
        .collect();
    let replay: Vec<Value> =
        replay_agent_events_materialized(PARENT, parent_events, &HashMap::new(), &capabilities())
            .iter()
            .map(to_value)
            .collect();

    let replay_events: Vec<Value> = journal
        .iter()
        .map(|event| {
            json!({
                "seq": event.session_seq(),
                "kind": event.kind().tag(),
                "updates": translate_replay_event_to_updates(event)
                    .iter()
                    .map(to_value)
                    .collect::<Vec<_>>(),
            })
        })
        .collect();

    json!({"live": live, "replay": replay, "replay_events": replay_events})
}

fn write_pretty(name: &str, value: &Value) {
    let path = fixture_dir().join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut text = serde_json::to_string_pretty(value).unwrap();
    text.push('\n');
    std::fs::write(path, text).unwrap();
}

fn read(name: &str) -> Value {
    let path = fixture_dir().join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Writes `journal.json` and `updates.json`. Run only when the projection is
/// meant to change; see the module doc.
#[test]
#[ignore = "writes tests/fixtures/replay; see the module doc"]
fn record_the_replay_fixture() {
    let journal = journal();
    write_pretty("journal.json", &to_value(&journal));
    write_pretty("updates.json", &project(&journal));
}

/// The kinds the script covers are the 42 the translator matches, plus the
/// ones the projection reads without a match of its own.
#[test]
fn the_replay_fixture_covers_the_kinds_the_translator_matches() {
    let journal: Vec<EventEnvelope> =
        serde_json::from_value(read("journal.json")).expect("the stored journal decodes");
    let covered: std::collections::BTreeSet<&str> =
        journal.iter().map(|event| event.kind().tag()).collect();
    // Cut at the first test module, not at the first `#[cfg(test)]`: a
    // test-only `use` sits above production code (`handle_rpc_message`).
    let matched = include_str!("shared.rs")
        .split("\n#[cfg(test)]\nmod ")
        .next()
        .expect("the production part of shared.rs")
        .split("AgentEventKind::")
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
        })
        .collect::<std::collections::BTreeSet<String>>();
    let covered_names: std::collections::BTreeSet<String> = covered
        .iter()
        .map(|tag| tag.split('_').map(capitalize).collect::<String>())
        .collect();
    let missing: Vec<&String> = matched
        .iter()
        .filter(|name| !covered_names.contains(*name))
        .collect();
    assert!(
        missing.is_empty(),
        "the translator matches kinds the fixture lacks: {missing:?}"
    );
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[test]
fn recorded_session_replays_to_the_same_updates() {
    let stored = read("journal.json");
    let journal: Vec<EventEnvelope> =
        serde_json::from_value(stored.clone()).expect("the stored journal decodes");
    // The journal encodes back to what was stored: nothing in it is dropped.
    assert_eq!(to_value(&journal), stored, "the stored journal round-trips");
    assert_eq!(
        project(&journal),
        read("updates.json"),
        "the projection of the recorded journal changed"
    );
}
