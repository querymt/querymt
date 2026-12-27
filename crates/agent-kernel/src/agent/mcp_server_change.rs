//! Replacing the client-supplied MCP servers of a running session in place
//! (design D1 and D2).
//!
//! [`server_change_plan`] decides what a `session/resume` has to connect and
//! remove; [`apply_server_change`] does it: every server of the plan is
//! connected first (nothing published), then the whole change is committed to
//! the session's [`McpToolState`](crate::agent::core::McpToolState) in one
//! update, and the replaced and dropped connections are closed afterwards.
//!
//! The caller holds the session's single-flight lock and its execution
//! permit for the whole change (see `AgentRuntime::resume_session_in_runtime`),
//! so nothing else connects or commits servers of the session meanwhile.

use crate::acp::protocol::{Error, McpServer};
use crate::agent::agent_config::KernelContext;
use crate::agent::core::{ScopedServerCommitError, ServerCommit, SessionRuntime, SkippedMcpServer};
use crate::agent::mcp::get_mcp_server_name;
use crate::agent::mcp_server_set::{McpConnection, client_names, effective_servers};
use crate::agent::native_mcp::{NativeMcpScope, discover_catalog, no_native_mcp_route};
use crate::agent::protocol::{ConnectedServer, ServerConnection, connect_server};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// How long a replaced or dropped connection gets to shut down.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// What a resume changes about the servers of a session (design D2).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ServerChangePlan {
    /// Servers to connect, in session order: new ones, ones whose effective
    /// settings changed, and unchanged client-supplied ones that are skipped
    /// or whose connection ended.
    pub connect: Vec<String>,
    /// Servers that leave the session: names no longer in the effective list.
    pub remove: Vec<String>,
}

impl ServerChangePlan {
    /// Nothing to connect or remove: the resume is today's shortcut.
    pub(crate) fn is_empty(&self) -> bool {
        self.connect.is_empty() && self.remove.is_empty()
    }
}

