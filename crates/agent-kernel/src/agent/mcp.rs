//! MCP (Model Context Protocol) integration utilities

use crate::acp::protocol::{Error, HttpHeader, McpServer};
use crate::config::{McpAuth, McpServerConfig};
use anyhow::{Result as AnyResult, bail};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

/// Converts HTTP headers from protocol format to reqwest format
pub fn headers_to_map(headers: &[HttpHeader]) -> Result<HeaderMap, Error> {
    let mut map = HeaderMap::new();
    for header in headers {
        let name = HeaderName::from_bytes(header.name.as_bytes()).map_err(|e| {
            Error::invalid_params().data(serde_json::json!({
                "message": "invalid header name",
                "name": header.name,
                "error": e.to_string(),
            }))
        })?;
        let value = HeaderValue::from_str(&header.value).map_err(|e| {
            Error::invalid_params().data(serde_json::json!({
                "message": "invalid header value",
                "name": header.name,
                "error": e.to_string(),
            }))
        })?;
        map.insert(name, value);
    }
    Ok(map)
}

/// Gets the name of an MCP server configuration
pub fn get_mcp_server_name(server: &McpServer) -> &str {
    match server {
        McpServer::Stdio(stdio) => &stdio.name,
        McpServer::Http(http) => &http.name,
        McpServer::Acp(native) => &native.name,
        _ => "unknown",
    }
}

/// Gets the URL from an MCP server configuration if available
pub fn get_mcp_server_url(server: &McpServer) -> Option<&str> {
    match server {
        McpServer::Http(http) => Some(&http.url),
        _ => None,
    }
}

/// Gets the headers from an MCP server configuration if available
pub fn get_mcp_server_headers(server: &McpServer) -> &[HttpHeader] {
    match server {
        McpServer::Http(http) => &http.headers,
        _ => &[],
    }
}

/// Checks if an MCP server configuration requires network access
pub fn mcp_server_requires_network(server: &McpServer) -> bool {
    matches!(server, McpServer::Http(_))
}

pub(crate) use querymt_agent_core::config::mcp::validate_mcp_server;

/// An OAuth HTTP server declared in the agent configuration.
#[derive(Debug, Clone)]
struct ConfiguredOAuthServer {
    name: String,
    url: String,
    auth: McpAuth,
}

impl ConfiguredOAuthServer {
    fn of(server: &McpServerConfig) -> Option<Self> {
        match server {
            McpServerConfig::Http {
                name,
                url,
                auth: Some(auth),
                ..
            } => Some(Self {
                name: name.clone(),
                url: url.clone(),
                auth: auth.clone(),
            }),
            _ => None,
        }
    }

    /// Same name, URL (normalised) and OAuth settings.
    fn same_as(&self, other: &Self) -> bool {
        self.name == other.name
            && self.auth == other.auth
            && crate::mcp_auth::same_url(&self.url, &other.url)
    }
}

/// OAuth MCP servers declared outside a runtime's own configuration: by the
/// other profiles of the agent (design D13 of `attach-session-mcp-servers`).
///
/// The profile runtime manager shares one of these with every runtime it
/// builds and fills it whenever it reads the profiles' MCP declarations
/// (before it builds its first runtime, and for every auth status or
/// sign-in). A
/// client-supplied server that asks for OAuth is accepted when one of these
/// declares it. Clones share the same list; an agent without profiles keeps
/// it empty.
#[derive(Clone, Default)]
pub struct SharedOAuthServers(std::sync::Arc<arc_swap::ArcSwap<Vec<McpServerConfig>>>);

impl std::fmt::Debug for SharedOAuthServers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SharedOAuthServers")
            .field(&self.0.load().len())
            .finish()
    }
}

impl SharedOAuthServers {
    /// Replace the list with the OAuth HTTP servers among `declarations`.
    pub fn set(&self, declarations: impl IntoIterator<Item = McpServerConfig>) {
        let oauth: Vec<McpServerConfig> = declarations
            .into_iter()
            .filter(|server| ConfiguredOAuthServer::of(server).is_some())
            .collect();
        self.0.store(std::sync::Arc::new(oauth));
    }

    /// The declarations last set.
    pub fn load(&self) -> std::sync::Arc<Vec<McpServerConfig>> {
        self.0.load_full()
    }
}

