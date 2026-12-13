//! Activity watchdog of one running delegation.
//!
//! A delegate is stalled when its session emits no event for the configured
//! limit. The watchdog is a filtered subscription to the root's event fanout
//! with `tokio_stream`'s `timeout`: every event of the child session restarts
//! the clock. Nothing is sent to any model.

use querymt_agent_core::events::EventEnvelope;
use querymt_agent_runtime::elicitation::{
    PendingElicitationMap, has_pending_elicitation_for_session,
};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::time::Instant;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

/// Why a delegate was judged stalled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StallReport {
    /// The silence limit that expired (`wait_timeout_secs`).
    pub(crate) limit: Duration,
    /// Tag of the delegate's last event, `None` when it emitted none since the
    /// watch started.
    pub(crate) last_event: Option<&'static str>,
    /// Time since that event, or since the watch started when there was none.
    pub(crate) silent_for: Duration,
}

/// Seconds as the reason text shows them: whole when they are whole, rounded
/// to whole seconds from one second up, with decimals below that.
fn secs(d: Duration, exact: bool) -> String {
    if exact {
        d.as_secs_f64().to_string()
    } else if d >= Duration::from_secs(1) {
        (d.as_secs() + u64::from(d.subsec_millis() >= 500)).to_string()
    } else {
        format!("{:.1}", d.as_secs_f64())
    }
}

impl fmt::Display for StallReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let limit = secs(self.limit, true);
        write!(
            f,
            "no delegate activity for {limit}s (wait_timeout_secs = {limit}); "
        )?;
        match self.last_event {
            Some(tag) => write!(f, "last event {tag} {}s ago", secs(self.silent_for, false)),
            None => write!(f, "no event since the prompt was sent"),
        }
    }
}

