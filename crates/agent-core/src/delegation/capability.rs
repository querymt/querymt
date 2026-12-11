//! What a tool or a roster member needs from its session.

use serde::{Deserialize, Serialize};

/// Capability requirements that tools may need
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum CapabilityRequirement {
    /// Requires filesystem access (cwd must be set).
    Filesystem,
    /// Mutates durable session control-plane state.
    SessionState,
}
