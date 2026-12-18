//! Unified model registry for all model enumeration paths.
//!
//! Consolidates model listing from three previously separate implementations:
//! - UI dashboard model picker (`ui/handlers/models.rs`)
//! - ACP `querymt/models` ext method (`agent/handle.rs`)
//! - Remote node advertisement (`agent/remote/node_manager.rs`)
//!
//! Uses `moka` caches exclusively — no hand-rolled cache paths.

use futures_util::future;
use moka::future::Cache;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::Duration;
use typeshare::typeshare;

use querymt::error::LLMError;

use crate::agent::agent_config::AgentConfig;
use crate::session::error::SessionError;
use crate::session::provider_config::{ProviderConfigMode, resolve_provider_config};

/// TTL for local provider model listings (relatively stable).
const LOCAL_TTL: Duration = Duration::from_secs(300); // 5 min

/// TTL for remote mesh model listings (dynamic topology).
const REMOTE_TTL: Duration = Duration::from_secs(60); // 1 min

/// Cached model list entry with canonical identity.
#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelEntry {
    /// Canonical internal identifier (e.g., "hf:repo:file.gguf", "file:/path/to/model.gguf", or provider-specific ID)
    pub id: String,
    /// Human-readable display label
    pub label: String,
    /// Model source: "preset", "cached", "custom", "catalog"
    pub source: String,
    /// Provider name
    pub provider: String,
    /// Original model identifier (for backwards compatibility)
    pub model: String,
    /// Stable node id where this provider lives. `None` = local node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    /// Human-readable node label for display purposes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_label: Option<String>,
    /// Model family/repo for grouping (e.g., "Qwen2.5-Coder-32B-Instruct")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// Quantization level (e.g., "Q8_0", "Q6_K", "unknown")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quant: Option<String>,
    /// Set when `source` is `"recipe"`: what the recipe is and its state on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<RecipeSummary>,
    /// Set on a cached file that a ready recipe covers: the model id of its default recipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_recipe: Option<String>,
    /// Set on a cached file whose provider's type has a base recipes are defined for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub takes_recipes: bool,
}

/// A recipe as a model list entry carries it.
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecipeSummary {
    pub id: String,
    pub title: String,
    /// `production`, `caveats` or `experimental`.
    pub status: String,
    /// `saved` or `catalog:<name>`.
    pub origin: String,
    /// `yes`, `no` or `unknown`.
    pub fit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit_reason: Option<String>,
    /// `ready`, `missing` or `downloading`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<number>")]
    pub size_bytes: Option<u64>,
    pub caveat_count: u32,
    /// The recipe's provider type (`provider.factory`).
    #[serde(default)]
    pub provider_type: String,
    /// `supported`, `unsupported` or `unknown`: whether this entry's provider accepts the
    /// recipe's options.
    #[serde(default)]
    pub support: String,
    /// Which option the provider does not accept, when `support` is `unsupported`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support_reason: Option<String>,
    /// Set on an entry under a host-added provider: the pinned artifact and whether it is
    /// trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<RecipePin>,
    /// The file name of `model.ref`.
    pub model_file: String,
    /// The Hugging Face repository of `model.ref`, so clients can search by it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model_repo: String,
    /// Set on the entry of a variant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<RecipeVariantRef>,
    /// Set while the recipe downloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download: Option<RecipeDownloadState>,
}

/// The pinned provider build of a recipe entry under a host-added provider.
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecipePin {
    pub artifact: String,
    /// The signer the recipe names, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer: Option<String>,
    pub trusted: bool,
}

/// The variant a recipe entry stands for.
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecipeVariantRef {
    pub id: String,
    pub name: String,
}

/// How far a recipe's download is.
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecipeDownloadState {
    #[typeshare(serialized_as = "number")]
    pub bytes_done: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<number>")]
    pub bytes_total: Option<u64>,
}

