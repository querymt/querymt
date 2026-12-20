//! Delegated child sessions as ACP subagents: the `subagent_update` mapping,
//! its ordering against child traffic, and the delegate tool call's session
//! reference, for clients that advertise `subagents`.

use crate::shared::{AcpLiveEventTranslator, AcpSessionUpdateCapabilities};
use querymt_agent_core::delegation_update::DelegationStage;
use querymt_agent_core::events::{
    AgentEventKind, DurableEvent, EphemeralEvent, EventEnvelope, EventOrigin,
};
use querymt_agent_kernel::session::domain::{
    Delegation, DelegationStatus, ForkOrigin, ForkPointType,
};
use serde_json::{Value, json};
use time::OffsetDateTime;

const PARENT: &str = "parent-1";
const CHILD: &str = "c1";

fn subagents() -> AcpSessionUpdateCapabilities {
    AcpSessionUpdateCapabilities {
        subagents: true,
        ..Default::default()
    }
}

fn translator(capabilities: AcpSessionUpdateCapabilities) -> AcpLiveEventTranslator {
    let mut translator = AcpLiveEventTranslator::new();
    translator.set_capabilities(capabilities);
    translator
}

fn durable(session_id: &str, seq: i64, kind: AgentEventKind) -> EventEnvelope {
    EventEnvelope::Durable(DurableEvent {
        session_seq: 0,
        event_id: format!("evt-{seq}"),
        stream_seq: seq,
        timestamp: seq,
        session_id: session_id.to_owned(),
        origin: EventOrigin::Local,
        source_node: None,
        kind,
    })
}

