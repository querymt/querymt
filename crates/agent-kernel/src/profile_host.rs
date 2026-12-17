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
///
/// Implemented by the composition root; the kernel calls it directly and through its own
/// `ProfileHost` provider, `ProfileSessionHost`.
#[async_trait]
pub trait ProfileRuntimeHost: Send + Sync {
    /// The profiles the catalog lists.
    async fn list_profiles(&self) -> Result<Vec<ProfileMetadata>>;
    /// The id of the active profile.
    async fn active_profile_id(&self) -> String;
    /// Makes `profile_id` the active profile; fails when the catalog cannot load it.
    async fn set_active_profile(&self, profile_id: &str) -> Result<()>;
    /// The runtime of the active profile, built on first use.
    async fn active_runtime(&self) -> Result<Arc<ProfileRuntimeView>>;
    /// The runtime of `profile_id`, built on first use; fails once the manager is shut down.
    async fn runtime_for_profile(&self, profile_id: &str) -> Result<Arc<ProfileRuntimeView>>;
    /// Binds `session_id` to the profile of `runtime`, persists the binding and returns it.
    async fn bind_session_to_runtime(
        &self,
        session_id: &str,
        runtime: &ProfileRuntimeView,
    ) -> Result<SessionProfileBinding>;
    /// Stores `binding` for `session_id`, persisted when shared storage exists.
    async fn set_session_binding(
        &self,
        session_id: &str,
        binding: SessionProfileBinding,
    ) -> Result<()>;
    /// The binding of `session_id`: the cached one, else the persisted one checked against its profile.
    async fn session_binding(&self, session_id: &str) -> Option<SessionProfileBinding>;
    /// Binds a session without a usable binding to the default embedded profile, else the active one.
    async fn adopt_unbound_session(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionProfileBinding>>;
    /// The runtimes built so far.
    async fn materialized_runtimes(&self) -> Vec<Arc<ProfileRuntimeView>>;
    /// Every MCP server declaration across profiles, labelled with its source.
    async fn mcp_servers(&self) -> Vec<(String, crate::config::McpServerConfig)>;
    /// Ids and settings of the listed profiles that enable managed
    /// worktrees, read from the catalog without building runtimes.
    async fn workspace_profiles(&self) -> Vec<(String, crate::config::WorkspaceSettings)>;
    /// Drops the binding of `session_id` from the cache and from storage; returns the cached one.
    async fn forget_session_binding(&self, session_id: &str) -> Option<SessionProfileBinding>;
    /// Shuts down every built runtime; later `runtime_for_profile` calls fail.
    async fn shutdown(&self);
}

/// Shared handle to the profile runtime manager.
pub type ProfileRuntimeHandle = Arc<dyn ProfileRuntimeHost>;
