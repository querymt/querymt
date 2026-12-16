use super::profile_binding::{ProfileMetadata, ProfileRuntimeView, SessionProfileBinding};
use crate::acp::protocol::Error;
use async_trait::async_trait;
use std::sync::Arc;

/// What the kernel and the mesh ask of the profiles of a runtime (design D2,
/// D3). A single port: the kernel's `ProfileSessionHost`, which `Core` registers, provides it.
///
/// It is not a question of who owns a session (that is
/// [`SessionHost`](super::SessionHost)): it lists profiles, builds their
/// runtimes, writes the binding of a new or forked session and answers what
/// a peer asks of the profiles of its owner. The provider is always present
/// in a runtime of the default composition; [`configured`](Self::configured)
/// says whether a profile manager has been set yet.
#[async_trait]
pub trait ProfileHost: Send + Sync {
    /// Whether a profile manager is set. Every other method answers as for a
    /// runtime without profiles while it is not.
    fn configured(&self) -> bool;

    /// The listed profiles.
    ///
    /// # Errors
    ///
    /// The catalog's error.
    async fn list_profiles(&self) -> anyhow::Result<Vec<ProfileMetadata>>;

    /// The id of the active profile (empty without profiles).
    async fn active_profile_id(&self) -> String;

    /// The runtime of profile `profile_id`, built if needed.
    ///
    /// # Errors
    ///
    /// The profile cannot be loaded, or no profiles are configured.
    async fn runtime_for_profile(
        &self,
        profile_id: &str,
    ) -> anyhow::Result<Arc<ProfileRuntimeView>>;

    /// Writes `binding` as the binding of `session_id`.
    ///
    /// # Errors
    ///
    /// The store's error, or no profiles are configured.
    async fn set_session_binding(
        &self,
        session_id: &str,
        binding: SessionProfileBinding,
    ) -> anyhow::Result<()>;

    /// The profile runtimes built so far.
    async fn materialized_runtimes(&self) -> Vec<Arc<ProfileRuntimeView>>;

    /// Ids and settings of the listed profiles that enable managed
    /// worktrees, read from the catalog without building runtimes.
    async fn workspace_profiles(&self) -> Vec<(String, crate::config::WorkspaceSettings)>;

    /// The answer to a peer's `ListRemoteProfiles`: the profiles and the
    /// active one, as the wire has them.
    ///
    /// # Errors
    ///
    /// The ACP error the handler reports.
    async fn owner_profiles(&self) -> Result<serde_json::Value, Error>;
}
