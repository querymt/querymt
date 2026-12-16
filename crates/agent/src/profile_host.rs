//! Profile contracts at the path they had before the split.
//!
//! The kernel's part (`ProfileRuntimeHost`, `ProfileRuntimeHandle` and the data
//! types of `extension/profile_binding.rs`) is re-exported from
//! `querymt_agent_runtime::profile_host`; the catalog types are the root's.

use crate::config::Config;
use anyhow::Result;
use async_trait::async_trait;
pub use querymt_agent_runtime::profile_host::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Optional top-level `[profile]` TOML metadata used only by local catalogs.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProfileProviderMode {
    #[default]
    Legacy,
    Overlay,
    Locked,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProfileProviderRequirement {
    pub artifact: String,
    pub factory: String,
    #[serde(default = "default_native_provider_kind")]
    pub kind: String,
    #[serde(default)]
    pub plugin_api: Option<u32>,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub signer: Option<String>,
}

fn default_native_provider_kind() -> String {
    "native".to_string()
}

/// Loaded profile document backed by the existing config model.
#[derive(Debug)]
pub struct ProfileDocument {
    pub metadata: ProfileMetadata,
    pub provider_mode: ProfileProviderMode,
    pub providers: BTreeMap<String, ProfileProviderRequirement>,
    pub config: Config,
}

#[async_trait]
pub trait ProfileCatalog: Send + Sync {
    async fn list_profiles(&self) -> Result<Vec<ProfileMetadata>>;
    async fn load_profile(&self, id: &str) -> Result<ProfileDocument>;

    fn watch_roots(&self) -> Vec<PathBuf> {
        Vec::new()
    }
}

#[async_trait]
impl<T> ProfileCatalog for Arc<T>
where
    T: ProfileCatalog + ?Sized,
{
    async fn list_profiles(&self) -> Result<Vec<ProfileMetadata>> {
        (**self).list_profiles().await
    }

    async fn load_profile(&self, id: &str) -> Result<ProfileDocument> {
        (**self).load_profile(id).await
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        (**self).watch_roots()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requirement_toml(plugin_api: &str) -> String {
        format!(
            "artifact = \"ghcr.io/querymt/llama-cpp:0.6.0\"\nfactory = \"llama_cpp\"\nplugin_api = {plugin_api}\n"
        )
    }

    #[test]
    fn configured_abi_is_not_an_unsigned_integer() {
        for value in ["-1", "\"3\""] {
            let error = toml::from_str::<ProfileProviderRequirement>(&requirement_toml(value))
                .expect_err("a non-unsigned plugin_api must fail to load");
            let message = error.to_string();
            assert!(
                message.contains("plugin_api"),
                "error for plugin_api = {value} must name the key: {message}"
            );
        }

        let requirement = toml::from_str::<ProfileProviderRequirement>(&requirement_toml("3"))
            .expect("an unsigned integer is accepted");
        assert_eq!(requirement.plugin_api, Some(3));
    }
}
