//! A kind of wait that finished tool calls can start.

use super::wait_set::WaitSet;

/// Opens the [`WaitSet`] for the tickets one waiter issued in a turn.
///
/// The kernel groups the tickets of a turn by waiter and opens one set for
/// each group; a later ticket of the same waiter is added to the open set.
pub trait Waiter: Send + Sync {
    /// One set for every ticket this waiter issued in the turn.
    fn open(&self, session_id: &str, ids: Vec<String>) -> Box<dyn WaitSet>;
}
