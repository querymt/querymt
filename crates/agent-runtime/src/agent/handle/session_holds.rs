//! Sessions an extension holds busy.
//!
//! A feature can still be working with a session after the session's actor is
//! idle: the delegation extension verifies in a delegate's checkout, reads the
//! delegate's history through its actor and publishes the worktree's result.
//! Until it is done the session must not be unloaded or its workspace handed
//! off, archived or merged from a snapshot.
//!
//! A held session reports itself busy to [`LocalAgentHandle::session_is_busy`]
//! and [`LocalAgentHandle::unload_session_if_idle`], so every worktree
//! operation refuses it with `owner_active` without unloading it. The hold
//! also keeps a shared checkout activity lease, so an exclusive lease (taken by
//! archive, removal and handoff, also from another process) is refused while
//! the hold lasts even when the actor itself is gone.
//!
//! The hold is state of the runtime that hosts the session (a member's, for a
//! delegate), not of the extension that takes it: a predicate would exist only
//! where that extension is installed (deviations.md DEV-91, point 1).
//!
//! [`LocalAgentHandle::session_is_busy`]: super::LocalAgentHandle::session_is_busy
//! [`LocalAgentHandle::unload_session_if_idle`]: super::LocalAgentHandle::unload_session_if_idle

use crate::worktree::gate::CheckoutActivityLease;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

type Held = Arc<Mutex<HashMap<String, Option<CheckoutActivityLease>>>>;

/// The sessions an extension holds busy on one runtime, by session id.
#[derive(Default)]
pub(crate) struct SessionHolds {
    held: Held,
}

/// A hold on one session. Dropping it releases the hold (and its lease)
/// unless [`LocalAgentHandle::release_session_hold`] already did.
///
/// [`LocalAgentHandle::release_session_hold`]: super::LocalAgentHandle::release_session_hold
pub struct SessionHold {
    session_id: String,
    held: Held,
}

impl SessionHolds {
    /// Holds `session_id` until the returned guard is dropped or the hold is
    /// released. `lease` is the shared checkout activity lease kept with it.
    ///
    /// A session is the child of exactly one delegation, so one hold per
    /// session exists at a time.
    pub(crate) fn hold(
        &self,
        session_id: &str,
        lease: Option<CheckoutActivityLease>,
    ) -> SessionHold {
        self.held.lock().insert(session_id.to_string(), lease);
        SessionHold {
            session_id: session_id.to_string(),
            held: Arc::clone(&self.held),
        }
    }

    /// Whether an extension still holds `session_id`.
    pub(crate) fn is_held(&self, session_id: &str) -> bool {
        self.held.lock().contains_key(session_id)
    }

    /// Releases the hold on `session_id` (and its lease), before the holder
    /// reports its terminal state, so the delegating session can hand the
    /// worktree on as soon as it learns the delegation ended.
    pub(crate) fn release(&self, session_id: &str) {
        let lease = self.held.lock().remove(session_id);
        drop(lease);
    }
}

impl Drop for SessionHold {
    fn drop(&mut self) {
        let lease = self.held.lock().remove(&self.session_id);
        drop(lease);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hold_ends_with_its_guard_or_an_early_release() {
        let holds = SessionHolds::default();
        let guard = holds.hold("a", None);
        let other = holds.hold("b", None);
        assert!(holds.is_held("a") && holds.is_held("b"));

        holds.release("a");
        assert!(!holds.is_held("a"));
        // Dropping a released guard is a no-op.
        drop(guard);
        assert!(holds.is_held("b"));

        drop(other);
        assert!(!holds.is_held("b"));
    }

    #[test]
    fn the_lease_is_kept_until_the_hold_ends() {
        let storage = tempfile::TempDir::new().unwrap();
        let checkout = tempfile::TempDir::new().unwrap();
        let shared =
            CheckoutActivityLease::acquire(storage.path(), checkout.path(), false).unwrap();
        let holds = SessionHolds::default();
        let _guard = holds.hold("a", Some(shared));
        assert!(
            CheckoutActivityLease::acquire(storage.path(), checkout.path(), true).is_err(),
            "the held shared lease refuses an exclusive one"
        );
        holds.release("a");
        assert!(CheckoutActivityLease::acquire(storage.path(), checkout.path(), true).is_ok());
    }
}
