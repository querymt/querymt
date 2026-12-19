use crate::acp::protocol::ContentBlock;
use querymt_agent_core::model::TurnId;
use querymt_agent_core::slash::builtin::Submission;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, Notify};
use tokio_util::sync::CancellationToken;

pub const MAX_STEERING_MESSAGES: usize = 32;
pub const MAX_STEERING_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_STEERING_INPUT_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputDelivery {
    Steer,
    Queue,
}

impl From<InputDelivery> for Submission {
    fn from(delivery: InputDelivery) -> Self {
        match delivery {
            InputDelivery::Steer => Submission::Steer,
            InputDelivery::Queue => Submission::Turn,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitInput {
    pub session_id: String,
    #[serde(default)]
    pub client_input_id: Option<String>,
    #[serde(default)]
    pub expected_run_id: Option<String>,
    pub delivery: InputDelivery,
    pub prompt: Vec<ContentBlock>,
}

#[typeshare::typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "data", rename_all = "snake_case")]
pub enum SubmitInputResult {
    Steered {
        run_id: String,
        input_id: String,
        position: u32,
    },
    Queued {
        input_id: String,
        position: u32,
    },
    Started {
        run_id: String,
        input_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunPhase {
    Starting,
    Model,
    Tools,
    Waiting,
    Closing,
}

/// What a run tells its session actor about itself: the phase it is in and a
/// revision that moves when something else the actor publishes changed (the
/// steering inbox drained). Sent through a `watch` channel, so a burst of
/// changes reaches the actor as the latest value, not as every step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunSignal {
    pub phase: RunPhase,
    pub revision: u64,
}

impl RunSignal {
    /// The signal of a run that has not reported yet.
    pub fn starting() -> Self {
        Self {
            phase: RunPhase::Starting,
            revision: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TurnControlError {
    #[error("there is no active run to steer")]
    NoActiveRun,
    #[error("expected_run_id is required for steering")]
    ExpectedRunIdRequired,
    #[error("active run mismatch: expected {expected}, active {active}")]
    RunMismatch { expected: TurnId, active: TurnId },
    #[error("run {run_id} is closing and no longer accepts steering")]
    RunClosing { run_id: TurnId },
    #[error("steering queue is full")]
    QueueFull,
    #[error("steering input is too large ({bytes} bytes, maximum {max_bytes})")]
    InputTooLarge { bytes: usize, max_bytes: usize },
    #[error("submission session mismatch: expected {expected}, received {received}")]
    SessionMismatch { expected: String, received: String },
}

impl TurnControlError {
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::NoActiveRun => "no_active_run",
            Self::ExpectedRunIdRequired => "expected_run_id_required",
            Self::RunMismatch { .. } => "run_mismatch",
            Self::RunClosing { .. } => "run_closing",
            Self::QueueFull => "queue_full",
            Self::InputTooLarge { .. } => "input_too_large",
            Self::SessionMismatch { .. } => "session_mismatch",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SteeringInput {
    pub input_id: String,
    pub client_input_id: Option<String>,
    pub blocks: Vec<ContentBlock>,
    pub accepted_at_ms: u64,
}

#[derive(Debug)]
struct SteeringInboxState {
    accepting: bool,
    total_bytes: usize,
    pending: VecDeque<SteeringInput>,
}

#[derive(Debug)]
pub struct SteeringInbox {
    run_id: TurnId,
    state: Mutex<SteeringInboxState>,
    changed: Notify,
}

impl SteeringInbox {
    pub fn new(run_id: TurnId) -> Self {
        Self {
            run_id,
            state: Mutex::new(SteeringInboxState {
                accepting: true,
                total_bytes: 0,
                pending: VecDeque::new(),
            }),
            changed: Notify::new(),
        }
    }

    pub async fn push(
        &self,
        input_id: String,
        client_input_id: Option<String>,
        blocks: Vec<ContentBlock>,
    ) -> Result<usize, TurnControlError> {
        let bytes = serde_json::to_vec(&blocks)
            .map(|value| value.len())
            .unwrap_or(usize::MAX);
        if bytes > MAX_STEERING_INPUT_BYTES {
            return Err(TurnControlError::InputTooLarge {
                bytes,
                max_bytes: MAX_STEERING_INPUT_BYTES,
            });
        }

        let mut state = self.state.lock().await;
        if !state.accepting {
            return Err(TurnControlError::RunClosing {
                run_id: self.run_id,
            });
        }
        if state.pending.len() >= MAX_STEERING_MESSAGES
            || state.total_bytes.saturating_add(bytes) > MAX_STEERING_BYTES
        {
            return Err(TurnControlError::QueueFull);
        }
        state.total_bytes += bytes;
        state.pending.push_back(SteeringInput {
            input_id,
            client_input_id,
            blocks,
            accepted_at_ms: now_ms(),
        });
        let position = state.pending.len();
        drop(state);
        self.changed.notify_one();
        Ok(position)
    }

    pub async fn drain(&self) -> Vec<SteeringInput> {
        let mut state = self.state.lock().await;
        state.total_bytes = 0;
        state.pending.drain(..).collect()
    }

    pub async fn pending_count(&self) -> usize {
        self.state.lock().await.pending.len()
    }

    pub async fn begin_closing_and_drain(&self) -> Vec<SteeringInput> {
        let mut state = self.state.lock().await;
        state.accepting = false;
        state.total_bytes = 0;
        state.pending.drain(..).collect()
    }

    /// The run is about to complete: close the inbox if nothing is waiting,
    /// atomically with any concurrent [`Self::push`]. If something is
    /// waiting, take it and leave the inbox open: the run applies it and goes
    /// on, and must keep accepting steering while it does. So every push is
    /// either applied by this run or refused with `RunClosing`, never
    /// accepted and then lost, and an inbox never reopens once closed (by
    /// cancellation, or here).
    pub async fn close_if_empty(&self) -> Vec<SteeringInput> {
        let mut state = self.state.lock().await;
        if state.pending.is_empty() {
            state.accepting = false;
            return Vec::new();
        }
        state.total_bytes = 0;
        state.pending.drain(..).collect()
    }

    /// Withdraw the pending steer `input_id` before the run takes it. The
    /// inbox stays locked while `commit` records the withdrawal, so a
    /// concurrent drain or close either took the steer first (`Ok(None)`) or
    /// waits and never sees it. When `commit` fails the steer stays pending.
    /// Its bytes are given back to the inbox's budget.
    pub async fn withdraw<F, Fut, E>(
        &self,
        input_id: &str,
        commit: F,
    ) -> Result<Option<SteeringInput>, E>
    where
        F: FnOnce(&SteeringInput) -> Fut,
        Fut: std::future::Future<Output = Result<(), E>>,
    {
        let mut state = self.state.lock().await;
        let Some(at) = state
            .pending
            .iter()
            .position(|input| input.input_id == input_id)
        else {
            return Ok(None);
        };
        commit(&state.pending[at]).await?;
        let Some(input) = state.pending.remove(at) else {
            return Ok(None);
        };
        let bytes = serde_json::to_vec(&input.blocks).map_or(0, |value| value.len());
        state.total_bytes = state.total_bytes.saturating_sub(bytes);
        Ok(Some(input))
    }

    /// Whether a push would be accepted (unless the inbox is full).
    pub async fn is_accepting(&self) -> bool {
        self.state.lock().await.accepting
    }

    pub async fn discard(&self) -> Vec<SteeringInput> {
        self.begin_closing_and_drain().await
    }

    pub async fn notified(&self) {
        self.changed.notified().await;
    }
}

#[derive(Debug, Clone)]
pub struct ActiveRun {
    pub run_id: TurnId,
    pub generation: u64,
    pub cancellation: CancellationToken,
    pub steering: Arc<SteeringInbox>,
    pub phase: RunPhase,
    pub started_at_ms: u64,
}

impl ActiveRun {
    pub fn new(run_id: TurnId, generation: u64, cancellation: CancellationToken) -> Self {
        Self {
            steering: Arc::new(SteeringInbox::new(run_id)),
            run_id,
            generation,
            cancellation,
            phase: RunPhase::Starting,
            started_at_ms: now_ms(),
        }
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::protocol::TextContent;

    fn text(value: &str) -> Vec<ContentBlock> {
        vec![ContentBlock::Text(TextContent::new(value))]
    }

    #[test]
    fn delivery_maps_onto_submission() {
        assert_eq!(Submission::from(InputDelivery::Steer), Submission::Steer);
        assert_eq!(Submission::from(InputDelivery::Queue), Submission::Turn);
    }

    #[tokio::test]
    async fn inbox_preserves_order_and_closes_atomically() {
        let inbox = SteeringInbox::new(TurnId::new());
        assert_eq!(inbox.push("a".into(), None, text("one")).await.unwrap(), 1);
        assert_eq!(inbox.push("b".into(), None, text("two")).await.unwrap(), 2);
        let drained = inbox.begin_closing_and_drain().await;
        assert_eq!(
            drained
                .iter()
                .map(|item| item.input_id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        assert!(matches!(
            inbox.push("c".into(), None, text("three")).await,
            Err(TurnControlError::RunClosing { .. })
        ));
    }

    /// Waiting steering keeps the inbox open (the run goes on to apply it);
    /// an empty inbox closes, and a closed one stays closed.
    #[tokio::test]
    async fn close_if_empty_closes_only_an_empty_inbox() {
        let inbox = SteeringInbox::new(TurnId::new());
        inbox.push("a".into(), None, text("one")).await.unwrap();
        let drained = inbox.close_if_empty().await;
        assert_eq!(drained.len(), 1, "what was waiting is taken");
        assert!(inbox.is_accepting().await, "and the inbox stays open");
        assert_eq!(inbox.push("b".into(), None, text("two")).await.unwrap(), 1);
        assert_eq!(inbox.close_if_empty().await.len(), 1);

        assert!(inbox.close_if_empty().await.is_empty());
        assert!(!inbox.is_accepting().await, "empty: closed");
        assert!(matches!(
            inbox.push("c".into(), None, text("three")).await,
            Err(TurnControlError::RunClosing { .. })
        ));

        // Cancellation closed it: it is not reopened.
        let cancelled = SteeringInbox::new(TurnId::new());
        assert!(cancelled.discard().await.is_empty());
        assert!(cancelled.close_if_empty().await.is_empty());
        assert!(!cancelled.is_accepting().await);
    }

    /// Withdrawing a steer competes with the run taking it: exactly one of
    /// them gets it, and a withdrawal that loses reports nothing. A failed
    /// commit (the discard could not be recorded) leaves the steer in place.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn withdrawing_a_steer_competes_with_the_run_taking_it() {
        for round in 0..200 {
            let inbox = Arc::new(SteeringInbox::new(TurnId::new()));
            inbox.push("keep".into(), None, text("k")).await.unwrap();
            inbox.push("w".into(), None, text("w")).await.unwrap();
            let run = {
                let inbox = inbox.clone();
                tokio::spawn(async move { inbox.drain().await })
            };
            let withdrawn = inbox
                .withdraw("w", |_| async { Ok::<_, ()>(()) })
                .await
                .unwrap();
            let taken = run.await.unwrap();
            let taken_w = taken.iter().any(|i| i.input_id == "w");
            assert!(
                withdrawn.is_some() != taken_w,
                "round {round}: exactly one gets it"
            );
            assert!(taken.iter().any(|i| i.input_id == "keep"));
        }

        let inbox = SteeringInbox::new(TurnId::new());
        inbox.push("a".into(), None, text("one")).await.unwrap();
        inbox.push("b".into(), None, text("two")).await.unwrap();
        let failed = inbox.withdraw("a", |_| async { Err("not recorded") }).await;
        assert_eq!(failed.unwrap_err(), "not recorded");
        let withdrawn = inbox.withdraw("a", |_| async { Ok::<_, ()>(()) }).await;
        assert_eq!(withdrawn.unwrap().map(|i| i.input_id), Some("a".into()));
        // The byte budget gives the withdrawn input's size back.
        assert_eq!(inbox.close_if_empty().await.len(), 1);
        assert_eq!(inbox.state.lock().await.total_bytes, 0);
    }

    /// A push racing the final close is either taken by it or refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_push_racing_the_final_close_is_never_lost() {
        for round in 0..200 {
            let inbox = Arc::new(SteeringInbox::new(TurnId::new()));
            let pusher = {
                let inbox = inbox.clone();
                tokio::spawn(async move { inbox.push(format!("p{round}"), None, text("x")).await })
            };
            let mut taken = inbox.close_if_empty().await;
            let pushed = pusher.await.unwrap();
            // Whatever the close did not take, the run's next close does.
            if inbox.is_accepting().await {
                taken.extend(inbox.close_if_empty().await);
            }
            match pushed {
                Ok(_) => assert_eq!(taken.len(), 1, "accepted and applied"),
                Err(TurnControlError::RunClosing { .. }) => assert!(taken.is_empty()),
                Err(other) => panic!("unexpected {other:?}"),
            }
        }
    }
}
