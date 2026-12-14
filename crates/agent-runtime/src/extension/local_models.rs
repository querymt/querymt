use async_trait::async_trait;
use querymt_agent_protocol_types::models::{ModelEntry, ProviderAccountStatus};
use tokio::sync::broadcast;

/// What the readers of the model inventory outside the models extension ask
/// of it: the mesh, which serves this node's models to its peers, and the
/// profile code (`querymt-agent`), which checks a delegate's model with
/// [`models_or_refresh`](Self::models_or_refresh). Provided by the models
/// extension and reached through `AgentRuntime::local_models`. The other
/// direction is [`ModelSource`](super::ModelSource) (registered through the
/// `model_source` list port), which lets the inventory ask the mesh for the
/// models of the peers; this port lets its callers read and invalidate the
/// node's own. It holds what these two callers call and no more.
#[async_trait]
pub trait LocalModels: Send + Sync {
    /// The local models of the last snapshot, without waiting for a refresh.
    fn local_snapshot_entries_blocking(&self) -> Vec<ModelEntry>;

    /// The models of the node and its peers; when there are none, waits for a
    /// refresh first, and then lists the local ones directly. Asked by the
    /// profile code (`querymt-agent`, `agent/handle/ext_profiles.rs`) that
    /// checks a delegate's model.
    async fn models_or_refresh(&self) -> Vec<ModelEntry>;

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

    async fn models_or_refresh(&self) -> Vec<ModelEntry> {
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
