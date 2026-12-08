//! Event waiting and delegation completion handling
//!
//! This module handles the WaitingForEvent state, where the agent pauses execution
//! to wait for external events (like delegation completions).

use crate::agent::agent_config::AgentConfig;
use crate::agent::execution::TurnError;
use crate::agent::execution::turn::{Turn, TurnEnv};
use crate::agent::execution::{CycleOutcome, Stage, Step};
use crate::delegation::{format_delegation_completion_message, format_delegation_failure_message};
use crate::middleware::{WaitCondition, WaitReason};
use log::{debug, warn};
use querymt::chat::ChatRole;
use querymt_agent_core::events::{AgentEventKind, StopType};
use querymt_agent_core::model::{AgentMessage, MessagePart};
use std::collections::HashSet;
use uuid::Uuid;

pub(crate) struct DelegationRecovery {
    /// Wrapped so that a run (`Turn`) holding it stays `Sync`: the tool wave
    /// shares the run by `&`. Only `&mut` access ever polls it.
    outcomes:
        sync_wrapper::SyncWrapper<futures_util::future::BoxFuture<'static, Vec<WaitEventOutcome>>>,
    ids: HashSet<String>,
    dirty: bool,
}

impl DelegationRecovery {
    fn new(config: &AgentConfig, session_id: &str, ids: Vec<String>) -> Self {
        let journal = config.event_sink.journal().clone();
        let session_id = session_id.to_string();
        let covered_ids = ids.iter().cloned().collect();
        Self {
            ids: covered_ids,
            dirty: false,
            outcomes: sync_wrapper::SyncWrapper::new(Box::pin(async move {
                let mut delay = std::time::Duration::from_millis(100);
                loop {
                    match durable_wait_outcomes(journal.as_ref(), &session_id, &ids).await {
                        Ok(outcomes) => return outcomes,
                        Err(error) => warn!(
                            "Delegation terminal recovery unavailable for {session_id}: {error}"
                        ),
                    }
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(std::time::Duration::from_secs(1));
                }
            })),
        }
    }
}

async fn recovery_outcomes(recovery: &mut Option<DelegationRecovery>) -> Vec<WaitEventOutcome> {
    match recovery {
        Some(recovery) => recovery.outcomes.get_mut().as_mut().await,
        None => std::future::pending().await,
    }
}

enum WaitEventOutcome {
    Completed {
        delegation_id: String,
        result: Option<String>,
    },
    Failed {
        delegation_id: String,
        error: String,
    },
    Cancelled {
        delegation_id: String,
        /// Why the runtime cancelled it (`DelegationCancelled.reason`).
        reason: Option<String>,
    },
}

/// Resolves once steering input is pending for the run.
async fn wait_for_pending_steering(env: &TurnEnv) {
    let Some(inbox) = &env.steering else {
        std::future::pending::<()>().await;
        return;
    };
    loop {
        if inbox.pending_count().await > 0 {
            return;
        }
        inbox.notified().await;
        if inbox.pending_count().await > 0 {
            return;
        }
    }
}

/// Handle the WaitingForEvent state transition.
///
/// This function blocks until matching events are received or execution is cancelled.
/// For delegation waits, policy controls whether we resume on first result (Any)
/// or wait for all requested delegations (All). The wait has no timer of its own:
/// a stalled delegate is cancelled by the delegation orchestrator, and that
/// cancellation arrives here like any other outcome.
pub(super) async fn transition_waiting_for_event(
    config: &AgentConfig,
    wait: &WaitCondition,
    env: &TurnEnv,
    turn: &mut Turn,
    event_rx: &mut tokio::sync::broadcast::Receiver<
        std::sync::Arc<querymt_agent_core::events::EventEnvelope>,
    >,
) -> Result<Step, TurnError> {
    debug!(
        "WaitingForEvent: session={}, reason={:?}",
        env.session_id, wait.reason
    );

    if env.cancellation_token.is_cancelled() {
        return Ok(Step::Break(CycleOutcome::Cancelled));
    }

    // Set by a run end deferred for suspended delegations (see `Run::ending`).
    let run_end_wait = std::mem::take(&mut turn.run_end_wait);

    if wait.reason != WaitReason::Delegation {
        return Ok(Step::Continue(Stage::BeforeRequest));
    }

    if config.delegation_wait_policy == crate::config::DelegationWaitPolicy::Any {
        let mut recovery = Some(DelegationRecovery::new(
            config,
            &env.session_id,
            wait.correlation_ids.clone(),
        ));
        loop {
            tokio::select! {
                biased;
                _ = env.cancellation_token.cancelled() => {
                    return Ok(Step::Break(CycleOutcome::Cancelled));
                }
                _ = wait_for_pending_steering(env) => {
                    turn
                        .suspended_delegations
                        .extend(wait.correlation_ids.iter().cloned());
                    let pending = wait.correlation_ids.join(", ");
                    let message = format!(
                        "New user steering was received. Delegations still running and awaiting later reconciliation: {pending}"
                    );
                    inject_wait_message(config, env, &mut turn.history, message).await?;
                    return Ok(Step::Continue(Stage::BeforeRequest));
                }
                recovered = recovery_outcomes(&mut recovery) => {
                    let dirty = recovery.take().is_some_and(|read| read.dirty);
                    if dirty {
                        recovery = Some(DelegationRecovery::new(config, &env.session_id, wait.correlation_ids.clone()));
                    }
                    if let Some(outcome) = recovered.into_iter().next() {
                        if run_end_wait {
                            resuspend_unreported(turn, wait, outcome_id(&outcome));
                        }
                        inject_wait_message(config, env, &mut turn.history, format_wait_outcome(&outcome)).await?;
                        return Ok(Step::Continue(Stage::BeforeRequest));
                    }
                }
                event = event_rx.recv() => {
                    let event = match event {
                        Ok(event) => event,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            if let Some(read) = &mut recovery {
                                read.dirty = true;
                            } else {
                                recovery = Some(DelegationRecovery::new(config, &env.session_id, wait.correlation_ids.clone()));
                            }
                            continue;
                        },
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            return Ok(super::stopping(
                                StopType::Other,
                                "Event stream closed while waiting",
                            ));
                        }
                    };

                    if event.session_id() != env.session_id {
                        continue;
                    }

                    if let Some(outcome) = match_wait_event(wait, &event) {
                        if run_end_wait {
                            resuspend_unreported(turn, wait, outcome_id(&outcome));
                        }
                        let message = format_wait_outcome(&outcome);
                        inject_wait_message(config, env, &mut turn.history, message).await?;
                        return Ok(Step::Continue(Stage::BeforeRequest));
                    }
                }
            }
        }
    }

    let mut pending: HashSet<String> = wait.correlation_ids.iter().cloned().collect();
    if pending.is_empty() {
        return Ok(Step::Continue(Stage::BeforeRequest));
    }

    let mut outcomes: Vec<String> = Vec::new();
    let mut recovery = Some(DelegationRecovery::new(
        config,
        &env.session_id,
        pending.iter().cloned().collect(),
    ));

    loop {
        tokio::select! {
            biased;
            _ = env.cancellation_token.cancelled() => {
                return Ok(Step::Break(CycleOutcome::Cancelled));
            }
            _ = wait_for_pending_steering(env) => {
                turn
                    .suspended_delegations
                    .extend(pending.iter().cloned());
                let message = format!(
                    "New user steering was received. Delegations still running and awaiting later reconciliation: {}",
                    pending.iter().cloned().collect::<Vec<_>>().join(", ")
                );
                inject_wait_message(config, env, &mut turn.history, message).await?;
                return Ok(Step::Continue(Stage::BeforeRequest));
            }
            recovered = recovery_outcomes(&mut recovery) => {
                let dirty = recovery.take().is_some_and(|read| read.dirty);
                for outcome in recovered {
                    if pending.remove(outcome_id(&outcome)) {
                        outcomes.push(format_wait_all_item(&outcome));
                    }
                }
                if pending.is_empty() {
                    inject_wait_message(config, env, &mut turn.history, format_wait_all_summary(&outcomes)).await?;
                    return Ok(Step::Continue(Stage::BeforeRequest));
                }
                if dirty {
                    recovery = Some(DelegationRecovery::new(config, &env.session_id, pending.iter().cloned().collect()));
                }
            }
            event = event_rx.recv() => {
                let event = match event {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(read) = &mut recovery {
                            read.dirty = true;
                        } else {
                            recovery = Some(DelegationRecovery::new(config, &env.session_id, pending.iter().cloned().collect()));
                        }
                        continue;
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return Ok(super::stopping(
                            StopType::Other,
                            "Event stream closed while waiting",
                        ));
                    }
                };

                if event.session_id() != env.session_id {
                    continue;
                }

                let Some(outcome) = match_wait_event(wait, &event) else {
                    continue;
                };

                if !pending.remove(outcome_id(&outcome)) {
                    continue;
                }

                outcomes.push(format_wait_all_item(&outcome));
                if pending.is_empty() {
                    let message = format_wait_all_summary(&outcomes);
                    inject_wait_message(config, env, &mut turn.history, message).await?;
                    return Ok(Step::Continue(Stage::BeforeRequest));
                }
            }
        }
    }
}

