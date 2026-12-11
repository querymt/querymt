//! What delegation takes from a mesh without naming it (design D2, D9).
//!
//! The mesh builds the routing of delegates that run on a peer before the
//! root is built, and the composition root hands the result to `build_root`
//! in `RootParts`. Delegation reads the table at delegation time and offers
//! the tools; it names no mesh type.

use crate::agent::LocalAgentHandle;
use crate::tools::Tool;
use std::sync::Arc;

/// The routing table delegation reads when it starts a delegate's session.
pub trait RoutingTable: Send + Sync + 'static {
    /// The node a delegate's LLM calls are routed to, when the delegate's
    /// provider target is a peer and that peer is resolved.
    fn resolved_provider_node(&self, agent_id: &str) -> Option<String>;
}

/// The routing of delegates that run on a peer: the table delegation reads
/// and the tools the mesh contributes to the root's tool registry.
#[derive(Clone)]
pub struct PeerRouting {
    /// Read at delegation time.
    pub table: Arc<dyn RoutingTable>,
    /// Registered after the `delegate` tool, in this order.
    pub tools: Vec<Arc<dyn Tool>>,
}

/// What a member built by delegation joins when the runtime has a mesh.
pub trait MemberMesh: Send + Sync + 'static {
    /// Makes `member` a participant of the mesh.
    fn join(&self, member: &LocalAgentHandle);
}

/// What a runtime built outside delegation (a profile's runtime) does to
/// join the mesh: the whole runtime, its members and its future members.
pub trait MeshAttach: Send + Sync + 'static {
    /// Makes `runtime` a participant of the mesh.
    fn attach(&self, runtime: &LocalAgentHandle);
}
