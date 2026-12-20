pub mod provider_type;
pub mod str_utils;
pub mod telemetry;

pub const BUILD_VERSION: &str = env!("QMT_BUILD_VERSION");

/// The release or workspace version with its source revision, for `--version`.
pub const CLI_VERSION: &str = env!("QMT_CLI_VERSION");

#[cfg(feature = "secret-store")]
pub mod secret_store;

#[cfg(feature = "oauth")]
pub mod oauth;

#[cfg(feature = "providers")]
pub mod providers;

#[cfg(feature = "test-support")]
pub mod test_home;

/// OAuth flow interaction mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum OAuthFlowKind {
    /// Redirect/callback flow where the user pastes the callback URL or code.
    RedirectCode,
    /// Device flow where the backend polls the provider's token endpoint.
    DevicePoll,
}
