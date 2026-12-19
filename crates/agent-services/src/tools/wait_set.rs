//! The state a turn shares between the waits of one waiter.

use async_trait::async_trait;
use std::time::Duration;

/// What a wait tells the turn when something ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitReport {
    /// What the model is told.
    pub message: String,
    /// The ids that ended.
    pub ended: Vec<String>,
}

/// The waits of one waiter in one turn: its receiver, its journal reads and
/// its policy (any or all).
///
/// The kernel suspends the turn, parks the set on a steer, calls
/// [`reconcile`](Self::reconcile) before each request and waits again at the
/// end of the run. The set decides what ended and what the model is told.
#[async_trait]
pub trait WaitSet: Send {
    /// The ids still awaited.
    fn pending(&self) -> Vec<String>;
    /// Adds ids that a later ticket of the same waiter asked for.
    fn add(&mut self, ids: Vec<String>);
    /// Resolves when the set's own policy is met. Cancel-safe: a dropped
    /// call loses no outcome.
    async fn wait(&mut self) -> WaitReport;
    /// The bounded pass before a request: what ended since the last report.
    /// A read slower than `budget` goes on in the next call.
    async fn reconcile(&mut self, budget: Duration) -> Option<WaitReport>;
    /// What the model is told when a steer parks the waits.
    fn parked_notice(&self) -> String;
}
