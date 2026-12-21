use querymt_agent_kernel::agent::agent_config::KernelContext;
use querymt_agent_kernel::extension::LocalModels;
use querymt_agent_protocol_types::models::ModelEntry;
use querymt_remote::{
    ProviderCatalogBackend, ProviderCatalogEntry, ProviderCatalogNodeInfo, ProviderCatalogSnapshot,
};
use std::sync::Arc;

/// `ModelEntry::source` of a model recipe row in the local model list.
const RECIPE_SOURCE: &str = "recipe";

/// The entries of the local model list this node may offer to a peer.
///
/// A recipe row (`recipe:<id>`) stands for a local setup, not for a model the
/// node can load by name: a peer that requests it reaches no model and cannot
/// run it. Recipes are not offered, and their ids are not grantable, until the
/// node resolves them for a peer.
pub(crate) fn shareable_entries(entries: Vec<ModelEntry>) -> Vec<ModelEntry> {
    entries
        .into_iter()
        .filter(|entry| entry.source != RECIPE_SOURCE)
        .collect()
}

/// [`shareable_entries`] of the node's last local model snapshot.
pub(crate) fn shareable_local_entries(inventory: &dyn LocalModels) -> Vec<ModelEntry> {
    shareable_entries(inventory.local_snapshot_entries_blocking())
}

pub(crate) struct AgentProviderCatalogBackend {
    _config: Arc<KernelContext>,
    model_inventory: Arc<dyn LocalModels>,
    node_id: String,
    node_label: Option<String>,
}

impl AgentProviderCatalogBackend {
    pub(crate) fn new(
        config: Arc<KernelContext>,
        model_inventory: Arc<dyn LocalModels>,
        node_id: String,
        node_label: Option<String>,
    ) -> Self {
        Self {
            _config: config,
            model_inventory,
            node_id,
            node_label,
        }
    }
}

impl ProviderCatalogBackend for AgentProviderCatalogBackend {
    fn snapshot(&self) -> ProviderCatalogSnapshot {
        let local_entries = shareable_local_entries(self.model_inventory.as_ref());
        if local_entries.is_empty() {
            log::debug!(
                "provider catalog snapshot has 0 local models; local inventory may still be refreshing"
            );
        }
        let providers = local_entries
            .into_iter()
            .map(|entry| ProviderCatalogEntry {
                provider: entry.provider,
                model: Some(entry.model),
                label: Some(entry.label),
                family: entry.family,
                quant: entry.quant,
            })
            .collect();

        ProviderCatalogSnapshot {
            node: ProviderCatalogNodeInfo {
                node_id: self.node_id.clone(),
                node_label: self.node_label.clone(),
                capabilities: vec!["shell".to_string(), "filesystem".to_string()],
            },
            providers,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use querymt_agent_protocol_types::models::ProviderAccountStatus;
    use tokio::sync::broadcast;

    fn entry(provider: &str, model: &str, source: &str) -> ModelEntry {
        ModelEntry {
            id: format!("{provider}/{model}"),
            label: model.to_string(),
            source: source.to_string(),
            provider: provider.to_string(),
            model: model.to_string(),
            ..ModelEntry::default()
        }
    }

    /// A model inventory that lists fixed entries.
    struct Listed(Vec<ModelEntry>);

    #[async_trait]
    impl LocalModels for Listed {
        fn local_snapshot_entries_blocking(&self) -> Vec<ModelEntry> {
            self.0.clone()
        }
        async fn ensure_local_refresh(&self) {}
        fn subscribe_updates(&self) -> broadcast::Receiver<u64> {
            broadcast::channel(1).1
        }
        async fn invalidate_remote(&self) {}
        async fn provider_accounts(
            &self,
            _provider: Option<&str>,
            _refresh: bool,
        ) -> Result<Vec<ProviderAccountStatus>, String> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn recipe_entries_are_not_offered_to_peers() {
        let inventory = Listed(vec![
            entry("llama_cpp", "hf:o/r:m.gguf", "cached"),
            entry("llama_cpp", "recipe:qwen4", "recipe"),
            entry("llama_cpp", "recipe:qwen4@fast", "recipe"),
            entry("llama_cpp", "file:/models/m.gguf", "custom"),
            entry("openai", "gpt-demo", "catalog"),
        ]);
        let offered = shareable_local_entries(&inventory);
        let models: Vec<_> = offered.iter().map(|e| e.model.as_str()).collect();
        assert_eq!(
            models,
            ["hf:o/r:m.gguf", "file:/models/m.gguf", "gpt-demo"],
            "every non-recipe entry is kept, in order, and no recipe id reaches a peer"
        );
    }

    #[test]
    fn an_inventory_without_recipes_is_offered_whole() {
        let entries = vec![
            entry("llama_cpp", "hf:o/r:m.gguf", "cached"),
            entry("openai", "gpt-demo", "preset"),
        ];
        assert_eq!(shareable_entries(entries.clone()).len(), entries.len());
        assert!(shareable_entries(Vec::new()).is_empty());
    }
}
