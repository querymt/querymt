use super::super::*;

#[derive(Clone, Debug, Default)]
pub struct ProviderAuth {
    pub provider: String,
    pub display_name: String,
    pub oauth_status: Option<String>,
    pub has_stored_api_key: bool,
    pub can_store_api_key: Option<bool>,
    pub has_env_api_key: bool,
    pub env_var_name: Option<String>,
    pub supports_oauth: bool,
    /// `oauth`, `api_key`, `env_var`; `None` is Auto.
    pub preferred_method: Option<String>,
    /// URL of an MCP server login's declaration (`mcp_url`): with it the
    /// server can be attached to sessions (a connector). Older agents leave
    /// it out.
    pub mcp_url: Option<String>,
    /// Profiles (ids) that declare this MCP server login: a session of one
    /// of them has the server already. Older agents leave it out.
    pub mcp_profiles: Vec<String>,
    /// The agent's own configuration declares this MCP server login.
    pub mcp_agent_config: bool,
}

/// Auth ids of MCP server logins: `mcp:<server>` (desktop `isMcpAuthId`).
pub(in super::super) const MCP_AUTH_PREFIX: &str = "mcp:";

impl ProviderAuth {
    /// An MCP server login, not a model provider.
    pub fn is_mcp(&self) -> bool {
        self.provider.starts_with(MCP_AUTH_PREFIX)
    }

    /// Server name of an MCP login (desktop `mcpServerOfAuthId`).
    pub fn mcp_server(&self) -> &str {
        self.provider
            .strip_prefix(MCP_AUTH_PREFIX)
            .unwrap_or(&self.provider)
    }
}

/// `_querymt/auth/status` entries split into model providers and MCP server
/// logins (desktop `splitAuthEntries`).
pub(in super::super) fn parse_auth_status(v: &Value) -> (Vec<ProviderAuth>, Vec<ProviderAuth>) {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let flag = |p: &Value, k: &str| p.get(k).and_then(Value::as_bool).unwrap_or(false);
    v.get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let provider = text(p, "provider")?;
            Some(ProviderAuth {
                display_name: text(p, "display_name").unwrap_or_else(|| provider.clone()),
                provider,
                oauth_status: text(p, "oauth_status"),
                has_stored_api_key: flag(p, "has_stored_api_key"),
                can_store_api_key: p.get("can_store_api_key").and_then(Value::as_bool),
                has_env_api_key: flag(p, "has_env_api_key"),
                env_var_name: text(p, "env_var_name"),
                supports_oauth: flag(p, "supports_oauth"),
                preferred_method: text(p, "preferred_method"),
                mcp_url: text(p, "mcp_url").filter(|url| !url.is_empty()),
                mcp_profiles: p
                    .get("mcp_profiles")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|id| id.as_str().map(str::to_owned))
                    .collect(),
                mcp_agent_config: flag(p, "mcp_agent_config"),
            })
        })
        .partition(|p| !p.is_mcp())
}

/// Profile id that lets the agent use its active profile.
pub const DEFAULT_PROFILE: &str = "default";

/// `session/new` params; a non-default profile goes in `_meta.querymt.profile_id`.
/// Profiles of a `_querymt/profiles` response.
pub(in super::super) fn parse_profiles(v: &Value) -> Vec<Profile> {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    v.get("profiles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let id = text(p, "id")?;
            Some(Profile {
                name: text(p, "name").unwrap_or_else(|| id.clone()),
                id,
                description: text(p, "description").unwrap_or_default(),
            })
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub description: String,
}

/// `meta.provider_errors` of a models answer: provider -> error.
pub(in super::super) fn parse_provider_errors(
    v: &Value,
) -> std::collections::BTreeMap<String, String> {
    v.pointer("/meta/provider_errors")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(provider, error)| Some((provider.clone(), error.as_str()?.to_owned())))
        .collect()
}

#[cfg(test)]
mod tests;
