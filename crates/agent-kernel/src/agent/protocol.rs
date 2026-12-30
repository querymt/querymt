//! Agent Client Protocol helper functions for MCP server management
use crate::acp::protocol::{Error, McpServer, McpServerHttp, McpServerStdio};
use crate::agent::core::McpToolState;
use crate::agent::core::SkippedMcpServer;
pub(crate) use crate::agent::mcp::McpConnectContext;
use crate::agent::session_mcp::ConnectedMcpPeer;
use crate::error::AgentError;
use log::warn;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use rmcp::{
    RoleClient,
    model::Implementation,
    service::{RunningService, serve_client},
    transport::{
        IntoTransport, StreamableHttpClientTransport, child_process::TokioChildProcess,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use std::collections::HashMap;
use std::sync::Arc;

/// How long a client-supplied MCP server may take to start, handshake and list
/// its tools before it counts as failed to connect (design D5). Servers that
/// are not client-supplied have no limit.
pub(crate) const CLIENT_MCP_CONNECT_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(60);

/// A live connection to one MCP server.
pub(crate) type McpConnection = crate::agent::mcp_server_set::McpConnection;

/// The result of [`connect_server`].
pub(crate) enum ServerConnection {
    /// Connected and listed; nothing is published yet.
    Connected(Box<ConnectedServer>),
    /// Left out of the session (the matching event was already emitted). The
    /// caller records it with [`McpToolState::set_skipped_server`].
    Skipped(SkippedMcpServer),
}

/// A connected server whose tools and skills were listed but not published.
///
/// While it lives, the server's `tools/list_changed` and
/// `resources/list_changed` notifications only mark it stale (see
/// [`McpToolState::begin_connect`]); [`ConnectedServer::publish`] lists again
/// when that happened.
pub(crate) struct ConnectedServer {
    name: String,
    running: McpConnection,
    tools: Vec<Arc<querymt::mcp::adapter::McpToolAdapter>>,
    /// `None`: not eligible or the listing failed; keep the current skills.
    skills: Option<Vec<Arc<crate::agent::mcp_skills::McpSkill>>>,
    skill_peer: Option<rmcp::service::Peer<RoleClient>>,
    oauth: bool,
    pending: crate::agent::core::PendingConnection,
    /// End of the connect limit of a client-supplied server, which also
    /// bounds listing again before publication.
    deadline: Option<tokio::time::Instant>,
    /// The settings of a client-supplied server, whose error text is scrubbed
    /// of its secrets before it is logged (`scrub_mcp_error`).
    scrub: Option<crate::config::McpServerConfig>,
}

/// The warning for a failed second listing before publication. The error
/// text of a client-supplied server (`scrub`) is scrubbed of its secrets.
fn relist_warning(
    name: &str,
    message: &str,
    scrub: Option<&crate::config::McpServerConfig>,
) -> String {
    let message = crate::agent::mcp::loggable_mcp_error(message, scrub);
    format!(
        "MCP server '{name}': listing its tools again before publishing failed: {message}; \
         publishing the first listing"
    )
}

/// How often [`ConnectedServer::publish`] lists a server again because it
/// announced a change; after that the last listing is published and a later
/// announcement refreshes the published server as usual.
const MAX_RELISTS_BEFORE_PUBLISH: usize = 3;

impl ConnectedServer {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// What this server contributes to the tool state.
    pub(crate) fn publication(&self) -> crate::agent::core::ServerPublication {
        crate::agent::core::ServerPublication {
            server: self.name.clone(),
            tools: self.tools.clone(),
            skills: self.skills.clone(),
            skill_peer: self.skill_peer.clone(),
            oauth: self.oauth,
        }
    }

    /// The unpublished connection attempt (its generation, stale flag).
    pub(crate) fn pending(&self) -> &crate::agent::core::PendingConnection {
        &self.pending
    }

    /// The connection, which the caller keeps alive.
    pub(crate) fn into_connection(self) -> McpConnection {
        self.running
    }

    /// Whether a client-supplied server is past its connect limit.
    pub(crate) fn out_of_time(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
    }

    /// List the tools and skills again after the server announced a change.
    /// A failing listing keeps the first one and stops waiting for a quiet
    /// server.
    pub(crate) async fn relist(&mut self) {
        self.pending.clear_stale();
        let router = self.running.service().router();
        let listing = list_server(&self.name, self.running.peer(), &router);
        let listed = match self.deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, listing)
                .await
                .unwrap_or_else(|_| {
                    Err(Error::internal_error().data(format!(
                        "did not finish within {} seconds",
                        CLIENT_MCP_CONNECT_TIMEOUT.as_secs()
                    )))
                }),
            None => listing.await,
        };
        match listed {
            Ok((tools, skills)) => {
                self.tools = tools;
                self.skills = skills;
            }
            Err(err) => {
                warn!(
                    "{}",
                    relist_warning(&self.name, &err.message, self.scrub.as_ref())
                );
                self.pending.accept_stale();
            }
        }
    }

    /// Whether this server may no longer be waited for: it announced changes
    /// `relists` times, or a client-supplied one is past its connect limit.
    pub(crate) fn give_up_waiting(&self, relists: usize) {
        if relists >= MAX_RELISTS_BEFORE_PUBLISH || self.out_of_time() {
            self.pending.accept_stale();
        }
    }

    /// Publish the server to `tool_state` (tools in session order, skills,
    /// OAuth mark) and hand out its connection, which the caller keeps alive.
    ///
    /// When the server announced a changed list since it was listed, the
    /// list is read again first; a failing second listing publishes the
    /// first. `None`: another attempt for the same server superseded this
    /// one, nothing was published and the connection is dropped.
    pub(crate) async fn publish(
        mut self,
        tool_state: &McpToolState,
    ) -> Option<(String, McpConnection)> {
        use crate::agent::core::PublishOutcome;
        let mut relists = 0;
        loop {
            self.give_up_waiting(relists);
            match tool_state.publish_server(self.publication(), Some(&self.pending)) {
                PublishOutcome::Published => return Some((self.name, self.running)),
                PublishOutcome::Superseded => {
                    warn!(
                        "MCP server '{}': a newer connection attempt superseded this one; dropping it",
                        self.name
                    );
                    return None;
                }
                PublishOutcome::Stale => {
                    relists += 1;
                    self.relist().await;
                }
            }
        }
    }
}

/// The text of an ACP error for reports: its detail when it has one.
fn error_text(err: &Error) -> String {
    match &err.data {
        Some(serde_json::Value::String(detail)) => detail.clone(),
        Some(serde_json::Value::Object(map)) => map
            .get("message")
            .and_then(|m| m.as_str())
            .map_or_else(|| err.message.clone(), str::to_string),
        _ => err.message.clone(),
    }
}

/// Connect one MCP server, list its tools and skills, and publish nothing.
///
/// - An OAuth server without usable credentials, or whose authorization cannot
///   be checked, is skipped (kinds `auth_required` / `auth_unavailable`).
/// - A client-supplied server (`connect_ctx.is_client_supplied`) that fails
///   after validation, or does not finish within
///   [`CLIENT_MCP_CONNECT_TIMEOUT`], is skipped with kind `connect_failed`
///   and an error text without its secrets; a started stdio child ends with
///   the dropped attempt.
/// - Any other failure is returned, without a time limit.
///
/// A skipped server is logged and announced with `McpServerAuthRequired`.
/// Settings that fail validation are always request errors: callers validate
/// client servers first (`validate_client_servers`).
#[expect(
    clippy::too_many_arguments,
    reason = "baseline debt; use a parameter struct"
)]
pub(crate) async fn connect_server(
    server: &McpServer,
    connect_ctx: &McpConnectContext,
    pending_elicitations: crate::elicitation::PendingElicitationMap,
    event_sink: Arc<querymt_agent_services::event_sink::EventSink>,
    session_id: String,
    client_impl: &Implementation,
    tool_state: Arc<McpToolState>,
    cwd: Option<&std::path::Path>,
) -> Result<ServerConnection, Error> {
    let server_name = crate::agent::mcp::get_mcp_server_name(server).to_string();
    let client_supplied = connect_ctx.is_client_supplied(&server_name);
    let (config, oauth) = prepare_server(server, connect_ctx)?;
    let pending = tool_state.begin_connect(&server_name);
    let deadline =
        client_supplied.then(|| tokio::time::Instant::now() + CLIENT_MCP_CONNECT_TIMEOUT);

    let attempt = Box::pin(async {
        let (name, running, oauth_applied) = start_prepared(
            server,
            &config,
            oauth,
            connect_ctx,
            pending_elicitations,
            event_sink.clone(),
            session_id.clone(),
            client_impl,
            tool_state.clone(),
            Some(pending.generation()),
            cwd,
        )
        .await?;
        let router = running.service().router();
        let (tools, skills) = list_server(&name, running.peer(), &router).await?;
        let skill_peer = crate::agent::mcp_skills::is_skill_server(&name, running.peer())
            .then(|| running.peer().clone());
        Ok::<_, Error>(ConnectedServer {
            name,
            running,
            tools,
            skills,
            skill_peer,
            oauth: oauth_applied,
            pending,
            deadline,
            scrub: client_supplied.then(|| config.clone()),
        })
    });
    let result = if let Some(deadline) = deadline {
        match tokio::time::timeout_at(deadline, attempt).await {
            Ok(result) => result,
            Err(_) => Err(Error::from(AgentError::McpServerFailed {
                transport: match server {
                    McpServer::Stdio(_) => "stdio",
                    _ => "http",
                }
                .to_string(),
                reason: format!(
                    "did not finish connecting within {} seconds",
                    CLIENT_MCP_CONNECT_TIMEOUT.as_secs()
                ),
            })),
        }
    } else {
        attempt.await
    };

    let skipped = match result {
        Ok(connected) => return Ok(ServerConnection::Connected(Box::new(connected))),
        Err(err) => {
            if let Some(name) = crate::error::mcp_auth_required_server(&err) {
                warn!(
                    "MCP server '{name}' requires authorization; skipping it \
                     (log in with provider {})",
                    crate::mcp_auth::provider_id(name)
                );
                SkippedMcpServer::auth_required(name)
            } else if let Some((name, reason)) = crate::error::mcp_auth_unavailable(&err) {
                // A client server that overrides an agent OAuth server with
                // the same URL gets OAuth too; its text is reported as well.
                let reason = if client_supplied {
                    crate::agent::mcp::scrub_mcp_error(reason, &config)
                } else {
                    reason.to_string()
                };
                log::error!("MCP server '{name}' skipped: authorization is unavailable: {reason}");
                SkippedMcpServer::auth_unavailable(name, &reason)
            } else if client_supplied {
                let text = crate::agent::mcp::scrub_mcp_error(&error_text(&err), &config);
                warn!("Client-supplied MCP server '{server_name}' skipped: {text}");
                SkippedMcpServer::connect_failed(&server_name, &text)
            } else {
                return Err(err);
            }
        }
    };
    skipped.announce(&event_sink, &session_id);
    Ok(ServerConnection::Skipped(skipped))
}