/// Whether two servers have the same settings: compared as
/// `McpServerConfig::from_acp` values, where environment variables and
/// headers are maps (their order does not matter) and arguments are a list
/// (their order does). Servers that do not parse never compare equal.
fn same_settings(a: &McpServer, b: &McpServer) -> bool {
    use crate::config::McpServerConfig;
    if let (McpServer::Acp(a), McpServer::Acp(b)) = (a, b) {
        return a.server_id == b.server_id;
    }
    match (McpServerConfig::from_acp(a), McpServerConfig::from_acp(b)) {
        (Ok(a), Ok(b)) => match (serde_json::to_value(&a), serde_json::to_value(&b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        },
        _ => false,
    }
}

/// Compare the session's effective server list (`current`) with the one a
/// resume asks for (`requested`, `requested_client` naming its client-supplied
/// servers). `needs_retry` tells whether a server is skipped or its
/// connection ended.
pub(crate) fn server_change_plan(
    current: &[McpServer],
    requested: &[McpServer],
    requested_client: &HashSet<String>,
    needs_retry: impl Fn(&str) -> bool,
) -> ServerChangePlan {
    let mut plan = ServerChangePlan::default();
    for server in requested {
        let name = get_mcp_server_name(server);
        let unchanged = current
            .iter()
            .find(|existing| get_mcp_server_name(existing) == name)
            .is_some_and(|existing| same_settings(existing, server));
        if !unchanged || (requested_client.contains(name) && needs_retry(name)) {
            plan.connect.push(name.to_string());
        }
    }
    for server in current {
        let name = get_mcp_server_name(server);
        if !requested
            .iter()
            .any(|server| get_mcp_server_name(server) == name)
        {
            plan.remove.push(name.to_string());
        }
    }
    plan
}

/// The plan for replacing the client-supplied servers of `runtime` with
/// `requested_client`.
pub(crate) fn plan_for_runtime(
    runtime: &SessionRuntime,
    requested_client: &[McpServer],
    scope: Option<&NativeMcpScope>,
) -> ServerChangePlan {
    let current = runtime.mcp_servers.effective();
    let requested = effective_servers(&runtime.mcp_servers.base(), requested_client);
    let skipped: HashSet<String> = runtime
        .mcp_tool_state
        .skipped_servers()
        .into_iter()
        .map(|skipped| skipped.server_name)
        .collect();
    server_change_plan(
        &current,
        &requested,
        &client_names(requested_client),
        |name| {
            if requested_client
                .iter()
                .any(|server| matches!(server, McpServer::Acp(native) if native.name == name))
            {
                !scope.is_some_and(|scope| runtime.mcp_tool_state.has_native_route(name, scope))
            } else {
                skipped.contains(name) || runtime.mcp_servers.is_closed(name) != Some(false)
            }
        },
    )
}

/// The error of a change requested while a turn runs.
pub(crate) fn idle_only_error(session_id: &str) -> Error {
    Error::invalid_request().data(serde_json::json!({
        "message": "MCP servers can only change while the session is idle",
        "sessionId": session_id,
    }))
}

/// The one place where a committed server change is announced to the
/// session's clients: the ephemeral `AgentEventKind::ToolsChanged` (design D7,
/// item 1), which reaches every client of the session as
/// `querymt/session/toolsChanged`.
pub(crate) fn announce_servers_changed(config: &KernelContext, session_id: &str) {
    log::debug!("session={session_id}: MCP servers changed");
    config.emit_event(
        session_id,
        querymt_agent_core::events::AgentEventKind::ToolsChanged,
    );
}

/// Apply `plan` to `runtime`, whose client-supplied servers become
/// `requested_client`.
///
/// 1. Connect every server of the plan with [`connect_server`]; nothing is
///    published. A client-supplied server that fails is skipped; an
///    agent-provided one (an override given up) that fails ends the change
///    with its error, before anything was committed.
/// 2. Commit in one tool-state update: the session order, the dropped
///    servers, the published ones and the skipped ones. A server that
///    announced a changed tool list meanwhile is listed again first.
/// 3. Record the client list and the connections, and announce the change.
/// 4. Close the replaced and dropped connections.
///
/// The caller holds the single-flight lock and the execution permit.
pub(crate) async fn apply_server_change(
    config: &Arc<KernelContext>,
    session_id: &str,
    runtime: &SessionRuntime,
    requested_client: Vec<McpServer>,
    plan: ServerChangePlan,
    scope: Option<&NativeMcpScope>,
) -> Result<(), Error> {
    let requested = effective_servers(&runtime.mcp_servers.base(), &requested_client);
    let native_scope = scope.filter(|_| {
        requested_client
            .iter()
            .any(|s| matches!(s, McpServer::Acp(_)))
    });
    let order: Vec<String> = requested
        .iter()
        .map(|server| get_mcp_server_name(server).to_string())
        .collect();
    let connect_ctx = crate::agent::mcp::McpConnectContext::for_session(config, &requested_client);
    // As at materialization: only managed-checkout sessions run their MCP
    // servers inside the bound workspace.
    let cwd = if runtime.managed_checkout.get() == Some(&true) {
        runtime.cwd.as_deref()
    } else {
        None
    };
    let client_impl = crate::agent::mcp::agent_implementation();

    // 1. Connect.
    let attempts = plan.connect.iter().filter_map(|name| {
        requested
            .iter()
            .find(|server| get_mcp_server_name(server) == name)
    });
    let (native, peer): (Vec<_>, Vec<_>) =
        attempts.partition(|server| matches!(server, McpServer::Acp(_)));
    let stage_native =
        futures_util::future::join_all(native.into_iter().map(|server| async move {
            let McpServer::Acp(native) = server else {
                unreachable!("native partition")
            };
            let scope = native_scope.ok_or_else(no_native_mcp_route)?;
            Ok::<_, Error>((native.name.clone(), discover_catalog(scope, native).await))
        }));
    let stage_peer = futures_util::future::join_all(peer.into_iter().map(|server| {
        connect_server(
            server,
            &connect_ctx,
            config.pending_elicitations(),
            config.event_sink.clone(),
            session_id.to_string(),
            &client_impl,
            runtime.mcp_tool_state.clone(),
            cwd,
        )
    }));
    let (native, results) = tokio::join!(stage_native, stage_peer);
    let mut connected: Vec<ConnectedServer> = Vec::new();
    let mut skipped: Vec<SkippedMcpServer> = Vec::new();
    for result in results {
        // An error leaves the session as it was: what connected so far is
        // dropped, which ends it.
        match result? {
            ServerConnection::Connected(server) => connected.push(*server),
            ServerConnection::Skipped(entry) => skipped.push(entry),
        }
    }

    // 2. Commit. A skipped server also loses what it had: its old settings
    // are no longer requested.
    let mut remove = plan.remove;
    remove.extend(skipped.iter().map(|entry| entry.server_name.clone()));
    let mut staged = Vec::new();
    let mut native_skips = Vec::new();
    for result in native {
        let (name, catalog) = result?;
        match catalog {
            Ok(catalog) => staged.push(catalog),
            Err(_) => native_skips.push(SkippedMcpServer::connect_failed(
                &name,
                "Native MCP catalog could not be loaded",
            )),
        }
        remove.push(name);
    }
    skipped.extend(native_skips.iter().cloned());
    let mut relists: HashMap<String, usize> = HashMap::new();
    let outcome = loop {
        for server in &connected {
            server.give_up_waiting(relists.get(server.name()).copied().unwrap_or(0));
        }
        let commit = ServerCommit {
            order: Some(order.clone()),
            remove: remove.clone(),
            publish: connected
                .iter()
                .map(|server| (server.publication(), Some(server.pending())))
                .collect(),
            skipped: skipped.clone(),
        };
        match runtime
            .mcp_tool_state
            .commit_servers_scoped(commit, &mut staged, native_scope)
        {
            Ok(outcome) => break outcome,
            Err(ScopedServerCommitError::Revoked) => {
                return Err(Error::new(-32002, "Native MCP offering is unavailable"));
            }
            Err(ScopedServerCommitError::Stale(stale)) => {
                for server in connected
                    .iter_mut()
                    .filter(|server| stale.iter().any(|name| name == server.name()))
                {
                    *relists.entry(server.name().to_string()).or_insert(0) += 1;
                    server.relist().await;
                }
            }
        }
    };

    // 3. Record. No `.await` from the commit to here, so nobody sees the new
    // tool set with the old connections.
    let mut replaced: Vec<McpConnection> = Vec::new();
    for name in &remove {
        replaced.extend(runtime.mcp_servers.take_connection(name));
    }
    for server in connected {
        if outcome.superseded.iter().any(|name| name == server.name()) {
            log::warn!(
                "session={session_id}: connection of MCP server '{}' was superseded; dropped",
                server.name()
            );
            continue;
        }
        let name = server.name().to_string();
        replaced.extend(
            runtime
                .mcp_servers
                .insert_connection(name, server.into_connection()),
        );
    }
    runtime.mcp_servers.set_client(requested_client);
    for entry in native_skips {
        config.event_sink.emit_ephemeral(
            session_id,
            querymt_agent_core::events::AgentEventKind::McpServerAuthRequired {
                server_name: entry.server_name,
                provider_id: entry.provider_id,
                error: entry.error,
                kind: entry.kind,
            },
        );
    }
    crate::agent::mcp::warn_unmatched_permissions(
        connect_ctx.permissions(),
        &runtime.mcp_tool_state.load(),
        None,
    );
    announce_servers_changed(config, session_id);

    // 4. Close.
    futures_util::future::join_all(replaced.into_iter().map(|mut connection| async move {
        if let Err(error) = connection.close_with_timeout(CLOSE_TIMEOUT).await {
            log::warn!("closing a replaced MCP connection failed: {error}");
        }
    }))
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::protocol::{EnvVariable, HttpHeader, McpServerHttp, McpServerStdio};

    fn stdio(name: &str, args: &[&str], env: &[(&str, &str)]) -> McpServer {
        McpServer::Stdio(
            McpServerStdio::new(name, "cmd")
                .args(args.iter().map(|a| a.to_string()).collect())
                .env(env.iter().map(|(n, v)| EnvVariable::new(*n, *v)).collect()),
        )
    }

    fn http(name: &str, url: &str, headers: &[(&str, &str)]) -> McpServer {
        McpServer::Http(
            McpServerHttp::new(name, url).headers(
                headers
                    .iter()
                    .map(|(n, v)| HttpHeader::new(*n, *v))
                    .collect(),
            ),
        )
    }

    fn client(servers: &[McpServer]) -> HashSet<String> {
        client_names(servers)
    }

    fn plan(
        current: &[McpServer],
        requested: &[McpServer],
        requested_client: &[McpServer],
        retry: &[&str],
    ) -> ServerChangePlan {
        server_change_plan(current, requested, &client(requested_client), |name| {
            retry.contains(&name)
        })
    }

    fn names(plan: &ServerChangePlan) -> (Vec<&str>, Vec<&str>) {
        (
            plan.connect.iter().map(String::as_str).collect(),
            plan.remove.iter().map(String::as_str).collect(),
        )
    }

    #[test]
    fn server_change_plan_same_list_is_empty() {
        let list = [
            stdio("a", &["-x"], &[("K", "v")]),
            http("b", "http://b", &[("H", "v")]),
        ];
        assert!(plan(&list, &list, &list, &[]).is_empty());
    }

    #[test]
    fn server_change_plan_ignores_the_order_of_servers_env_and_headers() {
        let current = [
            stdio("a", &["-x"], &[("K1", "1"), ("K2", "2")]),
            http("b", "http://b", &[("H1", "1"), ("H2", "2")]),
        ];
        let requested = [
            http("b", "http://b", &[("H2", "2"), ("H1", "1")]),
            stdio("a", &["-x"], &[("K2", "2"), ("K1", "1")]),
        ];
        assert!(plan(&current, &requested, &requested, &[]).is_empty());
    }

    #[test]
    fn server_change_plan_argument_order_matters() {
        let current = [stdio("a", &["one", "two"], &[])];
        let requested = [stdio("a", &["two", "one"], &[])];
        let p = plan(&current, &requested, &requested, &[]);
        assert_eq!(names(&p), (vec!["a"], vec![]));
    }

    #[test]
    fn server_change_plan_changed_header_value_reconnects_that_server_only() {
        let current = [
            http("docs", "http://d", &[("Authorization", "old")]),
            stdio("other", &[], &[]),
        ];
        let requested = [
            http("docs", "http://d", &[("Authorization", "new")]),
            stdio("other", &[], &[]),
        ];
        let p = plan(&current, &requested, &requested, &[]);
        assert_eq!(names(&p), (vec!["docs"], vec![]));
    }

    #[test]
    fn server_change_plan_adds_and_removes_by_name() {
        let current = [stdio("docs", &[], &[]), stdio("search", &[], &[])];
        let requested = [stdio("docs", &[], &[]), stdio("new", &[], &[])];
        let p = plan(&current, &requested, &requested, &[]);
        assert_eq!(names(&p), (vec!["new"], vec!["search"]));
    }

    #[test]
    fn server_change_plan_retries_skipped_and_closed_client_servers_only() {
        let base = stdio("linear", &[], &[]);
        let docs = stdio("docs", &[], &[]);
        let current = [base.clone(), docs.clone()];
        // `docs` is client-supplied and not connected; so is `linear`, but
        // that one comes from the agent and is left alone.
        let p = plan(
            &current,
            &current,
            std::slice::from_ref(&docs),
            &["docs", "linear"],
        );
        assert_eq!(names(&p), (vec!["docs"], vec![]));
        // A connected client server is not touched.
        assert!(plan(&current, &current, std::slice::from_ref(&docs), &[]).is_empty());
    }

    #[test]
    fn server_change_plan_removed_override_connects_the_agent_server_again() {
        let agent_docs = http("docs", "http://agent", &[]);
        let client_docs = http("docs", "http://client", &[]);
        let linear = stdio("linear", &[], &[]);
        // Before: the client's `docs` replaces the agent's in place.
        let current = [client_docs, linear.clone()];
        // After: no client servers, the effective `docs` is the agent's.
        let requested = [agent_docs, linear];
        let p = plan(&current, &requested, &[], &[]);
        assert_eq!(names(&p), (vec!["docs"], vec![]));
    }
}
