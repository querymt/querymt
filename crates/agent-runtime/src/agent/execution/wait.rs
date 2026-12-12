//! What a turn waits for after a tool call
//!
//! A finished call can hand the kernel a [`WaitTicket`]. The kernel groups the
//! tickets of a turn by waiter and keeps one [`WaitSet`] for each. It
//! suspends the turn on them, parks them when a steer arrives, reconciles
//! them before each request and waits for them again at run end. What a wait
//! matches, recovers and tells the model is the waiter's (the delegation
//! waiter is `delegation/wait.rs`).

use crate::agent::agent_config::AgentConfig;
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
pub(crate) struct OpenWait {
    waiter: Arc<dyn Waiter>,
    /// Wrapped so that a run holding it stays `Sync`: the tool wave shares
    /// the run by `&`. Only `&mut` access ever polls it.
    set: sync_wrapper::SyncWrapper<Box<dyn WaitSet>>,
}

impl OpenWait {
    /// A set of `waiter` for `ids`.
    pub(crate) fn open(waiter: Arc<dyn Waiter>, session_id: &str, ids: Vec<String>) -> Self {
        let set = waiter.open(session_id, ids);
        Self {
            waiter,
            set: sync_wrapper::SyncWrapper::new(set),
        }
    }

    fn set(&mut self) -> &mut dyn WaitSet {
        &mut **self.set.get_mut()
    }

