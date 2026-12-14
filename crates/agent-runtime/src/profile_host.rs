//! Runtime-side profile contracts.
//!
//! The profile manager lives in the top crate because it builds `api::Agent`.
//! Runtime code only needs the data types, the catalog trait and the
//! [`ProfileRuntimeHost`] abstraction defined here. The types that the
//! `ProfileHost` port names (bindings, metadata, the runtime view) are kernel
//! data in `extension/profile_binding.rs`; the catalog types are here.

use crate::config::Config;
pub use crate::extension::profile_binding::{
    ProfileConfigKind, ProfileMetadata, ProfileRuntimeView, ProfileSource,
    ResolvedProfileProviderLock, ResolvedProviderLockEntry, SessionProfileBinding,
};
use anyhow::Result;
use async_trait::async_trait;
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

impl ProfileRuntimeView {
    /// Local member by id, built on first use (`None` for unknown ids, remote
    /// members and members that cannot be built).
    pub fn delegate(&self, id: &str) -> Option<Arc<crate::agent::AgentRuntime>> {
        self.handle.local_member(id)
    }
}

/// Object-safe interface to the profile runtime manager, implemented by the
/// top crate's `ProfileRuntimeManager`.
#[async_trait]
pub trait ProfileRuntimeHost: Send + Sync {
    async fn list_profiles(&self) -> Result<Vec<ProfileMetadata>>;
    async fn active_profile_id(&self) -> String;
    async fn set_active_profile(&self, profile_id: &str) -> Result<()>;
    async fn active_runtime(&self) -> Result<Arc<ProfileRuntimeView>>;
    async fn runtime_for_profile(&self, profile_id: &str) -> Result<Arc<ProfileRuntimeView>>;
    async fn bind_session_to_runtime(
        &self,
        session_id: &str,
        runtime: &ProfileRuntimeView,
    ) -> Result<SessionProfileBinding>;
    async fn set_session_binding(
        &self,
        session_id: &str,
        binding: SessionProfileBinding,
    ) -> Result<()>;
    async fn session_binding(&self, session_id: &str) -> Option<SessionProfileBinding>;
    async fn adopt_unbound_session(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionProfileBinding>>;
    async fn materialized_runtimes(&self) -> Vec<Arc<ProfileRuntimeView>>;
    async fn mcp_servers(&self) -> Vec<(String, crate::config::McpServerConfig)>;
    /// Ids and settings of the listed profiles that enable managed
    /// worktrees, read from the catalog without building runtimes.
    async fn workspace_profiles(&self) -> Vec<(String, crate::config::WorkspaceSettings)>;
    async fn forget_session_binding(&self, session_id: &str) -> Option<SessionProfileBinding>;
    async fn shutdown(&self);
}

/// Shared handle to the profile runtime manager.
pub type ProfileRuntimeHandle = Arc<dyn ProfileRuntimeHost>;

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