/// Shared model registry with dual moka caches.
///
/// Used by UI, ACP, and `RemoteNodeManager` for model enumeration.
pub struct ModelRegistry {
    local_cache: Cache<(), Vec<ModelEntry>>,
    remote_cache: Cache<(), Vec<ModelEntry>>,
}

impl Clone for ModelRegistry {
    fn clone(&self) -> Self {
        Self {
            local_cache: self.local_cache.clone(),
            remote_cache: self.remote_cache.clone(),
        }
    }
}

impl std::fmt::Debug for ModelRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelRegistry")
            .field("local_cache_size", &self.local_cache.entry_count())
            .field("remote_cache_size", &self.remote_cache.entry_count())
            .finish()
    }
}

impl Default for ModelRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelRegistry {
    /// Create a new `ModelRegistry` with dual moka caches.
    pub fn new() -> Self {
        let local_cache = Cache::builder().time_to_live(LOCAL_TTL).build();
        let remote_cache = Cache::builder().time_to_live(REMOTE_TTL).build();
        Self {
            local_cache,
            remote_cache,
        }
    }

    /// Local-only list from configured providers on this node.
    pub async fn get_local_models(&self, config: &AgentConfig) -> Vec<ModelEntry> {
        let config = config.clone();
        self.local_cache
            .try_get_with((), async {
                Ok::<_, String>(enumerate_local_models(&config).await)
            })
            .await
            .unwrap_or_default()
    }

