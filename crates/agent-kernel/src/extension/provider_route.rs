use super::turn_principal::TurnPrincipal;
use crate::error::AgentError;
use crate::session::error::SessionResult;
use crate::session::provider::{ProviderRequest, ProviderSnapshot};
use async_trait::async_trait;
use querymt::error::LLMError;
use std::sync::Arc;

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

    /// Checks, before a session is set to it, that the recipe `model` (`recipe:<id>[@<variant>]`)
    /// is one `node` offers for `provider` and can run now. The peer decides: its catalog is
    /// asked afresh for this selection, and what it says of the recipe is what counts. Nothing is
    /// downloaded or changed on the peer.
    ///
    /// # Errors
    ///
    /// The error a local selection of the recipe gives (`recipe_unknown`,
    /// `recipe_variant_unknown`, `recipe_not_downloaded`, `recipe_not_supported`), naming the
    /// node. The default, for a port that does not reach the peers' recipes, refuses with
    /// `recipe_unknown`.
    async fn check_peer_recipe(
        &self,
        node: &str,
        _provider: &str,
        model: &str,
    ) -> Result<(), AgentError> {
        Err(AgentError::ModelSelectionRejected {
            message: format!("node `{node}` offers no recipe `{model}`"),
            data: serde_json::json!({
                "error": "recipe_unknown",
                "recipe": model.strip_prefix("recipe:").unwrap_or(model),
                "node": node,
            }),
        })
    }

    /// The principal of the peer that a schedule or a delegation stored as
    /// its origin (`host` is this node's identity at the time, `peer` the
    /// caller), read against the mesh's current access state. A principal
    /// that is no longer admitted is refused here or by its `check`.
    ///
    /// # Errors
    ///
    /// The peer's grant is gone or the mesh is not available.
    async fn stored_principal(
        &self,
        host: &str,
        peer: &str,
    ) -> Result<Arc<dyn TurnPrincipal>, AgentError>;

    /// A session stopped: the stream receivers it created for hosted
    /// provider streams end with it. A stream still in progress ends from
    /// both sides (the cancelled run drops it, and the host's next relay to
    /// the released receiver is refused). The default has nothing to release.
    async fn release_session_streams(&self, _session_id: &str) {}
}
