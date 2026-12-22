use crate::error::AgentError;
use async_trait::async_trait;
use querymt::LLMParams;
use querymt_agent_protocol_types::models::{ModelEntry, ProviderAccountStatus, RecipeOffer};
use tokio::sync::broadcast;

/// What a recipe named by a peer comes to on this node.
pub struct ResolvedPeerRecipe {
    /// The model the recipe runs, as grants and quotas name it; `None` when there is no such
    /// recipe. A peer whose grant does not cover it is not told why `params` failed.
    pub model: Option<String>,
    /// The recipe's options, with its files (`model` too) named by their paths on this node, or
    /// the error a local selection gives.
    pub params: Result<LLMParams, AgentError>,
}

/// What the readers of the model inventory outside the models extension ask
/// of it: the mesh, which serves this node's models to its peers. Provided by
/// the models extension and reached through `AgentRuntime::local_models`. The other
/// direction is [`ModelSource`](super::ModelSource) (registered through the
/// `model_source` list port), which lets the inventory ask the mesh for the
/// models of the peers; this port lets its callers read and invalidate the
/// node's own. It holds what the mesh calls and no more.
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

    /// The recipes of this node that a peer may be offered, of the last snapshot, without
    /// waiting for a refresh. State, fit and support are this node's own. A node without
    /// recipes offers none.
    fn local_recipe_offers_blocking(&self) -> Vec<RecipeOffer> {
        Vec::new()
    }

    /// Resolves the model name of a request from a peer on `provider`: `None` when it is not a
    /// recipe (`recipe:<id>[@<variant>]`), which the caller runs by its name. A recipe is
    /// looked up on this node and checked as a local selection checks it (known, variant known,
    /// files ready, provider runs and supports it, pin trusted). Nothing is downloaded, fetched,
    /// saved or loaded: a provider that is not loaded on this node is refused.
    async fn resolve_peer_recipe(
        &self,
        _provider: &str,
        _model: &str,
    ) -> Option<ResolvedPeerRecipe> {
        None
    }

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

/// The answer of a runtime in which no models extension is installed: it has
/// no local models and no provider accounts.
pub(crate) struct NoLocalModels {
    updates: broadcast::Sender<u64>,
}

impl NoLocalModels {
    pub(crate) fn new() -> Self {
        Self {
            updates: broadcast::channel(1).0,
        }
    }
}

#[async_trait]
impl LocalModels for NoLocalModels {
    fn local_snapshot_entries_blocking(&self) -> Vec<ModelEntry> {
        Vec::new()
    }

    async fn ensure_local_refresh(&self) {}

    fn subscribe_updates(&self) -> broadcast::Receiver<u64> {
        self.updates.subscribe()
    }

    async fn invalidate_remote(&self) {}

    async fn provider_accounts(
        &self,
        provider: Option<&str>,
        _refresh: bool,
    ) -> Result<Vec<ProviderAccountStatus>, String> {
        match provider {
            Some(provider) => Err(format!("Provider '{provider}' is not configured")),
            None => Ok(Vec::new()),
        }
    }
}
