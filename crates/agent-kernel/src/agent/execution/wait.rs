//! What a turn waits for after a tool call
//!
//! A finished call can hand the kernel a [`WaitTicket`]. The kernel groups the
//! tickets of a turn by waiter and keeps one [`WaitSet`] for each. It
//! suspends the turn on them, parks them when a steer arrives, reconciles
//! them before each request and waits for them again at run end. What a wait
//! matches, recovers and tells the model is the waiter's (the delegation
//! waiter is `delegation/wait.rs`).
// `pub` under `test-support` for the turn tests of `querymt-agent-delegation`, `pub(crate)`
// otherwise (DEV-108).
#![cfg_attr(not(any(test, feature = "test-support")), expect(
        unreachable_pub,
        reason = "pub for test-support users"
    ))]

use crate::agent::agent_config::KernelContext;
use crate::agent::execution::TurnError;
use crate::agent::execution::turn::{Turn, TurnEnv};
use crate::agent::execution::{CycleOutcome, Stage, Step};
use log::debug;
use querymt::chat::ChatRole;
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_core::model::{AgentMessage, MessagePart};
use querymt_agent_services::tools::{WaitReport, WaitSet, WaitTicket, Waiter};
use std::sync::Arc;
use uuid::Uuid;

/// The waits of a turn, each with the waiter that opened it. The turn keeps
/// the ones a steer parked; a wait of the turn is one set for every ticket of
/// one waiter.
pub struct OpenWait {
    waiter: Arc<dyn Waiter>,
    /// Wrapped so that a run holding it stays `Sync`: the tool wave shares
    /// the run by `&`. Only `&mut` access ever polls it.
    set: sync_wrapper::SyncWrapper<Box<dyn WaitSet>>,
}

impl OpenWait {
    /// A set of `waiter` for `ids`.
    pub fn open(waiter: Arc<dyn Waiter>, session_id: &str, ids: Vec<String>) -> Self {
        let set = waiter.open(session_id, ids);
        Self {
            waiter,
            set: sync_wrapper::SyncWrapper::new(set),
        }
    }

    pub fn set(&mut self) -> &mut dyn WaitSet {
        &mut **self.set.get_mut()
    }

    fn of(&self, waiter: &Arc<dyn Waiter>) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.waiter), Arc::as_ptr(waiter))
    }

    /// Whether the set still awaits something.
    pub fn owes(&mut self) -> bool {
        !self.set().pending().is_empty()
    }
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
/// This function blocks until a set reports, a steer parks the sets or
/// execution is cancelled. Each set decides by its own policy (any or all)
/// when it reports. The wait has no timer of its own: whatever ends a wait
/// (a stalled delegate is cancelled by the delegation orchestrator) arrives
/// here as the set's report.
pub async fn transition_waiting_for_event(
    config: &KernelContext,
    tickets: Vec<WaitTicket>,
    env: &TurnEnv,
    turn: &mut Turn,
) -> Result<Step, TurnError> {
    debug!(
        "WaitingForEvent: session={}, tickets={}",
        env.session_id,
        tickets.len()
    );

    if env.cancellation_token.is_cancelled() {
        return Ok(Step::Break(CycleOutcome::Cancelled));
    }

    // Set by a run end deferred for parked waits (see `Run::ending`): the
    // parked sets are waited for again.
    let run_end_wait = std::mem::take(&mut turn.run_end_wait);
    let mut active = if run_end_wait {
        std::mem::take(&mut turn.waits)
    } else {
        Vec::new()
    };
    let mut opened = Vec::new();
    // One set for every ticket of a waiter: a ticket of a waiter that has a
    // set (open here or parked) is added to it.
    for ticket in tickets {
        let mut sets = active.iter_mut().chain(opened.iter_mut());
        if let Some(open) = sets.find(|open| open.of(&ticket.waiter)) {
            open.set().add(vec![ticket.id]);
        } else if let Some(position) = turn.waits.iter().position(|open| open.of(&ticket.waiter)) {
            let mut open = turn.waits.remove(position);
            open.set().add(vec![ticket.id]);
            active.push(open);
        } else {
            opened.push(OpenWait::open(
                ticket.waiter,
                &env.session_id,
                vec![ticket.id],
            ));
        }
    }
    active.retain_mut(OpenWait::owes);
    opened.retain_mut(OpenWait::owes);
    // The sets a steer had parked come first, then those opened here.
    let parked = active.len();
    active.append(&mut opened);
    if active.is_empty() {
        return Ok(Step::Continue(Stage::BeforeRequest));
    }

    let ended = {
        let waits: Vec<_> = active.iter_mut().map(|open| open.set().wait()).collect();
        tokio::select! {
            biased;
            _ = env.cancellation_token.cancelled() => WaitEnd::Cancelled,
            _ = wait_for_pending_steering(env) => WaitEnd::Steered,
            (report, index, _) = futures_util::future::select_all(waits) => {
                WaitEnd::Reported(report, index)
            }
        }
    };
    match ended {
        WaitEnd::Cancelled => Ok(Step::Break(CycleOutcome::Cancelled)),
        WaitEnd::Steered => {
            let notices: Vec<String> = active
                .iter_mut()
                .map(|open| open.set().parked_notice())
                .collect();
            turn.waits.extend(active);
            for notice in notices {
                inject_wait_message(config, env, &mut turn.history, notice).await?;
            }
            Ok(Step::Continue(Stage::BeforeRequest))
        }
        WaitEnd::Reported(report, index) => {
            let mut reporter = active.remove(index);
            // The other waits are still owed to the run.
            turn.waits.extend(active);
            // What a run-end wait or a set a steer had parked did not report
            // is still owed (the next run end waits for it again); a set
            // opened for an ordinary wait hands nothing back.
            if (run_end_wait || index < parked) && reporter.owes() {
                turn.waits.push(reporter);
            }
            inject_wait_message(config, env, &mut turn.history, report.message).await?;
            Ok(Step::Continue(Stage::BeforeRequest))
        }
    }
}

/// How a turn's wait ended.
enum WaitEnd {
    Cancelled,
    Steered,
    /// The report of the set at the index.
    Reported(WaitReport, usize),
}

/// What ended since the last pass, from the sets a steer parked. The pass has
/// one bounded budget, shared by all sets; a read that is slower goes on in
/// the next pass.
pub async fn reconcile_waits(
    config: &KernelContext,
    env: &TurnEnv,
    turn: &mut Turn,
) -> Result<(), anyhow::Error> {
    turn.waits.retain_mut(OpenWait::owes);
    if turn.waits.is_empty() {
        return Ok(());
    }
    let deadline = tokio::time::Instant::now() + RECONCILE_BUDGET;
    let mut waits = std::mem::take(&mut turn.waits);
    let passed = async {
        for open in &mut waits {
            loop {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                let report = tokio::select! {
                    biased;
                    _ = env.cancellation_token.cancelled() => return Ok(()),
                    report = open.set().reconcile(left) => report,
                };
                let Some(report) = report else {
                    break;
                };
                inject_wait_message(config, env, &mut turn.history, report.message).await?;
            }
        }
        Ok::<(), TurnError>(())
    }
    .await;
    waits.retain_mut(OpenWait::owes);
    turn.waits = waits;
    Ok(passed?)
}

/// The budget of one reconcile pass before a request.
pub const RECONCILE_BUDGET: std::time::Duration = std::time::Duration::from_millis(50);

/// Store a wait completion message as a user message of the run.
async fn inject_wait_message(
    config: &KernelContext,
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