/// A run-end wait under the `any` policy ends on its first outcome. The
/// delegations it did not report are still owed to the run, so they go back
/// to the suspended set and the next run end waits for them again.
fn resuspend_unreported(turn: &mut Turn, wait: &WaitCondition, reported: &str) {
    turn.suspended_delegations.extend(
        wait.correlation_ids
            .iter()
            .filter(|id| id.as_str() != reported)
            .cloned(),
    );
}

pub(super) async fn reconcile_suspended_delegations(
    config: &AgentConfig,
    env: &TurnEnv,
    turn: &mut Turn,
    event_rx: &mut tokio::sync::broadcast::Receiver<
        std::sync::Arc<querymt_agent_core::events::EventEnvelope>,
    >,
) -> Result<(), anyhow::Error> {
    if turn.suspended_delegations.is_empty() {
        turn.suspended_recovery = None;
        return Ok(());
    }
    let mut lagged = false;
    // Only a consumed outcome changes the suspended set, so the condition is
    // built once and rebuilt then, not for every event of the session.
    let mut wait = suspended_wait(&turn.suspended_delegations);
    loop {
        let event = match event_rx.try_recv() {
            Ok(event) => event,
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                lagged = true;
                continue;
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
            | Err(tokio::sync::broadcast::error::TryRecvError::Closed) => break,
        };
        if event.session_id() != env.session_id {
            continue;
        }
        let Some(condition) = &wait else {
            break;
        };
        let Some(outcome) = match_wait_event(condition, &event) else {
            continue;
        };
        turn.suspended_delegations.remove(outcome_id(&outcome));
        wait = suspended_wait(&turn.suspended_delegations);
        inject_wait_message(
            config,
            env,
            &mut turn.history,
            format_wait_outcome(&outcome),
        )
        .await?;
    }
    recover_suspended(config, env, turn, lagged).await
}

/// The wait that matches any of `suspended`, or `None` when nothing is
/// suspended (an empty condition would match every delegation).
fn suspended_wait(suspended: &HashSet<String>) -> Option<WaitCondition> {
    (!suspended.is_empty()).then(|| WaitCondition {
        reason: WaitReason::Delegation,
        correlation_ids: suspended.iter().cloned().collect(),
    })
}

async fn recover_suspended(
    config: &AgentConfig,
    env: &TurnEnv,
    turn: &mut Turn,
    lagged: bool,
) -> Result<(), anyhow::Error> {
    let ids: Vec<_> = turn.suspended_delegations.iter().cloned().collect();
    let recovery = &mut turn.suspended_recovery;
    if ids.is_empty() {
        *recovery = None;
        return Ok(());
    }
    if let Some(read) = recovery.as_mut() {
        read.dirty |= lagged || ids.iter().any(|id| !read.ids.contains(id));
    } else {
        *recovery = Some(DelegationRecovery::new(config, &env.session_id, ids));
    }
    // Keep the captured read, but remember newer lag/IDs need one follow-up.
    // Both reads share a bounded BeforeModel budget, including across boundaries.
    let budget = tokio::time::sleep(std::time::Duration::from_millis(50));
    tokio::pin!(budget);
    loop {
        let outcomes = tokio::select! {
            biased;
            _ = env.cancellation_token.cancelled() => return Ok(()),
            _ = &mut budget => return Ok(()),
            outcomes = recovery_outcomes(recovery) => outcomes,
        };
        let dirty = recovery.take().is_some_and(|read| read.dirty);
        for outcome in outcomes {
            if turn.suspended_delegations.remove(outcome_id(&outcome)) {
                inject_wait_message(
                    config,
                    env,
                    &mut turn.history,
                    format_wait_outcome(&outcome),
                )
                .await?;
            }
        }
        if !dirty {
            return Ok(());
        }
        let ids = turn
            .suspended_delegations
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return Ok(());
        }
        *recovery = Some(DelegationRecovery::new(config, &env.session_id, ids));
    }
}

fn outcome_id(outcome: &WaitEventOutcome) -> &str {
    match outcome {
        WaitEventOutcome::Completed { delegation_id, .. }
        | WaitEventOutcome::Failed { delegation_id, .. }
        | WaitEventOutcome::Cancelled { delegation_id, .. } => delegation_id,
    }
}

async fn durable_wait_outcomes(
    journal: &dyn crate::session::projection::EventJournal,
    session_id: &str,
    ids: &[String],
) -> Result<Vec<WaitEventOutcome>, anyhow::Error> {
    let wait = WaitCondition {
        reason: WaitReason::Delegation,
        correlation_ids: ids.to_vec(),
    };
    let events = journal.load_delegation_terminals(session_id, ids).await?;
    let mut seen = HashSet::new();
    Ok(events
        .into_iter()
        .filter_map(|event| {
            let outcome = match_wait_event(
                &wait,
                &querymt_agent_core::events::EventEnvelope::Durable(event),
            )?;
            seen.insert(outcome_id(&outcome).to_string())
                .then_some(outcome)
        })
        .collect())
}