    /// Local + remote mesh models. This is the default for UI + ACP.
    ///
    /// `mesh` is `None` in local-only mode or when the remote feature is disabled.
    pub async fn get_all_models(
        &self,
        config: &AgentConfig,
        #[cfg(feature = "remote")] mesh: Option<&crate::agent::remote::MeshHandle>,
    ) -> Vec<ModelEntry> {
        let local = self.get_local_models(config).await;

        #[cfg(feature = "remote")]
        let remote = if let Some(mesh) = mesh {
            let mesh = mesh.clone();
            self.remote_cache
                .try_get_with((), async {
                    Ok::<_, String>(enumerate_remote_models(&mesh).await)
                })
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        #[cfg(not(feature = "remote"))]
        let remote: Vec<ModelEntry> = Vec::new();

        let mut all = local;
        all.extend(remote);
        all
    }

    /// Invalidate only remote mesh model cache entries.
    pub async fn invalidate_remote(&self) {
        self.remote_cache.invalidate(&()).await;
    }

    /// Invalidate all caches.
    pub async fn invalidate_all(&self) {
        self.local_cache.invalidate(&()).await;
        self.invalidate_remote().await;
    }

    /// Refresh local + remote caches and return fresh aggregated list.
    pub async fn refresh_all(
        &self,
        config: &AgentConfig,
        #[cfg(feature = "remote")] mesh: Option<&crate::agent::remote::MeshHandle>,
    ) -> Vec<ModelEntry> {
        self.invalidate_all().await;

        #[cfg(feature = "remote")]
        {
            self.get_all_models(config, mesh).await
        }
        #[cfg(not(feature = "remote"))]
        {
            self.get_all_models(config).await
        }
    }
}

// ── Shared local enumerator ───────────────────────────────────────────────────

/// Local models and the providers whose model listing failed.
#[derive(Debug, Clone, Default)]
pub(crate) struct LocalCatalog {
    pub(crate) models: Vec<ModelEntry>,
    /// Provider name -> why listing its models failed. Providers that are
    /// simply not configured (no credentials) are not listed.
    pub(crate) provider_errors: std::collections::BTreeMap<String, String>,
}

/// Shared local enumerator used by UI, ACP, and RemoteNodeManager.
pub(crate) async fn enumerate_local_models(config: &AgentConfig) -> Vec<ModelEntry> {
    enumerate_local_catalog(config).await.models
}

/// [`enumerate_local_models`] with the per-provider listing errors.
pub(crate) async fn enumerate_local_catalog(config: &AgentConfig) -> LocalCatalog {
    let registry = config.provider.plugin_registry();
    registry.load_all_plugins().await;

    let factories = registry.list_bindings();
    let provider_names: Vec<_> = factories.iter().map(|(name, _)| name.as_str()).collect();
    log::debug!(
        "enumerate_local_models: loaded {} providers: {:?}",
        provider_names.len(),
        provider_names
    );

    let added: std::collections::HashSet<String> =
        registry.list_added_provider_names().into_iter().collect();
    let futures: Vec<_> = factories
        .into_iter()
        .map(|(provider_name, factory)| {
            let config = config.clone();
            let host_added = added.contains(&provider_name);
            async move {
                // A host-added provider (a trusted pinned build) lists recipe entries only.
                if host_added {
                    return (provider_name, Vec::new(), None);
                }
                let (mut models, error) = match fetch_catalog_models(&config, &provider_name).await
                {
                    Ok(models) => (models, None),
                    Err(error) => (Vec::new(), Some(error)),
                };
                let catalog_count = models.len();

                if factory.supports_custom_models() {
                    // The cache the recipe service reads (the Hugging Face cache), so the files
                    // listed and the state of the recipes that cover them agree.
                    let cache_root = config.provider.recipes().map(|r| r.cache_root().to_path_buf());
                    let cached = fetch_cached_gguf_models(&provider_name, factory.name(), || {
                        match &cache_root {
                            Some(root) => querymt_provider_common::list_cached_gguf_models_in(root),
                            None => querymt_provider_common::list_cached_hf_gguf_models(),
                        }
                    });
                    let cached_count = cached.len();
                    models.extend(cached);

                    let custom = fetch_custom_models(&config, &provider_name).await;
                    let custom_count = custom.len();
                    models.extend(custom);

                    let deduped = dedupe_models(models);
                    log::debug!(
                        "enumerate_local_models: provider='{}' supports_custom_models=true catalog={} cached={} custom={} final={}",
                        provider_name,
                        catalog_count,
                        cached_count,
                        custom_count,
                        deduped.len()
                    );
                    (provider_name, deduped, error)
                } else {
                    let deduped = dedupe_models(models);
                    log::debug!(
                        "enumerate_local_models: provider='{}' supports_custom_models=false catalog={} final={}",
                        provider_name,
                        catalog_count,
                        deduped.len()
                    );
                    (provider_name, deduped, error)
                }
            }
        })
        .collect();

    let mut catalog = LocalCatalog::default();
    for (provider_name, models, error) in future::join_all(futures).await {
        catalog.models.extend(models);
        if let Some(error) = error {
            catalog.provider_errors.insert(provider_name, error);
        }
    }
    add_recipes(config, &mut catalog.models).await;
    log::debug!(
        "enumerate_local_models: returning {} total models, {} provider errors",
        catalog.models.len(),
        catalog.provider_errors.len()
    );
    catalog
}

/// Mark the cached files a ready recipe covers and add the recipe entries, under every provider
/// that runs them (design D14). Saved recipes, the trusted pins and catalog copies are read
/// again, and the trusted pinned builds are registered as providers.
async fn add_recipes(config: &AgentConfig, models: &mut Vec<ModelEntry>) {
    let Some(recipes) = config.provider.recipes() else {
        return;
    };
    let registry = config.provider.plugin_registry();
    recipes.reload();
    recipes.register_pins(&registry);
    let providers = recipes.providers(&registry);
    for model in models.iter_mut() {
        if model.source != "cached" || !model.takes_recipes {
            continue;
        }
        let Some(fact) = providers.get(&model.provider) else {
            continue;
        };
        if let Some((repo, path)) = crate::session::recipes::split_hf_model(&model.model) {
            model.default_recipe = recipes.default_recipe_for(fact, repo, path);
        }
    }
    models.extend(recipes.entries(&providers));
}

// ── Provider-level helpers ────────────────────────────────────────────────────

/// Whether a catalog-listing config failed only because the provider is not set
/// up yet (no credentials, or a login that must be redone). Such a provider is
/// skipped quietly; any other failure is reported.
fn is_unconfigured(err: &SessionError) -> bool {
    matches!(
        err,
        SessionError::ProviderError(LLMError::AuthError(_))
            | SessionError::CredentialRefresh {
                relogin_required: true,
                ..
            }
    )
}

/// The catalog of one provider. A provider with no credentials is skipped
/// (`Ok` with no models). `Err` is a failure worth surfacing: a provider that
/// cannot be resolved, a config that cannot be built, or a listing that was
/// attempted and failed, e.g. a rejected token. What a provider lists without a
/// configured model is the provider's own call.
async fn fetch_catalog_models(
    config: &AgentConfig,
    provider_name: &str,
) -> Result<Vec<ModelEntry>, String> {
    let resolver = config.provider.provider_resolver();
    let binding = match resolver.resolve(provider_name).await {
        Ok(binding) => binding,
        Err(err) => {
            log::warn!(
                "fetch_catalog_models: cannot resolve provider='{}': {}",
                provider_name,
                err
            );
            return Err(err.to_string());
        }
    };
    let factory = binding.factory.clone();
    let resolved = match resolve_provider_config(
        &binding,
        config.provider.initial_config(),
        ProviderConfigMode::CatalogListing,
    )
    .await
    {
        Ok(resolved) => resolved,
        Err(err) if is_unconfigured(&err) => {
            log::debug!(
                "fetch_catalog_models: skipping provider='{}' because it is not configured: {}",
                provider_name,
                err
            );
            return Ok(Vec::new());
        }
        Err(err) => {
            log::warn!(
                "fetch_catalog_models: cannot build config for provider='{}': {}",
                provider_name,
                err
            );
            return Err(err.to_string());
        }
    };

    match factory.list_models(&resolved.pruned_config_str).await {
        Ok(model_list) => Ok(model_list
            .into_iter()
            .map(|model| ModelEntry {
                id: format!("{}/{}", provider_name, model),
                label: model.clone(),
                source: "catalog".to_string(),
                provider: provider_name.to_string(),
                model,
                node_id: None,
                node_label: None,
                family: None,
                quant: None,
                recipe: None,
                default_recipe: None,
                takes_recipes: false,
            })
            .collect()),
        Err(err) => {
            log::warn!(
                "fetch_catalog_models: failed to list models for {}: {}",
                provider_name,
                err
            );
            Err(err.to_string())
        }
    }
}

fn fetch_cached_gguf_models(
    provider: &str,
    factory_name: &str,
    list_cached: impl FnOnce() -> Result<
        Vec<querymt_provider_common::CachedGgufModel>,
        querymt_provider_common::ModelRefError,
    >,
) -> Vec<ModelEntry> {
    use querymt_provider_common::{canonical_id_from_hf, parse_gguf_metadata};

    // A patched build (`<base>+<build>`) is listed as its base.
    let base = querymt_utils::provider_type::provider_base(factory_name);
    if !matches!(base, "llama_cpp" | "mistralrs") {
        return Vec::new();
    }
    // Recipes are defined for `llama_cpp` only.
    let takes_recipes = base == "llama_cpp";

    let cached = match list_cached() {
        Ok(cached) => cached,
        Err(err) => {
            log::warn!(
                "fetch_cached_gguf_models: provider='{}' failed to read HF GGUF cache: {}",
                provider,
                err
            );
            return Vec::new();
        }
    };

    log::debug!(
        "fetch_cached_gguf_models: provider='{}' discovered {} cached GGUF files",
        provider,
        cached.len()
    );

    cached
        .into_iter()
        .map(|cached_model| {
            let id = canonical_id_from_hf(&cached_model.repo, &cached_model.filename);
            // `filename` is the repository-relative path: it stays in the id, the label is the
            // file name alone.
            let metadata = parse_gguf_metadata(&cached_model.filename);
            let label = cached_model
                .filename
                .rsplit('/')
                .next()
                .unwrap_or(&cached_model.filename)
                .to_string();
            ModelEntry {
                id: format!("{}/{}", provider, id),
                label,
                source: "cached".to_string(),
                provider: provider.to_string(),
                model: id,
                node_id: None,
                node_label: None,
                family: Some(metadata.family),
                quant: Some(metadata.quant),
                recipe: None,
                default_recipe: None,
                takes_recipes,
            }
        })
        .collect()
}

async fn fetch_custom_models(config: &AgentConfig, provider: &str) -> Vec<ModelEntry> {
    let store = config.provider.history_store();
    let Ok(custom_models) = store.list_custom_models(provider).await else {
        return Vec::new();
    };

    custom_models
        .into_iter()
        .map(|m| {
            let model = m
                .config_json
                .get("model")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| m.model_id.clone());
            ModelEntry {
                id: format!("{}/{}", m.provider.clone(), m.model_id),
                label: m.display_name,
                source: "custom".to_string(),
                provider: m.provider,
                model,
                node_id: None,
                node_label: None,
                family: m.family,
                quant: m.quant,
                recipe: None,
                default_recipe: None,
                takes_recipes: false,
            }
        })
        .collect()
}

