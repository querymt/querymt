//! The ticket a finished tool call hands to the kernel to start a wait.

use super::waiter::Waiter;
use std::sync::Arc;

/// A wait that a finished call asks the kernel to start.
#[derive(Clone)]
pub struct WaitTicket {
    /// The id awaited.
    pub id: String,
    /// The waiter that owns the wait.
    pub waiter: Arc<dyn Waiter>,
}

impl std::fmt::Debug for WaitTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WaitTicket")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}