fn match_wait_event(
    wait: &WaitCondition,
    event: &querymt_agent_core::events::EventEnvelope,
) -> Option<WaitEventOutcome> {
    match wait.reason {
        WaitReason::Delegation => match event.kind() {
            AgentEventKind::DelegationCompleted {
                delegation_id,
                result,
            } => {
                if !wait.correlation_ids.is_empty() && !wait.correlation_ids.contains(delegation_id)
                {
                    return None;
                }
                Some(WaitEventOutcome::Completed {
                    delegation_id: delegation_id.clone(),
                    result: result.clone(),
                })
            }
            AgentEventKind::DelegationFailed {
                delegation_id,
                error,
            } => {
                if !wait.correlation_ids.is_empty() && !wait.correlation_ids.contains(delegation_id)
                {
                    return None;
                }
                Some(WaitEventOutcome::Failed {
                    delegation_id: delegation_id.clone(),
                    error: error.clone(),
                })
            }
            AgentEventKind::DelegationCancelled {
                delegation_id,
                reason,
            } => {
                if !wait.correlation_ids.is_empty() && !wait.correlation_ids.contains(delegation_id)
                {
                    return None;
                }
                Some(WaitEventOutcome::Cancelled {
                    delegation_id: delegation_id.clone(),
                    reason: reason.clone(),
                })
            }
            _ => None,
        },
    }
}

fn format_wait_outcome(outcome: &WaitEventOutcome) -> String {
    match outcome {
        WaitEventOutcome::Completed {
            delegation_id,
            result,
        } => {
            let summary = result.as_deref().unwrap_or("No summary provided.");
            format_delegation_completion_message(delegation_id, summary)
        }
        WaitEventOutcome::Failed {
            delegation_id,
            error,
        } => format_delegation_failure_message(delegation_id, error),
        WaitEventOutcome::Cancelled {
            delegation_id,
            reason,
        } => {
            let mut message = format!("Delegation cancelled.\n\nDelegation ID: {}", delegation_id);
            if let Some(reason) = reason {
                message.push_str(&format!("\n\nReason: {reason}"));
            }
            message
        }
    }
}

fn format_wait_all_item(outcome: &WaitEventOutcome) -> String {
    match outcome {
        WaitEventOutcome::Completed {
            delegation_id,
            result,
        } => {
            let summary = result.as_deref().unwrap_or("No summary provided.");
            format!("- {}: completed ({})", delegation_id, summary)
        }
        WaitEventOutcome::Failed {
            delegation_id,
            error,
        } => format!("- {}: failed ({})", delegation_id, error),
        WaitEventOutcome::Cancelled {
            delegation_id,
            reason,
        } => match reason {
            Some(reason) => format!("- {}: cancelled ({})", delegation_id, reason),
            None => format!("- {}: cancelled", delegation_id),
        },
    }
}

fn format_wait_all_summary(items: &[String]) -> String {
    let mut msg = String::from("Delegation batch completed.\n\nResults:\n");
    for item in items {
        msg.push_str(item);
        msg.push('\n');
    }
    msg.push_str("\nPlease review outcomes and decide next actions.");
    msg
}