/// Dedupe models with source-priority: custom > cached > catalog > preset.
fn dedupe_models(models: Vec<ModelEntry>) -> Vec<ModelEntry> {
    const SOURCE_PRIORITY: [&str; 4] = ["custom", "cached", "catalog", "preset"];

    let rank = |model: &ModelEntry| SOURCE_PRIORITY.iter().position(|s| *s == model.source);

    // Keep only known sources, ordered by priority (stable within a source),
    // then keep the first entry per id. Entries are moved, never cloned.
    let mut ranked: Vec<(usize, ModelEntry)> = models
        .into_iter()
        .filter_map(|model| rank(&model).map(|rank| (rank, model)))
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);

    let mut seen = HashSet::new();
    ranked
        .into_iter()
        .filter(|(_, model)| seen.insert(model.id.clone()))
        .map(|(_, model)| model)
        .collect()
}

// ── Remote enumerator ─────────────────────────────────────────────────────────

/// Shared remote enumerator used by UI + ACP.
#[cfg(feature = "remote")]
async fn enumerate_remote_models(mesh: &crate::agent::remote::MeshHandle) -> Vec<ModelEntry> {
    use querymt_remote::request_timeout::ask;
    use querymt_remote::{GetProviderCatalog, ProviderCatalogActor, scoped_provider_catalog};

    let mut all_remote = Vec::new();
    let mut seen_peers = std::collections::HashSet::new();

    for scope in mesh.active_scopes() {
        for peer_id in mesh.route_peer_ids() {
            if !seen_peers.insert(peer_id) {
                continue;
            }

            let catalog_name = scoped_provider_catalog(&scope, &peer_id);
            let Ok(Some(catalog_ref)) = mesh
                .lookup_actor::<ProviderCatalogActor>(catalog_name)
                .await
            else {
                continue;
            };

            if catalog_ref.id().peer_id() != Some(&peer_id) {
                continue;
            }
            let snapshot = match ask::<_, _, querymt_remote::ProviderCatalogSnapshot, String>(
                mesh,
                &catalog_ref,
                &GetProviderCatalog,
                std::time::Duration::from_secs(10),
                std::time::Duration::from_secs(10),
            )
            .await
            {
                Ok(snapshot) => snapshot,
                Err(e) => {
                    log::warn!(
                        "enumerate_remote_models: GetProviderCatalog failed for '{}': {}",
                        peer_id,
                        e
                    );
                    continue;
                }
            };

            let node_id = peer_id.to_string();

            log::debug!(
                "enumerate_remote_models: got {} models from node '{}' ({})",
                snapshot.providers.len(),
                snapshot.node.node_label.as_deref().unwrap_or("unknown"),
                node_id
            );

            for m in snapshot.providers {
                let model = m.model.unwrap_or_else(|| "*".to_string());
                let provider = m.provider;
                all_remote.push(ModelEntry {
                    id: format!("{}/{}", provider, model),
                    label: m.label.unwrap_or_else(|| {
                        if model == "*" {
                            format!("{} (all models)", provider)
                        } else {
                            model.clone()
                        }
                    }),
                    source: "catalog".to_string(),
                    provider,
                    model,
                    node_id: Some(node_id.clone()),
                    node_label: snapshot.node.node_label.clone(),
                    family: m.family,
                    quant: m.quant,
                    recipe: None,
                    default_recipe: None,
                    takes_recipes: false,
                });
            }
        }
    }

    all_remote
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::agent_config_builder::AgentConfigBuilder;
    use crate::session::sqlite_storage::SqliteStorage;
    use crate::test_utils::helpers::empty_plugin_registry;
    use querymt::LLMParams;
    use querymt::plugin::{Fut, LLMProviderFactory};
    use std::sync::Arc;

    /// A native-style (non-HTTP) factory whose listing ignores the config, like
    /// `apple_fm`; `custom` mirrors `supports_custom_models`.
    struct NativeStub {
        name: &'static str,
        custom: bool,
        models: Vec<&'static str>,
    }

    impl LLMProviderFactory for NativeStub {
        fn name(&self) -> &str {
            self.name
        }

        fn config_schema(&self) -> String {
            r#"{"type":"object","properties":{"model":{"type":"string"}}}"#.into()
        }

        fn from_config(&self, _: &str) -> Result<Box<dyn querymt::LLMProvider>, LLMError> {
            panic!("listing a catalog must not create an inference provider")
        }

        fn list_models<'a>(&'a self, _: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
            let models = self.models.iter().map(|m| (*m).to_owned()).collect();
            Box::pin(async move { Ok(models) })
        }

        fn supports_custom_models(&self) -> bool {
            self.custom
        }
    }

    /// A config whose active provider is `anthropic`, so the factories under test
    /// are only registered and never receive the active model.
    async fn config_with(stubs: Vec<NativeStub>) -> (AgentConfig, tempfile::TempDir) {
        let (plugins, dir) = empty_plugin_registry().unwrap();
        for stub in stubs {
            plugins.register_static(Arc::new(stub));
        }
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm = LLMParams::new().provider("anthropic").model("claude");
        let config = AgentConfigBuilder::new(Arc::new(plugins), storage, llm).build();
        (config, dir)
    }

    #[tokio::test]
    async fn native_factory_lists_without_a_configured_model() {
        let (config, _dir) = config_with(vec![NativeStub {
            name: "apple_fm",
            custom: false,
            models: vec!["system", "content-tagging"],
        }])
        .await;

        let catalog = enumerate_local_catalog(&config).await;

        let ids: Vec<_> = catalog.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["apple_fm/system", "apple_fm/content-tagging"]);
        assert!(catalog.provider_errors.is_empty());
    }

    #[tokio::test]
    async fn custom_model_native_factory_with_a_static_catalog_is_listed() {
        let (config, _dir) = config_with(vec![NativeStub {
            name: "custom_native",
            custom: true,
            models: vec!["static-model"],
        }])
        .await;

        let catalog = enumerate_local_catalog(&config).await;

        let ids: Vec<_> = catalog.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["custom_native/static-model"]);
        assert!(catalog.provider_errors.is_empty());
    }

    #[test]
    fn only_missing_credentials_count_as_unconfigured() {
        assert!(is_unconfigured(&SessionError::ProviderError(
            LLMError::AuthError("no key".into())
        )));
        assert!(is_unconfigured(&SessionError::CredentialRefresh {
            message: "expired".into(),
            relogin_required: true,
        }));
        assert!(!is_unconfigured(&SessionError::CredentialRefresh {
            message: "network".into(),
            relogin_required: false,
        }));
        assert!(!is_unconfigured(&SessionError::InvalidOperation(
            "bad config".into()
        )));
    }

    #[test]
    fn cached_gguf_uses_factory_eligibility_and_binding_identity() {
        let cached = fetch_cached_gguf_models("local-vision", "llama_cpp", || {
            Ok(vec![
                querymt_provider_common::CachedGgufModel {
                    repo: "fixture/demo-GGUF".into(),
                    filename: "demo-Q4_K_M.gguf".into(),
                    path: "demo-Q4_K_M.gguf".into(),
                    size_bytes: 0,
                    modified: std::time::SystemTime::UNIX_EPOCH,
                },
                querymt_provider_common::CachedGgufModel {
                    repo: "unsloth/Qwen4-35B-A3B-GGUF".into(),
                    filename: "Q8_0/Qwen4-35B-A3B-Q8_0.gguf".into(),
                    path: "Q8_0/Qwen4-35B-A3B-Q8_0.gguf".into(),
                    size_bytes: 0,
                    modified: std::time::SystemTime::UNIX_EPOCH,
                },
            ])
        });
        let [entry, nested] = cached.as_slice() else {
            panic!("expected two cached models")
        };
        assert_eq!(entry.provider, "local-vision");
        assert_eq!(entry.id, format!("local-vision/{}", entry.model));
        assert_eq!(entry.label, "demo-Q4_K_M.gguf");
        assert_eq!(
            nested.model,
            "hf:unsloth/Qwen4-35B-A3B-GGUF:Q8_0/Qwen4-35B-A3B-Q8_0.gguf"
        );
        assert_eq!(nested.label, "Qwen4-35B-A3B-Q8_0.gguf");
        assert_eq!(nested.quant.as_deref(), Some("Q8_0"));
        assert!(
            fetch_cached_gguf_models("llama_cpp", "unrelated", || {
                panic!("ineligible factory should not scan cache")
            })
            .is_empty()
        );
    }

    #[test]
    fn cached_files_under_a_patched_build() {
        let list = || {
            Ok(vec![querymt_provider_common::CachedGgufModel {
                repo: "fixture/demo-GGUF".into(),
                filename: "demo-Q4_K_M.gguf".into(),
                path: "demo-Q4_K_M.gguf".into(),
                size_bytes: 0,
                modified: std::time::SystemTime::UNIX_EPOCH,
            }])
        };
        let cached = fetch_cached_gguf_models("fubar", "llama_cpp+club3090", list);
        let [entry] = cached.as_slice() else {
            panic!("expected one cached model")
        };
        assert_eq!(entry.provider, "fubar");
        assert_eq!(entry.source, "cached");
        assert!(entry.takes_recipes);
        // mistralrs has no recipes: its files are listed without the mark.
        let mrs = fetch_cached_gguf_models("mrs", "mistralrs", list);
        assert_eq!(mrs.len(), 1);
        assert!(!mrs[0].takes_recipes);
    }

    #[test]
    fn dedupe_models_source_priority() {
        let models = vec![
            ModelEntry {
                id: "openai/model-a".into(),
                label: "Model A (catalog)".into(),
                source: "catalog".into(),
                provider: "openai".into(),
                model: "model-a".into(),
                node_id: None,
                node_label: None,
                family: None,
                quant: None,
                recipe: None,
                default_recipe: None,
                takes_recipes: false,
            },
            ModelEntry {
                id: "openai/model-a".into(),
                label: "Model A (custom)".into(),
                source: "custom".into(),
                provider: "openai".into(),
                model: "model-a".into(),
                node_id: None,
                node_label: None,
                family: Some("custom-family".into()),
                quant: None,
                recipe: None,
                default_recipe: None,
                takes_recipes: false,
            },
            ModelEntry {
                id: "llama_cpp/model-b".into(),
                label: "Model B".into(),
                source: "cached".into(),
                provider: "llama_cpp".into(),
                model: "model-b".into(),
                node_id: None,
                node_label: None,
                family: None,
                quant: Some("Q8_0".into()),
                recipe: None,
                default_recipe: None,
                takes_recipes: false,
            },
        ];

        let deduped = dedupe_models(models);
        assert_eq!(deduped.len(), 2);
        // custom wins over catalog for model-a
        assert_eq!(deduped[0].label, "Model A (custom)");
        assert_eq!(deduped[0].source, "custom");
        assert_eq!(deduped[1].id, "llama_cpp/model-b");
    }

    #[test]
    fn model_entry_serialization_shape() {
        let entry = ModelEntry {
            id: "openai/gpt-4".into(),
            label: "GPT-4".into(),
            source: "catalog".into(),
            provider: "openai".into(),
            model: "gpt-4".into(),
            node_id: None,
            node_label: None,
            family: None,
            quant: None,
            recipe: None,
            default_recipe: None,
            takes_recipes: false,
        };

        let json = serde_json::to_value(&entry).expect("serialize");
        assert_eq!(json["id"], "openai/gpt-4");
        assert_eq!(json["source"], "catalog");
        // Optional None fields should be absent
        assert!(json.get("node_id").is_none());
        assert!(json.get("family").is_none());
    }

    #[test]
    fn model_entry_with_node_serialization() {
        let entry = ModelEntry {
            id: "anthropic/model-x".into(),
            label: "Model X".into(),
            source: "catalog".into(),
            provider: "anthropic".into(),
            model: "model-x".into(),
            node_id: Some("peer-abc".into()),
            node_label: Some("node-1".into()),
            family: Some("claude".into()),
            quant: None,
            recipe: None,
            default_recipe: None,
            takes_recipes: false,
        };

        let json = serde_json::to_value(&entry).expect("serialize");
        assert_eq!(json["node_id"], "peer-abc");
        assert_eq!(json["node_label"], "node-1");
        assert_eq!(json["family"], "claude");
        assert!(json.get("quant").is_none());
    }

    #[test]
    fn registry_invalidate_clears_caches() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        runtime.block_on(async {
            let registry = ModelRegistry::new();
            // Just verify invalidation doesn't panic on empty caches.
            registry.invalidate_all().await;
            drop(registry);
        });
    }

    /// Verifies that ModelEntry.id can be parsed back into (provider, model) by
    /// splitting on the first `/`. This is the contract that session_actor relies on.
    #[test]
    fn model_entry_id_parses_provider_and_model() {
        // Catalog model: provider/model
        let id = "anthropic/claude-opus-4-6";
        let slash = id.find('/').expect("should contain /");
        assert_eq!(&id[..slash], "anthropic");
        assert_eq!(&id[slash + 1..], "claude-opus-4-6");

        // HF cached model: provider/hf:org/repo:file (model part contains slashes)
        let id = "llama_cpp/hf:unsloth/Qwen2.5-Coder-32B-Instruct-GGUF:Q8_0.gguf";
        let slash = id.find('/').expect("should contain /");
        assert_eq!(&id[..slash], "llama_cpp");
        assert_eq!(
            &id[slash + 1..],
            "hf:unsloth/Qwen2.5-Coder-32B-Instruct-GGUF:Q8_0.gguf"
        );

        // File-path model: provider/file:/absolute/path
        let id = "llama_cpp/file:/home/user/models/model.gguf";
        let slash = id.find('/').expect("should contain /");
        assert_eq!(&id[..slash], "llama_cpp");
        assert_eq!(&id[slash + 1..], "file:/home/user/models/model.gguf");

        // OpenRouter model with nested slash in model name
        let id = "openrouter/openai/gpt-5.3-codex";
        let slash = id.find('/').expect("should contain /");
        assert_eq!(&id[..slash], "openrouter");
        assert_eq!(&id[slash + 1..], "openai/gpt-5.3-codex");
    }
}
