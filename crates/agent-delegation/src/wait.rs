//! The wait of a turn for the delegations it started: delegation's
//! [`Waiter`] and its [`WaitSet`].
//!
//! The kernel suspends the turn, parks the sets on a steer, reconciles them
//! before each request and waits again at run end. What belongs to a
//! delegation is here: matching completion events on the receiver the set
//! owns, recovering outcomes from the journal (a read that outlives a pass is
//! kept in the set), the any/all policy and the text the model is told.

use crate::{format_delegation_completion_message, format_delegation_failure_message};
use async_trait::async_trait;
use log::warn;
use querymt_agent_config::config::DelegationWaitPolicy;
use querymt_agent_core::events::{AgentEventKind, EventEnvelope};
use querymt_agent_kernel::session::projection::EventJournal;
use querymt_agent_services::event_fanout::EventFanout;
use querymt_agent_services::tools::{WaitReport, WaitSet, Waiter};
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;

/// Opens the [`WaitSet`] for the delegations a turn started. It is built with
/// the root's event stream and journal and the wait policy of its settings.
pub(crate) struct DelegationWaiter {
    journal: Arc<dyn EventJournal>,
    fanout: Arc<EventFanout>,
    policy: DelegationWaitPolicy,
}

impl DelegationWaiter {
    pub(crate) fn new(
        journal: Arc<dyn EventJournal>,
        fanout: Arc<EventFanout>,
        policy: DelegationWaitPolicy,
    ) -> Self {
        Self {
            journal,
            fanout,
            policy,
        }
    }
}

impl Waiter for DelegationWaiter {
    fn open(&self, session_id: &str, ids: Vec<String>) -> Box<dyn WaitSet> {
        Box::new(DelegationWaitSet::new(
            self.journal.clone(),
            self.fanout.subscribe(),
            self.policy.clone(),
            session_id,
            ids,
        ))
    }
}

/// A waiter whose first set reads `events`, a receiver the test subscribed
/// (and may have let lag) before the wait began.
#[cfg(test)]
pub(crate) fn waiter_over(
    journal: Arc<dyn EventJournal>,
    events: broadcast::Receiver<Arc<EventEnvelope>>,
    policy: DelegationWaitPolicy,
) -> Arc<dyn Waiter> {
    struct OverReceiver {
        journal: Arc<dyn EventJournal>,
        events: parking_lot::Mutex<Option<broadcast::Receiver<Arc<EventEnvelope>>>>,
        policy: DelegationWaitPolicy,
    }
    impl Waiter for OverReceiver {
        fn open(&self, session_id: &str, ids: Vec<String>) -> Box<dyn WaitSet> {
            let events = self
                .events
                .lock()
                .take()
                .expect("the receiver serves one set");
            Box::new(DelegationWaitSet::new(
                self.journal.clone(),
                events,
                self.policy.clone(),
                session_id,
                ids,
            ))
        }
    }
    Arc::new(OverReceiver {
        journal,
        events: parking_lot::Mutex::new(Some(events)),
        policy,
    })
}

/// How an awaited delegation ended.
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

impl WaitEventOutcome {
    fn id(&self) -> &str {
        match self {
            Self::Completed { delegation_id, .. }
            | Self::Failed { delegation_id, .. }
            | Self::Cancelled { delegation_id, .. } => delegation_id,
        }
    }
}

/// A read of the terminal events of some delegations from the journal. It is
/// kept across passes: a read slower than one pass's budget finishes in a
/// later one.
struct DelegationRecovery {
    /// Wrapped so that a run holding it stays `Sync`: the tool wave shares
    /// the run by `&`. Only `&mut` access ever polls it.
    outcomes:
        sync_wrapper::SyncWrapper<futures_util::future::BoxFuture<'static, Vec<WaitEventOutcome>>>,
    ids: HashSet<String>,
    dirty: bool,
}

