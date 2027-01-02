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
) -> Result<Option<String>, LLMError> {
    if let Some(key) = args.api_key.as_ref().filter(|key| !key.trim().is_empty()) {
        return Ok(Some(key.clone()));
    }
    let Some(factory) = registry.get(provider).await else {
        return Ok(None);
    };
    if !ProviderConfigBuilder::uses_openai_credentials(factory.as_ref())
        && let Some(key) = &args.api_key
    {
        return Ok(Some(key.clone()));
    }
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
) -> Result<Option<String>, LLMError> {
    let mut cfg = ProviderConfigBuilder::from_registry_provider(registry, provider)?;
    // Only the OpenAI group selects credential sources using CLI and recipe options.
    if ProviderConfigBuilder::uses_openai_credentials(factory) {
        cfg.merge_provider_overrides(factory, None, &serde_json::to_value(builder)?);
    }
    if cfg
        .get_str("api_key")
        .is_some_and(|key| !key.trim().is_empty())
        || cfg.no_auth(factory)
    {
        return Ok(None);
    }
    if cfg.allows_ambient_auth(provider, factory) {
        return Ok(lookup().await);
    }
    lookup_scoped_key(provider, &cfg, factory).await
}

pub(crate) async fn lookup_scoped_key(
    provider: &str,
    cfg: &ProviderConfigBuilder,
    factory: &dyn querymt::plugin::LLMProviderFactory,
) -> Result<Option<String>, LLMError> {
    let Some(name) = cfg.stored_api_key_name(provider, factory) else {
        return Ok(None);
    };
    let required =
        cfg.get_str("auth_type") == Some("api_key") || cfg.allows_ambient_auth("openai", factory);
    scoped_key_result(provider, required, read_stored_key(name).await)
}

fn scoped_key_result(
    provider: &str,
    required: bool,
    result: std::io::Result<Option<String>>,
) -> Result<Option<String>, LLMError> {
    let reason = match result {
        Ok(Some(key)) if !key.trim().is_empty() => return Ok(Some(key)),
        _ if !required => return Ok(None),
        Err(_) => "Could not read the credential store",
        Ok(_) => "No API key found",
    };
    Err(LLMError::AuthError(format!(
        "{reason} for provider '{provider}'. Set `api_key` for this provider in its configuration."
    )))
}

async fn read_stored_key(name: String) -> std::io::Result<Option<String>> {
    SecretStore::new_async()
        .await?
        .run(move |store| store.try_get(&name))
        .await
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
        fn from_config(&self, cfg: &str) -> Result<Box<dyn querymt::LLMProvider>, LLMError> {
            let cfg: serde_json::Value = serde_json::from_str(cfg)?;
            assert!(cfg["api_key"].as_str() == Some("stored-sentinel"));
            Err(LLMError::NotImplemented("fixture provider".into()))
        }
        fn list_models<'a>(&'a self, _: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
            unreachable!()
        }
    }

    #[test]
    fn scoped_key_result_respects_the_auth_requirement() {
        let empty = || Ok(None);
        let unavailable = || Err(std::io::Error::other("fixture error"));
        for (result, expected) in [
            (empty(), "No API key found"),
            (unavailable(), "Could not read the credential store"),
        ] {
            let Err(LLMError::AuthError(message)) = scoped_key_result("regional", true, result)
            else {
                panic!("expected a scoped credential diagnostic");
            };
            assert!(message.contains(expected));
            assert!(message.contains("'regional'") && message.contains("`api_key`"));
            assert!(!message.contains("fixture error"));
        }
        assert_eq!(scoped_key_result("regional", false, empty()).unwrap(), None);
        assert_eq!(
            scoped_key_result("regional", false, unavailable()).unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn direct_cli_fallback_respects_final_base_url() {
        let config = tempfile::Builder::new().suffix(".toml").tempfile().unwrap();
        std::fs::write(
            config.path(),
            r#"
[[providers]]
name = "openai"
path = "fixture"
[providers.config]
api_key = "   "
"#,
        )
        .unwrap();
        let registry = PluginRegistry::from_path(config.path()).unwrap();
        registry.register_static(std::sync::Arc::new(Fixture));
        let builder = || registry.builder("openai");
        let custom = "http://127.0.0.1:8080/v1";
        let stored = async || Some("stored-sentinel".to_string());
        let direct = builder();
        let key = fallback_key("openai", &registry, &direct, &Fixture, stored)
            .await
            .unwrap()
            .expect("a configured blank key allows lookup");
        assert!(matches!(
            direct.api_key(key).build().await,
            Err(LLMError::NotImplemented(_))
        ));
        for direct in [
            builder().base_url(custom).api_key(" \t"),
            builder()
                .base_url("https://api.openai.com/v1")
                .parameter("base_url", custom.into()),
        ] {
            assert_eq!(
                fallback_key("openai", &registry, &direct, &Fixture, stored)
                    .await
                    .unwrap(),
                None
            );
        }
    }
}
