//! What the MCP login service and the profile code say about MCP servers:
//! the labels of profile sources, the server name of an `mcp:<server>`
//! provider id and the error classes of OAuth failures. They moved here from
//! `mcp_auth.rs` because the kernel does not use them (deviations.md DEV-131
//! point 4, DEV-132); the kernel keeps the credential store.

use querymt_agent_runtime::mcp_auth::MCP_PROVIDER_PREFIX;

/// Server name of an `mcp:<server>` provider id.
pub fn server_of_provider(provider: &str) -> Option<&str> {
    provider.strip_prefix(MCP_PROVIDER_PREFIX)
}

/// Layers a profile's MCP servers come from besides its own file: its
/// `.agents/` layer, and the runtime built from it.
pub const PROFILE_SOURCE_LAYERS: [&str; 2] = [".agents", "running"];

/// Label of MCP servers that profile `profile_id` declares, for the auth
/// status and its errors: `profile <id>`, or `profile <id> (<layer>)` for one
/// of [`PROFILE_SOURCE_LAYERS`]. [`profile_of_source`] reads it back.
pub fn profile_source(profile_id: &str, layer: Option<&str>) -> String {
    debug_assert!(layer.is_none_or(|layer| PROFILE_SOURCE_LAYERS.contains(&layer)));
    match layer {
        Some(layer) => format!("profile {profile_id} ({layer})"),
        None => format!("profile {profile_id}"),
    }
}

/// The profile id of a [`profile_source`] label; `None` for other sources
/// (the agent configuration).
pub fn profile_of_source(source: &str) -> Option<&str> {
    let rest = source.strip_prefix("profile ")?;
    Some(
        PROFILE_SOURCE_LAYERS
            .iter()
            .find_map(|layer| rest.strip_suffix(&format!(" ({layer})")))
            .unwrap_or(rest),
    )
}

/// Low-cardinality class of an OAuth failure, for the `error.type` span
/// attribute and metric labels. Never contains server-provided text.
#[cfg(feature = "oauth")]
pub fn auth_error_type(error: &rmcp::transport::AuthError) -> &'static str {
    use rmcp::transport::AuthError;
    let forbidden = |text: &str| text.contains("403");
    match error {
        AuthError::RegistrationFailed(m) if forbidden(m) => "registration_http_403",
        AuthError::RegistrationFailed(_) => "registration",
        AuthError::MetadataError(m) if forbidden(m) => "metadata_http_403",
        AuthError::MetadataError(_)
        | AuthError::NoAuthorizationSupport
        | AuthError::PkceUnsupported
        | AuthError::AuthorizationServerMismatch { .. } => "metadata",
        AuthError::AuthorizationServerMissingIssuer { .. } => "missing_issuer",
        AuthError::TokenExchangeFailed(_) | AuthError::OAuthError(_) => "token_exchange",
        AuthError::CredentialStoreError(m) if m.contains("strict_scopes") => "scope_exceeded",
        AuthError::CredentialStoreError(_) => "credential_store",
        AuthError::HttpError(_) => "http",
        AuthError::UrlError(_) => "url",
        _ => "other",
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;

    #[test]
    fn profile_source_reads_back() {
        for layer in [None, Some(".agents"), Some("running")] {
            let label = profile_source("work (old)", layer);
            assert_eq!(profile_of_source(&label), Some("work (old)"), "{label}");
        }
        assert_eq!(profile_of_source("agent configuration"), None);
    }

    #[test]
    fn server_of_provider_reads_mcp_provider_ids() {
        assert_eq!(server_of_provider("mcp:linear"), Some("linear"));
        assert_eq!(server_of_provider("anthropic"), None);
    }
}