impl DelegationRecovery {
    fn new(journal: Arc<dyn EventJournal>, session_id: &str, ids: Vec<String>) -> Self {
        let session_id = session_id.to_string();
        let covered_ids = ids.iter().cloned().collect();
        Self {
            ids: covered_ids,
            dirty: false,
            outcomes: sync_wrapper::SyncWrapper::new(Box::pin(async move {
                let mut delay = Duration::from_millis(100);
                loop {
                    match durable_wait_outcomes(journal.as_ref(), &session_id, &ids).await {
                        Ok(outcomes) => return outcomes,
                        Err(error) => warn!(
                            "Delegation terminal recovery unavailable for {session_id}: {error}"
                        ),
                    }
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(1));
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

async fn durable_wait_outcomes(
    journal: &dyn EventJournal,
    session_id: &str,
    ids: &[String],
) -> Result<Vec<WaitEventOutcome>, anyhow::Error> {
    let events = journal.load_delegation_terminals(session_id, ids).await?;
    let mut seen = HashSet::new();
    Ok(events
        .into_iter()
        .filter_map(|event| {
            let outcome = match_wait_event(ids, &EventEnvelope::Durable(event))?;
            seen.insert(outcome.id().to_string()).then_some(outcome)
        })
        .collect())
}

/// The outcome `event` reports for one of `ids` (any delegation when `ids`
/// is empty).
fn match_wait_event(ids: &[String], event: &EventEnvelope) -> Option<WaitEventOutcome> {
    let wanted = |delegation_id: &String| ids.is_empty() || ids.contains(delegation_id);
    match event.kind() {
        AgentEventKind::DelegationCompleted {
            delegation_id,
            result,
        } if wanted(delegation_id) => Some(WaitEventOutcome::Completed {
            delegation_id: delegation_id.clone(),
            result: result.clone(),
        }),
        AgentEventKind::DelegationFailed {
            delegation_id,
            error,
        } if wanted(delegation_id) => Some(WaitEventOutcome::Failed {
            delegation_id: delegation_id.clone(),
            error: error.clone(),
        }),
        AgentEventKind::DelegationCancelled {
            delegation_id,
            reason,
        } if wanted(delegation_id) => Some(WaitEventOutcome::Cancelled {
            delegation_id: delegation_id.clone(),
            reason: reason.clone(),
        }),
        _ => None,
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

/// The delegations one turn waits for. One set holds what every wait of the
/// turn shares: the event receiver, the lag flag and the journal read.
struct DelegationWaitSet {
    journal: Arc<dyn EventJournal>,
    events: broadcast::Receiver<Arc<EventEnvelope>>,
    policy: DelegationWaitPolicy,
    session_id: String,
    /// The delegations still awaited, in the order they were asked for.
    ids: Vec<String>,
    /// The awaited delegations a steer parked. A later wait of the turn does
    /// not count them under its policy: they are reported one by one when
    /// reconciled, and waited for under the policy only at run end, when
    /// nothing else is awaited (as `Turn::suspended_delegations` was).
    parked: Vec<String>,
    /// `parked_notice` was asked: the kernel parked the set.
    noticed: std::cell::Cell<bool>,
    /// A `wait` is running; when the next call finds it still set, the wait
    /// was dropped and the set parked.
    polling: bool,
    recovery: Option<DelegationRecovery>,
    /// The receiver lagged since the journal was last read.
    lagged: bool,
    /// Outcomes found that were not reported yet: by a reconcile pass, or by
    /// a wait for a parked delegation (reported by the next reconcile).
    ready: VecDeque<WaitEventOutcome>,
    /// What the `all` policy has collected: the id and its line.
    collected: Vec<(String, String)>,
}

impl DelegationWaitSet {
    fn new(
        journal: Arc<dyn EventJournal>,
        events: broadcast::Receiver<Arc<EventEnvelope>>,
        policy: DelegationWaitPolicy,
        session_id: &str,
        ids: Vec<String>,
    ) -> Self {
        let mut set = Self {
            journal,
            events,
            policy,
            session_id: session_id.to_string(),
            ids: Vec::new(),
            parked: Vec::new(),
            noticed: std::cell::Cell::new(false),
            polling: false,
            recovery: None,
            lagged: false,
            ready: VecDeque::new(),
            collected: Vec::new(),
        };
        set.add(ids);
        set
    }

    fn awaits(&self, id: &str) -> bool {
        self.ids.iter().any(|awaited| awaited == id)
    }

    fn is_parked(&self, id: &str) -> bool {
        self.parked.iter().any(|parked| parked == id)
    }

    /// The awaited delegations a wait counts under the policy.
    fn active(&self) -> Vec<String> {
        self.ids
            .iter()
            .filter(|id| !self.is_parked(id))
            .cloned()
            .collect()
    }

    /// Parks what the set awaits when the kernel parked it (a steer, or the
    /// report of another set) since the last call. What the `all` policy had
    /// collected for the dropped wait is dropped with it, as before the
    /// split (deviations.md DEV-90).
    fn settle(&mut self) {
        let dropped = std::mem::take(&mut self.polling);
        if self.noticed.replace(false) || dropped {
            self.parked.clone_from(&self.ids);
            self.collected.clear();
        }
    }

    /// Keeps `outcome` of a parked delegation for the next reconcile.
    fn stash(&mut self, outcome: WaitEventOutcome) {
        if self.awaits(outcome.id()) && self.ready.iter().all(|o| o.id() != outcome.id()) {
            self.ready.push_back(outcome);
        }
    }

    /// Keeps the captured journal read, but remembers that lag or newer ids
    /// need one follow-up; starts a read when none is kept.
    fn sync_recovery(&mut self) {
        let lagged = std::mem::take(&mut self.lagged);
        if let Some(read) = self.recovery.as_mut() {
            read.dirty |= lagged || self.ids.iter().any(|id| !read.ids.contains(id));
        } else if !self.ids.is_empty() {
            self.recovery = Some(DelegationRecovery::new(
                self.journal.clone(),
                &self.session_id,
                self.ids.clone(),
            ));
        }
    }

    fn restart_recovery(&mut self) {
        self.recovery = Some(DelegationRecovery::new(
            self.journal.clone(),
            &self.session_id,
            self.ids.clone(),
        ));
    }

    fn forget(&mut self, id: &str) {
        self.ids.retain(|awaited| awaited != id);
        self.parked.retain(|parked| parked != id);
    }

    /// Counts `outcome` under the set's policy: the report when it meets the
    /// policy. `any` reports each outcome; `all` reports once nothing it
    /// counts is pending. An outcome of an id that is not awaited (any more)
    /// or parked is not counted.
    fn absorb(&mut self, outcome: &WaitEventOutcome) -> Option<WaitReport> {
        if !self.awaits(outcome.id()) || self.is_parked(outcome.id()) {
            return None;
        }
        self.forget(outcome.id());
        match self.policy {
            DelegationWaitPolicy::Any => Some(WaitReport {
                message: format_wait_outcome(outcome),
                ended: vec![outcome.id().to_string()],
            }),
            DelegationWaitPolicy::All => {
                self.collected
                    .push((outcome.id().to_string(), format_wait_all_item(outcome)));
                if !self.active().is_empty() {
                    return None;
                }
                let collected = std::mem::take(&mut self.collected);
                let items: Vec<String> = collected.iter().map(|(_, item)| item.clone()).collect();
                Some(WaitReport {
                    message: format_wait_all_summary(&items),
                    ended: collected.into_iter().map(|(id, _)| id).collect(),
                })
            }
        }
    }

    /// Counts `outcome` when it is one the wait counts, keeps it for the next
    /// reconcile when it is parked.
    fn take(&mut self, outcome: WaitEventOutcome) -> Option<WaitReport> {
        if self.is_parked(outcome.id()) {
            self.stash(outcome);
            return None;
        }
        self.absorb(&outcome)
    }

    /// The report of one outcome found while reconciling: a parked set tells
    /// the model each outcome as it ends, whatever the policy.
    fn individual(&mut self, outcome: &WaitEventOutcome) -> Option<WaitReport> {
        if !self.awaits(outcome.id()) {
            return None;
        }
        self.forget(outcome.id());
        Some(WaitReport {
            message: format_wait_outcome(outcome),
            ended: vec![outcome.id().to_string()],
        })
    }

    /// The wait under the policy, over what [`Self::active`] holds.
    async fn wait_for_policy(&mut self) -> WaitReport {
        let mut queued = std::mem::take(&mut self.ready);
        while let Some(outcome) = queued.pop_front() {
            if let Some(report) = self.take(outcome) {
                self.ready.extend(queued);
                return report;
            }
        }
        if self.active().is_empty() {
            return std::future::pending().await;
        }
        self.sync_recovery();
        loop {
            tokio::select! {
                biased;
                recovered = recovery_outcomes(&mut self.recovery) => {
                    let dirty = self.recovery.take().is_some_and(|read| read.dirty);
                    let (parked, counted): (Vec<_>, Vec<_>) = recovered
                        .into_iter()
                        .partition(|outcome| self.is_parked(outcome.id()));
                    for outcome in parked {
                        self.stash(outcome);
                    }
                    // `any` hands back the first outcome only; the others
                    // stay awaited.
                    for outcome in counted {
                        if let Some(report) = self.absorb(&outcome) {
                            return report;
                        }
                    }
                    if dirty && !self.ids.is_empty() {
                        self.restart_recovery();
                    }
                }
                event = self.events.recv() => {
                    let event = match event {
                        Ok(event) => event,
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if let Some(read) = &mut self.recovery {
                                read.dirty = true;
                            } else {
                                self.restart_recovery();
                            }
                            continue;
                        }
                        // The stream is gone: only the journal is left.
                        Err(broadcast::error::RecvError::Closed) => {
                            let outcomes = recovery_outcomes(&mut self.recovery).await;
                            for outcome in outcomes {
                                if let Some(report) = self.take(outcome) {
                                    return report;
                                }
                            }
                            return std::future::pending().await;
                        }
                    };
                    if event.session_id() != self.session_id {
                        continue;
                    }
                    if let Some(outcome) = match_wait_event(&self.ids, &event)
                        && let Some(report) = self.take(outcome)
                    {
                        return report;
                    }
                }
            }
        }
    }
}

#[async_trait]
impl WaitSet for DelegationWaitSet {
    fn pending(&self) -> Vec<String> {
        self.ids.clone()
    }

    /// A later ticket of the turn: what a steer parked stays parked, and the
    /// new delegations are the ones the next wait counts.
    fn add(&mut self, ids: Vec<String>) {
        self.settle();
        for id in ids {
            if !self.awaits(&id) {
                self.ids.push(id);
            }
        }
        self.sync_recovery();
    }

    /// The wait has no timer of its own: a stalled delegate is cancelled by
    /// the delegation orchestrator, and that cancellation arrives here like
    /// any other outcome.
    ///
    /// A wait with nothing new to count is the run-end wait for what a steer
    /// parked: it counts all of it under the policy. After an `any` report,
    /// the rest of a run-end wait stays owed (parked again), and the rest of
    /// an ordinary wait is not awaited any more; what a steer parked before
    /// stays parked.
    async fn wait(&mut self) -> WaitReport {
        self.settle();
        let run_end = self.active().is_empty() && !self.parked.is_empty();
        if run_end {
            self.parked.clear();
        }
        self.polling = true;
        let report = self.wait_for_policy().await;
        self.polling = false;
        if run_end {
            self.parked.clone_from(&self.ids);
        } else {
            let parked = self.parked.clone();
            if !parked.is_empty() {
                self.ids.retain(|id| parked.contains(id));
            }
        }
        report
    }

    async fn reconcile(&mut self, budget: Duration) -> Option<WaitReport> {
        self.settle();
        if self.ids.is_empty() {
            self.recovery = None;
            return None;
        }
        while let Some(outcome) = self.ready.pop_front() {
            if let Some(report) = self.individual(&outcome) {
                return Some(report);
            }
        }
        loop {
            let event = match self.events.try_recv() {
                Ok(event) => event,
                Err(broadcast::error::TryRecvError::Lagged(_)) => {
                    self.lagged = true;
                    continue;
                }
                Err(
                    broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed,
                ) => break,
            };
            if event.session_id() != self.session_id {
                continue;
            }
            // Kept, not reported at once: the journal phase below gets the
            // pass's whole budget, as it did when the live outcomes were
            // stored before the budget started.
            if let Some(outcome) = match_wait_event(&self.ids, &event) {
                self.stash(outcome);
            }
        }
        let unended = self
            .ids
            .iter()
            .any(|id| self.ready.iter().all(|outcome| outcome.id() != id));
        if unended {
            self.sync_recovery();
        } else {
            self.recovery = None;
        }
        // Both reads share a bounded budget, including across passes. What a
        // first read found is reported in this pass even when the follow-up
        // read outlives the budget (it goes on in the next pass).
        let budget = tokio::time::sleep(budget);
        tokio::pin!(budget);
        while self.recovery.is_some() {
            let outcomes = tokio::select! {
                biased;
                _ = &mut budget => break,
                outcomes = recovery_outcomes(&mut self.recovery) => outcomes,
            };
            let dirty = self.recovery.take().is_some_and(|read| read.dirty);
            for outcome in outcomes {
                if self.awaits(outcome.id()) && self.ready.iter().all(|o| o.id() != outcome.id()) {
                    self.ready.push_back(outcome);
                }
            }
            if !dirty || self.ids.is_empty() {
                break;
            }
            self.restart_recovery();
        }
        while let Some(outcome) = self.ready.pop_front() {
            if let Some(report) = self.individual(&outcome) {
                return Some(report);
            }
        }
        None
    }

    /// Lists the delegations of the wait the steer interrupted (all that is
    /// awaited for a run-end wait), as before the split.
    fn parked_notice(&self) -> String {
        self.noticed.set(true);
        let mut interrupted = self.active();
        if interrupted.is_empty() {
            interrupted.clone_from(&self.ids);
        }
        format!(
            "New user steering was received. Delegations still running and awaiting later reconciliation: {}",
            interrupted.join(", ")
        )
    }
}
