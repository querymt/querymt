use crate::agent::LocalAgentHandle;
use std::sync::Arc;

/// The runtimes a runtime has derived as members (design D3, deviations.md
/// DEV-91 point 2). A list port: the delegation extension provides it, and
/// the kernel walks it where it must reach a member (shutdown, pending
/// elicitations, the members' session registries and client bridges).
///
/// A runtime nobody provides it for has no members.
pub trait MemberRuntimes: Send + Sync {
    /// The members that have been built, in ID order. A member that is only
    /// listed and not yet built is not in it.
    fn built(&self) -> Vec<Arc<LocalAgentHandle>>;
}
