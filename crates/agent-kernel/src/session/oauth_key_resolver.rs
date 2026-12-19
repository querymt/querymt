//! The API-key resolver of OAuth providers: provider resolution installs it
//! so a request refreshes an expired token (deviations.md DEV-131 point 1;
//! the kernel calls `querymt_utils::oauth` directly, no port).

use querymt::auth::ApiKeyResolver;
use querymt::error::LLMError;
use querymt_utils::oauth::get_or_refresh_token;
use std::future::Future;
use std::pin::Pin;

/// Resolves API credentials by refreshing OAuth tokens from the system keyring.
///
/// On each [`resolve()`](ApiKeyResolver::resolve) call, this resolver invokes
/// [`get_or_refresh_token`] which:
/// - Returns the cached token if it's still valid
/// - Refreshes an expired token using the stored refresh token
/// - Fails if no OAuth session exists for the provider
///
/// The resolved token is stored internally and returned by
/// [`current()`](ApiKeyResolver::current) for synchronous access in
/// provider request builders.
pub(crate) struct OAuthKeyResolver {
    provider_name: String,
    cached_key: parking_lot::RwLock<String>,
}

impl OAuthKeyResolver {
    /// Create a new OAuth resolver for the given provider.
    ///
    /// `initial_key` is the token obtained at provider construction time.
    /// It will be returned by `current()` until the first `resolve()` call
    /// updates it.
    pub(crate) fn new(provider_name: impl Into<String>, initial_key: impl Into<String>) -> Self {
        Self {
            provider_name: provider_name.into(),
            cached_key: parking_lot::RwLock::new(initial_key.into()),
        }
    }
}

impl std::fmt::Debug for OAuthKeyResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthKeyResolver")
            .field("provider_name", &self.provider_name)
            .field("cached_key", &"<redacted>")
            .finish()
    }
}

impl ApiKeyResolver for OAuthKeyResolver {
    fn resolve(&self) -> Pin<Box<dyn Future<Output = Result<(), LLMError>> + Send + '_>> {
        Box::pin(async {
            let token = get_or_refresh_token(&self.provider_name)
                .await
                .map_err(|e| {
                    // A rejected login is permanent (AuthError); a temporary
                    // refresh failure is retryable (Transport).
                    if let Some(refresh) = querymt_utils::oauth::token_refresh_error(&e) {
                        return LLMError::from(
                            crate::session::error::SessionError::CredentialRefresh {
                                message: refresh.to_string(),
                                relogin_required: refresh.relogin_required(),
                            },
                        );
                    }
                    LLMError::AuthError(format!("OAuth refresh failed: {}", e))
                })?;
            *self.cached_key.write() = token;
            Ok(())
        })
    }

    fn current(&self) -> String {
        self.cached_key.read().clone()
    }
}
