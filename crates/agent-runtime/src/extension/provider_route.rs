use crate::session::error::SessionResult;
use crate::session::provider::{ProviderRequest, ProviderSnapshot};
use async_trait::async_trait;
use querymt::error::LLMError;

/// A provider that runs on another node (design D6). Single port, provided by
/// the mesh.
///
/// The kernel builds a session's provider in `session/provider.rs`. When the
/// session's model is pinned to another node, or the local build misses and
/// mesh fallback is on, the provider runs on a peer, which only the mesh can
/// reach. With no provider of this port every node is this one and nothing
/// falls back.
///
/// **After its provider stopped**, it answers as before (other runtimes share
/// it); once the node left the mesh it answers at once and never waits: a
/// request for another node is refused and nothing falls back.
#[async_trait]
pub trait ProviderRoute: Send + Sync + 'static {
    /// Whether `node` names this node (the literal `"local"` or the node's own
    /// id). `None` names no node and is not local.
    fn is_local_node(&self, node: Option<&str>) -> bool;

    /// Whether the node takes part in a mesh now.
    fn has_mesh(&self) -> bool;

    /// Whether a provider missing locally may be looked up on the mesh. The
    /// kernel keys its provider cache on the answer.
    fn fallback_enabled(&self) -> bool;

    /// Builds the provider of `request` on the node it names
    /// (`request.provider_node_id`), which is not this one. `None`: the port
    /// does not route (the kernel then builds locally).
    async fn build_on_node(
        &self,
        request: &ProviderRequest<'_>,
    ) -> Option<SessionResult<ProviderSnapshot>>;

    /// Looks for the provider of `request` on another node after the local
    /// build failed with `local_error`. `None`: no fallback applies and the
    /// kernel reports `local_error`.
    async fn fallback(
        &self,
        request: &ProviderRequest<'_>,
        local_error: &LLMError,
    ) -> Option<SessionResult<ProviderSnapshot>>;
}
