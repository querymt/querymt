//! What the kernel gives [`Tool::restricted_definition`](crate::tools::Tool::restricted_definition).

use std::path::Path;

/// The restricted turn a tool is asked to define itself for.
pub trait RestrictedCx: Send + Sync {
    /// The session the turn belongs to.
    fn session_id(&self) -> &str;
    /// The working directory of the session.
    fn cwd(&self) -> Option<&Path>;
}
