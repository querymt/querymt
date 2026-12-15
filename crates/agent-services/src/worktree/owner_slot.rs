//! The late-filled slot through which a tool reaches the session layer.

use super::ops::OwnerHost;
use std::sync::{Arc, OnceLock, Weak};

/// The session layer that worktree operations stop and notify sessions
/// through, as a tool reads it from [`ToolContext::extensions`] (a runtime's
/// owner is the runtime itself, so the slot is filled once the runtime
/// exists: by the worktree extension's `start` for a root, and after the
/// member is built for a member). Holds the host weakly: the runtime owns
/// its tools' state.
///
/// [`ToolContext::extensions`]: crate::tools::ToolContext::extensions
#[derive(Default)]
pub struct OwnerHostSlot(OnceLock<Weak<dyn OwnerHost>>);

impl OwnerHostSlot {
    /// An empty slot.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Fills the slot. A slot is filled once; a second host is ignored
    /// (and asserted against in debug builds when it is another one).
    pub fn bind(&self, host: Weak<dyn OwnerHost>) {
        if self.0.set(host).is_err() {
            debug_assert!(false, "an OwnerHostSlot is bound to one host only");
        }
    }

    /// The host, while the runtime that owns it lives.
    #[must_use]
    pub fn host(&self) -> Option<Arc<dyn OwnerHost>> {
        self.0.get().and_then(Weak::upgrade)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unfilled_slot_has_no_host() {
        assert!(OwnerHostSlot::new().host().is_none());
    }
}
