use crate::agent::local_session::LocalSession;

/// Is told of every local session that is registered or removed (design D8,
/// G6 and G10). A list port: each observer is told in contribution order.
///
/// Both callbacks are synchronous and run under the session registry's mutex,
/// so an observer must not await, must not block, and must not call the
/// registry. An observer that has work to do spawns it.
///
/// An observer is told whether or not a mesh exists: what it does with the
/// session is its own business (the mesh extension publishes it when a mesh is
/// set, now or later).
///
/// **After its provider stopped**, the port is still called and the observer
/// ignores the call: a stopped provider does nothing and never waits.
pub trait SessionObserver: Send + Sync {
    /// `session` was registered. A session registered again under the same id
    /// with another actor is announced after the removal of the first.
    fn session_registered(&self, session: &LocalSession);

    /// The session `session_id` was removed from the registry.
    fn session_removed(&self, session_id: &str);
}
