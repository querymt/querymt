//! OAuth token management for the agent crate
//!
//! This module provides functionality to read and refresh OAuth tokens from the system keyring.
//! It shares the same keyring storage as the CLI (`qmt auth login`) for seamless integration.
//!
//! # Features
//!
//! - Read OAuth tokens from system keyring
//! - Automatic token refresh when expired
//! - Compatible with CLI's token storage
//!
//! # Usage
//!
//! Enable the `oauth` feature in your `Cargo.toml`:
//!
//! ```toml
//! [dependencies]
//! querymt-agent = { version = "0.1", features = ["oauth"] }
//! ```
//!
//! The OAuth tokens are automatically used when building providers:
//!
//! ```rust,ignore
//! # // `Agent` is defined in the `querymt-agent` facade crate.
//! # use querymt_agent::prelude::*;
//! # async fn example() -> anyhow::Result<()> {
//! // Tokens from `qmt auth login anthropic` are automatically used
//! let agent = Agent::builder()
//!     .provider("anthropic", "claude-sonnet-4-20250514")
//!     .build()
//!     .await?;
//! # Ok(())
//! # }
//! ```

pub mod mcp_labels;
pub mod service;

// Re-export AuthMethod from session::provider (the canonical definition)
// so auth and ACP control code can access it via `crate::auth::AuthMethod`.
pub use querymt_agent_runtime::session::provider::AuthMethod;

// Re-export SecretStore unconditionally (used for plain API-key storage too).
pub use querymt_utils::secret_store::SecretStore;

// OAuth-specific re-exports — only available with the `oauth` feature.
#[cfg(feature = "oauth")]
pub use querymt_utils::OAuthFlowKind;
#[cfg(feature = "oauth")]
pub use querymt_utils::oauth::{
    OAuthFlowData, OAuthMode, OAuthProvider, OAuthUI, TokenSet, anthropic_callback_server,
    authenticate, extract_code_from_query, get_oauth_provider, get_or_refresh_token,
    get_valid_token, invalidate_cached_tokens, lock_provider_tokens, openai_callback_server,
    refresh_tokens, show_auth_status,
};
