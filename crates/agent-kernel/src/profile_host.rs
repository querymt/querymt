//! Runtime-side profile contracts.
//!
//! The profile manager lives in the top crate because it builds `api::Agent`.
//! Runtime code only needs the [`ProfileRuntimeHost`] abstraction defined here.
//! The types that the `ProfileHost` port names (bindings, metadata, the runtime
//! view) are kernel data in `extension/profile_binding.rs`; the catalog types
//! (`ProfileCatalog`, `ProfileDocument` and their provider types) are the
//! root crate's, `querymt_agent::profile_host`.

pub use crate::extension::profile_binding::{
    ProfileConfigKind, ProfileMetadata, ProfileRuntimeView, ProfileSource,
    ResolvedProfileProviderLock, ResolvedProviderLockEntry, SessionProfileBinding,
};
use anyhow::Result;
use async_trait::async_trait;
use std::sync::Arc;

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