fn delegation() -> Delegation {
    Delegation {
        isolation: Default::default(),
        id: 0,
        public_id: "delegation-1".into(),
        session_id: 0,
        task_id: None,
        target_agent_id: "coder".into(),
        objective: "fix the build".into(),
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

fn requested() -> EventEnvelope {
    durable(
        PARENT,
        1,
        AgentEventKind::DelegationRequested {
            delegation: delegation(),
            tool_call_id: Some("call-1".into()),
            batch_id: None,
            cycle_id: None,
            handoff_from: None,
        },
    )
}

fn forked(model: Option<&str>, node: Option<&str>) -> EventEnvelope {
    durable(
        PARENT,
        2,
        AgentEventKind::SessionForked {
            parent_session_id: PARENT.into(),
            child_session_id: CHILD.into(),
            target_agent_id: "coder".into(),
            origin: ForkOrigin::Delegation,
            fork_point_type: ForkPointType::ProgressEntry,
            fork_point_ref: "delegation-1".into(),
            instructions: None,
            selected_model_id: model.map(str::to_owned),
            selected_provider_node_id: node.map(str::to_owned),
        },
    )
}

fn stage(seq: i64, stage: Option<DelegationStage>) -> EventEnvelope {
    EventEnvelope::Ephemeral(EphemeralEvent {
        session_id: PARENT.into(),
        session_seq: seq,
        timestamp: 3,
        origin: EventOrigin::Local,
        source_node: None,
        kind: AgentEventKind::DelegationStageChanged {
            delegation_id: "delegation-1".into(),
            stage,
            source_epoch: "workflow-1".into(),
        },
    })
}

fn completed() -> EventEnvelope {
    durable(
        PARENT,
        5,
        AgentEventKind::DelegationCompleted {
            delegation_id: "delegation-1".into(),
            result: Some("done".into()),
        },
    )
}

fn failed() -> EventEnvelope {
    durable(
        PARENT,
        5,
        AgentEventKind::DelegationFailed {
            delegation_id: "delegation-1".into(),
            error: "boom".into(),
        },
    )
}

fn cancelled() -> EventEnvelope {
    durable(
        PARENT,
        5,
        AgentEventKind::DelegationCancelled {
            delegation_id: "delegation-1".into(),
            reason: None,
        },
    )
}

fn delegate_tool_end(is_error: bool) -> EventEnvelope {
    durable(
        PARENT,
        6,
        AgentEventKind::ToolCallEnd {
            tool_call_id: "call-1".into(),
            tool_name: "delegate".into(),
            is_error,
            result: "{}".into(),
            image_preview: None,
        },
    )
}

fn child_message() -> EventEnvelope {
    durable(
        CHILD,
        7,
        AgentEventKind::AssistantContentDelta {
            content: "hello from the child".into(),
            message_id: "child-msg-1".into(),
        },
    )
}

/// The addressed updates `event` produces, as `(session id, update JSON)`.
fn updates(translator: &mut AcpLiveEventTranslator, event: &EventEnvelope) -> Vec<(String, Value)> {
    translator
        .translate_event(event)
        .updates
        .into_iter()
        .map(|(session_id, update)| {
            (
                session_id,
                serde_json::to_value(update).expect("update serializes"),
            )
        })
        .collect()
}

fn kind(update: &Value) -> &str {
    update["sessionUpdate"].as_str().unwrap_or_default()
}

/// Runs the delegation up to its fork and returns the fork's updates.
fn fork_updates(translator: &mut AcpLiveEventTranslator) -> Vec<(String, Value)> {
    assert!(updates(translator, &requested()).is_empty());
    updates(translator, &forked(None, None))
}

fn subagent_update(updates: &[(String, Value)]) -> &Value {
    updates
        .iter()
        .map(|(_, update)| update)
        .find(|update| kind(update) == "subagent_update")
        .unwrap_or_else(|| panic!("no subagent_update in {updates:?}"))
}

#[test]
fn child_is_announced_before_its_events() {
    let mut translator = translator(subagents());
    let fork = fork_updates(&mut translator);

    let (session, announced) = &fork[0];
    assert_eq!(session, PARENT, "the announcement belongs to the parent");
    assert_eq!(kind(announced), "subagent_update");
    assert_eq!(announced["sessionId"], CHILD);
    assert_eq!(announced["title"], "coder");
    assert_eq!(announced["description"], "fix the build");

    let child = updates(&mut translator, &child_message());
    assert_eq!(child.len(), 1, "an announced child is not announced again");
    assert_eq!(child[0].0, CHILD);
    assert_eq!(kind(&child[0].1), "agent_message_chunk");
}

#[test]
fn child_is_announced_before_its_events_when_its_first_event_comes_first() {
    // A connection that learned of the delegation from a snapshot or a
    // recovery, not from the live fork event, never saw the fork.
    let mut live = translator(subagents());
    live.translate_event(&requested());
    let snapshot = live
        .translate_event(&forked(Some("gpt-5"), None))
        .delegation
        .expect("the fork projects a snapshot");

    let mut late = translator(subagents());
    late.restore_delegation_observations(&[snapshot]);
    let first = updates(&mut late, &child_message());

    let kinds: Vec<_> = first
        .iter()
        .map(|(session, update)| (session.as_str(), kind(update)))
        .collect();
    assert_eq!(
        kinds,
        [
            (PARENT, "subagent_update"),
            (PARENT, "tool_call_update"),
            (CHILD, "agent_message_chunk"),
        ],
        "the child's first event is preceded by its announcement"
    );
    assert_eq!(subagent_update(&first)["sessionId"], CHILD);

    let second = updates(&mut late, &child_message());
    assert_eq!(second.len(), 1, "announced once");
}

#[test]
fn client_without_the_subagents_capability() {
    let mut translator = translator(AcpSessionUpdateCapabilities::default());
    translator.translate_event(&requested());
    let fork = translator.translate_event(&forked(None, None));
    assert!(fork.updates.is_empty(), "no subagent_update: {fork:?}");
    assert!(
        fork.delegation.is_some(),
        "the delegation state is still projected"
    );

    // The delegate tool call and the child's events still arrive.
    let child = updates(&mut translator, &child_message());
    assert_eq!(child.len(), 1);
    assert_eq!(kind(&child[0].1), "agent_message_chunk");
    let end = updates(&mut translator, &delegate_tool_end(false));
    assert!(
        end.iter()
            .any(|(_, update)| kind(update) == "tool_call_update")
    );
    assert!(translator.translate_event(&completed()).updates.is_empty());
}

#[test]
fn tool_call_gains_a_session_reference() {
    let mut translator = translator(subagents());
    let fork = fork_updates(&mut translator);

    let kinds: Vec<_> = fork.iter().map(|(_, update)| kind(update)).collect();
    assert_eq!(kinds, ["subagent_update", "tool_call_update"]);
    let (session, reference) = &fork[1];
    assert_eq!(session, PARENT);
    assert_eq!(reference["toolCallId"], "call-1");
    assert_eq!(reference["content"][0]["type"], "session");
    assert_eq!(reference["content"][0]["sessionId"], CHILD);
}

#[test]
fn verification_is_reported_as_running_with_a_stage() {
    let mut translator = translator(subagents());
    fork_updates(&mut translator);

    let verifying = updates(
        &mut translator,
        &stage(10, Some(DelegationStage::Verifying)),
    );
    let update = subagent_update(&verifying);
    assert_eq!(update["sessionId"], CHILD);
    assert_eq!(update["state"]["state"], "running");
    assert_eq!(update["_meta"]["querymt"]["stage"], "verifying");
    assert!(update["capabilities"]["cancel"].is_object());

    // Leaving the stage clears it.
    let cleared = updates(&mut translator, &stage(11, None));
    let update = subagent_update(&cleared);
    assert!(
        update["_meta"]["querymt"].get("stage").is_none(),
        "{update}"
    );
}

#[test]
fn completion_reports_idle() {
    let mut translator = translator(subagents());
    fork_updates(&mut translator);

    let done = updates(&mut translator, &completed());
    assert_eq!(subagent_update(&done)["state"]["state"], "idle");

    let end = updates(&mut translator, &delegate_tool_end(false));
    let call = end
        .iter()
        .map(|(_, update)| update)
        .find(|update| kind(update) == "tool_call_update")
        .expect("the delegate tool call ends");
    assert_eq!(call["status"], "completed");
}

#[test]
fn failure_reports_idle_and_a_failed_tool_call() {
    let mut translator = translator(subagents());
    fork_updates(&mut translator);

    // The delegate tool call ends `completed` as soon as the delegation is
    // accepted; the delegation's failure arrives later.
    updates(&mut translator, &delegate_tool_end(false));

    let failure = updates(&mut translator, &failed());
    assert_eq!(subagent_update(&failure)["state"]["state"], "idle");
    let call = failure
        .iter()
        .map(|(_, update)| update)
        .find(|update| kind(update) == "tool_call_update")
        .expect("the failed delegation fails its tool call");
    assert_eq!(call["toolCallId"], "call-1");
    assert_eq!(call["status"], "failed");
    let order: Vec<_> = failure.iter().map(|(_, update)| kind(update)).collect();
    assert_eq!(order, ["subagent_update", "tool_call_update"]);
}

#[test]
fn cancellation_reports_idle_and_a_failed_tool_call() {
    let mut translator = translator(subagents());
    fork_updates(&mut translator);
    updates(&mut translator, &delegate_tool_end(false));

    let cancelled = updates(&mut translator, &cancelled());
    assert_eq!(subagent_update(&cancelled)["state"]["state"], "idle");
    let call = cancelled
        .iter()
        .map(|(_, update)| update)
        .find(|update| kind(update) == "tool_call_update")
        .expect("the cancelled delegation fails its tool call");
    assert_eq!(call["toolCallId"], "call-1");
    assert_eq!(call["status"], "failed");
}

#[test]
fn completion_leaves_the_tool_call_completed() {
    let mut translator = translator(subagents());
    fork_updates(&mut translator);
    updates(&mut translator, &delegate_tool_end(false));

    let done = updates(&mut translator, &completed());
    assert!(
        done.iter()
            .all(|(_, update)| kind(update) != "tool_call_update"),
        "a completed delegation does not touch its tool call: {done:?}"
    );
}

#[test]
fn failure_without_the_subagents_capability_leaves_the_tool_call_alone() {
    let mut translator = translator(AcpSessionUpdateCapabilities::default());
    updates(&mut translator, &requested());
    updates(&mut translator, &forked(None, None));
    assert!(updates(&mut translator, &failed()).is_empty());
}

#[test]
fn selected_model_is_reported_in_metadata() {
    let mut translator = translator(subagents());
    translator.translate_event(&requested());
    let fork = updates(&mut translator, &forked(Some("gpt-5"), Some("gpu-node")));

    let meta = &subagent_update(&fork)["_meta"]["querymt"];
    assert_eq!(meta["modelId"], "gpt-5");
    assert_eq!(meta["providerNodeId"], "gpu-node");
    assert_eq!(meta["delegationId"], "delegation-1");
    assert!(meta["requestedAt"].is_number() && meta["forkedAt"].is_number());
}

#[test]
fn cancel_capability_is_withdrawn_after_completion() {
    let mut translator = translator(subagents());
    let fork = fork_updates(&mut translator);
    assert!(
        subagent_update(&fork)["capabilities"]["cancel"].is_object(),
        "a running child can be cancelled"
    );

    let done = updates(&mut translator, &completed());
    let update = subagent_update(&done);
    assert_eq!(
        update["capabilities"],
        json!(null),
        "the final update clears the capability set: {update}"
    );
}

#[test]
fn clients_advertise_different_preview_capabilities_for_subagents() {
    // Two connections over the same events: only the one that advertised
    // `subagents` receives subagent variants, both get the child's traffic.
    let mut with = translator(subagents());
    let mut without = translator(AcpSessionUpdateCapabilities {
        cursors: true,
        ..Default::default()
    });
    for translator in [&mut with, &mut without] {
        translator.translate_event(&requested());
    }
    let fork = forked(Some("gpt-5"), None);
    let kinds = |translator: &mut AcpLiveEventTranslator, event: &EventEnvelope| {
        updates(translator, event)
            .iter()
            .map(|(_, update)| kind(update).to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kinds(&mut with, &fork),
        ["subagent_update", "tool_call_update"]
    );
    assert!(kinds(&mut without, &fork).is_empty());
    let message = child_message();
    assert_eq!(kinds(&mut with, &message), ["agent_message_chunk"]);
    assert_eq!(kinds(&mut without, &message), ["agent_message_chunk"]);
}

/// `_meta.querymt.delegation` of a tool call update, when it has one.
fn delegation_meta(update: &Value) -> Option<&Value> {
    update.get("_meta")?.get("querymt")?.get("delegation")
}

fn requested_without_a_tool_call() -> EventEnvelope {
    durable(
        PARENT,
        1,
        AgentEventKind::DelegationRequested {
            delegation: delegation(),
            tool_call_id: None,
            batch_id: None,
            cycle_id: None,
            handoff_from: None,
        },
    )
}

#[test]
fn queued_delegation_is_reported_on_its_tool_call() {
    let mut translator = translator(subagents());
    assert!(updates(&mut translator, &requested()).is_empty());

    let queued = updates(&mut translator, &stage(3, Some(DelegationStage::Queued)));

    assert_eq!(queued.len(), 1, "{queued:?}");
    let (session, update) = &queued[0];
    assert_eq!(session, PARENT);
    assert_eq!(kind(update), "tool_call_update");
    assert_eq!(update["toolCallId"], "call-1");
    assert_eq!(
        delegation_meta(update),
        Some(&json!({ "delegationId": "delegation-1", "stage": "queued" }))
    );
    // Only the stage: status and content of the tool call are untouched.
    for field in ["status", "content", "title", "kind", "rawOutput"] {
        assert!(update.get(field).is_none(), "{field} in {update}");
    }
}

#[test]
fn slot_acquired_is_reported_before_the_child_exists() {
    let mut translator = translator(subagents());
    updates(&mut translator, &requested());
    updates(&mut translator, &stage(3, Some(DelegationStage::Queued)));

    let executing = updates(&mut translator, &stage(4, Some(DelegationStage::Executing)));
    assert_eq!(executing.len(), 1, "{executing:?}");
    assert_eq!(executing[0].1["toolCallId"], "call-1");
    assert_eq!(
        delegation_meta(&executing[0].1),
        Some(&json!({ "delegationId": "delegation-1", "stage": "executing" }))
    );

    // The child's own announcement comes after, and stops the stage updates.
    let fork = updates(&mut translator, &forked(None, None));
    assert_eq!(kind(&fork[0].1), "subagent_update");
    assert!(
        fork.iter()
            .all(|(_, update)| delegation_meta(update).is_none()),
        "no stage once the child is announced: {fork:?}"
    );
}

#[test]
fn client_without_the_subagents_capability_gets_no_delegation_stage() {
    let mut translator = translator(AcpSessionUpdateCapabilities::default());
    let mut all = updates(&mut translator, &requested());
    all.extend(updates(
        &mut translator,
        &stage(3, Some(DelegationStage::Queued)),
    ));
    all.extend(updates(
        &mut translator,
        &stage(4, Some(DelegationStage::Executing)),
    ));
    all.extend(updates(&mut translator, &forked(None, None)));

    assert!(
        all.iter()
            .all(|(_, update)| delegation_meta(update).is_none()),
        "{all:?}"
    );
}

#[test]
fn repeated_stage_is_sent_once() {
    let mut translator = translator(subagents());
    updates(&mut translator, &requested());

    assert_eq!(
        updates(&mut translator, &stage(3, Some(DelegationStage::Queued))).len(),
        1
    );
    assert!(updates(&mut translator, &stage(4, Some(DelegationStage::Queued))).is_empty());
    assert_eq!(
        updates(&mut translator, &stage(5, Some(DelegationStage::Executing))).len(),
        1,
        "a changed stage is sent"
    );
}

/// The delegation stages, in order, that `updates` carry (`Value::Null` for
/// an ended delegation).
fn stages_of(updates: &[(String, Value)]) -> Vec<Value> {
    updates
        .iter()
        .filter_map(|(_, update)| delegation_meta(update))
        .map(|meta| meta["stage"].clone())
        .collect()
}

// agent-delegation / Delegation cancelled while queued clears its stage
#[test]
fn delegation_cancelled_while_queued_clears_its_stage() {
    let mut translator = translator(subagents());
    updates(&mut translator, &requested());
    updates(&mut translator, &stage(3, Some(DelegationStage::Queued)));

    let cancel_requested = updates(
        &mut translator,
        &stage(4, Some(DelegationStage::CancelRequested)),
    );
    assert_eq!(cancel_requested.len(), 1, "{cancel_requested:?}");
    let (session, update) = &cancel_requested[0];
    assert_eq!(session, PARENT);
    assert_eq!(kind(update), "tool_call_update");
    assert_eq!(update["toolCallId"], "call-1");
    assert_eq!(
        delegation_meta(update),
        Some(&json!({ "delegationId": "delegation-1", "stage": null }))
    );
    for field in ["status", "content", "title", "kind", "rawOutput"] {
        assert!(update.get(field).is_none(), "{field} in {update}");
    }

    // The cancellation itself and the workflow's end carry no stage.
    let mut later = updates(&mut translator, &cancelled());
    later.extend(updates(&mut translator, &stage(6, None)));
    assert!(stages_of(&later).is_empty(), "{later:?}");
}

// agent-delegation / Delegation that fails before its child clears its stage
#[test]
fn delegation_that_fails_before_its_child_clears_its_stage() {
    let mut translator = translator(subagents());
    updates(&mut translator, &requested());
    updates(&mut translator, &stage(3, Some(DelegationStage::Queued)));
    updates(&mut translator, &stage(4, Some(DelegationStage::Executing)));

    let failure = updates(&mut translator, &failed());
    assert_eq!(stages_of(&failure), [Value::Null], "{failure:?}");
    assert_eq!(failure[0].1["toolCallId"], "call-1");
    assert!(
        failure
            .iter()
            .all(|(_, update)| update.get("status").is_none()),
        "the tool call's status is untouched: {failure:?}"
    );

    let end = updates(&mut translator, &stage(6, None));
    assert!(stages_of(&end).is_empty(), "{end:?}");
}

#[test]
fn delegation_that_ends_without_a_reported_stage_sends_nothing() {
    let mut translator = translator(subagents());
    updates(&mut translator, &requested());
    let failure = updates(&mut translator, &failed());
    assert!(stages_of(&failure).is_empty(), "{failure:?}");
}

#[test]
fn delegation_without_a_tool_call_reports_no_stage() {
    let mut translator = translator(subagents());
    updates(&mut translator, &requested_without_a_tool_call());
    assert!(updates(&mut translator, &stage(3, Some(DelegationStage::Queued))).is_empty());
}

#[test]
fn child_announced_before_the_tool_call_id_is_known() {
    let mut translator = translator(subagents());
    // The delegation is requested without a tool call id and forks its child.
    updates(&mut translator, &requested_without_a_tool_call());
    let fork = updates(&mut translator, &forked(None, None));
    assert_eq!(
        fork.iter()
            .map(|(_, update)| kind(update))
            .collect::<Vec<_>>(),
        ["subagent_update"],
        "announced, but there is no tool call to reference yet"
    );

    // A later event of the same delegation carries the tool call id.
    let later = updates(&mut translator, &requested());
    let references: Vec<_> = later
        .iter()
        .filter(|(_, update)| {
            kind(update) == "tool_call_update" && update["content"][0]["type"] == "session"
        })
        .collect();
    assert_eq!(references.len(), 1, "{later:?}");
    assert_eq!(references[0].1["toolCallId"], "call-1");
    assert_eq!(references[0].1["content"][0]["sessionId"], CHILD);

    // Once per connection.
    let again = updates(&mut translator, &stage(6, Some(DelegationStage::Verifying)));
    assert!(
        again
            .iter()
            .all(|(_, update)| update["content"][0]["type"] != "session"),
        "{again:?}"
    );
}

#[test]
fn delegation_before_its_fork_has_no_subagent_update() {
    let mut translator = translator(subagents());
    assert!(updates(&mut translator, &requested()).is_empty());
}

fn agent_event(seq: i64, kind: AgentEventKind) -> querymt_agent_core::events::AgentEvent {
    querymt_agent_core::events::AgentEvent {
        session_seq: seq,
        seq,
        timestamp: seq,
        session_id: PARENT.into(),
        origin: EventOrigin::Local,
        source_node: None,
        kind,
    }
}

/// A completed delegation as the journal records it: the delegate tool call
/// starts and ends (delegation is asynchronous), then the delegation is
/// requested, forks its child and completes.
fn delegation_history(
    n: i64,
    delegation_id: &str,
    tool_call_id: &str,
    child: &str,
) -> Vec<querymt_agent_core::events::AgentEvent> {
    delegation_history_ending(
        n,
        delegation_id,
        tool_call_id,
        child,
        AgentEventKind::DelegationCompleted {
            delegation_id: delegation_id.into(),
            result: Some("done".into()),
        },
    )
}

fn delegation_history_ending(
    n: i64,
    delegation_id: &str,
    tool_call_id: &str,
    child: &str,
    outcome: AgentEventKind,
) -> Vec<querymt_agent_core::events::AgentEvent> {
    let mut delegation = delegation();
    delegation.public_id = delegation_id.into();
    vec![
        agent_event(
            n * 10,
            AgentEventKind::ToolCallStart {
                tool_call_id: tool_call_id.into(),
                tool_name: "delegate".into(),
                arguments: "{}".into(),
            },
        ),
        agent_event(
            n * 10 + 1,
            AgentEventKind::ToolCallEnd {
                tool_call_id: tool_call_id.into(),
                tool_name: "delegate".into(),
                is_error: false,
                result: "{}".into(),
                image_preview: None,
            },
        ),
        agent_event(
            n * 10 + 2,
            AgentEventKind::DelegationRequested {
                delegation,
                tool_call_id: Some(tool_call_id.into()),
                batch_id: None,
                cycle_id: None,
                handoff_from: None,
            },
        ),
        agent_event(
            n * 10 + 3,
            AgentEventKind::SessionForked {
                parent_session_id: PARENT.into(),
                child_session_id: child.into(),
                target_agent_id: "coder".into(),
                origin: ForkOrigin::Delegation,
                fork_point_type: ForkPointType::ProgressEntry,
                fork_point_ref: delegation_id.into(),
                instructions: None,
                selected_model_id: Some("gpt-5".into()),
                selected_provider_node_id: None,
            },
        ),
        agent_event(n * 10 + 4, outcome),
    ]
}

fn replayed(
    events: Vec<querymt_agent_core::events::AgentEvent>,
    capabilities: AcpSessionUpdateCapabilities,
) -> Vec<Value> {
    crate::shared::replay_agent_events_materialized(
        PARENT,
        events,
        &std::collections::HashMap::new(),
        &capabilities,
    )
    .into_iter()
    .map(|notification| {
        assert_eq!(notification.session_id.0.as_ref(), PARENT);
        serde_json::to_value(notification.update).expect("update serializes")
    })
    .collect()
}

#[test]
fn replay_restores_completed_delegations() {
    let mut history = delegation_history(1, "delegation-1", "call-1", "c1");
    history.extend(delegation_history(2, "delegation-2", "call-2", "c2"));
    let updates = replayed(history.clone(), subagents());

    let announced: Vec<_> = updates
        .iter()
        .enumerate()
        .filter(|(_, update)| kind(update) == "subagent_update")
        .collect();
    assert_eq!(announced.len(), 2, "one subagent_update per child");
    for (child, (position, update)) in ["c1", "c2"].into_iter().zip(announced) {
        assert_eq!(update["sessionId"], child);
        assert_eq!(update["state"]["state"], "idle");
        assert_eq!(update["capabilities"], json!(null));
        let referenced = updates
            .iter()
            .position(|update| {
                kind(update) == "tool_call_update" && update["content"][0]["sessionId"] == child
            })
            .unwrap_or_else(|| panic!("no session reference to {child}"));
        assert!(
            position < referenced,
            "{child} is announced at {position}, before its reference at {referenced}"
        );
    }

    // A client without the capability replays no subagent state.
    let without = replayed(history, AcpSessionUpdateCapabilities::default());
    assert!(
        without
            .iter()
            .all(|update| kind(update) != "subagent_update")
    );
    assert!(
        without
            .iter()
            .all(|update| update["content"][0]["type"] != "session")
    );
}

#[test]
fn replay_fails_the_tool_call_of_a_failed_or_cancelled_delegation() {
    let mut history = delegation_history_ending(
        1,
        "delegation-1",
        "call-1",
        "c1",
        AgentEventKind::DelegationFailed {
            delegation_id: "delegation-1".into(),
            error: "boom".into(),
        },
    );
    history.extend(delegation_history_ending(
        2,
        "delegation-2",
        "call-2",
        "c2",
        AgentEventKind::DelegationCancelled {
            delegation_id: "delegation-2".into(),
            reason: None,
        },
    ));
    history.extend(delegation_history(3, "delegation-3", "call-3", "c3"));
    let updates = replayed(history.clone(), subagents());

    // The last status of each delegate call: the failed and the cancelled
    // delegation end `failed` (after the call's own `completed`), the
    // completed one stays `completed`.
    let last_status = |call: &str| {
        updates
            .iter()
            .rev()
            .find(|update| {
                kind(update) == "tool_call_update"
                    && update["toolCallId"] == call
                    && update["status"].is_string()
            })
            .map(|update| update["status"].clone())
    };
    assert_eq!(last_status("call-1"), Some(json!("failed")));
    assert_eq!(last_status("call-2"), Some(json!("failed")));
    assert_eq!(last_status("call-3"), Some(json!("completed")));

    let without = replayed(history, AcpSessionUpdateCapabilities::default());
    assert!(without.iter().all(|update| update["status"] != "failed"));
}

#[tokio::test]
async fn snapshot_shows_a_running_delegation() {
    let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
    let session_id = fixture.create_session().await;
    let stream = fixture.config.event_sink.session_stream(&session_id);
    stream.emit(AgentEventKind::DelegationRequested {
        delegation: delegation(),
        tool_call_id: Some("call-1".into()),
        batch_id: None,
        cycle_id: None,
        handoff_from: None,
    });
    stream.emit(AgentEventKind::SessionForked {
        parent_session_id: session_id.clone(),
        child_session_id: CHILD.into(),
        target_agent_id: "coder".into(),
        origin: ForkOrigin::Delegation,
        fork_point_type: ForkPointType::ProgressEntry,
        fork_point_ref: "delegation-1".into(),
        instructions: None,
        selected_model_id: None,
        selected_provider_node_id: None,
    });
    stream.emit(AgentEventKind::DelegationStageChanged {
        delegation_id: "delegation-1".into(),
        stage: Some(DelegationStage::Verifying),
        source_epoch: "workflow-1".into(),
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while stream.published_tip() < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("events are published");

    let snapshot = querymt_agent_kernel::session::load_session_snapshot(
        fixture.handle.as_ref(),
        querymt_agent_kernel::session::backend::StorageBackend::view_store(
            fixture.storage.as_ref(),
        )
        .unwrap(),
        &session_id,
    )
    .await
    .unwrap();

    assert_eq!(snapshot.subagent_updates.len(), 1);
    let update = serde_json::to_value(&snapshot.subagent_updates[0]).unwrap();
    assert_eq!(update["sessionId"], CHILD);
    assert_eq!(update["state"]["state"], "running");
    assert_eq!(update["_meta"]["querymt"]["stage"], "verifying");
    assert_eq!(
        snapshot.delegation_updates.len(),
        1,
        "the snapshot still carries delegationUpdates"
    );
    let wire = serde_json::to_value(&snapshot).unwrap();
    assert_eq!(wire["subagentUpdates"][0]["sessionId"], CHILD);
    assert_eq!(wire["delegationUpdates"][0]["stage"], "verifying");
}

#[tokio::test]
async fn snapshot_shows_a_queued_delegation() {
    let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
    let session_id = fixture.create_session().await;
    let stream = fixture.config.event_sink.session_stream(&session_id);
    stream.emit(AgentEventKind::DelegationRequested {
        delegation: delegation(),
        tool_call_id: Some("t2".into()),
        batch_id: None,
        cycle_id: None,
        handoff_from: None,
    });
    stream.emit(AgentEventKind::DelegationStageChanged {
        delegation_id: "delegation-1".into(),
        stage: Some(DelegationStage::Queued),
        source_epoch: "workflow-1".into(),
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while stream.published_tip() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("events are published");

    let snapshot = querymt_agent_kernel::session::load_session_snapshot(
        fixture.handle.as_ref(),
        querymt_agent_kernel::session::backend::StorageBackend::view_store(
            fixture.storage.as_ref(),
        )
        .unwrap(),
        &session_id,
    )
    .await
    .unwrap();

    assert!(snapshot.subagent_updates.is_empty(), "no child yet");
    assert_eq!(snapshot.delegate_tool_call_updates.len(), 1);
    let wire = serde_json::to_value(&snapshot).unwrap();
    let update = &wire["delegateToolCallUpdates"][0];
    assert_eq!(update["sessionUpdate"], "tool_call_update");
    assert_eq!(update["toolCallId"], "t2");
    assert_eq!(
        delegation_meta(update),
        Some(&json!({ "delegationId": "delegation-1", "stage": "queued" }))
    );
}

// agent-delegation / Snapshot omits a delegation that ended without a child
#[tokio::test]
async fn snapshot_omits_a_delegation_that_ended_without_a_child() {
    let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
    let session_id = fixture.create_session().await;
    let stream = fixture.config.event_sink.session_stream(&session_id);
    stream.emit(AgentEventKind::DelegationRequested {
        delegation: delegation(),
        tool_call_id: Some("t2".into()),
        batch_id: None,
        cycle_id: None,
        handoff_from: None,
    });
    for stage in [DelegationStage::Queued, DelegationStage::CancelRequested] {
        stream.emit(AgentEventKind::DelegationStageChanged {
            delegation_id: "delegation-1".into(),
            stage: Some(stage),
            source_epoch: "workflow-1".into(),
        });
    }
    stream.emit(AgentEventKind::DelegationCancelled {
        delegation_id: "delegation-1".into(),
        reason: None,
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while stream.published_tip() < 4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("events are published");

    let snapshot = querymt_agent_kernel::session::load_session_snapshot(
        fixture.handle.as_ref(),
        querymt_agent_kernel::session::backend::StorageBackend::view_store(
            fixture.storage.as_ref(),
        )
        .unwrap(),
        &session_id,
    )
    .await
    .unwrap();

    assert!(
        snapshot.delegate_tool_call_updates.is_empty(),
        "{:?}",
        snapshot.delegate_tool_call_updates
    );
    assert!(snapshot.subagent_updates.is_empty(), "no child");
}

#[tokio::test]
async fn snapshot_omits_delegations_that_have_a_child() {
    let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
    let session_id = fixture.create_session().await;
    let stream = fixture.config.event_sink.session_stream(&session_id);
    stream.emit(AgentEventKind::DelegationRequested {
        delegation: delegation(),
        tool_call_id: Some("call-1".into()),
        batch_id: None,
        cycle_id: None,
        handoff_from: None,
    });
    stream.emit(AgentEventKind::DelegationStageChanged {
        delegation_id: "delegation-1".into(),
        stage: Some(DelegationStage::Executing),
        source_epoch: "workflow-1".into(),
    });
    stream.emit(AgentEventKind::SessionForked {
        parent_session_id: session_id.clone(),
        child_session_id: CHILD.into(),
        target_agent_id: "coder".into(),
        origin: ForkOrigin::Delegation,
        fork_point_type: ForkPointType::ProgressEntry,
        fork_point_ref: "delegation-1".into(),
        instructions: None,
        selected_model_id: None,
        selected_provider_node_id: None,
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while stream.published_tip() < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("events are published");

    let snapshot = querymt_agent_kernel::session::load_session_snapshot(
        fixture.handle.as_ref(),
        querymt_agent_kernel::session::backend::StorageBackend::view_store(
            fixture.storage.as_ref(),
        )
        .unwrap(),
        &session_id,
    )
    .await
    .unwrap();

    assert!(snapshot.delegate_tool_call_updates.is_empty());
    assert_eq!(snapshot.subagent_updates.len(), 1);
    assert_eq!(
        serde_json::to_value(&snapshot).unwrap()["subagentUpdates"][0]["sessionId"],
        CHILD
    );
}

// --- Pre-child stages a load snapshot gave the client ---------------------

/// The state of `delegation-1` while it waits for a slot, as a load
/// snapshot's `delegationUpdates` carries it.
fn queued_observation()
-> querymt_agent_services::control::delegation_notifications::DelegationUpdateNotification {
    let mut live = translator(subagents());
    live.translate_event(&requested());
    live.translate_event(&stage(3, Some(DelegationStage::Queued)))
        .delegation
        .expect("the stage projects a snapshot")
}

/// A `session/load` snapshot of `PARENT` with `events` (`None`: the snapshot
/// carries no event list) that reports `delegation-1` as queued.
fn queued_load_meta(events: Option<Vec<Value>>) -> serde_json::Map<String, Value> {
    let observation = queued_observation();
    let mut snapshot = json!({
        "history": { "complete": false },
        "delegateToolCallUpdates": [
            querymt_agent_core::replay::delegate_tool_call_update(&observation).expect("a queued stage")
        ],
        "delegationUpdates": [observation],
    });
    if let Some(events) = events {
        snapshot["audit"] = json!({ "events": events });
    }
    serde_json::Map::from_iter([(
        querymt_agent_protocol_types::names::SESSION_LOAD_SNAPSHOT_RESPONSE_KEY.to_owned(),
        snapshot,
    )])
}

/// Seeds `translator` the way both load paths do.
async fn seed_from_load(
    translator: AcpLiveEventTranslator,
    meta: &serde_json::Map<String, Value>,
) -> AcpLiveEventTranslator {
    let view = crate::snapshot_view::LoadSnapshotView::from_meta(Some(meta)).expect("a snapshot");
    let translator = std::sync::Arc::new(std::sync::Mutex::new(translator));
    crate::shared::seed_translator_from_load(
        None,
        PARENT,
        &querymt_agent_kernel::acp::protocol::LoadSessionResponse::new(),
        Some(&view),
        &translator,
    )
    .await;
    std::sync::Arc::into_inner(translator)
        .expect("one owner")
        .into_inner()
        .expect("not poisoned")
}

fn requested_history() -> Value {
    serde_json::to_value(agent_event(
        1,
        AgentEventKind::DelegationRequested {
            delegation: delegation(),
            tool_call_id: Some("call-1".into()),
            batch_id: None,
            cycle_id: None,
            handoff_from: None,
        },
    ))
    .expect("event serializes")
}

// agent-delegation / Delegation cancelled while queued clears its stage,
// for a stage the client got from a load snapshot.
#[tokio::test]
async fn stage_from_a_load_is_cleared_when_the_delegation_is_cancelled() {
    let mut translator = seed_from_load(
        translator(subagents()),
        &queued_load_meta(Some(vec![requested_history()])),
    )
    .await;

    let cancel = updates(&mut translator, &cancelled());
    assert_eq!(stages_of(&cancel), [Value::Null], "{cancel:?}");
    assert_eq!(cancel[0].0, PARENT);
    assert_eq!(cancel[0].1["toolCallId"], "call-1");
}

#[tokio::test]
async fn stage_from_a_load_is_cleared_for_a_delegation_requested_before_the_window() {
    // The window holds none of the delegation's events.
    let mut translator =
        seed_from_load(translator(subagents()), &queued_load_meta(Some(Vec::new()))).await;

    let failure = updates(&mut translator, &failed());
    assert_eq!(stages_of(&failure), [Value::Null], "{failure:?}");
    assert_eq!(failure[0].1["toolCallId"], "call-1");
}

#[tokio::test]
async fn stage_from_a_load_is_not_sent_again() {
    let mut translator =
        seed_from_load(translator(subagents()), &queued_load_meta(Some(Vec::new()))).await;

    assert!(
        updates(&mut translator, &stage(4, Some(DelegationStage::Queued))).is_empty(),
        "the client has `queued` from the snapshot"
    );
    let executing = updates(&mut translator, &stage(5, Some(DelegationStage::Executing)));
    assert_eq!(stages_of(&executing), [json!("executing")], "{executing:?}");
}

#[tokio::test]
async fn stage_from_a_load_without_events_is_recorded_too() {
    // A snapshot without an event list (and no local agent to read the
    // history from) still records what it told the client.
    let mut translator = seed_from_load(translator(subagents()), &queued_load_meta(None)).await;

    let cancel = updates(&mut translator, &cancelled());
    assert_eq!(stages_of(&cancel), [Value::Null], "{cancel:?}");
}

#[test]
fn lag_recovery_clears_the_stage_of_a_delegation_that_ended_meanwhile() {
    let mut translator = translator(subagents());
    updates(&mut translator, &requested());
    updates(&mut translator, &stage(3, Some(DelegationStage::Queued)));

    // The cancellation was lost in the lag; the recovery observes its end.
    let mut ended = queued_observation();
    ended.state =
        querymt_agent_services::control::delegation_notifications::DelegationUpdateState::Cancelled;
    ended.finished_at = Some(5);
    ended.stage = None;
    ended.session_seq = Some(5);
    let recovered = translator.restore_delegation_observations(&[ended.clone()]);
    let recovered: Vec<_> = recovered
        .into_iter()
        .map(|(session, update)| (session, serde_json::to_value(update).unwrap()))
        .collect();
    assert_eq!(stages_of(&recovered), [Value::Null], "{recovered:?}");
    assert_eq!(recovered[0].0, PARENT);

    // Nothing more once the end was reported.
    assert!(
        translator
            .restore_delegation_observations(&[ended])
            .is_empty()
    );
}

#[test]
fn lag_recovery_without_the_subagents_capability_sends_no_stage() {
    let mut translator = translator(AcpSessionUpdateCapabilities::default());
    assert!(
        translator
            .restore_delegation_observations(&[queued_observation()])
            .is_empty()
    );
}

#[tokio::test]
async fn full_load_of_a_queued_delegation_then_cancel_clears_the_stage() {
    // End to end: the snapshot as the agent builds it.
    let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
    let session_id = fixture.create_session().await;
    let stream = fixture.config.event_sink.session_stream(&session_id);
    stream.emit(AgentEventKind::DelegationRequested {
        delegation: delegation(),
        tool_call_id: Some("t2".into()),
        batch_id: None,
        cycle_id: None,
        handoff_from: None,
    });
    stream.emit(AgentEventKind::DelegationStageChanged {
        delegation_id: "delegation-1".into(),
        stage: Some(DelegationStage::Queued),
        source_epoch: "workflow-1".into(),
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while stream.published_tip() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("events are published");
    let snapshot = querymt_agent_kernel::session::load_session_snapshot(
        fixture.handle.as_ref(),
        querymt_agent_kernel::session::backend::StorageBackend::view_store(
            fixture.storage.as_ref(),
        )
        .unwrap(),
        &session_id,
    )
    .await
    .unwrap();
    let meta = serde_json::Map::from_iter([(
        querymt_agent_protocol_types::names::SESSION_LOAD_SNAPSHOT_RESPONSE_KEY.to_owned(),
        serde_json::to_value(&snapshot).unwrap(),
    )]);
    let view = crate::snapshot_view::LoadSnapshotView::from_meta(Some(&meta)).unwrap();
    assert_eq!(view.delegate_stages.len(), 1, "{:?}", view.delegate_stages);
    assert_eq!(view.delegate_stages[0].tool_call_id, "t2");

    let translator = std::sync::Arc::new(std::sync::Mutex::new(translator(subagents())));
    crate::shared::seed_translator_from_load(
        None,
        &session_id,
        &querymt_agent_kernel::acp::protocol::LoadSessionResponse::new(),
        Some(&view),
        &translator,
    )
    .await;
    // Live events carry real timestamps, later than the request's.
    let cancel = EventEnvelope::Durable(DurableEvent {
        session_seq: 0,
        event_id: "evt-cancel".into(),
        stream_seq: 9,
        timestamp: OffsetDateTime::now_utc().unix_timestamp() + 60,
        session_id: session_id.clone(),
        origin: EventOrigin::Local,
        source_node: None,
        kind: AgentEventKind::DelegationCancelled {
            delegation_id: "delegation-1".into(),
            reason: None,
        },
    });
    let cancel = updates(&mut translator.lock().unwrap(), &cancel);
    assert_eq!(stages_of(&cancel), [Value::Null], "{cancel:?}");
    assert_eq!(cancel[0].1["toolCallId"], "t2");
}
