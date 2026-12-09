//! The plugin registry as the recipe code's providers, signature check and pinned-artifact
//! fetcher.

use async_trait::async_trait;
use querymt::plugin::host::{PluginRegistry, SignatureCheck};
use querymt_recipes::provider::{SignatureChecker, SignatureResult, TrustedPin, type_mismatch};

use super::plan::{LoadedProvider, ProviderLoader};
use super::step::PinFetcher;

pub struct RegistryHost<'a> {
    pub registry: &'a PluginRegistry,
}

#[async_trait]
impl ProviderLoader for RegistryHost<'_> {
    async fn load(&self, name: &str) -> Option<LoadedProvider> {
        let factory = self.registry.get(name).await?;
        Some(LoadedProvider {
            provider_type: factory.name().to_string(),
            schema: serde_json::from_str(&factory.config_schema()).ok(),
        })
    }
}

#[async_trait]
impl SignatureChecker for RegistryHost<'_> {
    async fn check(&self, artifact: &str, signer: Option<&str>) -> SignatureResult {
        let reference = artifact.strip_prefix("oci://").unwrap_or(artifact);
        match self
            .registry
            .oci_downloader
            .check_signature(reference, signer)
            .await
        {
            SignatureCheck::Verified => SignatureResult::Verified,
            SignatureCheck::NotVerified => SignatureResult::NotVerified,
            SignatureCheck::Unchecked => SignatureResult::Unchecked,
        }
    }
}

#[async_trait]
impl PinFetcher for RegistryHost<'_> {
    /// Add the trusted artifact to the registry as a provider, then fetch and load it (the
    /// registry verifies it under the entry's signature policy) and check its type.
    async fn fetch(&self, entry: &TrustedPin) -> Result<(), String> {
        let name = entry.provider_name();
        if self.registry.added_provider(&name).is_none() {
            self.registry
                .add_provider(entry.provider_config())
                .map_err(|e| e.to_string())?;
        }
        let factory = match self.registry.get(&name).await {
            Some(factory) => factory,
            None => {
                // `get` only logs why; load once more to give the reason.
                let config = self
                    .registry
                    .added_provider(&name)
                    .ok_or_else(|| format!("provider `{name}` was not added"))?;
                return match self.registry.load_and_process_plugin(&config).await {
                    Err(error) => Err(error.to_string()),
                    Ok(_) => Err(format!("`{}` could not be loaded", entry.artifact)),
                };
            }
        };
        if factory.name() != entry.factory {
            self.registry.remove_provider(&name);
            return Err(type_mismatch(&entry.factory, factory.name()).to_string());
        }
        Ok(())
    }
}