impl SkippedMcpServer {
    pub(crate) fn announce(
        &self,
        sink: &querymt_agent_services::event_sink::EventSink,
        session: &str,
    ) {
        sink.emit_ephemeral(
            session,
            querymt_agent_core::events::AgentEventKind::McpServerAuthRequired {
                server_name: self.server_name.clone(),
                provider_id: self.provider_id.clone(),
                error: self.error.clone(),
                kind: self.kind,
            },
        );
    }
}

/// Builds MCP state by connecting to configured servers.
///
/// Fixes the session server order on `tool_state` (the order of `servers`),
/// then connects each server with [`connect_server`] and publishes it. Each
/// [`McpClientHandler`][crate::elicitation::McpClientHandler] created here
/// holds a clone of `tool_state` so it can refresh the maps live when the server
/// sends a `tools/list_changed` notification.
///
/// `connect_ctx` carries the agent-config OAuth servers (OAuth is applied to a
/// session server only when it matches one of them) and the names of the
/// client-supplied servers, which are skipped instead of failing the session.
///
/// Returns the `RunningService` map (must be kept alive to maintain connections).
#[expect(
    clippy::too_many_arguments,
    reason = "baseline debt; use a parameter struct"
)]
#[cfg(any(test, feature = "test-support"))]
pub(crate) async fn build_mcp_state(
    servers: &[McpServer],
    connect_ctx: &McpConnectContext,
    pending_elicitations: crate::elicitation::PendingElicitationMap,
    event_sink: Arc<querymt_agent_services::event_sink::EventSink>,
    session_id: String,
    client_impl: &Implementation,
    tool_state: Arc<McpToolState>,
    cwd: Option<&std::path::Path>,
) -> Result<HashMap<String, McpConnection>, Error> {
    build_mcp_state_scoped(
        servers,
        connect_ctx,
        pending_elicitations,
        event_sink,
        session_id,
        client_impl,
        tool_state,
        cwd,
        None,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "shares the peer setup inputs and explicit native scope"
)]
pub(crate) async fn build_mcp_state_scoped(
    servers: &[McpServer],
    connect_ctx: &McpConnectContext,
    pending_elicitations: crate::elicitation::PendingElicitationMap,
    event_sink: Arc<querymt_agent_services::event_sink::EventSink>,
    session_id: String,
    client_impl: &Implementation,
    tool_state: Arc<McpToolState>,
    cwd: Option<&std::path::Path>,
    scope: Option<&crate::agent::native_mcp::NativeMcpScope>,
) -> Result<HashMap<String, McpConnection>, Error> {
    let mut clients = HashMap::new();
    let order: Vec<String> = servers
        .iter()
        .map(|server| crate::agent::mcp::get_mcp_server_name(server).to_string())
        .collect();
    tool_state.set_server_order(&order);

    for server in servers {
        if let McpServer::Acp(native) = server {
            let scope = scope.ok_or_else(crate::agent::native_mcp::no_native_mcp_route)?;
            match crate::agent::native_mcp::discover_catalog(scope, native).await {
                Ok(catalog) => {
                    let route = catalog.route.clone();
                    tool_state.publish_native_catalog(native.name.clone(), catalog);
                    tool_state.watch_native_route(route, &event_sink, &session_id);
                }
                Err(_) => {
                    let skipped = SkippedMcpServer::connect_failed(
                        &native.name,
                        "Native MCP catalog could not be loaded",
                    );
                    skipped.announce(&event_sink, &session_id);
                    tool_state.set_skipped_server(skipped);
                }
            }
            continue;
        }
        match connect_server(
            server,
            connect_ctx,
            pending_elicitations.clone(),
            event_sink.clone(),
            session_id.clone(),
            client_impl,
            tool_state.clone(),
            cwd,
        )
        .await?
        {
            // Skipped servers are also recorded on the state: events emitted
            // while the session is being created can precede the client's
            // subscription, so the session responses disclose them too.
            ServerConnection::Skipped(skipped) => tool_state.set_skipped_server(skipped),
            ServerConnection::Connected(connected) => {
                if let Some((name, running)) = connected.publish(&tool_state).await {
                    clients.insert(name, running);
                }
            }
        }
    }

    crate::agent::mcp::warn_unmatched_permissions(
        connect_ctx.permissions(),
        &tool_state.load(),
        None,
    );

    Ok(clients)
}

/// [`merge_connected_mcp_peers`] for the tests of `querymt-agent-skills`
/// (test-only users, task 10.3).
#[cfg(feature = "test-support")]
pub async fn merge_connected_mcp_peers_for_tests(
    tool_state: Arc<McpToolState>,
    connected_peers: &[ConnectedMcpPeer],
) -> Result<(), Error> {
    merge_connected_mcp_peers(tool_state, connected_peers).await
}

/// Merge tools from already-connected MCP peers into an existing tool state.
///
/// The peers are already initialized and can be reused across sessions without
/// re-initializing.
pub(crate) async fn merge_connected_mcp_peers(
    tool_state: Arc<McpToolState>,
    connected_peers: &[ConnectedMcpPeer],
) -> Result<(), Error> {
    for connected in connected_peers {
        let tool_list = list_server_tools(&connected.peer).await?;
        let mut adapters = Vec::with_capacity(tool_list.len());
        for tool in tool_list {
            let adapter = querymt::mcp::adapter::McpToolAdapter::try_new(
                tool,
                connected.peer.clone(),
                connected.server_name.clone(),
            )
            .map_err(|e| Error::internal_error().data(e.to_string()))?;
            adapters.push(Arc::new(adapter));
        }
        // Publish the tools before the (slow) skills discovery, so a tool
        // refresh pushed meanwhile is not overwritten afterwards. A failed
        // or timed-out skills listing never fails the merge (it is logged
        // inside) and keeps the current skills.
        let skill_peer =
            crate::agent::mcp_skills::is_skill_server(&connected.server_name, &connected.peer)
                .then(|| connected.peer.clone());
        tool_state.publish_server(
            crate::agent::core::ServerPublication {
                server: connected.server_name.clone(),
                tools: adapters,
                skills: None,
                skill_peer,
                oauth: false,
            },
            None,
        );
        let skills = crate::agent::mcp_skills::discover_server_skills(
            &connected.server_name,
            &connected.peer,
        )
        .await;
        tool_state.replace_server(&connected.server_name, None, skills.as_deref());
    }

    Ok(())
}

/// List one server's tools (as adapters bound to its router) and skills. A
/// failed or timed-out skills listing never fails the connection (it is
/// logged inside) and yields `None`, which keeps the server's current skills.
async fn list_server(
    server_name: &str,
    peer: &rmcp::service::Peer<RoleClient>,
    router: &querymt::mcp::progress::McpNotificationRouter,
) -> Result<
    (
        Vec<Arc<querymt::mcp::adapter::McpToolAdapter>>,
        Option<Vec<Arc<crate::agent::mcp_skills::McpSkill>>>,
    ),
    Error,
> {
    let tool_list = list_server_tools(peer).await?;
    let mut adapters = Vec::with_capacity(tool_list.len());
    for tool in tool_list {
        let adapter = querymt::mcp::adapter::McpToolAdapter::try_new(
            tool,
            peer.clone(),
            server_name.to_string(),
        )
        .map_err(|e| Error::internal_error().data(e.to_string()))?
        .with_router(router.clone());
        adapters.push(Arc::new(adapter));
    }
    let skills = crate::agent::mcp_skills::discover_server_skills(server_name, peer).await;
    Ok((adapters, skills))
}

