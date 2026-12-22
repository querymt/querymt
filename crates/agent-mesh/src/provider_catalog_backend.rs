use querymt_agent_kernel::agent::agent_config::KernelContext;
use querymt_agent_kernel::extension::LocalModels;
use querymt_agent_protocol_types::models::{ModelEntry, RecipeOffer};
use querymt_remote::{
    PeerRecipe, PeerRecipeVariant, ProviderCatalogBackend, ProviderCatalogEntry,
    ProviderCatalogNodeInfo, ProviderCatalogSnapshot, RECIPE_MODEL_PREFIX,
};
use std::sync::Arc;

/// `ModelEntry::source` of a model recipe row in the local model list.
const RECIPE_SOURCE: &str = "recipe";

/// The entries of the local model list this node may offer to a peer as models.
///
/// A recipe row (`recipe:<id>`) of the model list stands for a local setup, not for a
/// model the node can load by name, so it is not a model entry here: a recipe is offered
/// through its own entry ([`recipe_entry`], from the node's recipe offers), judged by the
/// model it resolves to. The id of a recipe is therefore not grantable.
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

/// The catalog entry of a recipe the node offers: `recipe:<id>` on the provider that runs it,
/// with the node's own state, fit and support, and no options, source or document.
fn recipe_entry(offer: RecipeOffer) -> ProviderCatalogEntry {
    let RecipeOffer {
        provider,
        summary,
        variants,
        unsupported_option,
        resolves_to,
        context_tokens,
        family,
        quant,
    } = offer;
    ProviderCatalogEntry {
        provider,
        model: Some(format!("{RECIPE_MODEL_PREFIX}{}", summary.id)),
        label: Some(summary.title.clone()),
        family,
        quant,
        recipe: Some(PeerRecipe {
            title: summary.title,
            status: summary.status,
            provider_type: summary.provider_type,
            variants: variants
                .into_iter()
                .map(|variant| PeerRecipeVariant {
                    id: variant.id,
                    name: variant.name,
                    support: variant.support,
                    support_reason: variant.support_reason,
                    unsupported_option: variant.unsupported_option,
                })
                .collect(),
            ready: summary.state == "ready",
            fit: summary.fit,
            fit_reason: summary.fit_reason,
            support: summary.support,
            support_reason: summary.support_reason,
            unsupported_option,
            resolves_to,
            context_tokens,
        }),
    }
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
                recipe: None,
            })
            .chain(
                self.model_inventory
                    .local_recipe_offers_blocking()
                    .into_iter()
                    .map(recipe_entry),
            )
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

    /// A model inventory that lists fixed entries and offers fixed recipes.
    struct Listed(Vec<ModelEntry>, Vec<RecipeOffer>);

    #[async_trait]
    impl LocalModels for Listed {
        fn local_snapshot_entries_blocking(&self) -> Vec<ModelEntry> {
            self.0.clone()
        }
        fn local_recipe_offers_blocking(&self) -> Vec<RecipeOffer> {
            self.1.clone()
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
        let inventory = Listed(
            vec![
                entry("llama_cpp", "hf:o/r:m.gguf", "cached"),
                entry("llama_cpp", "recipe:qwen4", "recipe"),
                entry("llama_cpp", "recipe:qwen4@fast", "recipe"),
                entry("llama_cpp", "file:/models/m.gguf", "custom"),
                entry("openai", "gpt-demo", "catalog"),
            ],
            Vec::new(),
        );
        let offered = shareable_local_entries(&inventory);
        let models: Vec<_> = offered.iter().map(|e| e.model.as_str()).collect();
        assert_eq!(
            models,
            ["hf:o/r:m.gguf", "file:/models/m.gguf", "gpt-demo"],
            "every non-recipe entry is kept, in order, and no recipe id reaches a peer"
        );
    }

    async fn backend(inventory: Listed) -> (AgentProviderCatalogBackend, tempfile::TempDir) {
        let (config, dir) = crate::test_helpers::fixtures::test_agent_config().await;
        let backend = AgentProviderCatalogBackend::new(
            config,
            Arc::new(inventory),
            "node".to_string(),
            Some("workstation".to_string()),
        );
        (backend, dir)
    }

    fn offer(provider: &str, id: &str, state: &str, resolves_to: &str) -> RecipeOffer {
        RecipeOffer {
            provider: provider.to_string(),
            summary: querymt_agent_protocol_types::models::RecipeSummary {
                id: id.to_string(),
                title: format!("Title {id}"),
                status: "production".to_string(),
                origin: "saved".to_string(),
                fit: "no".to_string(),
                fit_reason: Some("needs 48 GB of GPU memory".to_string()),
                state: state.to_string(),
                provider_type: "llama_cpp".to_string(),
                support: "supported".to_string(),
                ..Default::default()
            },
            variants: vec![querymt_agent_protocol_types::models::RecipeOfferVariant {
                id: "fast".to_string(),
                name: "Fast".to_string(),
                support: "unsupported".to_string(),
                support_reason: Some("dspark_window".to_string()),
                unsupported_option: Some("dspark_window".to_string()),
            }],
            unsupported_option: None,
            resolves_to: resolves_to.to_string(),
            context_tokens: Some(65536),
            family: Some("Qwen".to_string()),
            quant: Some("Q4_K_M".to_string()),
        }
    }

    /// Task 2.1: what the catalog lists today. The node's models are listed, and a recipe
    /// row of the model list is not a model entry, so with no recipe offers no recipe entry
    /// reaches a peer. This holds before and after recipes are offered.
    #[tokio::test]
    async fn the_catalog_lists_the_nodes_models_and_no_recipe_without_offers() {
        let (backend, _dir) = backend(Listed(
            vec![
                entry("llama_cpp", "hf:o/r:m.gguf", "cached"),
                entry("llama_cpp", "recipe:qwen4", "recipe"),
                entry("openai", "gpt-demo", "catalog"),
            ],
            Vec::new(),
        ))
        .await;
        let snapshot = backend.snapshot();
        let models: Vec<_> = snapshot
            .providers
            .iter()
            .map(|e| e.model.as_deref().unwrap())
            .collect();
        assert_eq!(models, ["hf:o/r:m.gguf", "gpt-demo"]);
        assert!(snapshot.providers.iter().all(|e| e.recipe.is_none()));
    }

    #[tokio::test]
    async fn recipe_offers_are_appended_with_the_nodes_own_state_and_no_document() {
        let (backend, _dir) = backend(Listed(
            vec![
                entry("llama_cpp", "hf:o/r:m.gguf", "cached"),
                entry("llama_cpp", "recipe:qwen4", "recipe"),
            ],
            vec![
                offer("llama_cpp", "qwen4", "ready", "hf:o/r:m.gguf"),
                offer("fubar", "qwen4", "missing", "hf:o/r:m.gguf"),
            ],
        ))
        .await;
        let snapshot = backend.snapshot();
        let recipes: Vec<_> = snapshot
            .providers
            .iter()
            .filter(|e| e.recipe.is_some())
            .collect();
        assert_eq!(recipes.len(), 2, "one entry per provider");
        let ready = recipes[0];
        assert_eq!(ready.provider, "llama_cpp");
        assert_eq!(ready.model.as_deref(), Some("recipe:qwen4"));
        assert_eq!(ready.label.as_deref(), Some("Title qwen4"));
        let recipe = ready.recipe.as_ref().unwrap();
        assert!(recipe.ready);
        assert_eq!(recipe.fit, "no");
        assert_eq!(
            recipe.fit_reason.as_deref(),
            Some("needs 48 GB of GPU memory")
        );
        assert_eq!(recipe.resolves_to, "hf:o/r:m.gguf");
        assert_eq!(recipe.context_tokens, Some(65536));
        assert_eq!(recipe.variants.len(), 1);
        assert!(!recipes[1].recipe.as_ref().unwrap().ready);
        // The recipe's own model-list row is still not a model entry.
        assert!(
            !snapshot
                .providers
                .iter()
                .any(|e| e.recipe.is_none() && e.model.as_deref() == Some("recipe:qwen4"))
        );
        // And nothing but the summary crosses: the entry has no options or document.
        let json = serde_json::to_string(ready).unwrap();
        assert!(
            !json.contains("n_ctx") && !json.contains("options"),
            "{json}"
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