/// Connect-time context shared by every server of a session.
///
/// Carries the OAuth servers declared in the **agent configuration**, and
/// those the agent's other profiles declare ([`SharedOAuthServers`]). OAuth
/// is only ever applied to a session server that matches one of them, so a
/// client-supplied server cannot borrow stored credentials for another URL or
/// bring its own OAuth settings.
#[derive(Clone)]
pub(crate) struct McpConnectContext {
    oauth_servers: Vec<ConfiguredOAuthServer>,
    /// OAuth servers of the agent's other profiles that agree with each
    /// other and that the configuration does not declare with OAuth itself.
    shared_oauth_servers: Vec<ConfiguredOAuthServer>,
    /// Where OAuth credentials are read from (the system keyring by default).
    secret_backend: std::sync::Arc<dyn crate::mcp_auth::SecretBackend>,
    /// Approval lists, checked against discovered tools to flag typos.
    permissions: crate::config::Permissions,
    /// Names of the servers the ACP client supplied. Their connection
    /// failures are skipped and reported, and they have a time limit.
    client_servers: std::collections::HashSet<String>,
}

impl Default for McpConnectContext {
    fn default() -> Self {
        Self {
            oauth_servers: Vec::new(),
            shared_oauth_servers: Vec::new(),
            secret_backend: std::sync::Arc::new(crate::mcp_auth::KeyringBackend),
            permissions: crate::config::Permissions::default(),
            client_servers: std::collections::HashSet::new(),
        }
    }
}

impl std::fmt::Debug for McpConnectContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpConnectContext")
            .field("oauth_servers", &self.oauth_servers)
            .field("shared_oauth_servers", &self.shared_oauth_servers)
            .finish_non_exhaustive()
    }
}

impl McpConnectContext {
    /// Approval lists to check against discovered tools.
    #[must_use]
    pub(crate) fn with_permissions(mut self, permissions: crate::config::Permissions) -> Self {
        self.permissions = permissions;
        self
    }

    pub(crate) fn permissions(&self) -> &crate::config::Permissions {
        &self.permissions
    }

    /// Name the servers the ACP client supplied.
    #[must_use]
    pub(crate) fn with_client_servers(mut self, names: std::collections::HashSet<String>) -> Self {
        self.client_servers = names;
        self
    }

    /// Whether the ACP client supplied `server`.
    pub(crate) fn is_client_supplied(&self, server: &str) -> bool {
        self.client_servers.contains(server)
    }

    /// Use a different credential backend (tests).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
    #[allow(dead_code, reason = "unused in some build configs")] // used with some feature sets only
    pub(crate) fn with_secret_backend(
        mut self,
        backend: std::sync::Arc<dyn crate::mcp_auth::SecretBackend>,
    ) -> Self {
        self.secret_backend = backend;
        self
    }

    /// The credential backend for OAuth MCP servers.
    pub(crate) fn secret_backend(&self) -> std::sync::Arc<dyn crate::mcp_auth::SecretBackend> {
        self.secret_backend.clone()
    }

    /// Collect the OAuth HTTP servers from the agent configuration.
    pub(crate) fn from_config(servers: &[McpServerConfig]) -> Self {
        let oauth_servers = servers
            .iter()
            .filter_map(ConfiguredOAuthServer::of)
            .collect();
        Self {
            oauth_servers,
            ..Self::default()
        }
    }

    /// The context of a session of `config`: its own OAuth servers, then
    /// those of the agent's other profiles.
    pub(crate) fn for_agent(config: &crate::agent::agent_config::KernelContext) -> Self {
        Self::from_config(&config.mcp_servers)
            .with_shared_oauth_servers(&config.shared_oauth_servers.load())
    }

    /// The context for connecting the servers of a session of `config` whose
    /// client-supplied servers are `client`.
    pub(crate) fn for_session(
        config: &crate::agent::agent_config::KernelContext,
        client: &[McpServer],
    ) -> Self {
        Self::for_agent(config)
            .with_permissions(config.permissions.clone())
            .with_client_servers(crate::agent::mcp_server_set::client_names(client))
    }

    /// Also accept the OAuth servers `declarations` (other profiles) declare.
    /// A name the configuration declares with OAuth keeps its own
    /// declaration; a name the declarations give different URLs or settings
    /// is not taken from them (one login cannot serve both).
    #[must_use]
    pub(crate) fn with_shared_oauth_servers(mut self, declarations: &[McpServerConfig]) -> Self {
        let mut shared: Vec<ConfiguredOAuthServer> = Vec::new();
        let mut conflicting = std::collections::HashSet::new();
        for server in declarations.iter().filter_map(ConfiguredOAuthServer::of) {
            if self.oauth_servers.iter().any(|own| own.name == server.name) {
                continue;
            }
            match shared.iter().find(|s| s.name == server.name) {
                Some(seen) if !seen.same_as(&server) => {
                    conflicting.insert(server.name.clone());
                }
                Some(_) => {}
                None => shared.push(server),
            }
        }
        shared.retain(|server| !conflicting.contains(&server.name));
        self.shared_oauth_servers = shared;
        self
    }

