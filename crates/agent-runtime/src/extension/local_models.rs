use async_trait::async_trait;
use querymt_agent_protocol_types::models::{ModelEntry, ProviderAccountStatus};
use tokio::sync::broadcast;

/// What an extension that serves the models of this node (the mesh) asks of
/// the local model inventory, provided by the models extension and reached
/// through `LocalAgentHandle::local_models`.
///
/// This is the other direction of [`ModelSource`](super::ModelSource): a
/// source lets the inventory ask the mesh for the models of the peers (it is
/// registered through the `model_source` list port, not here); this port
/// lets the mesh read and invalidate the node's own. It holds what the
/// mesh's production code calls and no more.
#[async_trait]
pub trait LocalModels: Send + Sync {
    /// The local models of the last snapshot, without waiting for a refresh.
    fn local_snapshot_entries_blocking(&self) -> Vec<ModelEntry>;

    /// Starts a refresh of the local models when none is current or running.
    /// It does not wait for the refresh to end.
    async fn ensure_local_refresh(&self);

    /// A version number each time a refresh cycle completes successfully.
    fn subscribe_updates(&self) -> broadcast::Receiver<u64>;

    /// Marks the models of the peers stale: every source is told to ask again
    /// and a refresh runs, without hiding the last-known-good catalogs. This
    /// is more than `ModelSource::force_refresh`, which only reaches the
    /// sources: the inventory's own remote timestamp, debounce and pending
    /// refresh are reset here.
    async fn invalidate_remote(&self);

    /// The account status of `provider` (or of every configured provider),
    /// as the `querymt/auth/account` method answers it.
    ///
    /// # Errors
    ///
    /// A message when `provider` is not a configured provider.
    async fn provider_accounts(
        &self,
        provider: Option<&str>,
        refresh: bool,
    ) -> Result<Vec<ProviderAccountStatus>, String>;
}