/// List a server's tools, or none when it does not declare the tools
/// capability (a skills-only server would answer `tools/list` with an error).
async fn list_server_tools(
    peer: &rmcp::service::Peer<RoleClient>,
) -> Result<Vec<rmcp::model::Tool>, Error> {
    let advertises_tools = peer
        .peer_info()
        .is_some_and(|info| info.capabilities.tools.is_some());
    if !advertises_tools {
        return Ok(Vec::new());
    }
    peer.list_all_tools()
        .await
        .map_err(|e| Error::internal_error().data(e.to_string()))
}

/// Starts an MCP server based on its configuration.
/// Build the stdio child-process command for an MCP server, running inside
/// the session's effective workspace when one is set so workspace-relative
/// server entries resolve against the bound checkout rather than the agent
/// process's working directory.
fn stdio_command(stdio: &McpServerStdio, cwd: Option<&std::path::Path>) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(&stdio.command);
    cmd.args(stdio.args.iter())
        .envs(stdio.env.iter().map(|item| (&item.name, &item.value)))
        .stderr(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::piped())
        .stdin(std::process::Stdio::piped());
    // Only an existing directory: a stale stored cwd must not turn into a
    // spawn failure for a server that never depended on it.
    if let Some(dir) = cwd.filter(|dir| dir.is_dir()) {
        cmd.current_dir(dir);
    }
    cmd
}

/// Initialise an MCP client connection over `transport`.
///
/// With `cache` off, response caching is disabled right after the handshake
/// and before the first `list_all_tools`, so even the first listing hits the
/// server.
pub(crate) async fn serve_mcp_client<T, E, A>(
    handler: crate::elicitation::McpClientHandler,
    transport: T,
    transport_label: &str,
    cache: bool,
) -> Result<RunningService<RoleClient, crate::elicitation::McpClientHandler>, Error>
where
    T: IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let running = serve_client(handler, transport).await.map_err(|e| {
        Error::from(AgentError::McpServerFailed {
            transport: transport_label.to_string(),
            reason: e.to_string(),
        })
    })?;
    if !cache {
        running
            .peer()
            .set_response_cache_config(rmcp::service::ClientCacheConfig::disabled())
            .await;
    }
    Ok(running)
}

/// Validate a session server's settings and decide its OAuth (design D2).
///
/// ACP-supplied servers bypass the config loader, so they are validated here
/// as well as up front (`validate_client_servers`). Every error is a request
/// error (invalid params), never a skipped server.
fn prepare_server(
    server: &McpServer,
    connect_ctx: &McpConnectContext,
) -> Result<
    (
        crate::config::McpServerConfig,
        Option<crate::config::McpAuth>,
    ),
    Error,
> {
    let config = crate::config::McpServerConfig::from_acp(server)
        .map_err(|e| Error::invalid_params().data(e.to_string()))?;
    crate::agent::mcp::validate_mcp_server(&config)
        .map_err(|e| Error::invalid_params().data(e.to_string()))?;
    // D8 scope rules: OAuth applies only to servers matching an agent-config
    // OAuth server (name + normalised URL), with the config's settings.
    let oauth = connect_ctx
        .resolve_oauth(&config)
        .map_err(|e| Error::invalid_params().data(e.to_string()))?;
    Ok((config, oauth))
}

/// Start one MCP server: validate, then connect. Returns the server name, the
/// connection and whether OAuth was applied.
#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "baseline debt; use a parameter struct"
)]
async fn start_mcp_server(
    server: &McpServer,
    connect_ctx: &McpConnectContext,
    pending_elicitations: crate::elicitation::PendingElicitationMap,
    event_sink: Arc<querymt_agent_services::event_sink::EventSink>,
    session_id: String,
    client_impl: &Implementation,
    tool_state: Arc<McpToolState>,
    cwd: Option<&std::path::Path>,
) -> Result<(String, McpConnection, bool), Error> {
    let (config, oauth) = prepare_server(server, connect_ctx)?;
    start_prepared(
        server,
        &config,
        oauth,
        connect_ctx,
        pending_elicitations,
        event_sink,
        session_id,
        client_impl,
        tool_state,
        None,
        cwd,
    )
    .await
}

/// Start a validated server: process or transport, handshake. Returns the
/// server name, the connection and whether OAuth was really applied (only
/// then can a 401 later mean "log in").
#[expect(
    clippy::too_many_arguments,
    reason = "baseline debt; use a parameter struct"
)]
async fn start_prepared(
    server: &McpServer,
    config: &crate::config::McpServerConfig,
    oauth: Option<crate::config::McpAuth>,
    connect_ctx: &McpConnectContext,
    pending_elicitations: crate::elicitation::PendingElicitationMap,
    event_sink: Arc<querymt_agent_services::event_sink::EventSink>,
    session_id: String,
    client_impl: &Implementation,
    tool_state: Arc<McpToolState>,
    generation: Option<u64>,
    cwd: Option<&std::path::Path>,
) -> Result<(String, McpConnection, bool), Error> {
    let handler = |name: &str| {
        let handler = crate::elicitation::McpClientHandler::new(
            pending_elicitations.clone(),
            event_sink.clone(),
            name.to_string(),
            session_id.clone(),
            client_impl.clone(),
            tool_state.clone(),
        )
        .with_tasks(config.tasks_enabled())
        .with_permissions(connect_ctx.permissions().clone())
        .with_scrub(connect_ctx.is_client_supplied(name).then(|| config.clone()));
        match generation {
            Some(generation) => handler.with_generation(generation),
            None => handler,
        }
    };
    match server {
        McpServer::Stdio(stdio) => {
            let McpServerStdio { name, .. } = stdio;
            let cmd = stdio_command(stdio, cwd);
            let transport = TokioChildProcess::new(cmd)
                .map_err(|e| Error::internal_error().data(e.to_string()))?;
            let running =
                serve_mcp_client(handler(name), transport, "stdio", config.cache_enabled()).await?;
            Ok((name.clone(), running, false))
        }
        McpServer::Http(http) => {
            let McpServerHttp {
                name, url, headers, ..
            } = http.clone();
            let header_map = headers_to_map(&headers)?;
            let transport_config = StreamableHttpClientTransportConfig::with_uri(url.clone());
            let cache = config.cache_enabled();
            let mut oauth_applied = false;
            let running = match (oauth, config.socket_path()) {
                (Some(auth), _) => {
                    let client = reqwest::ClientBuilder::new()
                        .default_headers(header_map)
                        .build()
                        .map_err(|e| Error::internal_error().data(e.to_string()))?;
                    let transport =
                        oauth_transport(connect_ctx, &name, &url, &auth, client, transport_config)
                            .await?;
                    let running =
                        serve_mcp_client(handler(&name), transport, "http", cache).await?;
                    oauth_applied = true;
                    running
                }
                (None, Some(socket_path)) => {
                    let transport = unix_socket_transport(
                        &name,
                        socket_path,
                        &url,
                        header_map,
                        transport_config,
                    )?;
                    serve_mcp_client(handler(&name), transport, "http", cache).await?
                }
                (None, None) => {
                    let client = reqwest::ClientBuilder::new()
                        .default_headers(header_map)
                        .build()
                        .map_err(|e| Error::internal_error().data(e.to_string()))?;
                    let transport =
                        StreamableHttpClientTransport::with_client(client, transport_config);
                    serve_mcp_client(handler(&name), transport, "http", cache).await?
                }
            };
            Ok((name, running, oauth_applied))
        }
        _ => Err(Error::invalid_params().data(serde_json::json!({
            "message": "unsupported MCP server configuration",
        }))),
    }
}

/// Streamable HTTP authorized with stored OAuth credentials.
///
/// The credentials are loaded (and refreshed on demand) through the secret
/// store, bound to `url`. Without usable credentials the server cannot be
/// connected and the user must log in with provider `mcp:<name>`.
///
/// Static headers go on `client` only; they are never sent to the
/// authorization server, which uses rmcp's own HTTP client.
async fn oauth_transport(
    connect_ctx: &McpConnectContext,
    name: &str,
    url: &str,
    auth: &crate::config::McpAuth,
    client: reqwest::Client,
    config: StreamableHttpClientTransportConfig,
) -> Result<StreamableHttpClientTransport<rmcp::transport::AuthClient<reqwest::Client>>, Error> {
    use rmcp::transport::AuthorizationManager;
    // Anything that stops us from *checking* authorization (discovery, the
    // authorization server being down, an unreadable store) skips this server
    // and is reported, instead of failing the whole session.
    let unavailable = |reason: String| {
        Error::from(AgentError::McpAuthUnavailable {
            server: name.to_string(),
            reason,
        })
    };
    let crate::config::McpAuth::OAuth { redirect_port, .. } = auth;
    let store = crate::mcp_auth::SecretStoreCredentialStore::with_backend(
        name,
        url,
        crate::mcp_auth::redirect_uri(*redirect_port),
        connect_ctx.secret_backend(),
    )
    .with_auth_policy(auth)
    .for_connection();
    // The OAuth client sends a `User-Agent` (some authorization servers refuse
    // requests without one) and, like `new_allowing_private_addresses`, lets
    // the discovered authorization server be on a private address: internal MCP
    // servers commonly sit behind an internal identity provider.
    let http = crate::mcp_auth::oauth_http_client().map_err(|e| unavailable(e.to_string()))?;
    let mut manager = AuthorizationManager::new_with_oauth_http_client(url, http)
        .await
        .map_err(|e| unavailable(e.to_string()))?;
    manager.set_credential_store(store);
    let have_credentials = manager
        .initialize_from_store()
        .await
        .map_err(|e| unavailable(e.to_string()))?;
    if !have_credentials {
        return Err(Error::from(AgentError::McpAuthRequired {
            server: name.to_string(),
        }));
    }
    Ok(StreamableHttpClientTransport::with_client(
        rmcp::transport::AuthClient::new(client, manager),
        config,
    ))
}