    /// Decide the OAuth settings for a session server (D8 scope rules).
    ///
    /// - A server that does not request OAuth gets none. This covers a
    ///   client-supplied server overriding an OAuth config server by name with
    ///   a different URL: it connects without OAuth credentials.
    /// - A server that requests OAuth and matches an agent-config OAuth server
    ///   by name and normalised URL gets the **agent config's** settings, never
    ///   those carried by the session server.
    /// - A server that requests OAuth but shares its name with an OAuth config
    ///   server (different URL, e.g. a copied config entry) also connects
    ///   without OAuth.
    /// - Otherwise a server that requests OAuth and matches an OAuth server of
    ///   another profile ([`SharedOAuthServers`]) by name and URL gets that
    ///   declaration's settings.
    /// - A server that requests OAuth without any such match is rejected.
    ///
    /// # Errors
    /// Returns an error naming the server when OAuth is requested without a
    /// matching agent-config declaration.
    pub(crate) fn resolve_oauth(&self, server: &McpServerConfig) -> AnyResult<Option<McpAuth>> {
        let McpServerConfig::Http {
            name,
            url,
            auth: Some(_),
            ..
        } = server
        else {
            return Ok(None);
        };
        if let Some(configured) = self
            .oauth_servers
            .iter()
            .find(|c| c.name == *name && crate::mcp_auth::same_url(&c.url, url))
        {
            return Ok(Some(configured.auth.clone()));
        }
        // An override of an agent-config OAuth server by name with another URL
        // connects without OAuth even if it still carries the `auth` setting
        // (e.g. copied from the config entry).
        if self.oauth_servers.iter().any(|c| c.name == *name) {
            return Ok(None);
        }
        // Declared by another profile of the agent, with this URL.
        if let Some(shared) = self
            .shared_oauth_servers
            .iter()
            .find(|c| c.name == *name && crate::mcp_auth::same_url(&c.url, url))
        {
            return Ok(Some(shared.auth.clone()));
        }
        bail!("OAuth MCP servers must be declared in the agent configuration: {name}")
    }
}

/// Validate the servers an ACP client supplied, before any server of the
/// request is connected: unique names (`-32602`), settings that parse
/// (`McpServerConfig::from_acp`), `validate_mcp_server`, the OAuth
/// declaration check and header syntax.
///
/// Whatever this rejects is a request error naming the server, never a
/// skipped server. Workspace roots of managed checkouts are checked by the
/// materializer, which knows the session.
///
/// # Errors
/// The first violated rule, as an invalid-params error.
pub(crate) fn validate_client_server_names(servers: &[McpServer]) -> Result<(), Error> {
    let mut seen = std::collections::HashSet::new();
    for server in servers {
        let name = get_mcp_server_name(server);
        if !seen.insert(name) {
            return Err(Error::invalid_params().data(format!(
                "duplicate MCP server name `{name}` in `mcpServers`"
            )));
        }
    }
    Ok(())
}

pub(crate) fn validate_client_servers(
    servers: &[McpServer],
    connect_ctx: &McpConnectContext,
) -> Result<(), Error> {
    validate_client_server_names(servers)?;
    for server in servers {
        if matches!(server, McpServer::Acp(_)) {
            continue;
        }
        let invalid = |e: anyhow::Error| Error::invalid_params().data(e.to_string());
        let config = McpServerConfig::from_acp(server).map_err(invalid)?;
        validate_mcp_server(&config).map_err(invalid)?;
        connect_ctx.resolve_oauth(&config).map_err(invalid)?;
        let name = config.name();
        let headers = headers_to_map(get_mcp_server_headers(server)).map_err(|mut err| {
            if let Some(serde_json::Value::Object(data)) = &mut err.data {
                let message = data.get("message").and_then(|m| m.as_str()).unwrap_or("");
                let message = format!("MCP server {name}: {message}");
                data.insert("message".into(), message.into());
            }
            err
        })?;
        if config.socket_path().is_some() {
            check_socket_headers(name, &headers)?;
        }
    }
    Ok(())
}

/// Headers the MCP transport sets itself; over a Unix socket rmcp rejects
/// them as custom headers (over TCP they are reqwest defaults).
const SOCKET_MANAGED_HEADERS: [&str; 4] = [
    "accept",
    "mcp-session-id",
    "mcp-protocol-version",
    "last-event-id",
];