/// Resolves with a [`StallReport`] once the session `child` has been silent for
/// `limit` and is not waiting for the user. Stays pending when `events` ends,
/// so the delegate's own prompt decides the outcome.
///
/// `pending` is the delegate's pending-question map when it runs in this
/// process. Without it, the delegate counts as waiting for the user when its
/// last event was a permission or elicitation request.
pub(crate) async fn stalled(
    events: broadcast::Receiver<Arc<EventEnvelope>>,
    child: &str,
    limit: Duration,
    pending: Option<PendingElicitationMap>,
) -> StallReport {
    let stream = BroadcastStream::new(events)
        .filter(|item| {
            item.as_ref()
                .map_or(true, |event| event.session_id() == child)
        })
        .timeout(limit);
    tokio::pin!(stream);

    let mut last_event: Option<&'static str> = None;
    let mut last_at = Instant::now();
    while let Some(item) = stream.next().await {
        match item {
            // A child event, or a lag: events were produced, so it is activity.
            Ok(Ok(event)) => {
                last_event = Some(event.kind().tag());
                last_at = Instant::now();
            }
            Ok(Err(_lagged)) => last_at = Instant::now(),
            Err(_elapsed) => {
                let waiting_for_user = match &pending {
                    Some(map) => has_pending_elicitation_for_session(map, child).await,
                    None => false,
                } || matches!(
                    last_event,
                    Some("permission_requested" | "elicitation_requested")
                );
                if !waiting_for_user {
                    return StallReport {
                        limit,
                        last_event,
                        silent_for: last_at.elapsed(),
                    };
                }
                // Quiet until the next child event (normally the answer),
                // which restarts the clock.
            }
        }
    }
    std::future::pending().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt_agent_core::events::{AgentEventKind, EphemeralEvent, EventOrigin};
    use querymt_agent_runtime::elicitation::PendingElicitation;
    use tokio::sync::oneshot;

    const LIMIT: Duration = Duration::from_secs(2);

    fn event(session: &str, kind: AgentEventKind) -> Arc<EventEnvelope> {
        Arc::new(EventEnvelope::Ephemeral(EphemeralEvent {
            session_id: session.into(),
            session_seq: 0,
            timestamp: 0,
            origin: EventOrigin::Local,
            source_node: None,
            kind,
        }))
    }

    fn tool_start(session: &str) -> Arc<EventEnvelope> {
        event(
            session,
            AgentEventKind::ToolCallStart {
                tool_call_id: "t".into(),
                tool_name: "shell".into(),
                arguments: "{}".into(),
            },
        )
    }

    fn tool_progress(session: &str) -> Arc<EventEnvelope> {
        event(
            session,
            AgentEventKind::ToolCallProgress {
                tool_call_id: "t".into(),
                tool_name: "shell".into(),
                progress: None,
                total: None,
                message: None,
            },
        )
    }

    fn permission_requested(session: &str) -> Arc<EventEnvelope> {
        event(
            session,
            AgentEventKind::PermissionRequested {
                permission_id: "p".into(),
                task_id: None,
                tool_name: "shell".into(),
                reason: "r".into(),
                tool_call_id: "t".into(),
                request: None,
            },
        )
    }

    fn permission_granted(session: &str) -> Arc<EventEnvelope> {
        event(
            session,
            AgentEventKind::PermissionGranted {
                permission_id: "p".into(),
                granted: true,
            },
        )
    }

    struct Watch {
        tx: broadcast::Sender<Arc<EventEnvelope>>,
        task: tokio::task::JoinHandle<StallReport>,
    }

    /// Starts the watchdog on `child` and lets it arm its timer.
    async fn watch(capacity: usize, pending: Option<PendingElicitationMap>) -> Watch {
        let (tx, rx) = broadcast::channel(capacity);
        let task = tokio::spawn(async move { stalled(rx, "child", LIMIT, pending).await });
        settle().await;
        Watch { tx, task }
    }

    async fn settle() {
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
    }

    async fn advance(d: Duration) {
        tokio::time::advance(d).await;
        settle().await;
    }

    impl Watch {
        fn send(&self, envelope: Arc<EventEnvelope>) {
            let _ = self.tx.send(envelope);
        }

        fn fired(&self) -> bool {
            self.task.is_finished()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn busy_delegate_outlives_the_limit() {
        let w = watch(16, None).await;
        for _ in 0..10 {
            advance(Duration::from_secs(1)).await;
            w.send(tool_progress("child"));
            settle().await;
        }
        assert!(!w.fired());
    }

    #[tokio::test(start_paused = true)]
    async fn tool_progress_keeps_a_long_call_alive() {
        let w = watch(16, None).await;
        w.send(tool_start("child"));
        for _ in 0..6 {
            advance(Duration::from_secs(1)).await;
            w.send(tool_progress("child"));
            settle().await;
        }
        assert!(!w.fired());
    }

    #[tokio::test(start_paused = true)]
    async fn silent_long_tool_call_is_cancelled() {
        let w = watch(16, None).await;
        w.send(tool_start("child"));
        settle().await;
        advance(Duration::from_secs(1)).await;
        assert!(!w.fired());
        advance(Duration::from_secs(1)).await;
        assert!(w.fired(), "silent for the limit");
        let report = w.task.await.unwrap();
        assert_eq!(report.last_event, Some("tool_call_start"));
        assert_eq!(report.limit, LIMIT);
        assert_eq!(report.silent_for, LIMIT);
    }

    #[tokio::test(start_paused = true)]
    async fn unanswered_permission_request() {
        let pending: PendingElicitationMap = Default::default();
        let (answer_tx, _answer_rx) = oneshot::channel();
        pending
            .lock()
            .await
            .insert("p".into(), PendingElicitation::for_test("child", answer_tx));
        let w = watch(16, Some(pending.clone())).await;
        w.send(permission_requested("child"));
        settle().await;
        advance(Duration::from_secs(10)).await;
        assert!(!w.fired(), "waiting for the user");

        // The user answers: the entry goes and the delegate emits again.
        pending.lock().await.clear();
        w.send(permission_granted("child"));
        settle().await;
        advance(Duration::from_secs(1)).await;
        assert!(!w.fired(), "the clock restarted with the answer");
        advance(Duration::from_secs(1)).await;
        assert!(w.fired(), "silent for the limit after the answer");
    }

    #[tokio::test(start_paused = true)]
    async fn unanswered_question() {
        // No pending map, as for a remote delegate: the last event decides.
        let w = watch(16, None).await;
        w.send(event(
            "child",
            AgentEventKind::ElicitationRequested {
                elicitation_id: "e".into(),
                session_id: "child".into(),
                message: "m".into(),
                requested_schema: serde_json::Value::Null,
                source: "test".into(),
            },
        ));
        settle().await;
        advance(Duration::from_secs(10)).await;
        assert!(!w.fired());
    }

    #[tokio::test(start_paused = true)]
    async fn other_sessions_do_not_reset_the_clock() {
        let w = watch(16, None).await;
        advance(Duration::from_secs(1)).await;
        w.send(tool_progress("other"));
        settle().await;
        advance(Duration::from_secs(1)).await;
        assert!(w.fired());
        let report = w.task.await.unwrap();
        assert_eq!(report.last_event, None);
    }

    #[tokio::test(start_paused = true)]
    async fn lag_counts_as_activity() {
        let w = watch(2, None).await;
        advance(Duration::from_secs(1)).await;
        // Overflow the channel before the watchdog polls again.
        for _ in 0..5 {
            w.send(tool_progress("other"));
        }
        settle().await;
        advance(Duration::from_secs(1)).await;
        assert!(!w.fired(), "the lag restarted the clock");
        advance(Duration::from_secs(1)).await;
        assert!(w.fired());
    }

    #[tokio::test(start_paused = true)]
    async fn closed_fanout_never_reports() {
        let Watch { tx, task } = watch(16, None).await;
        drop(tx);
        settle().await;
        advance(Duration::from_secs(100)).await;
        assert!(!task.is_finished());
    }

    #[test]
    fn stall_reason_names_the_limit_and_last_event() {
        let report = StallReport {
            limit: Duration::from_secs(600),
            last_event: Some("tool_call_start"),
            silent_for: Duration::from_secs(600),
        };
        assert_eq!(
            report.to_string(),
            "no delegate activity for 600s (wait_timeout_secs = 600); \
             last event tool_call_start 600s ago"
        );
    }

    #[test]
    fn stall_reason_without_any_event() {
        let report = StallReport {
            limit: Duration::from_secs(600),
            last_event: None,
            silent_for: Duration::from_secs(600),
        };
        assert_eq!(
            report.to_string(),
            "no delegate activity for 600s (wait_timeout_secs = 600); \
             no event since the prompt was sent"
        );
    }
}