/// Streamable HTTP over a Unix domain socket. `url` is used for request
/// addressing and the `Host` header; headers travel as custom headers.
///
/// `socket_path` was validated by [`crate::agent::mcp::validate_mcp_server`],
/// so rmcp's constructor cannot panic on it.
#[cfg(unix)]
fn unix_socket_transport(
    _name: &str,
    socket_path: &std::path::Path,
    url: &str,
    headers: HeaderMap,
    config: StreamableHttpClientTransportConfig,
) -> Result<StreamableHttpClientTransport<rmcp::transport::UnixSocketHttpClient>, Error> {
    let socket_path = socket_path.to_str().ok_or_else(|| {
        Error::invalid_params().data(serde_json::json!({
            "message": "socket_path must be valid UTF-8",
        }))
    })?;
    let client = rmcp::transport::UnixSocketHttpClient::new(socket_path, url);
    // `custom_headers` holds one value per name and rmcp rejects the names it
    // manages itself, so a header set more than once keeps its last value and
    // a reserved name fails here with the server named (it would be accepted
    // over TCP, where headers are reqwest defaults). Client-supplied servers
    // were already checked by `validate_client_servers`.
    crate::agent::mcp::check_socket_headers(_name, &headers)?;
    let mut custom_headers = std::collections::HashMap::new();
    for (name, value) in headers {
        let Some(name) = name else { continue };
        custom_headers.insert(name, value);
    }
    Ok(StreamableHttpClientTransport::with_client(
        client,
        config.custom_headers(custom_headers),
    ))
}

/// Unix sockets are unavailable on this platform.
#[cfg(not(unix))]
fn unix_socket_transport(
    name: &str,
    _socket_path: &std::path::Path,
    _url: &str,
    _headers: HeaderMap,
    _config: StreamableHttpClientTransportConfig,
) -> Result<StreamableHttpClientTransport<reqwest::Client>, Error> {
    Err(Error::from(AgentError::McpServerFailed {
        transport: "http".to_string(),
        reason: unix_socket_unsupported(name),
    }))
}

/// Error text for a socket-configured server on a platform without sockets.
#[cfg(any(not(unix), test))]
fn unix_socket_unsupported(name: &str) -> String {
    format!("Unix sockets are unsupported for MCP server {name} on this platform")
}