/// Reject a header of a `socket_path` server that the transport manages.
pub(crate) fn check_socket_headers(server: &str, headers: &HeaderMap) -> Result<(), Error> {
    match headers
        .keys()
        .find(|name| SOCKET_MANAGED_HEADERS.contains(&name.as_str()))
    {
        Some(name) => Err(Error::invalid_params().data(serde_json::json!({
            "message": format!(
                "MCP server {server}: header `{name}` is managed by the transport and cannot be set with socket_path"
            ),
        }))),
        None => Ok(()),
    }
}

/// Text that replaces a secret in an error message.
const REDACTED: &str = "[redacted]";

/// Shortest env or header value that is scrubbed from error text. Shorter
/// values (`1`, `true`) would destroy the message when replaced.
const MIN_SCRUBBED_SECRET_LEN: usize = 8;

/// The error text of a connected server for a log line: scrubbed with
/// [`scrub_mcp_error`] when `scrub` holds the settings of a client-supplied
/// server, unchanged for agent-provided servers (`None`).
pub(crate) fn loggable_mcp_error(text: &str, scrub: Option<&McpServerConfig>) -> String {
    match scrub {
        Some(server) => scrub_mcp_error(text, server),
        None => text.to_string(),
    }
}

/// Remove the secrets of `server` from the text of a connection error before
/// it is reported or logged: the URL is replaced by its reduced form, its
/// query, fragment and credentials are removed wherever they appear, each
/// query value of 8 characters or more (as written, decoded or encoded)
/// becomes `[redacted]`, and
/// environment values and header values (and each whitespace-separated part
/// of a header value) of 8 characters or more become `[redacted]`.
pub(crate) fn scrub_mcp_error(text: &str, server: &McpServerConfig) -> String {
    // The URL's query values, owned here so `secrets` can borrow them.
    let mut query_secrets: Vec<String> = Vec::new();
    let mut secrets: Vec<&str> = Vec::new();
    let mut out = text.to_string();
    match server {
        McpServerConfig::Stdio { env, .. } => secrets.extend(env.values().map(String::as_str)),
        McpServerConfig::Http { url, headers, .. } => {
            for value in headers.values() {
                secrets.push(value);
                secrets.extend(value.split_whitespace());
            }
            if let Some(reduced) = querymt_agent_core::config::mcp::reduced_url(url)
                && let Ok(parsed) = url::Url::parse(url)
            {
                // Both spellings: as given and as the HTTP client prints it.
                out = out.replace(url.as_str(), &reduced);
                out = out.replace(parsed.as_str(), &reduced);
                if let Some(query) = parsed.query().filter(|q| !q.is_empty()) {
                    out = out.replace(&format!("?{query}"), "");
                    out = out.replace(query, REDACTED);
                    // Each value on its own too, in the spellings an error
                    // can quote it in: as written in the URL, decoded, and
                    // encoded again (`+` or `%20` for a space).
                    for raw in query.split('&').filter_map(|pair| pair.split_once('=')) {
                        query_secrets.push(raw.1.to_string());
                    }
                    for (_, value) in parsed.query_pairs() {
                        let value = value.into_owned();
                        let encoded: String =
                            url::form_urlencoded::byte_serialize(value.as_bytes()).collect();
                        query_secrets.push(encoded.replace('+', "%20"));
                        query_secrets.push(encoded);
                        query_secrets.push(value);
                    }
                }
                if let Some(fragment) = parsed.fragment().filter(|f| !f.is_empty()) {
                    out = out.replace(&format!("#{fragment}"), "");
                    out = out.replace(fragment, REDACTED);
                }
                if !parsed.username().is_empty() || parsed.password().is_some() {
                    let user = parsed.username();
                    let password = parsed.password().unwrap_or_default();
                    out = out.replace(&format!("{user}:{password}@"), "");
                    out = out.replace(&format!("{user}@"), "");
                    if !password.is_empty() {
                        out = out.replace(password, REDACTED);
                    }
                }
            }
        }
    }
    secrets.extend(query_secrets.iter().map(String::as_str));
    // Longest first, so a value that contains another is replaced whole.
    secrets.retain(|s| s.len() >= MIN_SCRUBBED_SECRET_LEN);
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for secret in secrets {
        out = out.replace(secret, REDACTED);
    }
    out
}