/// Store a wait completion message as a user message of the run.
async fn inject_wait_message(
    config: &AgentConfig,
    env: &TurnEnv,
    history: &mut super::turn::History,
    content: String,
) -> Result<(), TurnError> {
    let agent_msg = AgentMessage {
        id: Uuid::new_v4().to_string(),
        session_id: env.session_id.clone(),
        role: ChatRole::User,
        parts: vec![MessagePart::Text {
            content: content.clone(),
        }],
        created_at: time::OffsetDateTime::now_utc().unix_timestamp(),
        parent_message_id: None,
        source_provider: None,
        source_model: None,
    };
    agent_msg
        .to_chat_message()
        .map_err(|e| anyhow::anyhow!("Invalid wait message content: {}", e))?;

    history
        .commit(&env.session_handle, vec![agent_msg])
        .await
        .map_err(TurnError::history("Failed to store wait message"))?;

    config.emit_event(
        &env.session_id,
        AgentEventKind::UserMessageStored { content },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{backend::StorageBackend, sqlite_storage::SqliteStorage};
    use std::sync::Arc;

    /// A watchdog reason, as the orchestrator puts it on `DelegationCancelled`.
    const STALL_REASON: &str =
        "no delegate activity for 1s (wait_timeout_secs = 1); last event tool_call_start 1s ago";

    fn stalled(id: &str) -> AgentEventKind {
        AgentEventKind::DelegationCancelled {
            delegation_id: id.into(),
            reason: Some(STALL_REASON.into()),
        }
    }

    async fn fixture() -> (AgentConfig, TurnEnv, Turn, tempfile::TempDir) {
        let (plugins, dir) = crate::test_utils::empty_plugin_registry().unwrap();
        let storage = Arc::new(
            SqliteStorage::connect(dir.path().join("wait.db"))
                .await
                .unwrap(),
        );
        let store = storage.session_store();
        let session = store.create_session(None, None, None, None).await.unwrap();
        let config = crate::agent::agent_config_builder::AgentConfigBuilder::new(
            Arc::new(plugins),
            storage,
            querymt::LLMParams::new()
                .provider("mock")
                .model("mock-model"),
        )
        .build();
        let handle =
            crate::session::provider::SessionHandle::new(config.provider.clone(), session.clone())
                .await
                .unwrap();
        let state = crate::session::runtime::RuntimeContext::new(store, session.public_id.clone())
            .await
            .unwrap();
        let runtime = crate::agent::core::SessionRuntime::new(
            None,
            Default::default(),
            crate::agent::core::McpToolState::empty(),
        );
        let (exec, turn) =
            crate::test_utils::inert_turn_parts(&config, handle, runtime, state).await;
        (config, exec, turn, dir)
    }

    async fn last_message_text(config: &AgentConfig, session_id: &str) -> String {
        let history = config
            .provider
            .history_store()
            .get_history(session_id)
            .await
            .unwrap();
        format!("{:?}", history.last().unwrap().parts)
    }

    /// The cancellation that the orchestrator's watchdog emits ends an `all`
    /// wait without any timer in the wait itself.
    #[tokio::test]
    async fn recovered_cancellation_keeps_reason() {
        for policy in [
            crate::config::DelegationWaitPolicy::Any,
            crate::config::DelegationWaitPolicy::All,
        ] {
            let (mut config, exec, mut turn, _dir) = fixture().await;
            config.delegation_wait_policy = policy.clone();
            config
                .emit_event_persisted(&exec.session_id, stalled("stalled-child"))
                .await
                .unwrap();
            // Entered after the event: only the journal still has it.
            let mut rx = config.subscribe_events();
            let wait = WaitCondition {
                reason: WaitReason::Delegation,
                correlation_ids: vec!["stalled-child".into()],
            };
            let result = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx),
            )
            .await;
            assert!(
                matches!(result, Ok(Ok(Step::Continue(Stage::BeforeRequest)))),
                "{policy:?}"
            );
            let text = last_message_text(&config, &exec.session_id).await;
            assert!(text.contains(STALL_REASON), "{policy:?}: {text}");
        }
    }

    #[tokio::test]
    async fn stalled_delegate_that_is_not_being_waited_for() {
        let (config, exec, mut turn, _dir) = fixture().await;
        // What steering does to a wait: the pending delegations are suspended.
        turn.suspended_delegations.insert("quiet-child".into());
        let mut rx = config.subscribe_events();
        // The watchdog cancels it while no wait is running.
        config
            .emit_event_persisted(&exec.session_id, stalled("quiet-child"))
            .await
            .unwrap();
        reconcile_suspended_delegations(&config, &exec, &mut turn, &mut rx)
            .await
            .unwrap();
        assert!(turn.suspended_delegations.is_empty());
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(text.contains("Delegation cancelled"), "{text}");
        assert!(text.contains(STALL_REASON), "{text}");
    }

    /// The wait has no timer: however long a delegate runs, the wait ends only
    /// on its outcome.
    #[tokio::test]
    async fn waiting_does_not_cancel_an_active_delegate() {
        let (mut config, exec, mut turn, _dir) = fixture().await;
        config.delegation_wait_policy = crate::config::DelegationWaitPolicy::All;
        let mut rx = config.subscribe_events();
        let wait = WaitCondition {
            reason: WaitReason::Delegation,
            correlation_ids: vec!["busy-child".into()],
        };
        tokio::time::pause();
        let waiting = transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx);
        tokio::pin!(waiting);
        // Ten hours pass on the paused clock.
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(36_000), &mut waiting)
                .await
                .is_err(),
            "the wait ended without an outcome"
        );
        config.event_sink.emit_ephemeral(
            &exec.session_id,
            AgentEventKind::DelegationCompleted {
                delegation_id: "busy-child".into(),
                result: Some("done at last".into()),
            },
        );
        assert!(matches!(
            tokio::time::timeout(std::time::Duration::from_secs(60), &mut waiting).await,
            Ok(Ok(Step::Continue(Stage::BeforeRequest)))
        ));
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(text.contains("done at last"), "{text}");
    }

    #[tokio::test]
    async fn delegation_wait_recovers_terminal_after_broadcast_lag_or_late_entry() {
        for policy in [
            crate::config::DelegationWaitPolicy::Any,
            crate::config::DelegationWaitPolicy::All,
        ] {
            for late_entry in [false, true] {
                let (mut config, exec, mut turn, _dir) = fixture().await;
                config.delegation_wait_policy = policy.clone();
                let mut rx = config.subscribe_events();
                config
                    .emit_event_persisted(
                        &exec.session_id,
                        AgentEventKind::DelegationCompleted {
                            delegation_id: "finished-child".into(),
                            result: Some("result survives lost wakeup".into()),
                        },
                    )
                    .await
                    .unwrap();
                if late_entry {
                    rx = config.subscribe_events();
                } else {
                    for _ in 0..2048 {
                        config.event_sink.emit_ephemeral(
                            &exec.session_id,
                            AgentEventKind::AssistantContentDelta {
                                message_id: "noise".into(),
                                content: "x".into(),
                            },
                        );
                    }
                    config
                        .event_sink
                        .session_stream(&exec.session_id)
                        .flush()
                        .await;
                    assert!(matches!(
                        rx.try_recv(),
                        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
                    ));
                }
                let wait = WaitCondition {
                    reason: WaitReason::Delegation,
                    correlation_ids: vec!["finished-child".into()],
                };
                let result = tokio::time::timeout(
                    std::time::Duration::from_millis(200),
                    transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx),
                )
                .await;
                assert!(
                    matches!(result, Ok(Ok(Step::Continue(Stage::BeforeRequest)))),
                    "terminal outcome lost for {policy:?}, late_entry={late_entry}"
                );
            }
        }
    }

    #[tokio::test]
    async fn delegation_wait_recovers_lag_after_wait_entry() {
        for policy in [
            crate::config::DelegationWaitPolicy::Any,
            crate::config::DelegationWaitPolicy::All,
        ] {
            let (mut config, exec, mut turn, _dir) = fixture().await;
            config.delegation_wait_policy = policy;
            let mut rx = config.subscribe_events();
            let mut lag_witness = config.subscribe_events();
            let wait = WaitCondition {
                reason: WaitReason::Delegation,
                correlation_ids: vec!["mid-wait-child".into()],
            };
            let waiting = transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx);
            tokio::pin!(waiting);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(30), &mut waiting)
                    .await
                    .is_err()
            );
            config
                .emit_event_persisted(
                    &exec.session_id,
                    AgentEventKind::DelegationCompleted {
                        delegation_id: "mid-wait-child".into(),
                        result: Some("durable mid-wait completion".into()),
                    },
                )
                .await
                .unwrap();
            for _ in 0..2200 {
                config.event_sink.emit_ephemeral(
                    &exec.session_id,
                    AgentEventKind::AssistantContentDelta {
                        message_id: "noise".into(),
                        content: "x".into(),
                    },
                );
            }
            config
                .event_sink
                .session_stream(&exec.session_id)
                .flush()
                .await;
            assert!(matches!(
                lag_witness.try_recv(),
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
            ));
            assert!(matches!(
                tokio::time::timeout(std::time::Duration::from_secs(1), &mut waiting).await,
                Ok(Ok(Step::Continue(Stage::BeforeRequest)))
            ));
        }
    }

    struct TerminalReadGate {
        inner: Arc<dyn crate::session::projection::EventJournal>,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
        reads: std::sync::atomic::AtomicUsize,
        failures: std::sync::atomic::AtomicUsize,
        block_after: usize,
        blocking: std::sync::atomic::AtomicBool,
        snapshot_before_wait: std::sync::atomic::AtomicBool,
    }

    impl TerminalReadGate {
        fn new(
            inner: Arc<dyn crate::session::projection::EventJournal>,
            block_after: usize,
        ) -> Self {
            Self {
                inner,
                entered: Default::default(),
                release: Default::default(),
                reads: Default::default(),
                failures: Default::default(),
                block_after,
                blocking: std::sync::atomic::AtomicBool::new(true),
                snapshot_before_wait: Default::default(),
            }
        }
    }

    #[async_trait::async_trait]
    impl crate::session::projection::EventJournal for TerminalReadGate {
        async fn load_delegation_terminals(
            &self,
            session: &str,
            ids: &[String],
        ) -> crate::session::error::SessionResult<Vec<querymt_agent_core::events::DurableEvent>>
        {
            use std::sync::atomic::Ordering;
            let read = self.reads.fetch_add(1, Ordering::SeqCst);
            let snapshot = if self.snapshot_before_wait.load(Ordering::SeqCst) {
                Some(self.inner.load_delegation_terminals(session, ids).await?)
            } else {
                None
            };
            self.entered.notify_one();
            let mut failures = self.failures.load(Ordering::SeqCst);
            while failures > 0 {
                match self.failures.compare_exchange_weak(
                    failures,
                    failures - 1,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(_) => {
                        return Err(crate::session::error::SessionError::Other(
                            "transient terminal read".into(),
                        ));
                    }
                    Err(current) => failures = current,
                }
            }
            if read >= self.block_after && self.blocking.load(Ordering::SeqCst) {
                self.release.notified().await;
            }
            match snapshot {
                Some(snapshot) => Ok(snapshot),
                None => self.inner.load_delegation_terminals(session, ids).await,
            }
        }
        async fn max_session_seq(
            &self,
            session: &str,
        ) -> querymt_agent_core::session::error::SessionResult<i64> {
            self.inner.max_session_seq(session).await
        }
        async fn append_durable(
            &self,
            event: &crate::session::projection::NewDurableEvent,
        ) -> crate::session::error::SessionResult<querymt_agent_core::events::DurableEvent>
        {
            self.inner.append_durable(event).await
        }
        async fn load_session_stream(
            &self,
            session: &str,
            after: Option<i64>,
            limit: Option<usize>,
        ) -> crate::session::error::SessionResult<Vec<querymt_agent_core::events::DurableEvent>>
        {
            self.inner.load_session_stream(session, after, limit).await
        }
        async fn load_global_stream(
            &self,
            after: Option<i64>,
            limit: Option<usize>,
        ) -> crate::session::error::SessionResult<Vec<querymt_agent_core::events::DurableEvent>>
        {
            self.inner.load_global_stream(after, limit).await
        }
        async fn delete_session_events_range(
            &self,
            session: &str,
            from: i64,
            before: Option<i64>,
        ) -> crate::session::error::SessionResult<usize> {
            self.inner
                .delete_session_events_range(session, from, before)
                .await
        }
        async fn append_durable_from_source(
            &self,
            event: &crate::session::projection::NewDurableEvent,
        ) -> crate::session::error::SessionResult<Option<querymt_agent_core::events::DurableEvent>>
        {
            self.inner.append_durable_from_source(event).await
        }
        async fn latest_source_seq(
            &self,
            session: &str,
            node: &str,
        ) -> crate::session::error::SessionResult<Option<i64>> {
            self.inner.latest_source_seq(session, node).await
        }
        async fn remote_sync_cursor(
            &self,
            session: &str,
            node: &str,
        ) -> crate::session::error::SessionResult<Option<i64>> {
            self.inner.remote_sync_cursor(session, node).await
        }
        async fn advance_remote_sync_cursor(
            &self,
            session: &str,
            node: &str,
            seq: i64,
            complete: bool,
        ) -> crate::session::error::SessionResult<()> {
            self.inner
                .advance_remote_sync_cursor(session, node, seq, complete)
                .await
        }
        async fn load_remote_session_stream(
            &self,
            session: &str,
            node: &str,
        ) -> crate::session::error::SessionResult<Vec<querymt_agent_core::events::DurableEvent>>
        {
            self.inner.load_remote_session_stream(session, node).await
        }
        async fn max_stream_seq(&self, session: &str) -> crate::session::error::SessionResult<i64> {
            self.inner.max_stream_seq(session).await
        }
    }

    #[tokio::test]
    async fn delayed_durable_recovery_preserves_cancellation_and_cancelled_outcome() {
        for cancel in [true, false] {
            let (mut config, exec, mut turn, _dir) = fixture().await;
            config.delegation_wait_policy = crate::config::DelegationWaitPolicy::All;
            let gate = Arc::new(TerminalReadGate::new(
                config.event_sink.journal().clone(),
                0,
            ));
            config.event_sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
                gate.clone(),
                Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
            ));
            let mut rx = config.subscribe_events();
            let wait = WaitCondition {
                reason: WaitReason::Delegation,
                correlation_ids: vec!["stalled-child".into()],
            };
            let token = exec.cancellation_token.clone();
            let trigger_gate = gate.clone();
            let sink = config.event_sink.clone();
            let session_id = exec.session_id.clone();
            let trigger = tokio::spawn(async move {
                trigger_gate.entered.notified().await;
                if cancel {
                    token.cancel();
                } else {
                    // The orchestrator's cancellation arrives live while the
                    // durable read is still blocked.
                    sink.emit_ephemeral(&session_id, stalled("stalled-child"));
                }
            });
            let result = tokio::time::timeout(
                std::time::Duration::from_millis(1500),
                transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx),
            )
            .await;
            gate.release.notify_waiters();
            trigger.abort();
            if cancel {
                assert!(matches!(
                    result,
                    Ok(Ok(Step::Break(CycleOutcome::Cancelled)))
                ));
            } else {
                assert!(
                    matches!(result, Ok(Ok(Step::Continue(Stage::BeforeRequest)))),
                    "a blocked terminal read must not defeat the live cancellation"
                );
                let history = config
                    .provider
                    .history_store()
                    .get_history(&exec.session_id)
                    .await
                    .unwrap();
                let text = format!("{:?}", history.last().unwrap().parts);
                assert!(text.contains(STALL_REASON), "{text}");
            }
        }
    }

    fn gated_sink(config: &mut AgentConfig, block_after: usize) -> Arc<TerminalReadGate> {
        let gate = Arc::new(TerminalReadGate::new(
            config.event_sink.journal().clone(),
            block_after,
        ));
        config.event_sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
            gate.clone(),
            Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
        ));
        gate
    }

    #[tokio::test]
    async fn live_terminal_is_consumed_during_retained_recovery_entry_and_lag() {
        for policy in [
            crate::config::DelegationWaitPolicy::Any,
            crate::config::DelegationWaitPolicy::All,
        ] {
            for lag in [false, true] {
                let (mut config, exec, mut turn, _dir) = fixture().await;
                config.delegation_wait_policy = policy.clone();
                let gate = gated_sink(&mut config, usize::from(lag));
                let mut rx = config.subscribe_events();
                let wait = WaitCondition {
                    reason: WaitReason::Delegation,
                    correlation_ids: vec!["live-child".into()],
                };
                let waiting =
                    transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx);
                tokio::pin!(waiting);
                tokio::select! {
                    _ = gate.entered.notified() => {},
                    result = &mut waiting => panic!("wait ended before recovery: {result:?}"),
                }
                if lag {
                    assert!(
                        tokio::time::timeout(std::time::Duration::from_millis(20), &mut waiting)
                            .await
                            .is_err()
                    );
                    for _ in 0..2200 {
                        config.event_sink.emit_ephemeral(
                            &exec.session_id,
                            AgentEventKind::AssistantContentDelta {
                                message_id: "noise".into(),
                                content: "x".into(),
                            },
                        );
                    }
                    tokio::select! {
                        _ = gate.entered.notified() => {},
                        result = &mut waiting => panic!("wait ended during lag recovery: {result:?}"),
                    }
                }
                config.event_sink.emit_ephemeral(
                    &exec.session_id,
                    AgentEventKind::AssistantContentDelta {
                        message_id: "unrelated".into(),
                        content: "x".into(),
                    },
                );
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(20), &mut waiting)
                        .await
                        .is_err()
                );
                assert_eq!(
                    gate.reads.load(std::sync::atomic::Ordering::SeqCst),
                    1 + usize::from(lag),
                    "unrelated events must not restart recovery"
                );
                config.event_sink.emit_ephemeral(
                    &exec.session_id,
                    AgentEventKind::DelegationCompleted {
                        delegation_id: "live-child".into(),
                        result: Some("live result".into()),
                    },
                );
                assert!(
                    matches!(
                        tokio::time::timeout(std::time::Duration::from_millis(200), &mut waiting)
                            .await,
                        Ok(Ok(Step::Continue(Stage::BeforeRequest)))
                    ),
                    "live completion blocked by recovery: {policy:?} lag={lag}"
                );
            }
        }
    }

    #[tokio::test]
    async fn live_all_outcomes_are_consumed_while_recovery_is_pending() {
        let (mut config, exec, mut turn, _dir) = fixture().await;
        config.delegation_wait_policy = crate::config::DelegationWaitPolicy::All;
        let gate = gated_sink(&mut config, 0);
        let mut rx = config.subscribe_events();
        let wait = WaitCondition {
            reason: WaitReason::Delegation,
            correlation_ids: vec!["a".into(), "b".into()],
        };
        let waiting = transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx);
        tokio::pin!(waiting);
        tokio::select! { _ = gate.entered.notified() => {}, _ = &mut waiting => panic!("early wait exit") }
        for id in ["a", "b"] {
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(60), &mut waiting)
                    .await
                    .is_err(),
                "the wait has no timer: it ends only on outcomes"
            );
            let kind = if id == "b" {
                stalled(id)
            } else {
                AgentEventKind::DelegationCompleted {
                    delegation_id: id.into(),
                    result: Some(format!("result-{id}")),
                }
            };
            config.event_sink.emit_ephemeral(&exec.session_id, kind);
        }
        assert!(matches!(
            tokio::time::timeout(std::time::Duration::from_millis(200), &mut waiting).await,
            Ok(Ok(Step::Continue(Stage::BeforeRequest)))
        ));
        let history = config
            .provider
            .history_store()
            .get_history(&exec.session_id)
            .await
            .unwrap();
        let text = format!("{:?}", history.last().unwrap().parts);
        assert!(text.contains("- a: completed (result-a)"), "{text}");
        assert!(
            text.contains(&format!("- b: cancelled ({STALL_REASON})")),
            "the cancellation reason is reported: {text}"
        );
    }

    #[tokio::test]
    async fn transient_recovery_error_is_nonfatal_for_any_all_and_suspended() {
        use std::sync::atomic::Ordering;
        for policy in [
            crate::config::DelegationWaitPolicy::Any,
            crate::config::DelegationWaitPolicy::All,
        ] {
            for lag in [false, true] {
                let (mut config, exec, mut turn, _dir) = fixture().await;
                config.delegation_wait_policy = policy.clone();
                let gate = gated_sink(&mut config, usize::MAX);
                let mut rx = config.subscribe_events();
                let wait = WaitCondition {
                    reason: WaitReason::Delegation,
                    correlation_ids: vec!["retry-child".into()],
                };
                if !lag {
                    gate.failures.store(1, Ordering::SeqCst);
                }
                let waiting =
                    transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx);
                tokio::pin!(waiting);
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(25), &mut waiting)
                        .await
                        .is_err(),
                    "recovery error must not fail a viable wait"
                );
                if lag {
                    gate.failures.store(1, Ordering::SeqCst);
                    for _ in 0..2200 {
                        config.event_sink.emit_ephemeral(
                            &exec.session_id,
                            AgentEventKind::AssistantContentDelta {
                                message_id: "noise".into(),
                                content: "x".into(),
                            },
                        );
                    }
                    assert!(
                        tokio::time::timeout(std::time::Duration::from_millis(25), &mut waiting)
                            .await
                            .is_err()
                    );
                }
                config
                    .emit_event_persisted(
                        &exec.session_id,
                        AgentEventKind::DelegationCompleted {
                            delegation_id: "retry-child".into(),
                            result: Some("recovered result".into()),
                        },
                    )
                    .await
                    .unwrap();
                assert!(matches!(
                    tokio::time::timeout(std::time::Duration::from_millis(500), &mut waiting).await,
                    Ok(Ok(Step::Continue(Stage::BeforeRequest)))
                ));
            }
        }
        let (mut config, exec, mut turn, _dir) = fixture().await;
        let gate = gated_sink(&mut config, usize::MAX);
        config
            .emit_event_persisted(
                &exec.session_id,
                AgentEventKind::DelegationCompleted {
                    delegation_id: "saved".into(),
                    result: Some("saved".into()),
                },
            )
            .await
            .unwrap();
        turn.suspended_delegations.insert("saved".into());
        let mut rx = config.subscribe_events();
        gate.failures.store(1, Ordering::SeqCst);
        reconcile_suspended_delegations(&config, &exec, &mut turn, &mut rx)
            .await
            .expect("transient read must not fail BeforeModel");
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        reconcile_suspended_delegations(&config, &exec, &mut turn, &mut rx)
            .await
            .unwrap();
        assert!(
            turn.suspended_delegations.is_empty(),
            "pending IDs must survive and retry durable recovery"
        );
    }

    #[tokio::test]
    async fn suspended_live_progress_does_not_wait_for_stalled_recovery() {
        let (mut config, exec, mut turn, _dir) = fixture().await;
        let gate = gated_sink(&mut config, 0);
        turn.suspended_delegations.insert("live".into());
        let mut rx = config.subscribe_events();
        // The stream base resolves off the caller's path; wait for it so the
        // ephemeral event below is published inline.
        config
            .event_sink
            .session_stream(&exec.session_id)
            .resolved_tip()
            .await;
        config.event_sink.emit_ephemeral(
            &exec.session_id,
            AgentEventKind::DelegationCompleted {
                delegation_id: "live".into(),
                result: Some("live".into()),
            },
        );
        assert!(
            matches!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(150),
                    reconcile_suspended_delegations(&config, &exec, &mut turn, &mut rx)
                )
                .await,
                Ok(Ok(_))
            ),
            "BeforeModel blocked by a supplementary recovery read"
        );
        assert!(turn.suspended_delegations.is_empty());
        drop(gate);
    }

    #[tokio::test]
    async fn lag_during_captured_recovery_requests_a_followup_read() {
        use std::sync::atomic::Ordering;
        for policy in [
            crate::config::DelegationWaitPolicy::Any,
            crate::config::DelegationWaitPolicy::All,
        ] {
            let (mut config, exec, mut turn, _dir) = fixture().await;
            config.delegation_wait_policy = policy;
            let gate = gated_sink(&mut config, 0);
            gate.snapshot_before_wait.store(true, Ordering::SeqCst);
            let mut rx = config.subscribe_events();
            let mut witness = config.subscribe_events();
            let wait = WaitCondition {
                reason: WaitReason::Delegation,
                correlation_ids: vec!["lost-after-snapshot".into()],
            };
            let waiting = transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx);
            tokio::pin!(waiting);
            tokio::select! { _ = gate.entered.notified() => {}, _ = &mut waiting => panic!("early wait exit") }
            // The actual query has already returned an empty snapshot; only its delivery is held.
            config
                .emit_event_persisted(
                    &exec.session_id,
                    AgentEventKind::DelegationCompleted {
                        delegation_id: "lost-after-snapshot".into(),
                        result: Some("saved after first query".into()),
                    },
                )
                .await
                .unwrap();
            for _ in 0..2200 {
                config.event_sink.emit_ephemeral(
                    &exec.session_id,
                    AgentEventKind::AssistantContentDelta {
                        message_id: "noise".into(),
                        content: "x".into(),
                    },
                );
            }
            assert!(matches!(
                witness.try_recv(),
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
            ));
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(30), &mut waiting)
                    .await
                    .is_err()
            );
            assert_eq!(gate.reads.load(Ordering::SeqCst), 1);
            gate.blocking.store(false, Ordering::SeqCst);
            gate.release.notify_one();
            assert!(
                matches!(
                    tokio::time::timeout(std::time::Duration::from_millis(250), &mut waiting).await,
                    Ok(Ok(Step::Continue(Stage::BeforeRequest)))
                ),
                "lag during a retained old read must not lose the durable wakeup"
            );
            assert_eq!(gate.reads.load(Ordering::SeqCst), 2);
        }
    }

    #[tokio::test]
    async fn suspended_recovery_retains_new_ids_and_lag_during_a_captured_read() {
        use std::sync::atomic::Ordering;
        let (mut config, exec, mut turn, _dir) = fixture().await;
        let gate = gated_sink(&mut config, 0);
        gate.snapshot_before_wait.store(true, Ordering::SeqCst);
        turn.suspended_delegations.insert("older".into());
        let mut rx = config.subscribe_events();
        tokio::time::timeout(
            std::time::Duration::from_millis(150),
            reconcile_suspended_delegations(&config, &exec, &mut turn, &mut rx),
        )
        .await
        .unwrap()
        .unwrap();
        turn.suspended_delegations.insert("newer".into());
        for id in ["older", "newer"] {
            config
                .emit_event_persisted(
                    &exec.session_id,
                    AgentEventKind::DelegationCompleted {
                        delegation_id: id.into(),
                        result: Some("late durable result".into()),
                    },
                )
                .await
                .unwrap();
        }
        for _ in 0..2200 {
            config.event_sink.emit_ephemeral(
                &exec.session_id,
                AgentEventKind::AssistantContentDelta {
                    message_id: "noise".into(),
                    content: "x".into(),
                },
            );
        }
        reconcile_suspended_delegations(&config, &exec, &mut turn, &mut rx)
            .await
            .unwrap();
        assert_eq!(
            gate.reads.load(Ordering::SeqCst),
            1,
            "boundaries must retain the in-flight read"
        );
        gate.blocking.store(false, Ordering::SeqCst);
        gate.release.notify_one();
        reconcile_suspended_delegations(&config, &exec, &mut turn, &mut rx)
            .await
            .unwrap();
        assert!(
            turn.suspended_delegations.is_empty(),
            "lag and new IDs must survive the old query result"
        );
        assert_eq!(gate.reads.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn duplicate_live_and_recovered_outcomes_are_summarised_once() {
        use std::sync::atomic::Ordering;
        let (mut config, exec, mut turn, _dir) = fixture().await;
        config.delegation_wait_policy = crate::config::DelegationWaitPolicy::All;
        let gate = gated_sink(&mut config, 0);
        config
            .emit_event_persisted(
                &exec.session_id,
                AgentEventKind::DelegationCompleted {
                    delegation_id: "a".into(),
                    result: Some("a".into()),
                },
            )
            .await
            .unwrap();
        gate.snapshot_before_wait.store(true, Ordering::SeqCst);
        let mut rx = config.subscribe_events();
        let wait = WaitCondition {
            reason: WaitReason::Delegation,
            correlation_ids: vec!["a".into(), "b".into()],
        };
        let waiting = transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx);
        tokio::pin!(waiting);
        tokio::select! { _ = gate.entered.notified() => {}, _ = &mut waiting => panic!("early wait exit") }
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(60), &mut waiting)
                .await
                .is_err()
        );
        config.event_sink.emit_ephemeral(
            &exec.session_id,
            AgentEventKind::DelegationCompleted {
                delegation_id: "a".into(),
                result: Some("a".into()),
            },
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(60), &mut waiting)
                .await
                .is_err(),
            "a duplicate of a is not b's outcome"
        );
        gate.release.notify_one();
        config.event_sink.emit_ephemeral(
            &exec.session_id,
            AgentEventKind::DelegationCompleted {
                delegation_id: "a".into(),
                result: Some("a".into()),
            },
        );
        config
            .event_sink
            .emit_ephemeral(&exec.session_id, stalled("b"));
        assert!(
            matches!(
                tokio::time::timeout(std::time::Duration::from_millis(650), waiting).await,
                Ok(Ok(Step::Continue(Stage::BeforeRequest)))
            ),
            "b's cancellation ends the wait"
        );
        let history = config
            .provider
            .history_store()
            .get_history(&exec.session_id)
            .await
            .unwrap();
        let text = format!("{:?}", history.last().unwrap().parts);
        assert_eq!(
            text.matches("- a:").count(),
            1,
            "recovery/live duplicates must be summarized once"
        );
        assert!(
            text.contains(&format!("- b: cancelled ({STALL_REASON})")),
            "{text}"
        );
    }

    #[tokio::test]
    async fn persistent_recovery_errors_keep_cancel_and_pending_ids() {
        use std::sync::atomic::Ordering;
        for cancel in [true, false] {
            let (mut config, exec, mut turn, _dir) = fixture().await;
            config.delegation_wait_policy = crate::config::DelegationWaitPolicy::All;
            let gate = gated_sink(&mut config, usize::MAX);
            gate.failures.store(usize::MAX, Ordering::SeqCst);
            let mut rx = config.subscribe_events();
            let wait = WaitCondition {
                reason: WaitReason::Delegation,
                correlation_ids: vec!["pending".into()],
            };
            let waiting = transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx);
            tokio::pin!(waiting);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(250), &mut waiting)
                    .await
                    .is_err()
            );
            assert_eq!(
                gate.reads.load(Ordering::SeqCst),
                2,
                "read errors must back off, not spin"
            );
            if cancel {
                exec.cancellation_token.cancel();
            } else {
                // The recovery keeps failing, but the live cancellation ends the wait.
                config
                    .event_sink
                    .emit_ephemeral(&exec.session_id, stalled("pending"));
            }
            let result = tokio::time::timeout(std::time::Duration::from_millis(1000), &mut waiting)
                .await
                .unwrap()
                .unwrap();
            if cancel {
                assert!(matches!(result, Step::Break(CycleOutcome::Cancelled)));
            } else {
                assert!(matches!(result, Step::Continue(Stage::BeforeRequest)));
                assert!(
                    format!(
                        "{:?}",
                        config
                            .provider
                            .history_store()
                            .get_history(&exec.session_id)
                            .await
                            .unwrap()
                    )
                    .contains(STALL_REASON)
                );
            }
            assert!(gate.reads.load(Ordering::SeqCst) <= 5);
        }
        let (mut config, exec, mut turn, _dir) = fixture().await;
        let gate = gated_sink(&mut config, usize::MAX);
        gate.failures.store(usize::MAX, Ordering::SeqCst);
        turn.suspended_delegations.insert("pending".into());
        let mut rx = config.subscribe_events();
        tokio::time::timeout(
            std::time::Duration::from_millis(150),
            reconcile_suspended_delegations(&config, &exec, &mut turn, &mut rx),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(turn.suspended_delegations.contains("pending"));
        assert!(turn.suspended_recovery.is_some());
        exec.cancellation_token.cancel();
        reconcile_suspended_delegations(&config, &exec, &mut turn, &mut rx)
            .await
            .unwrap();
        assert_eq!(gate.reads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn steering_during_recovery_suspends_only_pending_ids_for_reconciliation() {
        use std::sync::atomic::Ordering;
        for policy in [
            crate::config::DelegationWaitPolicy::Any,
            crate::config::DelegationWaitPolicy::All,
        ] {
            let (mut config, mut exec, mut turn, _dir) = fixture().await;
            config.delegation_wait_policy = policy.clone();
            let gate = gated_sink(&mut config, usize::MAX);
            gate.failures.store(usize::MAX, Ordering::SeqCst);
            let inbox = Arc::new(crate::agent::turn_control::SteeringInbox::new(
                querymt_agent_core::model::TurnId::new(),
            ));
            exec.steering = Some(inbox.clone());
            let mut rx = config.subscribe_events();
            let wait = WaitCondition {
                reason: WaitReason::Delegation,
                correlation_ids: vec!["a".into(), "b".into()],
            };
            {
                let waiting =
                    transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx);
                tokio::pin!(waiting);
                tokio::select! { _ = gate.entered.notified() => {}, _ = &mut waiting => panic!("early wait exit") }
                if policy == crate::config::DelegationWaitPolicy::All {
                    config.event_sink.emit_ephemeral(
                        &exec.session_id,
                        AgentEventKind::DelegationCompleted {
                            delegation_id: "a".into(),
                            result: Some("a".into()),
                        },
                    );
                    assert!(
                        tokio::time::timeout(std::time::Duration::from_millis(20), &mut waiting)
                            .await
                            .is_err()
                    );
                }
                inbox
                    .push(
                        "steering".into(),
                        None,
                        vec![crate::acp::protocol::ContentBlock::Text(
                            crate::acp::protocol::TextContent::new("continue"),
                        )],
                    )
                    .await
                    .unwrap();
                let result =
                    tokio::time::timeout(std::time::Duration::from_millis(150), &mut waiting)
                        .await
                        .unwrap()
                        .unwrap();
                assert!(matches!(result, Step::Continue(Stage::BeforeRequest)));
            }
            let suspended = turn.suspended_delegations.clone();
            assert!(suspended.contains("b"));
            assert_eq!(
                suspended.contains("a"),
                policy == crate::config::DelegationWaitPolicy::Any
            );
            assert_eq!(
                inbox.pending_count().await,
                1,
                "waiting must not consume accepted steering"
            );
            gate.failures.store(0, Ordering::SeqCst);
            for id in suspended {
                config
                    .emit_event_persisted(
                        &exec.session_id,
                        AgentEventKind::DelegationCompleted {
                            delegation_id: id,
                            result: Some("late".into()),
                        },
                    )
                    .await
                    .unwrap();
            }
            reconcile_suspended_delegations(&config, &exec, &mut turn, &mut rx)
                .await
                .unwrap();
            assert!(turn.suspended_delegations.is_empty());
        }
    }

    /// A run-end wait under `any` ends on its first outcome; the delegation it
    /// did not report stays owed to the run. An ordinary wait hands nothing back.
    #[tokio::test]
    async fn run_end_wait_under_any_hands_back_the_unreported_delegations() {
        for run_end_wait in [true, false] {
            let (mut config, exec, mut turn, _dir) = fixture().await;
            config.delegation_wait_policy = crate::config::DelegationWaitPolicy::Any;
            turn.run_end_wait = run_end_wait;
            let mut rx = config.subscribe_events();
            let wait = WaitCondition {
                reason: WaitReason::Delegation,
                correlation_ids: vec!["a".into(), "b".into()],
            };
            config.event_sink.emit_ephemeral(
                &exec.session_id,
                AgentEventKind::DelegationCompleted {
                    delegation_id: "a".into(),
                    result: Some("a".into()),
                },
            );
            let step = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx),
            )
            .await
            .expect("the wait ends on the first outcome")
            .unwrap();
            assert!(matches!(step, Step::Continue(Stage::BeforeRequest)));
            assert!(!turn.run_end_wait, "the flag is consumed by the wait");
            assert_eq!(
                turn.suspended_delegations.contains("b"),
                run_end_wait,
                "run_end_wait = {run_end_wait}"
            );
            assert!(!turn.suspended_delegations.contains("a"));
        }
    }

    #[tokio::test]
    async fn live_completion_still_propagates_real_wait_message_write_failure() {
        let (mut config, exec, mut turn, _dir) = fixture().await;
        let gate = gated_sink(&mut config, 0);
        let mut rx = config.subscribe_events();
        let wait = WaitCondition {
            reason: WaitReason::Delegation,
            correlation_ids: vec!["live".into()],
        };
        let waiting = transition_waiting_for_event(&config, &wait, &exec, &mut turn, &mut rx);
        tokio::pin!(waiting);
        tokio::select! { _ = gate.entered.notified() => {}, _ = &mut waiting => panic!("early wait exit") }
        config
            .provider
            .history_store()
            .delete_session(&exec.session_id)
            .await
            .unwrap();
        config.event_sink.emit_ephemeral(
            &exec.session_id,
            AgentEventKind::DelegationCompleted {
                delegation_id: "live".into(),
                result: Some("live".into()),
            },
        );
        let result = tokio::time::timeout(std::time::Duration::from_millis(200), waiting)
            .await
            .unwrap();
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Failed to store wait message")
        );
    }

    #[tokio::test]
    async fn suspended_delegation_recovery_does_not_depend_on_live_receiver() {
        let (config, exec, mut turn, _dir) = fixture().await;
        turn.suspended_delegations.insert("finished-child".into());
        config
            .emit_event_persisted(
                &exec.session_id,
                AgentEventKind::DelegationCompleted {
                    delegation_id: "finished-child".into(),
                    result: Some("saved result".into()),
                },
            )
            .await
            .unwrap();
        let mut rx = config.subscribe_events();
        reconcile_suspended_delegations(&config, &exec, &mut turn, &mut rx)
            .await
            .unwrap();
        assert!(
            turn.suspended_delegations.is_empty(),
            "durable result must resolve suspended steering wait"
        );
    }
}