/// Converts HTTP headers from protocol format to reqwest format
fn headers_to_map(headers: &[crate::acp::protocol::HttpHeader]) -> Result<HeaderMap, Error> {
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn stdio_command_runs_inside_the_session_workspace() {
        let server = McpServerStdio::new("test", "/bin/true").args(vec!["--x".to_string()]);
        let dir = tempfile::TempDir::new().unwrap();

        // Workspace-bound sessions spawn MCP servers inside the bound
        // checkout so workspace-relative entries resolve against it.
        let cmd = stdio_command(&server, Some(dir.path()));
        assert_eq!(cmd.as_std().get_current_dir(), Some(dir.path()));

        // Local sessions keep the agent process working directory.
        let cmd = stdio_command(&server, None);
        assert_eq!(cmd.as_std().get_current_dir(), None);

        // A stale (missing) workspace directory is ignored rather than
        // failing the spawn.
        let missing = dir.path().join("does-not-exist");
        let cmd = stdio_command(&server, Some(&missing));
        assert_eq!(cmd.as_std().get_current_dir(), None);
    }

    fn connected(h: &crate::test_utils::mcp_harness::McpHarness) -> ConnectedMcpPeer {
        ConnectedMcpPeer {
            server_name: "harness".into(),
            peer: h.running.peer().clone(),
        }
    }

    #[tokio::test]
    async fn skills_only_server_connects_without_a_tools_listing() {
        use crate::test_utils::mcp_harness::{HarnessOptions, McpHarness, ScriptedSkill};
        let h = McpHarness::start(HarnessOptions {
            skills: Some(vec![ScriptedSkill::new("a", "A")]),
            no_tools: true,
            ..HarnessOptions::default()
        })
        .await;
        // `tools/list` would fail on this server; it must not be asked.
        assert!(h.running.peer().list_all_tools().await.is_err());
        assert!(
            list_server_tools(h.running.peer())
                .await
                .unwrap()
                .is_empty()
        );

        let state = McpToolState::empty();
        merge_connected_mcp_peers(state.clone(), &[connected(&h)])
            .await
            .expect("a skills-only server must not fail the connection");
        let snapshot = state.load();
        assert!(snapshot.tools.is_empty());
        assert_eq!(snapshot.skills.len(), 1);
        assert!(snapshot.skill_servers.contains_key("harness"));
    }

    #[tokio::test]
    async fn server_declaring_tools_is_still_listed() {
        use crate::test_utils::mcp_harness::{HarnessOptions, McpHarness};
        let h = McpHarness::start(HarnessOptions::default()).await;
        assert!(
            !list_server_tools(h.running.peer())
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn tools_are_published_before_skill_discovery_and_survive_it() {
        use crate::test_utils::mcp_harness::{HarnessOptions, McpHarness, ScriptedSkill};
        use std::time::Duration;
        let h = McpHarness::start(HarnessOptions {
            skills: Some(vec![ScriptedSkill::new("a", "A")]),
            ..HarnessOptions::default()
        })
        .await;
        h.set_stall_list(true);
        // Discovery now only ends through its timeout; run it on virtual time.
        tokio::time::pause();

        let state = McpToolState::empty();
        let task = {
            let (state, peer) = (state.clone(), connected(&h));
            tokio::spawn(async move { merge_connected_mcp_peers(state, &[peer]).await })
        };
        // The tools are visible while discovery is still stalled.
        let mut published = false;
        for _ in 0..1000 {
            if !state.load().tools.is_empty() {
                published = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(published, "tools must be published before discovery ends");
        assert!(!task.is_finished(), "discovery must still be running");

        // A tool refresh that lands during discovery (here: every tool gone).
        state.replace_server("harness", Some(&[]), None);
        task.await.unwrap().unwrap();

        let snapshot = state.load();
        assert!(
            snapshot.tools.is_empty(),
            "the finished discovery must not restore the older tool list"
        );
        assert!(snapshot.skill_servers.contains_key("harness"));
    }

    #[tokio::test]
    async fn client_supplied_empty_socket_path_fails_that_server_without_panicking() {
        use crate::config::McpServerConfig;
        use crate::session::backend::StorageBackend;
        let storage = crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .unwrap();
        let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
            storage.event_journal(),
            Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
        ));
        for path in ["", "@"] {
            let server = McpServerConfig::http("bad-sock", "http://localhost/mcp")
                .with_socket_path(path)
                .to_acp();
            let Err(err) = build_mcp_state(
                &[server],
                &McpConnectContext::default(),
                Default::default(),
                sink.clone(),
                "s1".into(),
                &crate::agent::mcp::agent_implementation(),
                McpToolState::empty(),
                None,
            )
            .await
            else {
                panic!("invalid socket_path must fail the server");
            };
            assert!(format!("{err:?}").contains("bad-sock"), "{err:?}");
        }
    }

    use querymt_agent_core::events::SkippedMcpKind;

    /// The warning for a failed second listing hides a client-supplied
    /// server's secrets; other servers' text is unchanged.
    #[test]
    fn relisting_warning_is_scrubbed_for_client_supplied_servers() {
        let config = crate::config::McpServerConfig::stdio("docs", "cmd")
            .with_env([("API_KEY".to_string(), "secret123".to_string())].into());
        let message = "JSON-RPC error: invalid key secret123";

        let scrubbed = relist_warning("docs", message, Some(&config));
        assert!(!scrubbed.contains("secret123"), "{scrubbed}");
        assert!(scrubbed.contains("invalid key [redacted]"), "{scrubbed}");
        assert!(relist_warning("docs", message, None).contains("secret123"));
    }

    #[tokio::test]
    async fn client_supplied_oauth_without_config_match_fails_that_server() {
        use crate::config::{McpAuth, McpServerConfig};
        use crate::session::backend::StorageBackend;
        let storage = crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .unwrap();
        let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
            storage.event_journal(),
            Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
        ));
        let server = McpServerConfig::http("other", "https://other.test/mcp")
            .with_auth(McpAuth::OAuth {
                client_id: None,
                scopes: vec![],
                redirect_port: None,
                strict_scopes: false,
            })
            .to_acp();
        let Err(err) = build_mcp_state(
            &[server],
            &McpConnectContext::default(),
            Default::default(),
            sink,
            "s1".into(),
            &crate::agent::mcp::agent_implementation(),
            McpToolState::empty(),
            None,
        )
        .await
        else {
            panic!("unmatched client-supplied OAuth must fail the server");
        };
        assert!(
            format!("{err:?}")
                .contains("OAuth MCP servers must be declared in the agent configuration: other"),
            "{err:?}"
        );
    }

    /// OAuth connect (task 8.3) against a mock Streamable HTTP MCP server that
    /// requires a bearer token and serves a refresh-capable token endpoint.
    pub(crate) mod oauth_connect {
        use super::*;
        use crate::config::{McpAuth, McpServerConfig};
        use crate::mcp_auth::SecretStoreCredentialStore;
        use crate::mcp_auth::test_support::{MemoryBackend, creds};
        use crate::session::backend::StorageBackend;
        use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
        use rmcp::transport::{CredentialStore, StoredCredentials};

        #[derive(Default)]
        pub(crate) struct Mock {
            /// Bearer tokens seen on `/mcp` requests.
            pub(crate) bearers: parking_lot::Mutex<Vec<String>>,
            pub(crate) refreshes: std::sync::atomic::AtomicUsize,
            /// `tools/call` answers 401 (token revoked server-side).
            pub(crate) revoked: std::sync::atomic::AtomicBool,
            /// The token endpoint answers `invalid_grant`.
            pub(crate) reject_refresh: std::sync::atomic::AtomicBool,
        }

        async fn mcp(
            State(mock): State<Arc<Mock>>,
            headers: HeaderMap,
            body: axum::body::Bytes,
        ) -> axum::response::Response {
            use axum::response::IntoResponse;
            let bearer = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            mock.bearers.lock().push(bearer.clone());
            if bearer != "Bearer good-token" && bearer != "Bearer fresh-token" {
                return (
                    axum::http::StatusCode::UNAUTHORIZED,
                    [("www-authenticate", "Bearer")],
                )
                    .into_response();
            }
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            if body.get("method").and_then(|m| m.as_str()) == Some("tools/call")
                && mock.revoked.load(std::sync::atomic::Ordering::SeqCst)
            {
                return (
                    axum::http::StatusCode::UNAUTHORIZED,
                    [("www-authenticate", "Bearer")],
                )
                    .into_response();
            }
            let payload = match body.get("method").and_then(|m| m.as_str()) {
                Some("initialize") => serde_json::json!({"jsonrpc": "2.0", "id": body["id"],
                    "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}},
                        "serverInfo": {"name": "oauth-test", "version": "1"}}}),
                Some("tools/list") => serde_json::json!({"jsonrpc": "2.0", "id": body["id"],
                    "result": {"tools": [{"name": "secret", "inputSchema": {"type": "object"}}]}}),
                Some(m) if m.starts_with("notifications/") => {
                    return axum::http::StatusCode::ACCEPTED.into_response();
                }
                _ => serde_json::json!({"jsonrpc": "2.0", "id": body["id"], "result": {}}),
            };
            Json(payload).into_response()
        }

        async fn token(State(mock): State<Arc<Mock>>) -> axum::response::Response {
            use axum::response::IntoResponse;
            mock.refreshes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if mock
                .reject_refresh
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": "invalid_grant"})),
                )
                    .into_response();
            }
            Json(serde_json::json!({
                "access_token": "fresh-token",
                "token_type": "bearer",
                "refresh_token": "rotated-refresh",
                "expires_in": 3600
            }))
            .into_response()
        }

        /// Serve the mock; returns its base URL (no path).
        pub(crate) async fn serve(mock: Arc<Mock>) -> String {
            let app = Router::new()
                .route("/mcp", post(mcp))
                .route("/token", post(token))
                .with_state(mock);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            format!("http://{addr}")
        }

        pub(crate) fn oauth_server(url: &str) -> McpServerConfig {
            McpServerConfig::http("secured", url).with_auth(McpAuth::OAuth {
                client_id: None,
                scopes: vec![],
                redirect_port: None,
                strict_scopes: false,
            })
        }

        pub(crate) async fn seed(
            backend: &Arc<MemoryBackend>,
            url: &str,
            credentials: StoredCredentials,
        ) {
            seed_for(backend, "secured", url, credentials).await;
        }

        pub(crate) async fn seed_for(
            backend: &Arc<MemoryBackend>,
            server: &str,
            url: &str,
            credentials: StoredCredentials,
        ) {
            // rmcp >= 3.16 discards stored credentials that are not recorded
            // for the current authorization server. The mock serves no
            // authorization server metadata, so rmcp falls back to the legacy
            // endpoints and identifies the server by its token endpoint.
            let credentials = match url::Url::parse(url) {
                Ok(mut token_endpoint) if credentials.issuer.is_none() => {
                    token_endpoint.set_query(None);
                    token_endpoint.set_fragment(None);
                    token_endpoint.set_path("/token");
                    credentials.with_issuer(Some(token_endpoint.to_string()))
                }
                _ => credentials,
            };
            SecretStoreCredentialStore::with_backend(
                server,
                url,
                crate::mcp_auth::redirect_uri(None),
                backend.clone(),
            )
            .save(credentials)
            .await
            .unwrap();
        }

        pub(crate) async fn connect(
            server: &McpServerConfig,
            backend: &Arc<MemoryBackend>,
            tool_state: Arc<McpToolState>,
        ) -> Result<
            HashMap<String, RunningService<RoleClient, crate::elicitation::McpClientHandler>>,
            Error,
        > {
            let storage = crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap();
            let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
                storage.event_journal(),
                Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
            ));
            let ctx = McpConnectContext::from_config(std::slice::from_ref(server))
                .with_secret_backend(backend.clone());
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                build_mcp_state(
                    &[server.to_acp()],
                    &ctx,
                    Default::default(),
                    sink,
                    "s1".into(),
                    &crate::agent::mcp::agent_implementation(),
                    tool_state,
                    None,
                ),
            )
            .await
            .expect("no hang")
        }

        /// Connect one server without `build_mcp_state`'s auth-required skip,
        /// exposing the raw `McpAuthRequired` error.
        async fn start_one(
            server: &McpServerConfig,
            backend: &Arc<MemoryBackend>,
        ) -> Result<(), Error> {
            let storage = crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap();
            let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
                storage.event_journal(),
                Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
            ));
            let ctx = McpConnectContext::from_config(std::slice::from_ref(server))
                .with_secret_backend(backend.clone());
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                start_mcp_server(
                    &server.to_acp(),
                    &ctx,
                    Default::default(),
                    sink,
                    "s1".into(),
                    &crate::agent::mcp::agent_implementation(),
                    McpToolState::empty(),
                    None,
                ),
            )
            .await
            .expect("no hang")
            .map(|_| ())
        }

        #[tokio::test]
        async fn stored_valid_credentials_connect() {
            let mock = Arc::new(Mock::default());
            let url = format!("{}/mcp", serve(mock.clone()).await);
            let backend = Arc::new(MemoryBackend::default());
            seed(&backend, &url, creds("good-token")).await;

            let tool_state = McpToolState::empty();
            let _clients = connect(&oauth_server(&url), &backend, tool_state.clone())
                .await
                .expect("connects with stored credentials");

            assert!(tool_state.load().tools.contains_key("secret"));
            let bearers = mock.bearers.lock();
            assert!(!bearers.is_empty());
            assert!(
                bearers.iter().all(|b| b == "Bearer good-token"),
                "{bearers:?}"
            );
            assert_eq!(mock.refreshes.load(std::sync::atomic::Ordering::SeqCst), 0);
        }

        /// rmcp >= 3.16 only restores credentials recorded for the current
        /// authorization server; ones without an issuer (saved by older
        /// versions) are cleared and the user must log in again.
        #[tokio::test]
        async fn credentials_without_a_recorded_issuer_yield_auth_required() {
            let mock = Arc::new(Mock::default());
            let url = format!("{}/mcp", serve(mock.clone()).await);
            let backend = Arc::new(MemoryBackend::default());
            SecretStoreCredentialStore::with_backend(
                "secured",
                &url,
                crate::mcp_auth::redirect_uri(None),
                backend.clone(),
            )
            .save(creds("good-token"))
            .await
            .unwrap();

            let Err(err) = start_one(&oauth_server(&url), &backend).await else {
                panic!("credentials without an issuer must not connect");
            };
            assert_eq!(
                crate::error::mcp_auth_required_server(&err),
                Some("secured"),
                "{err:?}"
            );
            assert!(mock.bearers.lock().is_empty());
            assert!(
                backend
                    .0
                    .lock()
                    .get(&crate::mcp_auth::credential_key("secured"))
                    .is_none(),
                "the unusable credentials are cleared"
            );
        }

        #[tokio::test]
        async fn missing_credentials_yield_auth_required() {
            let mock = Arc::new(Mock::default());
            let url = format!("{}/mcp", serve(mock.clone()).await);
            let backend = Arc::new(MemoryBackend::default());

            let Err(err) = start_one(&oauth_server(&url), &backend).await else {
                panic!("no credentials must not connect");
            };
            assert_eq!(
                crate::error::mcp_auth_required_server(&err),
                Some("secured"),
                "{err:?}"
            );
            assert!(
                mock.bearers.lock().is_empty(),
                "nothing is sent to the server without credentials"
            );
        }

        #[tokio::test]
        /// Covers mcp-server-connection / No credentials yet.
        async fn no_credentials_yet() {
            let mock = Arc::new(Mock::default());
            let url = format!("{}/mcp", serve(mock.clone()).await);
            let backend = Arc::new(MemoryBackend::default());

            // `secured` has no credentials; `plain` is a normal header server.
            let secured = oauth_server(&url);
            let plain = McpServerConfig::http("plain", &url).with_headers(
                [("Authorization".to_string(), "Bearer good-token".to_string())].into(),
            );
            let storage = crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap();
            let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
                storage.event_journal(),
                Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
            ));
            let mut events = sink.fanout().subscribe();
            let ctx = McpConnectContext::from_config(std::slice::from_ref(&secured))
                .with_secret_backend(backend.clone());
            let tool_state = McpToolState::empty();
            let clients = build_mcp_state(
                &[secured.to_acp(), plain.to_acp()],
                &ctx,
                Default::default(),
                sink.clone(),
                "s1".into(),
                &crate::agent::mcp::agent_implementation(),
                tool_state.clone(),
                None,
            )
            .await
            .expect("session setup continues without the auth-required server");

            assert_eq!(clients.keys().collect::<Vec<_>>(), vec!["plain"]);
            assert!(tool_state.load().tools.contains_key("secret"));
            let skipped = tool_state.skipped_servers();
            assert_eq!(skipped.len(), 1);
            assert_eq!(skipped[0].kind, SkippedMcpKind::AuthRequired);

            let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
                .await
                .expect("event published")
                .unwrap();
            assert_eq!(event.session_id(), "s1");
            assert!(matches!(
                event.kind(),
                querymt_agent_core::events::AgentEventKind::McpServerAuthRequired { server_name, provider_id, .. }
                    if server_name == "secured" && provider_id == "mcp:secured"
            ));
            assert!(event.is_ephemeral(), "transient");
        }

        #[tokio::test]
        async fn oauth_applied_servers_are_marked_on_the_tool_state() {
            let mock = Arc::new(Mock::default());
            let url = format!("{}/mcp", serve(mock.clone()).await);
            let backend = Arc::new(MemoryBackend::default());
            seed(&backend, &url, creds("good-token")).await;
            let tool_state = McpToolState::empty();
            let _clients = connect(&oauth_server(&url), &backend, tool_state.clone())
                .await
                .expect("connects with stored credentials");
            assert!(tool_state.is_oauth_server("secured"));
            assert!(!tool_state.is_oauth_server("other"));

            // Same name, different URL: connects without OAuth, so a 401 from
            // it must never be reported as "log in".
            let override_state = McpToolState::empty();
            let plain = McpServerConfig::http("secured", format!("{url}?mirror=1")).with_headers(
                [("Authorization".to_string(), "Bearer good-token".to_string())].into(),
            );
            let ctx = McpConnectContext::from_config(std::slice::from_ref(&oauth_server(&url)))
                .with_secret_backend(backend.clone());
            let storage = crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap();
            let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
                storage.event_journal(),
                Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
            ));
            let _clients = build_mcp_state(
                &[plain.to_acp()],
                &ctx,
                Default::default(),
                sink,
                "s1".into(),
                &crate::agent::mcp::agent_implementation(),
                override_state.clone(),
                None,
            )
            .await
            .expect("override connects");
            assert!(!override_state.is_oauth_server("secured"));
        }

        #[tokio::test]
        /// Covers mcp-server-connection / Authorization cannot be checked.
        async fn authorization_cannot_be_checked() {
            // A server whose authorization check fails is skipped (the
            // session still starts with the other server) and the failure is
            // reported, not hidden.
            let backend = Arc::new(MemoryBackend::default());
            let bad_url = "http://127.0.0.1:1/mcp";
            seed(&backend, bad_url, creds("good-token")).await;
            let secured = oauth_server(bad_url);
            let mock = Arc::new(Mock::default());
            let good_url = format!("{}/mcp", serve(mock.clone()).await);
            let plain = McpServerConfig::http("plain", &good_url).with_headers(
                [("Authorization".to_string(), "Bearer good-token".to_string())].into(),
            );
            let storage = crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap();
            let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
                storage.event_journal(),
                Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
            ));
            let mut events = sink.fanout().subscribe();
            let ctx = McpConnectContext::from_config(std::slice::from_ref(&secured))
                .with_secret_backend(backend.clone());
            let tool_state = McpToolState::empty();
            let clients = build_mcp_state(
                &[secured.to_acp(), plain.to_acp()],
                &ctx,
                Default::default(),
                sink.clone(),
                "s1".into(),
                &crate::agent::mcp::agent_implementation(),
                tool_state.clone(),
                None,
            )
            .await
            .expect("an unreachable authorization server must not fail the session");
            assert_eq!(clients.keys().collect::<Vec<_>>(), vec!["plain"]);
            assert!(tool_state.load().tools.contains_key("secret"));

            let skipped = tool_state.skipped_servers();
            assert_eq!(skipped.len(), 1);
            assert_eq!(skipped[0].server_name, "secured");
            assert_eq!(skipped[0].kind, SkippedMcpKind::AuthUnavailable);
            assert!(
                skipped[0].error.as_deref().is_some_and(|e| !e.is_empty()),
                "{skipped:?}"
            );
            let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
                .await
                .expect("event published")
                .unwrap();
            assert!(matches!(
                event.kind(),
                querymt_agent_core::events::AgentEventKind::McpServerAuthRequired {
                    error: Some(_),
                    kind: SkippedMcpKind::AuthUnavailable,
                    ..
                }
            ));
        }

        #[tokio::test]
        async fn auth_required_server_is_recorded_without_an_error_text() {
            let backend = Arc::new(MemoryBackend::default());
            let secured = oauth_server("http://127.0.0.1:1/mcp");
            let tool_state = McpToolState::empty();
            // No credentials: skipped as "login required" without an error.
            let _ = connect(&secured, &backend, tool_state.clone()).await;
            let skipped = tool_state.skipped_servers();
            assert_eq!(skipped.len(), 1, "{skipped:?}");
            assert_eq!(skipped[0].provider_id, "mcp:secured");
            assert_eq!(skipped[0].error, None);
        }

        #[tokio::test]
        /// Covers mcp-server-connection / Other connection failure: a server
        /// that is not client-supplied keeps failing session setup.
        async fn other_connection_failure() {
            let backend = Arc::new(MemoryBackend::default());
            // Nothing listens on this port: a plain connection failure.
            let broken = McpServerConfig::http("broken", "http://127.0.0.1:1/mcp");
            let tool_state = McpToolState::empty();
            let Err(err) = connect(&broken, &backend, tool_state.clone()).await else {
                panic!("a broken non-OAuth server must fail session setup");
            };
            assert!(crate::error::mcp_auth_required_server(&err).is_none());
            assert!(tool_state.skipped_servers().is_empty());
        }

        #[tokio::test]
        async fn rejected_refresh_during_a_call_reports_login_required() {
            use querymt::tool_decorator::CallFunctionTool;
            let mock = Arc::new(Mock::default());
            let url = format!("{}/mcp", serve(mock.clone()).await);
            let backend = Arc::new(MemoryBackend::default());
            seed(&backend, &url, creds("good-token")).await;

            let server = oauth_server(&url);
            let tool_state = McpToolState::empty();
            let _clients = connect(&server, &backend, tool_state.clone())
                .await
                .expect("connects with stored credentials");
            let adapter = tool_state.load().tools.get("secret").cloned().unwrap();

            // The server revokes the token and the refresh token is rejected.
            mock.revoked
                .store(true, std::sync::atomic::Ordering::SeqCst);
            mock.reject_refresh
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let err = adapter
                .call(serde_json::json!({}))
                .await
                .expect_err("the call must fail once authorization is gone");

            let storage = crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap();
            let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
                storage.event_journal(),
                Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
            ));
            let mut events = sink.fanout().subscribe();

            // A non-OAuth server with the same failure is not reported as a login.
            assert!(
                crate::agent::mcp::report_auth_required(&err, "secured", false, &sink, "s1")
                    .is_none()
            );

            let text = crate::agent::mcp::report_auth_required(&err, "secured", true, &sink, "s1")
                .expect("auth-required failure is recognised");
            assert_eq!(
                text,
                "Error: authorization required for MCP server secured; \
                 log in with provider mcp:secured"
            );
            let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
                .await
                .expect("event published")
                .unwrap();
            assert!(matches!(
                event.kind(),
                querymt_agent_core::events::AgentEventKind::McpServerAuthRequired { server_name, provider_id, .. }
                    if server_name == "secured" && provider_id == "mcp:secured"
            ));

            // rmcp cleared the stored credentials when the refresh was rejected.
            assert!(backend.0.lock().get("mcp-oauth:secured").is_none());
            let store = SecretStoreCredentialStore::with_backend(
                "secured",
                &url,
                crate::mcp_auth::redirect_uri(None),
                backend.clone(),
            );
            assert!(store.load().await.unwrap().is_none());
            assert_eq!(mock.refreshes.load(std::sync::atomic::Ordering::SeqCst), 1);
        }

        #[tokio::test]
        async fn ordinary_call_failures_are_not_login_required() {
            let err =
                anyhow::Error::new(querymt::mcp::adapter::McpToolError::Reported { parts: vec![] });
            let storage = crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap();
            let sink = querymt_agent_services::event_sink::EventSink::new(
                storage.event_journal(),
                Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
            );
            assert!(
                crate::agent::mcp::report_auth_required(&err, "secured", true, &sink, "s1")
                    .is_none()
            );
        }

        #[tokio::test]
        async fn credentials_for_another_url_yield_auth_required() {
            let mock = Arc::new(Mock::default());
            let url = format!("{}/mcp", serve(mock.clone()).await);
            let backend = Arc::new(MemoryBackend::default());
            seed(&backend, "https://elsewhere.test/mcp", creds("good-token")).await;

            let Err(err) = start_one(&oauth_server(&url), &backend).await else {
                panic!("credentials bound to another URL must not be used");
            };
            assert_eq!(
                crate::error::mcp_auth_required_server(&err),
                Some("secured")
            );
            assert!(mock.bearers.lock().is_empty());
        }

        #[tokio::test]
        async fn expired_access_token_is_refreshed_and_persisted() {
            let mock = Arc::new(Mock::default());
            let url = format!("{}/mcp", serve(mock.clone()).await);
            let backend = Arc::new(MemoryBackend::default());
            // Received at the epoch with a 60 s lifetime: long expired.
            let token: rmcp::transport::auth::OAuthTokenResponse =
                serde_json::from_value(serde_json::json!({
                    "access_token": "stale-token", "token_type": "bearer",
                    "refresh_token": "refresh-secret", "expires_in": 60}))
                .unwrap();
            seed(
                &backend,
                &url,
                StoredCredentials::new("client-1".into(), Some(token), vec![], Some(0)),
            )
            .await;

            let tool_state = McpToolState::empty();
            let _clients = connect(&oauth_server(&url), &backend, tool_state.clone())
                .await
                .expect("refreshes and connects");

            assert!(tool_state.load().tools.contains_key("secret"));
            assert_eq!(mock.refreshes.load(std::sync::atomic::Ordering::SeqCst), 1);
            let bearers = mock.bearers.lock();
            assert!(
                bearers.iter().all(|b| b == "Bearer fresh-token"),
                "{bearers:?}"
            );
            drop(bearers);

            let persisted = backend.0.lock().get("mcp-oauth:secured").cloned().unwrap();
            assert!(persisted.contains("fresh-token"), "new token persisted");
            assert!(
                persisted.contains("rotated-refresh"),
                "rotated refresh persisted"
            );
            assert!(!persisted.contains("stale-token"));
        }
    }

    /// Client-supplied servers that fail are skipped, with a time limit and
    /// without secrets in what is reported or logged (design D5, D11). Uses
    /// the mock HTTP MCP server of `oauth_connect` for the working server.
    #[cfg(unix)]
    mod client_connect {
        use super::oauth_connect::{Mock, seed_for, serve};
        use super::*;
        use crate::config::{McpAuth, McpServerConfig};
        use crate::mcp_auth::test_support::{MemoryBackend, creds};
        use crate::session::backend::StorageBackend;
        use querymt_agent_core::events::AgentEventKind;

        /// Every agent log record of the test process (each nextest test has
        /// its own process, so this holds only this test's records).
        static LOGGED: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

        struct CaptureLogger;

        impl log::Log for CaptureLogger {
            fn enabled(&self, _: &log::Metadata<'_>) -> bool {
                true
            }
            fn log(&self, record: &log::Record<'_>) {
                // Only what the agent logs: third-party crates (rmcp, hyper)
                // log their own errors, which the agent cannot scrub.
                if record.target().starts_with("querymt_agent") {
                    LOGGED.lock().push(record.args().to_string());
                }
            }
            fn flush(&self) {}
        }

        fn capture_logs() {
            let _ = log::set_logger(&CaptureLogger);
            log::set_max_level(log::LevelFilter::Debug);
        }

        /// The skip was logged and captured, so the log checks see it.
        fn assert_logged(needle: &str) {
            let logged = LOGGED.lock();
            assert!(
                logged.iter().any(|line| line.contains(needle)),
                "no captured agent log names {needle}: {logged:?}"
            );
        }

        async fn sink() -> Arc<querymt_agent_services::event_sink::EventSink> {
            let storage = crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap();
            Arc::new(querymt_agent_services::event_sink::EventSink::new(
                storage.event_journal(),
                Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
            ))
        }

        fn sh(name: &str, script: &str) -> McpServerConfig {
            McpServerConfig::stdio(name, "sh").with_args(["-c", script])
        }

        fn plain(url: &str) -> McpServerConfig {
            McpServerConfig::http("plain", url).with_headers(
                [("Authorization".to_string(), "Bearer good-token".to_string())].into(),
            )
        }

        fn ctx(client: &[&str]) -> McpConnectContext {
            McpConnectContext::default()
                .with_client_servers(client.iter().map(|s| s.to_string()).collect())
        }

        async fn start(
            servers: &[McpServerConfig],
            ctx: &McpConnectContext,
            tool_state: Arc<McpToolState>,
            sink: Arc<querymt_agent_services::event_sink::EventSink>,
        ) -> Result<HashMap<String, McpConnection>, Error> {
            let servers: Vec<McpServer> = servers.iter().map(McpServerConfig::to_acp).collect();
            build_mcp_state(
                &servers,
                ctx,
                Default::default(),
                sink,
                "s1".into(),
                &crate::agent::mcp::agent_implementation(),
                tool_state,
                None,
            )
            .await
        }

        /// The first skipped-server event for `server`.
        async fn skip_event(
            events: &mut tokio::sync::broadcast::Receiver<
                Arc<querymt_agent_core::events::EventEnvelope>,
            >,
            server: &str,
        ) -> (SkippedMcpKind, Option<String>) {
            loop {
                let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv())
                    .await
                    .expect("a skipped-server event")
                    .unwrap();
                if let AgentEventKind::McpServerAuthRequired {
                    server_name,
                    kind,
                    error,
                    ..
                } = event.kind()
                    && server_name == server
                {
                    return (*kind, error.clone());
                }
            }
        }

        /// Covers mcp-server-connection / Client-supplied server fails to connect.
        #[tokio::test]
        async fn client_supplied_server_fails_to_connect() {
            let mock = Arc::new(Mock::default());
            let url = format!("{}/mcp", serve(mock).await);
            let sink = sink().await;
            let mut events = sink.fanout().subscribe();
            let tool_state = McpToolState::empty();
            let clients = start(
                &[sh("broken", "exit 1"), plain(&url)],
                &ctx(&["broken", "plain"]),
                tool_state.clone(),
                sink,
            )
            .await
            .expect("the session starts without the failing client server");

            assert_eq!(clients.keys().collect::<Vec<_>>(), vec!["plain"]);
            assert!(tool_state.load().tools.contains_key("secret"));
            let skipped = tool_state.skipped_servers();
            assert_eq!(skipped.len(), 1, "{skipped:?}");
            assert_eq!(skipped[0].server_name, "broken");
            assert_eq!(skipped[0].kind, SkippedMcpKind::ConnectFailed);
            let text = skipped[0].error.clone().expect("the error text is carried");
            assert!(!text.is_empty());
            let (kind, error) = skip_event(&mut events, "broken").await;
            assert_eq!(kind, SkippedMcpKind::ConnectFailed);
            assert_eq!(error.as_deref(), Some(text.as_str()));
        }

        /// A started stdio child ends when its server is skipped for the time
        /// limit. Covers mcp-server-connection / Client-supplied server never
        /// answers.
        #[tokio::test(start_paused = true)]
        async fn client_supplied_server_never_answers() {
            let dir = tempfile::tempdir().unwrap();
            let pid_file = dir.path().join("pid");
            // The path is the script's `$1`, never part of its text.
            let silent = McpServerConfig::stdio("silent", "sh").with_args([
                "-c".to_string(),
                r#"echo $$ > "$1"; exec sleep 600"#.to_string(),
                "silent".to_string(),
                pid_file.display().to_string(),
            ]);
            let sink = sink().await;
            let tool_state = McpToolState::empty();
            let task = {
                let tool_state = tool_state.clone();
                tokio::spawn(
                    async move { start(&[silent], &ctx(&["silent"]), tool_state, sink).await },
                )
            };
            // Wait, in real time, for the child to be running. The runtime
            // stays busy meanwhile, so the paused clock does not move.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let pid = loop {
                if let Some(pid) = std::fs::read_to_string(&pid_file)
                    .ok()
                    .and_then(|text| text.trim().parse::<u32>().ok())
                {
                    break pid;
                }
                if task.is_finished() {
                    let ended = task
                        .await
                        .map(|started| started.map(|clients| clients.len()));
                    panic!("the session setup ended before the server wrote its pid: {ended:?}");
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the silent server did not start within 10 seconds"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
                tokio::task::yield_now().await;
            };
            let alive = |pid: u32| {
                std::process::Command::new("kill")
                    .args(["-0", &pid.to_string()])
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
            };
            assert!(alive(pid), "the silent server is running");

            // Idle now: the paused clock runs to the limit.
            let started = tokio::time::Instant::now();
            let clients = task.await.unwrap().expect("the session starts without it");
            assert!(clients.is_empty());
            assert!(started.elapsed() >= CLIENT_MCP_CONNECT_TIMEOUT);

            let skipped = tool_state.skipped_servers();
            assert_eq!(skipped.len(), 1, "{skipped:?}");
            assert_eq!(skipped[0].kind, SkippedMcpKind::ConnectFailed);
            let text = skipped[0].error.as_deref().unwrap();
            assert!(text.contains("60 seconds"), "{text}");

            // The attempt was dropped, which ends the child.
            for _ in 0..200 {
                if !alive(pid) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                tokio::task::yield_now().await;
            }
            panic!("the silent server process {pid} is still running");
        }

        /// A server that announces a changed tool list with every listing is
        /// listed again a bounded number of times and then published, so it
        /// cannot hold session setup (agent servers have no time limit).
        #[tokio::test]
        async fn server_announcing_changes_while_connecting_is_published() {
            let chatty = sh(
                "chatty",
                r#"while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{"listChanged":true}},"serverInfo":{"name":"chatty","version":"1"}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}\n'
      sleep 0.05
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"chat","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
  esac
done"#,
            );
            let tool_state = McpToolState::empty();
            let clients = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                start(&[chatty], &ctx(&[]), tool_state.clone(), sink().await),
            )
            .await
            .expect("setup finishes although the server keeps announcing changes")
            .unwrap();
            assert_eq!(clients.keys().collect::<Vec<_>>(), vec!["chatty"]);
            assert!(tool_state.load().tools.contains_key("chat"));
        }

        /// Covers mcp-server-connection / Kinds of skipped servers.
        #[tokio::test]
        async fn kinds_of_skipped_servers() {
            let backend = Arc::new(MemoryBackend::default());
            let linear = McpServerConfig::http("linear", "http://127.0.0.1:1/linear")
                .with_auth(McpAuth::oauth(["read"]));
            let jira_url = "http://127.0.0.1:1/jira";
            seed_for(&backend, "jira", jira_url, creds("good-token")).await;
            let jira = McpServerConfig::http("jira", jira_url).with_auth(McpAuth::oauth(["read"]));
            let ctx = McpConnectContext::from_config(&[linear.clone(), jira.clone()])
                .with_secret_backend(backend)
                .with_client_servers(["broken".to_string()].into());
            let tool_state = McpToolState::empty();
            start(
                &[linear, jira, sh("broken", "exit 1")],
                &ctx,
                tool_state.clone(),
                sink().await,
            )
            .await
            .expect("all three are skipped, the session starts");

            let kinds: Vec<_> = tool_state
                .skipped_servers()
                .into_iter()
                .map(|s| (s.server_name, serde_json::to_value(s.kind).unwrap()))
                .collect();
            assert_eq!(
                kinds,
                [
                    ("linear".to_string(), "auth_required".into()),
                    ("jira".to_string(), "auth_unavailable".into()),
                    ("broken".to_string(), "connect_failed".into()),
                ]
            );
        }

        /// Covers mcp-server-connection / Failing stdio server with a secret
        /// environment value.
        #[tokio::test]
        async fn failing_stdio_server_with_a_secret_environment_value() {
            capture_logs();
            // The server rejects `initialize` with an error naming its key,
            // which ends up in the failure text; it is only free of the
            // value because the text was scrubbed.
            let api = sh(
                "api",
                r#"read line; id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/'); printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"invalid key %s"}}\n' "$id" "$API_KEY"; exit 1"#,
            )
                .with_env([("API_KEY".to_string(), "secret123".to_string())].into());
            let sink = sink().await;
            let mut events = sink.fanout().subscribe();
            let tool_state = McpToolState::empty();
            start(&[api], &ctx(&["api"]), tool_state.clone(), sink)
                .await
                .unwrap();
            let skipped = tool_state.skipped_servers();
            assert_eq!(skipped.len(), 1, "{skipped:?}");
            assert_logged("'api' skipped");
            let (_, event_error) = skip_event(&mut events, "api").await;
            for text in [skipped[0].error.clone(), event_error]
                .into_iter()
                .flatten()
                .chain(LOGGED.lock().iter().cloned())
            {
                assert!(!text.contains("secret123"), "{text}");
            }
        }

        /// Covers mcp-server-connection / Failing HTTP server with a key in
        /// the URL.
        #[tokio::test]
        async fn failing_http_server_with_a_key_in_the_url() {
            capture_logs();
            let docs = McpServerConfig::http("docs", "http://127.0.0.1:1/mcp?key=abc123");
            let sink = sink().await;
            let mut events = sink.fanout().subscribe();
            let tool_state = McpToolState::empty();
            start(&[docs], &ctx(&["docs"]), tool_state.clone(), sink)
                .await
                .unwrap();
            let skipped = tool_state.skipped_servers();
            assert_eq!(skipped.len(), 1, "{skipped:?}");
            let text = skipped[0].error.clone().unwrap();
            assert!(
                text.contains("127.0.0.1"),
                "the error is still useful: {text}"
            );
            assert_logged("'docs' skipped");
            let (_, event_error) = skip_event(&mut events, "docs").await;
            for text in [Some(text), event_error]
                .into_iter()
                .flatten()
                .chain(LOGGED.lock().iter().cloned())
            {
                assert!(!text.contains("abc123"), "{text}");
            }
        }
    }

    #[test]
    fn unsupported_platform_error_names_the_server() {
        assert_eq!(
            unix_socket_unsupported("sock"),
            "Unix sockets are unsupported for MCP server sock on this platform"
        );
    }

    /// Minimal HTTP/1.1 MCP endpoint on a Unix socket; records request headers.
    #[cfg(unix)]
    #[expect(
        clippy::excessive_nesting,
        reason = "baseline debt; split, do not copy"
    )]
    async fn serve_unix_mcp(
        listener: tokio::net::UnixListener,
        seen: Arc<parking_lot::Mutex<Vec<(String, String)>>>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let head_end = loop {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let mut len = 0usize;
                for line in head.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_string());
                        if k == "content-length" {
                            len = v.parse().unwrap_or(0);
                        }
                        seen.lock().push((k, v));
                    }
                }
                while buf.len() < head_end + len {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let body: serde_json::Value =
                    serde_json::from_slice(&buf[head_end..]).unwrap_or_default();
                let (status, payload) = match body.get("method").and_then(|m| m.as_str()) {
                    Some("initialize") => (
                        "200 OK",
                        serde_json::json!({"jsonrpc": "2.0", "id": body["id"], "result": {
                            "protocolVersion": "2024-11-05", "capabilities": {"tools": {}},
                            "serverInfo": {"name": "unix-test", "version": "1"}}}),
                    ),
                    Some("tools/list") => (
                        "200 OK",
                        serde_json::json!({"jsonrpc": "2.0", "id": body["id"],
                            "result": {"tools": [{"name": "ping", "inputSchema": {"type": "object"}}]}}),
                    ),
                    Some(m) if m.starts_with("notifications/") => {
                        ("202 Accepted", serde_json::Value::Null)
                    }
                    _ => (
                        "200 OK",
                        serde_json::json!({"jsonrpc": "2.0", "id": body["id"], "result": {}}),
                    ),
                };
                let text = if payload.is_null() {
                    String::new()
                } else {
                    payload.to_string()
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\nmcp-session-id: s\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn http_server_connects_over_unix_socket_with_host_and_headers() {
        use crate::config::McpServerConfig;
        use crate::session::backend::StorageBackend;
        let dir = tempfile::TempDir::new().unwrap();
        let socket = dir.path().join("mcp.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let server = tokio::spawn(serve_unix_mcp(listener, seen.clone()));

        let storage = crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .unwrap();
        let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
            storage.event_journal(),
            Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
        ));
        let config = McpServerConfig::http("sock", "http://mcp.internal/mcp")
            .with_socket_path(&socket)
            .with_headers([("X-Test".to_string(), "v1".to_string())].into());
        let tool_state = McpToolState::empty();
        let _clients = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            build_mcp_state(
                &[config.to_acp()],
                &McpConnectContext::default(),
                Default::default(),
                sink,
                "s1".into(),
                &crate::agent::mcp::agent_implementation(),
                tool_state.clone(),
                None,
            ),
        )
        .await
        .expect("no hang")
        .expect("connects over the socket");
        server.abort();

        assert!(
            tool_state.load().tools.contains_key("ping"),
            "tools listed over the socket"
        );
        let seen = seen.lock();
        assert!(
            seen.contains(&("host".into(), "mcp.internal".into())),
            "{seen:?}"
        );
        assert!(seen.contains(&("x-test".into(), "v1".into())), "{seen:?}");
    }
}

