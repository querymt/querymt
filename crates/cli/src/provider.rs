use querymt::dynamic::PluginRegistryDynamicExt;
use querymt::plugin::host::PluginRegistry;
use querymt::provider_config::ProviderConfigBuilder;

use crate::cli_args::CliArgs;
use crate::secret_store::SecretStore;
use querymt::error::LLMError;

/// Splits "provider:model" or just "provider" into (provider, Option<model>)
pub fn split_provider(s: &str) -> (String, Option<String>) {
    match s.split_once(':') {
        Some((p, m)) => (p.to_string(), Some(m.to_string())),
        None => (s.to_string(), None),
    }
}

/// Retrieves provider and model information from CLI args or default store
pub async fn get_provider_info(args: &CliArgs) -> Option<(String, Option<String>)> {
    if let Some(ref s) = args.backend {
        return Some(split_provider(s));
    }
    if let Ok(store) = SecretStore::new_async().await
        && let Ok(Some(default)) = store.run(|store| Ok(store.get_default_provider())).await
    {
        return Some(split_provider(&default));
    }
    None
}

/// Try to resolve an API key from CLI args, OAuth tokens, secret store, or environment
///
/// Priority order:
/// 1. CLI args (--api-key)
/// 2. providers.toml [providers.config].api_key (if explicitly set)
/// 3. OAuth tokens (if provider supports OAuth and tokens are valid)
/// 4. Secret store (API key)
/// 5. Environment variable
pub async fn get_api_key(
    provider: &str,
    args: &CliArgs,
    registry: &PluginRegistry,
    builder: &querymt::LLMBuilder<querymt::BoundRegistry<'_>>,
) -> Option<String> {
    if let Some(key) = &args.api_key {
        return Some(key.clone());
    }
    let factory = registry.get(provider).await?;
    fallback_key(provider, registry, builder, factory.as_ref(), async || {
        lookup_key(provider, factory.as_ref()).await
    })
    .await
}

async fn fallback_key(
    provider: &str,
    registry: &PluginRegistry,
    builder: &querymt::LLMBuilder<querymt::BoundRegistry<'_>>,
    factory: &dyn querymt::plugin::LLMProviderFactory,
    lookup: impl AsyncFnOnce() -> Option<String>,
) -> Option<String> {
    // Resolve credentials against the endpoint selected by CLI and recipe options.
    let mut cfg = ProviderConfigBuilder::from_registry_provider(registry, provider).ok()?;
    cfg.merge_provider_overrides(factory, &serde_json::to_value(builder).ok()?);
    if cfg.contains_non_empty_str("api_key") || cfg.no_auth(factory) {
        return None;
    }
    if cfg.allows_ambient_auth(provider, factory) {
        return lookup().await;
    }
    let name = cfg.stored_api_key_name(provider, factory)?;
    SecretStore::new_async()
        .await
        .ok()?
        .run(move |store| store.try_get(&name))
        .await
        .ok()
        .flatten()
}

async fn lookup_key(
    provider: &str,
    factory: &dyn querymt::plugin::LLMProviderFactory,
) -> Option<String> {
    // Prefer OAuth over API keys when no explicit config key exists.
    if let Ok(oauth_provider) = querymt_utils::oauth::get_oauth_provider(provider, None)
        && let Ok(mut store) = SecretStore::new_async().await
    {
        // Try to get a valid OAuth token (will refresh if needed)
        if let Ok(token) =
            querymt_utils::oauth::get_valid_token(oauth_provider.as_ref(), &mut store).await
        {
            log::debug!("Using OAuth token for {}", provider);
            return Some(token);
        }
    }

    // Fall back to API key from secret store or environment.
    if let Some(http_factory) = factory.as_http()
        && let Some(name) = http_factory.api_key_name()
    {
        let stored_name = name.clone();
        let key = if let Ok(store) = SecretStore::new_async().await {
            store
                .run(move |store| store.try_get(&stored_name))
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        return key.or_else(|| std::env::var(name).ok());
    }
    None
}

/// Initializes provider registry WITHOUT loading plugins (lazy loading)
pub async fn get_provider_registry(args: &CliArgs) -> Result<PluginRegistry, LLMError> {
    let cfg_path = querymt_utils::providers::get_providers_config(args.provider_config.clone())
        .await
        .map_err(|e| LLMError::GenericError(format!("{:?}", e)))?;

    Ok(PluginRegistry::from_path(cfg_path)?.with_dynamic_loaders())
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt::plugin::{Fut, LLMProviderFactory};

    struct Fixture;

    impl LLMProviderFactory for Fixture {
        fn name(&self) -> &str {
            "openai"
        }
        fn config_schema(&self) -> String {
            "{}".into()
        }
        fn from_config(&self, _: &str) -> Result<Box<dyn querymt::LLMProvider>, LLMError> {
            unreachable!()
        }
        fn list_models<'a>(&'a self, _: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn direct_cli_fallback_respects_final_base_url() {
        let registry = PluginRegistry::empty();
        let builder = || registry.builder("openai");
        let custom = "http://127.0.0.1:8080/v1";
        let stored = async || Some("stored-sentinel".to_string());
        assert_eq!(
            fallback_key("openai", &registry, &builder(), &Fixture, stored)
                .await
                .as_deref(),
            Some("stored-sentinel")
        );
        for direct in [
            builder().base_url(custom),
            builder()
                .base_url("https://api.openai.com/v1")
                .parameter("base_url", custom.into()),
        ] {
            assert_eq!(
                fallback_key("openai", &registry, &direct, &Fixture, stored).await,
                None
            );
        }
    }
}