    fn of(&self, waiter: &Arc<dyn Waiter>) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.waiter), Arc::as_ptr(waiter))
    }

    /// Whether the set still awaits something.
    pub(crate) fn owes(&mut self) -> bool {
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
pub(super) async fn transition_waiting_for_event(
    config: &AgentConfig,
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
pub(super) async fn reconcile_waits(
    config: &AgentConfig,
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
const RECONCILE_BUDGET: std::time::Duration = std::time::Duration::from_millis(50);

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

    type Receiver =
        tokio::sync::broadcast::Receiver<Arc<querymt_agent_core::events::EventEnvelope>>;

    /// The delegation waiter over the config's journal and a receiver the
    /// test subscribed before the wait began (the receiver of the first set).
    fn waiter(
        config: &AgentConfig,
        rx: Receiver,
        policy: crate::config::DelegationWaitPolicy,
    ) -> Arc<dyn Waiter> {
        crate::delegation::wait::waiter_over(config.event_sink.journal().clone(), rx, policy)
    }

    fn tickets_of(waiter: &Arc<dyn Waiter>, ids: &[&str]) -> Vec<WaitTicket> {
        ids.iter()
            .map(|id| WaitTicket {
                id: (*id).to_string(),
                waiter: waiter.clone(),
            })
            .collect()
    }

    /// What a steer does to a wait: a parked set for `ids`.
    fn park(turn: &mut Turn, session_id: &str, waiter: &Arc<dyn Waiter>, ids: &[&str]) {
        let ids = ids.iter().map(ToString::to_string).collect();
        turn.waits
            .push(OpenWait::open(waiter.clone(), session_id, ids));
    }

    fn parked_ids(turn: &mut Turn) -> Vec<String> {
        turn.waits
            .iter_mut()
            .flat_map(|open| open.set().pending())
            .collect()
    }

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
            let (config, exec, mut turn, _dir) = fixture().await;
            config
                .emit_event_persisted(&exec.session_id, stalled("stalled-child"))
                .await
                .unwrap();
            // Entered after the event: only the journal still has it.
            let rx = config.subscribe_events();
            let wait = tickets_of(&waiter(&config, rx, policy.clone()), &["stalled-child"]);
            let result = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                transition_waiting_for_event(&config, wait, &exec, &mut turn),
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
        let rx = config.subscribe_events();
        let waiter = waiter(&config, rx, Default::default());
        park(&mut turn, &exec.session_id, &waiter, &["quiet-child"]);
        // The watchdog cancels it while no wait is running.
        config
            .emit_event_persisted(&exec.session_id, stalled("quiet-child"))
            .await
            .unwrap();
        reconcile_waits(&config, &exec, &mut turn).await.unwrap();
        assert!(turn.waits.is_empty());
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(text.contains("Delegation cancelled"), "{text}");
        assert!(text.contains(STALL_REASON), "{text}");
    }

    /// The wait has no timer: however long a delegate runs, the wait ends only
    /// on its outcome.
    #[tokio::test]
    async fn waiting_does_not_cancel_an_active_delegate() {
        let (config, exec, mut turn, _dir) = fixture().await;
        let rx = config.subscribe_events();
        let wait = tickets_of(
            &waiter(&config, rx, crate::config::DelegationWaitPolicy::All),
            &["busy-child"],
        );
        tokio::time::pause();
        let waiting = transition_waiting_for_event(&config, wait, &exec, &mut turn);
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
                let (config, exec, mut turn, _dir) = fixture().await;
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
                let wait = tickets_of(&waiter(&config, rx, policy.clone()), &["finished-child"]);
                let result = tokio::time::timeout(
                    std::time::Duration::from_millis(200),
                    transition_waiting_for_event(&config, wait, &exec, &mut turn),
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
            let (config, exec, mut turn, _dir) = fixture().await;
            let rx = config.subscribe_events();
            let mut lag_witness = config.subscribe_events();
            let wait = tickets_of(&waiter(&config, rx, policy), &["mid-wait-child"]);
            let waiting = transition_waiting_for_event(&config, wait, &exec, &mut turn);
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
            let gate = Arc::new(TerminalReadGate::new(
                config.event_sink.journal().clone(),
                0,
            ));
            config.event_sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
                gate.clone(),
                Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
            ));
            let rx = config.subscribe_events();
            let wait = tickets_of(
                &waiter(&config, rx, crate::config::DelegationWaitPolicy::All),
                &["stalled-child"],
            );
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
                transition_waiting_for_event(&config, wait, &exec, &mut turn),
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
                let gate = gated_sink(&mut config, usize::from(lag));
                let rx = config.subscribe_events();
                let wait = tickets_of(&waiter(&config, rx, policy.clone()), &["live-child"]);
                let waiting = transition_waiting_for_event(&config, wait, &exec, &mut turn);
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
        let gate = gated_sink(&mut config, 0);
        let rx = config.subscribe_events();
        let wait = tickets_of(
            &waiter(&config, rx, crate::config::DelegationWaitPolicy::All),
            &["a", "b"],
        );
        let waiting = transition_waiting_for_event(&config, wait, &exec, &mut turn);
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
                let gate = gated_sink(&mut config, usize::MAX);
                let rx = config.subscribe_events();
                let wait = tickets_of(&waiter(&config, rx, policy.clone()), &["retry-child"]);
                if !lag {
                    gate.failures.store(1, Ordering::SeqCst);
                }
                let waiting = transition_waiting_for_event(&config, wait, &exec, &mut turn);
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
        let rx = config.subscribe_events();
        park(
            &mut turn,
            &exec.session_id,
            &waiter(&config, rx, Default::default()),
            &["saved"],
        );
        gate.failures.store(1, Ordering::SeqCst);
        reconcile_waits(&config, &exec, &mut turn)
            .await
            .expect("transient read must not fail BeforeModel");
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        reconcile_waits(&config, &exec, &mut turn).await.unwrap();
        assert!(
            turn.waits.is_empty(),
            "pending IDs must survive and retry durable recovery"
        );
    }

    #[tokio::test]
    async fn suspended_live_progress_does_not_wait_for_stalled_recovery() {
        let (mut config, exec, mut turn, _dir) = fixture().await;
        let gate = gated_sink(&mut config, 0);
        let rx = config.subscribe_events();
        park(
            &mut turn,
            &exec.session_id,
            &waiter(&config, rx, Default::default()),
            &["live"],
        );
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
                    reconcile_waits(&config, &exec, &mut turn)
                )
                .await,
                Ok(Ok(_))
            ),
            "BeforeModel blocked by a supplementary recovery read"
        );
        assert!(turn.waits.is_empty());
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
            let gate = gated_sink(&mut config, 0);
            gate.snapshot_before_wait.store(true, Ordering::SeqCst);
            let rx = config.subscribe_events();
            let mut witness = config.subscribe_events();
            let wait = tickets_of(&waiter(&config, rx, policy), &["lost-after-snapshot"]);
            let waiting = transition_waiting_for_event(&config, wait, &exec, &mut turn);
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
        let rx = config.subscribe_events();
        park(
            &mut turn,
            &exec.session_id,
            &waiter(&config, rx, Default::default()),
            &["older"],
        );
        tokio::time::timeout(
            std::time::Duration::from_millis(150),
            reconcile_waits(&config, &exec, &mut turn),
        )
        .await
        .unwrap()
        .unwrap();
        turn.waits[0].set().add(vec!["newer".into()]);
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
        reconcile_waits(&config, &exec, &mut turn).await.unwrap();
        assert_eq!(
            gate.reads.load(Ordering::SeqCst),
            1,
            "boundaries must retain the in-flight read"
        );
        gate.blocking.store(false, Ordering::SeqCst);
        gate.release.notify_one();
        reconcile_waits(&config, &exec, &mut turn).await.unwrap();
        assert!(
            turn.waits.is_empty(),
            "lag and new IDs must survive the old query result"
        );
        assert_eq!(gate.reads.load(Ordering::SeqCst), 2);
    }

    /// What a first journal read found is reported in the same pass, even when
    /// the follow-up read (for an id added meanwhile) outlives the budget.
    #[tokio::test]
    async fn outcome_of_a_first_read_is_reported_while_the_follow_up_read_is_slow() {
        use std::sync::atomic::Ordering;
        let (mut config, exec, mut turn, _dir) = fixture().await;
        let gate = gated_sink(&mut config, 1);
        completed(&config, &exec.session_id, "older").await;
        let rx = config.subscribe_events();
        park(
            &mut turn,
            &exec.session_id,
            &waiter(&config, rx, Default::default()),
            &["older"],
        );
        // Added before the first read ran: it needs a follow-up read.
        turn.waits[0].set().add(vec!["newer".into()]);
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            reconcile_waits(&config, &exec, &mut turn),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            gate.reads.load(Ordering::SeqCst),
            2,
            "the follow-up read runs"
        );
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(text.contains("Delegation ID: older"), "{text}");
        assert_eq!(parked_ids(&mut turn), ["newer"]);
    }

    #[tokio::test]
    async fn duplicate_live_and_recovered_outcomes_are_summarised_once() {
        use std::sync::atomic::Ordering;
        let (mut config, exec, mut turn, _dir) = fixture().await;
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
        let rx = config.subscribe_events();
        let wait = tickets_of(
            &waiter(&config, rx, crate::config::DelegationWaitPolicy::All),
            &["a", "b"],
        );
        let waiting = transition_waiting_for_event(&config, wait, &exec, &mut turn);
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
            let gate = gated_sink(&mut config, usize::MAX);
            gate.failures.store(usize::MAX, Ordering::SeqCst);
            let rx = config.subscribe_events();
            let wait = tickets_of(
                &waiter(&config, rx, crate::config::DelegationWaitPolicy::All),
                &["pending"],
            );
            let waiting = transition_waiting_for_event(&config, wait, &exec, &mut turn);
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
        let rx = config.subscribe_events();
        park(
            &mut turn,
            &exec.session_id,
            &waiter(&config, rx, Default::default()),
            &["pending"],
        );
        tokio::time::timeout(
            std::time::Duration::from_millis(150),
            reconcile_waits(&config, &exec, &mut turn),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(parked_ids(&mut turn), vec!["pending".to_string()]);
        exec.cancellation_token.cancel();
        reconcile_waits(&config, &exec, &mut turn).await.unwrap();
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
            let gate = gated_sink(&mut config, usize::MAX);
            gate.failures.store(usize::MAX, Ordering::SeqCst);
            let inbox = Arc::new(crate::agent::turn_control::SteeringInbox::new(
                querymt_agent_core::model::TurnId::new(),
            ));
            exec.steering = Some(inbox.clone());
            let rx = config.subscribe_events();
            let wait = tickets_of(&waiter(&config, rx, policy.clone()), &["a", "b"]);
            {
                let waiting = transition_waiting_for_event(&config, wait, &exec, &mut turn);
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
            let suspended = parked_ids(&mut turn);
            assert!(suspended.contains(&"b".to_string()));
            assert_eq!(
                suspended.contains(&"a".to_string()),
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
            reconcile_waits(&config, &exec, &mut turn).await.unwrap();
            assert!(turn.waits.is_empty());
        }
    }

    /// A run-end wait under `any` ends on its first outcome; the delegation it
    /// did not report stays owed to the run. An ordinary wait hands nothing back.
    #[tokio::test]
    async fn run_end_wait_under_any_hands_back_the_unreported_delegations() {
        for run_end_wait in [true, false] {
            let (config, exec, mut turn, _dir) = fixture().await;
            turn.run_end_wait = run_end_wait;
            let rx = config.subscribe_events();
            let wait = tickets_of(
                &waiter(&config, rx, crate::config::DelegationWaitPolicy::Any),
                &["a", "b"],
            );
            config.event_sink.emit_ephemeral(
                &exec.session_id,
                AgentEventKind::DelegationCompleted {
                    delegation_id: "a".into(),
                    result: Some("a".into()),
                },
            );
            let step = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                transition_waiting_for_event(&config, wait, &exec, &mut turn),
            )
            .await
            .expect("the wait ends on the first outcome")
            .unwrap();
            assert!(matches!(step, Step::Continue(Stage::BeforeRequest)));
            assert!(!turn.run_end_wait, "the flag is consumed by the wait");
            let parked = parked_ids(&mut turn);
            assert_eq!(
                parked.contains(&"b".to_string()),
                run_end_wait,
                "run_end_wait = {run_end_wait}"
            );
            assert!(!parked.contains(&"a".to_string()));
        }
    }

    #[tokio::test]
    async fn live_completion_still_propagates_real_wait_message_write_failure() {
        let (mut config, exec, mut turn, _dir) = fixture().await;
        let gate = gated_sink(&mut config, 0);
        let rx = config.subscribe_events();
        let wait = tickets_of(&waiter(&config, rx, Default::default()), &["live"]);
        let waiting = transition_waiting_for_event(&config, wait, &exec, &mut turn);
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
        // Subscribed after the event: only the journal has it.
        let rx = config.subscribe_events();
        park(
            &mut turn,
            &exec.session_id,
            &waiter(&config, rx, Default::default()),
            &["finished-child"],
        );
        reconcile_waits(&config, &exec, &mut turn).await.unwrap();
        assert!(
            turn.waits.is_empty(),
            "durable result must resolve suspended steering wait"
        );
    }

    // ── A later wait of a turn whose earlier wait a steer parked ──────────
    // As before the split (`Turn::suspended_delegations`): the parked
    // delegations are not counted by a later wait's policy, they stay owed
    // to the run and are reported one by one when reconciled.

    /// Gives the run a steer that is pending, so the next wait parks at once.
    async fn pending_steer(exec: &mut TurnEnv) {
        let inbox = Arc::new(crate::agent::turn_control::SteeringInbox::new(
            querymt_agent_core::model::TurnId::new(),
        ));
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
        exec.steering = Some(inbox);
    }

    async fn completed(config: &AgentConfig, session_id: &str, id: &str) {
        config
            .emit_event_persisted(
                session_id,
                AgentEventKind::DelegationCompleted {
                    delegation_id: id.into(),
                    result: Some(format!("result of {id}")),
                },
            )
            .await
            .unwrap();
    }

    /// Steers the wait for `parked` and leaves the run without steering.
    async fn park_by_steer(
        config: &AgentConfig,
        exec: &mut TurnEnv,
        turn: &mut Turn,
        waiter: &Arc<dyn Waiter>,
        parked: &[&str],
    ) {
        pending_steer(exec).await;
        let step = transition_waiting_for_event(config, tickets_of(waiter, parked), exec, turn)
            .await
            .unwrap();
        assert!(matches!(step, Step::Continue(Stage::BeforeRequest)));
        exec.steering = None;
    }

    #[tokio::test]
    async fn all_wait_after_a_steer_does_not_wait_for_the_parked_delegations() {
        let (config, mut exec, mut turn, _dir) = fixture().await;
        let rx = config.subscribe_events();
        let waiter = waiter(&config, rx, crate::config::DelegationWaitPolicy::All);
        park_by_steer(&config, &mut exec, &mut turn, &waiter, &["b"]).await;
        completed(&config, &exec.session_id, "b").await;
        completed(&config, &exec.session_id, "e").await;
        let step = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            transition_waiting_for_event(&config, tickets_of(&waiter, &["e"]), &exec, &mut turn),
        )
        .await
        .expect("the wait ends when its own delegations ended")
        .unwrap();
        assert!(matches!(step, Step::Continue(Stage::BeforeRequest)));
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(text.contains("- e: completed (result of e)"), "{text}");
        assert!(!text.contains("- b:"), "{text}");
        assert_eq!(parked_ids(&mut turn), ["b"]);
        reconcile_waits(&config, &exec, &mut turn).await.unwrap();
        assert!(turn.waits.is_empty());
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(text.contains("Delegation ID: b"), "{text}");
    }

    #[tokio::test]
    async fn any_wait_after_a_steer_keeps_the_parked_delegations_owed() {
        let (config, mut exec, mut turn, _dir) = fixture().await;
        let rx = config.subscribe_events();
        let waiter = waiter(&config, rx, crate::config::DelegationWaitPolicy::Any);
        park_by_steer(&config, &mut exec, &mut turn, &waiter, &["b"]).await;
        // `b` ends first, but only `e` is what this wait counts.
        completed(&config, &exec.session_id, "b").await;
        completed(&config, &exec.session_id, "e").await;
        let step = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            transition_waiting_for_event(&config, tickets_of(&waiter, &["e"]), &exec, &mut turn),
        )
        .await
        .expect("the wait ends on its own outcome")
        .unwrap();
        assert!(matches!(step, Step::Continue(Stage::BeforeRequest)));
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(text.contains("Delegation ID: e"), "{text}");
        assert_eq!(
            parked_ids(&mut turn),
            ["b"],
            "the parked delegation is still owed"
        );
        reconcile_waits(&config, &exec, &mut turn).await.unwrap();
        assert!(turn.waits.is_empty());
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(text.contains("Delegation ID: b"), "{text}");
    }

    #[tokio::test]
    async fn parked_notice_names_the_delegations_of_the_interrupted_wait() {
        let (config, mut exec, mut turn, _dir) = fixture().await;
        let rx = config.subscribe_events();
        let waiter = waiter(&config, rx, Default::default());
        park_by_steer(&config, &mut exec, &mut turn, &waiter, &["b"]).await;
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(
            text.contains("awaiting later reconciliation: b\""),
            "{text}"
        );
        park_by_steer(&config, &mut exec, &mut turn, &waiter, &["e"]).await;
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(
            text.contains("awaiting later reconciliation: e\""),
            "{text}"
        );
        let mut parked = parked_ids(&mut turn);
        parked.sort();
        assert_eq!(parked, ["b", "e"]);
    }

    /// What an `all` wait collected before a steer parked it is dropped with
    /// it: the run-end summary lists what ended in the run-end wait
    /// (deviations.md DEV-90).
    ///
    /// This pins a known defect, kept for behaviour parity with the code
    /// before the split; it is not the contract (design D6: a dropped `wait`
    /// loses no outcome). Under `all`, a delegate that finished before the
    /// steer is never reported to the parent model. Follow-up (design, Open
    /// Questions; DEV-90 option (B)): report the collected outcomes at the
    /// next reconcile. That fix changes this test on purpose.
    #[tokio::test]
    async fn steer_drops_what_an_all_wait_collected() {
        let (config, mut exec, mut turn, _dir) = fixture().await;
        let rx = config.subscribe_events();
        let waiter = waiter(&config, rx, crate::config::DelegationWaitPolicy::All);
        let inbox = Arc::new(crate::agent::turn_control::SteeringInbox::new(
            querymt_agent_core::model::TurnId::new(),
        ));
        exec.steering = Some(inbox.clone());
        {
            let waiting = transition_waiting_for_event(
                &config,
                tickets_of(&waiter, &["a", "b"]),
                &exec,
                &mut turn,
            );
            tokio::pin!(waiting);
            completed(&config, &exec.session_id, "a").await;
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(200), &mut waiting)
                    .await
                    .is_err()
            );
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
            let step = tokio::time::timeout(std::time::Duration::from_secs(5), &mut waiting)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(step, Step::Continue(Stage::BeforeRequest)));
        }
        exec.steering = None;
        assert_eq!(parked_ids(&mut turn), ["b"]);
        completed(&config, &exec.session_id, "b").await;
        turn.run_end_wait = true;
        let step = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            transition_waiting_for_event(&config, Vec::new(), &exec, &mut turn),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(matches!(step, Step::Continue(Stage::BeforeRequest)));
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(text.contains("- b: completed (result of b)"), "{text}");
        assert!(!text.contains("- a:"), "{text}");
        assert!(turn.waits.is_empty());
    }

    // ── What the kernel keeps, with a fake `WaitSet` ──────────────────────

    use async_trait::async_trait;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use std::time::Duration;

    #[derive(Default)]
    struct Shared {
        opens: AtomicUsize,
        adds: Mutex<Vec<String>>,
        budgets: Mutex<Vec<Duration>>,
    }

    /// A waiter whose sets report once, when told to, and otherwise wait
    /// forever.
    struct FakeWaiter {
        shared: Arc<Shared>,
        report: Mutex<Option<WaitReport>>,
        /// The first reconcile pass reads slower than its budget.
        slow_first_reconcile: bool,
    }

    impl FakeWaiter {
        fn new(shared: &Arc<Shared>) -> Arc<Self> {
            Arc::new(Self {
                shared: shared.clone(),
                report: Mutex::new(None),
                slow_first_reconcile: false,
            })
        }
    }

    impl Waiter for FakeWaiter {
        fn open(&self, _session_id: &str, ids: Vec<String>) -> Box<dyn WaitSet> {
            self.shared.opens.fetch_add(1, AtomicOrdering::SeqCst);
            Box::new(FakeSet {
                ids,
                shared: self.shared.clone(),
                report: self.report.lock().unwrap().take(),
                slow_first_reconcile: self.slow_first_reconcile,
                reconciles: 0,
            })
        }
    }

    struct FakeSet {
        ids: Vec<String>,
        shared: Arc<Shared>,
        report: Option<WaitReport>,
        slow_first_reconcile: bool,
        reconciles: usize,
    }

    #[async_trait]
    impl WaitSet for FakeSet {
        fn pending(&self) -> Vec<String> {
            self.ids.clone()
        }

        fn add(&mut self, ids: Vec<String>) {
            self.shared.adds.lock().unwrap().extend(ids.clone());
            self.ids.extend(ids);
        }

        async fn wait(&mut self) -> WaitReport {
            match self.report.take() {
                Some(report) => {
                    self.ids.retain(|id| !report.ended.contains(id));
                    report
                }
                None => std::future::pending().await,
            }
        }

        async fn reconcile(&mut self, budget: Duration) -> Option<WaitReport> {
            self.shared.budgets.lock().unwrap().push(budget);
            self.reconciles += 1;
            if self.slow_first_reconcile && self.reconciles == 1 {
                // The read outlived the pass's budget: it goes on in the next.
                return None;
            }
            let ended = std::mem::take(&mut self.ids);
            (!ended.is_empty()).then(|| WaitReport {
                message: "fake reconciled".into(),
                ended,
            })
        }

        fn parked_notice(&self) -> String {
            format!("fake parked: {}", self.ids.join(","))
        }
    }

    fn fake_ticket(waiter: &Arc<FakeWaiter>, id: &str) -> WaitTicket {
        let waiter: Arc<dyn Waiter> = waiter.clone();
        WaitTicket {
            id: id.into(),
            waiter,
        }
    }

    /// A steer parks the open sets (the same objects, with what they still
    /// await) and tells the model what the set says in `parked_notice`.
    #[tokio::test]
    async fn wait_set_is_parked_on_a_steer() {
        let (config, mut exec, mut turn, _dir) = fixture().await;
        let inbox = Arc::new(crate::agent::turn_control::SteeringInbox::new(
            querymt_agent_core::model::TurnId::new(),
        ));
        exec.steering = Some(inbox.clone());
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
        let shared = Arc::new(Shared::default());
        let waiter = FakeWaiter::new(&shared);
        let wait = vec![fake_ticket(&waiter, "a"), fake_ticket(&waiter, "b")];
        let step = transition_waiting_for_event(&config, wait, &exec, &mut turn)
            .await
            .unwrap();
        assert!(matches!(step, Step::Continue(Stage::BeforeRequest)));
        assert_eq!(parked_ids(&mut turn), ["a", "b"]);
        assert_eq!(shared.opens.load(AtomicOrdering::SeqCst), 1);
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(text.contains("fake parked: a,b"), "{text}");
        assert_eq!(
            inbox.pending_count().await,
            1,
            "waiting must not consume accepted steering"
        );
    }

    /// A pass has one budget. A read that is slower than it ends in no
    /// report, the set stays parked and a later pass reports it.
    #[tokio::test]
    async fn reconcile_read_slower_than_its_budget_finishes_in_a_later_pass() {
        let (config, exec, mut turn, _dir) = fixture().await;
        let shared = Arc::new(Shared::default());
        let waiter: Arc<dyn Waiter> = Arc::new(FakeWaiter {
            shared: shared.clone(),
            report: Mutex::new(None),
            slow_first_reconcile: true,
        });
        turn.waits.push(OpenWait::open(
            waiter,
            &exec.session_id,
            vec!["slow".into()],
        ));
        let stored = turn.history.as_slice().len();

        reconcile_waits(&config, &exec, &mut turn).await.unwrap();
        assert_eq!(turn.history.as_slice().len(), stored, "nothing ended yet");
        assert_eq!(parked_ids(&mut turn), ["slow"], "the set is kept");

        reconcile_waits(&config, &exec, &mut turn).await.unwrap();
        assert!(turn.waits.is_empty(), "the later pass reported it");
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(text.contains("fake reconciled"), "{text}");
        let budgets = shared.budgets.lock().unwrap().clone();
        assert!(budgets.iter().all(|budget| *budget <= RECONCILE_BUDGET));
    }

    /// The kernel opens one set for every ticket of a waiter.
    #[tokio::test]
    async fn tickets_of_one_waiter_share_one_set() {
        let (config, exec, mut turn, _dir) = fixture().await;
        let shared = Arc::new(Shared::default());
        let waiter = FakeWaiter::new(&shared);
        let other = FakeWaiter::new(&shared);
        *waiter.report.lock().unwrap() = Some(WaitReport {
            message: "fake ended".into(),
            ended: vec!["a1".into()],
        });
        let tickets = vec![
            fake_ticket(&waiter, "a1"),
            fake_ticket(&other, "b1"),
            fake_ticket(&waiter, "a2"),
        ];
        let step = transition_waiting_for_event(&config, tickets, &exec, &mut turn)
            .await
            .unwrap();
        assert!(matches!(step, Step::Continue(Stage::BeforeRequest)));
        // One set for `waiter` (a1 asked for at open, a2 added) and one for
        // `other`.
        assert_eq!(shared.opens.load(AtomicOrdering::SeqCst), 2);
        assert_eq!(*shared.adds.lock().unwrap(), ["a2"]);
        // The set of `waiter` reported; the other is still owed and parked.
        assert_eq!(parked_ids(&mut turn), ["b1"]);
    }

    /// What `WaitCondition::merge` did for two delegations (kept under its
    /// name): tickets of the same waiter in one batch are one wait for both
    /// ids, and no ticket is no wait.
    #[tokio::test]
    async fn test_wait_condition_merge() {
        let (config, exec, mut turn, _dir) = fixture().await;
        let shared = Arc::new(Shared::default());
        let waiter = FakeWaiter::new(&shared);
        *waiter.report.lock().unwrap() = Some(WaitReport {
            message: "fake ended".into(),
            ended: vec!["del-1".into(), "del-2".into()],
        });
        let tickets = vec![fake_ticket(&waiter, "del-1"), fake_ticket(&waiter, "del-2")];
        let _ = transition_waiting_for_event(&config, tickets, &exec, &mut turn)
            .await
            .unwrap();
        assert_eq!(shared.opens.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(*shared.adds.lock().unwrap(), ["del-2"]);

        let step = transition_waiting_for_event(&config, Vec::new(), &exec, &mut turn)
            .await
            .unwrap();
        assert!(matches!(step, Step::Continue(Stage::BeforeRequest)));
        assert_eq!(
            shared.opens.load(AtomicOrdering::SeqCst),
            1,
            "no ticket, no set"
        );
    }

    /// A run end deferred for parked sets waits for them again: the set that
    /// reports is dropped once it awaits nothing, and one that still awaits
    /// something goes back.
    #[tokio::test]
    async fn wait_resumes_at_run_end() {
        let (config, exec, mut turn, _dir) = fixture().await;
        let shared = Arc::new(Shared::default());
        let waiter = FakeWaiter::new(&shared);
        *waiter.report.lock().unwrap() = Some(WaitReport {
            message: "fake ended at run end".into(),
            ended: vec!["a".into()],
        });
        let parked: Arc<dyn Waiter> = waiter.clone();
        turn.waits.push(OpenWait::open(
            parked,
            &exec.session_id,
            vec!["a".into(), "b".into()],
        ));
        turn.run_end_wait = true;
        let step = transition_waiting_for_event(&config, Vec::new(), &exec, &mut turn)
            .await
            .unwrap();
        assert!(matches!(step, Step::Continue(Stage::BeforeRequest)));
        assert!(!turn.run_end_wait, "the flag is consumed by the wait");
        let text = last_message_text(&config, &exec.session_id).await;
        assert!(text.contains("fake ended at run end"), "{text}");
        assert_eq!(
            parked_ids(&mut turn),
            ["b"],
            "what it did not report goes back"
        );
    }
}