/// [`build_mcp_state`] for the tests of `querymt-agent-providers`, which connect the OAuth
/// servers of `config_servers` with `backend` as the credential store; the context type
/// stays crate-private. Forwarding only; fixed value: `pending_elicitations` is
/// `Default::default()` (an empty map).
#[cfg(any(test, feature = "test-support"))]
#[expect(
    clippy::too_many_arguments,
    reason = "baseline debt; use a parameter struct"
)]
// Reason: a test-support wrapper after the test module, so the kernel check counts no line of it (DEV-140).
#[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
#[allow(
    clippy::items_after_test_module,
    reason = "test-support item after the test mod"
)]
pub async fn build_mcp_state_for_tests(
    servers: &[McpServer],
    config_servers: &[crate::config::McpServerConfig],
    backend: Arc<dyn crate::mcp_auth::SecretBackend>,
    event_sink: Arc<querymt_agent_services::event_sink::EventSink>,
    session_id: String,
    client_impl: &Implementation,
    tool_state: Arc<McpToolState>,
    cwd: Option<&std::path::Path>,
) -> Result<HashMap<String, McpConnection>, Error> {
    let ctx = McpConnectContext::from_config(config_servers).with_secret_backend(backend);
    build_mcp_state(
        servers,
        &ctx,
        Default::default(),
        event_sink,
        session_id,
        client_impl,
        tool_state,
        cwd,
    )
    .await
}