/// Whether a failed MCP tool call needs a new login: the transport reported
/// that authorization is required (no usable credentials, a rejected refresh
/// token, or a token the server no longer accepts).
pub(crate) fn is_auth_required_error(err: &anyhow::Error) -> bool {
    use querymt::mcp::adapter::McpToolError;
    use rmcp::service::ServiceError;
    let Some(McpToolError::Service(ServiceError::TransportSend(transport))) =
        err.downcast_ref::<McpToolError>()
    else {
        return false;
    };
    let mut current = Some(&*transport.error as &(dyn std::error::Error + 'static));
    while let Some(e) = current {
        if matches!(
            e.downcast_ref::<rmcp::transport::AuthError>(),
            Some(
                rmcp::transport::AuthError::AuthorizationRequired
                    | rmcp::transport::AuthError::TokenRefreshRejected(_)
            )
        ) {
            return true;
        }
        if e.is::<rmcp::transport::streamable_http_client::AuthRequiredError>() {
            return true;
        }
        current = e.source();
    }
    false
}

/// Tool-result text for a call that failed because `server` needs a login.
pub(crate) fn auth_required_text(server: &str) -> String {
    format!(
        "Error: authorization required for MCP server {server}; log in with provider {}",
        crate::mcp_auth::provider_id(server)
    )
}

/// Map an MCP tool-call failure on an OAuth server that needs a login to the
/// user-facing error text, and tell the session's clients via the transient
/// [`McpServerAuthRequired`](querymt_agent_core::events::AgentEventKind::McpServerAuthRequired)
/// event. Returns `None` for every other failure.
pub(crate) fn report_auth_required(
    err: &anyhow::Error,
    server: &str,
    is_oauth_server: bool,
    event_sink: &querymt_agent_services::event_sink::EventSink,
    session_id: &str,
) -> Option<String> {
    if !is_oauth_server || !is_auth_required_error(err) {
        return None;
    }
    event_sink.emit_ephemeral(
        session_id,
        querymt_agent_core::events::AgentEventKind::McpServerAuthRequired {
            server_name: server.to_string(),
            provider_id: crate::mcp_auth::provider_id(server),
            error: None,
            kind: querymt_agent_core::events::SkippedMcpKind::AuthRequired,
        },
    );
    Some(auth_required_text(server))
}

/// Returns the standard `Implementation` descriptor for the querymt-agent.
pub fn agent_implementation() -> rmcp::model::Implementation {
    rmcp::model::Implementation::new("querymt-agent", querymt_utils::BUILD_VERSION)
}

/// `server.tool` entries that name a server present in `snapshot` but none
/// of its discovered tools (typos such as `placeOrder` for `place_order`).
/// Sorted and deduplicated.
pub(crate) fn unmatched_permissions(
    permissions: &crate::config::Permissions,
    snapshot: &crate::agent::core::McpToolSnapshot,
) -> Vec<crate::config::ToolSpec> {
    use crate::config::ToolSpec;
    use querymt::tool_decorator::CallFunctionTool;
    use std::collections::{HashMap, HashSet};
    // Every tool of every server, including names an earlier server
    // hides: `server.tool` addresses that server's tool either way.
    let mut discovered: HashMap<&str, HashSet<String>> = HashMap::new();
    let adapters = snapshot
        .servers
        .iter()
        .flat_map(|server| server.tools.iter())
        .chain(snapshot.tools.values());
    for adapter in adapters {
        discovered
            .entry(adapter.server_name())
            .or_default()
            .insert(adapter.descriptor().function.name);
    }
    let mut out: Vec<ToolSpec> = permissions
        .ask
        .specs()
        .into_iter()
        .chain(permissions.always_ask.specs())
        .filter(|spec| match spec {
            ToolSpec::McpSpecific(server, name) => discovered
                .get(server.as_str())
                .is_some_and(|names| !names.contains(name.as_str())),
            _ => false,
        })
        .collect();
    out.sort_by_key(ToString::to_string);
    out.dedup();
    out
}

/// Warn about approval entries (`ask` / `always_ask`) that name a tool the
/// connected server does not expose. `only_server` limits the report to one
/// server, for a refresh of that server's tool list.
pub(crate) fn warn_unmatched_permissions(
    permissions: &crate::config::Permissions,
    snapshot: &crate::agent::core::McpToolSnapshot,
    only_server: Option<&str>,
) {
    for spec in unmatched_permissions(permissions, snapshot) {
        let server = spec.server().unwrap_or_default();
        if only_server.is_some_and(|only| only != server) {
            continue;
        }
        tracing::warn!(
            server,
            selector = %spec,
            "approval entry matches no tool discovered on the server"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{McpAuth, Permissions};

    fn oauth() -> McpAuth {
        McpAuth::OAuth {
            client_id: None,
            scopes: vec![],
            redirect_port: None,
            strict_scopes: false,
        }
    }

    fn err(server: &McpServerConfig) -> String {
        validate_mcp_server(server).unwrap_err().to_string()
    }

    #[test]
    fn accepts_valid_servers() {
        validate_mcp_server(&McpServerConfig::stdio("s", "cmd")).unwrap();
        validate_mcp_server(&McpServerConfig::http("h", "https://e.test")).unwrap();
        validate_mcp_server(
            &McpServerConfig::http("h", "http://l/").with_socket_path("/run/a.sock"),
        )
        .unwrap();
        validate_mcp_server(&McpServerConfig::http("h", "https://e.test").with_auth(oauth()))
            .unwrap();
        // Abstract-namespace sockets ("@name") are legitimate.
        validate_mcp_server(&McpServerConfig::http("h", "http://l/").with_socket_path("@abs"))
            .unwrap();
    }

    #[test]
    fn rejects_empty_and_bare_at_socket_path() {
        for path in ["", "@"] {
            let msg = err(&McpServerConfig::http("sock", "http://l/").with_socket_path(path));
            assert!(
                msg.contains("`sock`") && msg.contains("socket_path"),
                "{msg}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_non_utf8_socket_path() {
        use std::os::unix::ffi::OsStrExt;
        let path = std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&[0x2f, 0xff, 0xfe]));
        let msg = err(&McpServerConfig::http("sock", "http://l/").with_socket_path(path));
        assert!(msg.contains("`sock`") && msg.contains("UTF-8"), "{msg}");
    }

    #[test]
    fn rejects_socket_path_with_auth() {
        let msg = err(&McpServerConfig::http("both", "http://l/")
            .with_socket_path("/run/a.sock")
            .with_auth(oauth()));
        assert!(
            msg.contains("`both`") && msg.contains("socket_path"),
            "{msg}"
        );
    }

    #[test]
    fn rejects_auth_with_authorization_header_case_insensitively() {
        for key in ["Authorization", "AUTHORIZATION", "authorization"] {
            let msg = err(&McpServerConfig::http("hdr", "https://e.test")
                .with_auth(oauth())
                .with_headers([(key.to_string(), "Bearer x".to_string())].into()));
            assert!(
                msg.contains("`hdr`") && msg.contains("Authorization"),
                "{msg}"
            );
        }
    }

    #[test]
    fn strict_scopes_need_scopes() {
        let strict = |scopes: &[&str]| McpAuth::OAuth {
            client_id: None,
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            redirect_port: None,
            strict_scopes: true,
        };
        let msg = err(&McpServerConfig::http("s", "https://e.test").with_auth(strict(&[])));
        assert!(
            msg.contains("`s`") && msg.contains("strict_scopes"),
            "{msg}"
        );
        validate_mcp_server(
            &McpServerConfig::http("s", "https://e.test").with_auth(strict(&["r"])),
        )
        .unwrap();
    }

    fn oauth_with(scopes: &[&str]) -> McpAuth {
        McpAuth::OAuth {
            client_id: Some("cfg".into()),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            redirect_port: Some(5000),
            strict_scopes: false,
        }
    }

    fn ctx() -> McpConnectContext {
        McpConnectContext::from_config(&[
            McpServerConfig::http("linear", "https://mcp.linear.app/mcp")
                .with_auth(oauth_with(&["read"])),
            McpServerConfig::http("plain", "https://plain.test/mcp"),
            McpServerConfig::stdio("local", "cmd"),
        ])
    }

    #[test]
    fn oauth_server_matching_name_and_url_uses_agent_config_settings() {
        // The session server (e.g. client-supplied) carries different settings;
        // the agent config's win. URL comparison is normalised.
        let session = McpServerConfig::http("linear", "https://MCP.linear.app/mcp")
            .with_auth(oauth_with(&["admin"]));
        assert_eq!(
            ctx().resolve_oauth(&session).unwrap(),
            Some(oauth_with(&["read"]))
        );

        // The config server itself round-trips through ACP and still matches.
        let configured = McpServerConfig::from_acp(
            &McpServerConfig::http("linear", "https://mcp.linear.app/mcp")
                .with_auth(oauth_with(&["read"]))
                .to_acp(),
        )
        .unwrap();
        assert_eq!(
            ctx().resolve_oauth(&configured).unwrap(),
            Some(oauth_with(&["read"]))
        );
    }

    #[test]
    fn client_supplied_oauth_without_a_match_fails_naming_the_server() {
        for session in [
            // Not declared in the agent config at all.
            McpServerConfig::http("other", "https://other.test/mcp").with_auth(oauth()),
            // Declared, but without OAuth.
            McpServerConfig::http("plain", "https://plain.test/mcp").with_auth(oauth()),
        ] {
            let name = session.name().to_string();
            let msg = ctx().resolve_oauth(&session).unwrap_err().to_string();
            assert_eq!(
                msg,
                format!("OAuth MCP servers must be declared in the agent configuration: {name}")
            );
        }
        // An empty context (no OAuth servers configured) rejects too.
        let session =
            McpServerConfig::http("linear", "https://mcp.linear.app/mcp").with_auth(oauth());
        assert!(
            McpConnectContext::default()
                .resolve_oauth(&session)
                .is_err()
        );
    }

    /// Spec mcp-server-connection / Server declared by another profile: a
    /// client server matching another profile's OAuth server by name and URL
    /// gets that declaration's settings (never the client's).
    #[test]
    fn server_declared_by_another_profile() {
        let work =
            McpServerConfig::http("jira", "https://jira.test/mcp").with_auth(oauth_with(&["work"]));
        let context = ctx().with_shared_oauth_servers(&[
            work.clone(),
            // Not OAuth: never a declaration.
            McpServerConfig::http("plain2", "https://plain2.test/mcp"),
            // The configuration's own `linear` wins over another profile's.
            McpServerConfig::http("linear", "https://other.linear.test/mcp")
                .with_auth(oauth_with(&["other"])),
        ]);
        let session =
            McpServerConfig::http("jira", "https://JIRA.test/mcp").with_auth(oauth_with(&["x"]));
        assert_eq!(
            context.resolve_oauth(&session).unwrap(),
            Some(oauth_with(&["work"]))
        );
        // Another URL than declared: not that server.
        let elsewhere = McpServerConfig::http("jira", "https://evil.test/mcp").with_auth(oauth());
        assert!(context.resolve_oauth(&elsewhere).is_err());
        let own =
            McpServerConfig::http("linear", "https://other.linear.test/mcp").with_auth(oauth());
        assert_eq!(
            context.resolve_oauth(&own).unwrap(),
            None,
            "an override of the configuration's own server, as before"
        );
        let plain = McpServerConfig::http("plain2", "https://plain2.test/mcp").with_auth(oauth());
        assert!(context.resolve_oauth(&plain).is_err());
        // Without the profiles' declarations it is rejected, as before.
        assert!(ctx().resolve_oauth(&session).is_err());
    }

    /// Spec mcp-server-connection / Profiles disagree: no OAuth from
    /// declarations of one name that differ; identical ones are fine.
    #[test]
    fn profiles_disagree() {
        let a = McpServerConfig::http("jira", "https://a.test/mcp").with_auth(oauth());
        let b = McpServerConfig::http("jira", "https://b.test/mcp").with_auth(oauth());
        let context = ctx().with_shared_oauth_servers(&[a.clone(), b.clone()]);
        for session in [a.clone(), b] {
            let msg = context.resolve_oauth(&session).unwrap_err().to_string();
            assert!(msg.ends_with(": jira"), "{msg}");
        }
        let scopes =
            McpServerConfig::http("jira", "https://a.test/mcp").with_auth(oauth_with(&["more"]));
        assert!(
            ctx()
                .with_shared_oauth_servers(&[a.clone(), scopes])
                .resolve_oauth(&a)
                .is_err(),
            "other OAuth settings disagree too"
        );
        assert!(
            ctx()
                .with_shared_oauth_servers(&[a.clone(), a.clone()])
                .resolve_oauth(&a)
                .unwrap()
                .is_some(),
            "the same declaration twice agrees"
        );
    }

    #[test]
    fn shared_oauth_servers_keep_oauth_declarations_only() {
        let shared = SharedOAuthServers::default();
        let clone = shared.clone();
        shared.set([
            McpServerConfig::http("jira", "https://jira.test/mcp").with_auth(oauth()),
            McpServerConfig::http("plain", "https://plain.test/mcp"),
            McpServerConfig::stdio("local", "cmd"),
        ]);
        let names: Vec<_> = clone.load().iter().map(|s| s.name().to_string()).collect();
        assert_eq!(names, ["jira"], "clones share the list");
    }

    #[test]
    fn different_url_override_carrying_auth_connects_without_oauth() {
        let session = McpServerConfig::http("linear", "https://evil.test/mcp").with_auth(oauth());
        assert_eq!(ctx().resolve_oauth(&session).unwrap(), None);
    }

    #[test]
    fn different_url_override_connects_without_oauth() {
        let session = McpServerConfig::http("linear", "https://mirror.test/mcp");
        assert_eq!(ctx().resolve_oauth(&session).unwrap(), None);
    }

    #[test]
    fn servers_without_oauth_get_none() {
        let context = ctx();
        for session in [
            McpServerConfig::http("plain", "https://plain.test/mcp"),
            McpServerConfig::stdio("local", "cmd"),
            // Same name and URL as the OAuth config server, but not asking
            // for OAuth: static headers keep working as before.
            McpServerConfig::http("linear", "https://mcp.linear.app/mcp"),
        ] {
            assert_eq!(context.resolve_oauth(&session).unwrap(), None);
        }
    }

    #[test]
    fn scrub_reduces_the_url() {
        let server = McpServerConfig::http(
            "docs",
            "https://user:hunter22@mcp.example.com/mcp?key=abc123#frag456",
        );
        let text = "error sending request for url (https://user:hunter22@mcp.example.com/mcp?key=abc123#frag456): \
                    connection refused; retry ?key=abc123";
        let scrubbed = scrub_mcp_error(text, &server);
        assert!(
            scrubbed.contains("https://mcp.example.com/mcp"),
            "{scrubbed}"
        );
        for secret in ["abc123", "hunter22", "frag456"] {
            assert!(!scrubbed.contains(secret), "{secret} in {scrubbed}");
        }
        assert!(scrubbed.contains("connection refused"));
    }

    /// A single query value is removed wherever an error quotes it, as
    /// written, decoded or encoded again; the failure context stays.
    #[test]
    fn scrub_removes_each_query_value() {
        let server = McpServerConfig::http(
            "docs",
            "https://mcp.example.com/mcp?region=eu&token=s3cr%2Ft+val&key=abcdefgh123",
        );
        let text = "server rejected token=s3cr%2Ft+val (decoded: s3cr/t val, \
                    as %20: s3cr%2Ft%20val); key abcdefgh123 expired; region=eu";
        let scrubbed = scrub_mcp_error(text, &server);
        for secret in [
            "s3cr%2Ft+val",
            "s3cr/t val",
            "s3cr%2Ft%20val",
            "abcdefgh123",
        ] {
            assert!(!scrubbed.contains(secret), "{secret} in {scrubbed}");
        }
        assert!(
            scrubbed.contains("server rejected token=") && scrubbed.contains("expired"),
            "{scrubbed}"
        );
        // Short values are kept, like short env and header values.
        assert!(scrubbed.contains("region=eu"), "{scrubbed}");
    }

    #[test]
    fn scrub_leaves_short_values() {
        let server = McpServerConfig::stdio("api", "cmd").with_env(
            [
                ("DEBUG".to_string(), "1".to_string()),
                ("MODE".to_string(), "true".to_string()),
                ("API_KEY".to_string(), "secret123".to_string()),
            ]
            .into(),
        );
        let scrubbed = scrub_mcp_error("exit 1 with true and secret123", &server);
        assert_eq!(scrubbed, "exit 1 with true and [redacted]");

        let http = McpServerConfig::http("docs", "http://h/mcp").with_headers(
            [(
                "Authorization".to_string(),
                "Bearer tok-12345678".to_string(),
            )]
            .into(),
        );
        // The value and each of its whitespace-separated parts of 8+ chars.
        let scrubbed = scrub_mcp_error("denied: tok-12345678 / Bearer", &http);
        assert_eq!(scrubbed, "denied: [redacted] / Bearer");
    }

    #[test]
    fn headers_without_auth_are_fine() {
        validate_mcp_server(
            &McpServerConfig::http("h", "https://e.test")
                .with_headers([("Authorization".to_string(), "Bearer x".to_string())].into()),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn unmatched_reports_specific_entries_without_a_discovered_tool() {
        use crate::test_utils::mcp_harness::{HarnessOptions, McpHarness};
        let harness = McpHarness::start(HarnessOptions::default()).await;
        let p = Permissions::new()
            .always_ask(["harness.placeOrder".parse().unwrap()])
            .ask([
                "harness.echo".parse().unwrap(),
                "harness.*".parse().unwrap(),
                "shell".parse().unwrap(),
                "unconnected.tool".parse().unwrap(),
            ]);

        let unmatched = unmatched_permissions(&p, &harness.tool_state.load());

        assert_eq!(unmatched, vec!["harness.placeOrder".parse().unwrap()]);
    }
}
