//! The MCP servers of one session and where they came from (design D2).

use crate::acp::protocol::McpServer;
use crate::agent::mcp::get_mcp_server_name;
use parking_lot::Mutex;
use rmcp::{RoleClient, service::RunningService};
use std::collections::{HashMap, HashSet};

/// A live connection to one MCP server.
pub type McpConnection = RunningService<RoleClient, crate::elicitation::McpClientHandler>;

/// The servers a session uses: `base` (agent configuration, `.agents/mcp.json`
/// and runtime attachments), `client` (the `mcpServers` of the request, as
/// received) and the live connections by server name.
///
/// The lock is a plain mutex and is never held across `.await`: callers take
/// what they need out of it (`take_connection`, `effective`, ...) and work on
/// it afterwards.
///
/// The client list holds environment and header values. It lives in memory
/// only and is never persisted, logged or put in an event.
#[derive(Default)]
pub struct McpServerSet {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    base: Vec<McpServer>,
    client: Vec<McpServer>,
    connections: HashMap<String, McpConnection>,
}

impl McpServerSet {
    /// A set holding `connections` and no recorded sources.
    pub fn new(connections: HashMap<String, McpConnection>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                connections,
                ..Inner::default()
            }),
        }
    }

    /// Record where the servers came from.
    pub fn set_sources(&self, base: Vec<McpServer>, client: Vec<McpServer>) {
        let mut inner = self.inner.lock();
        inner.base = base;
        inner.client = client;
    }

    /// The servers that do not come from the client.
    pub fn base(&self) -> Vec<McpServer> {
        self.inner.lock().base.clone()
    }

    /// The client-supplied servers, as received.
    pub fn client(&self) -> Vec<McpServer> {
        self.inner.lock().client.clone()
    }

    /// Replace the client-supplied servers.
    pub fn set_client(&self, client: Vec<McpServer>) {
        self.inner.lock().client = client;
    }

    /// The names of the client-supplied servers.
    pub fn client_names(&self) -> HashSet<String> {
        client_names(&self.inner.lock().client)
    }

    /// The session's server list: `base` with `client` applied
    /// ([`effective_servers`]).
    pub fn effective(&self) -> Vec<McpServer> {
        let inner = self.inner.lock();
        effective_servers(&inner.base, &inner.client)
    }

    /// Names of the servers with a live connection entry (closed or not).
    pub fn connection_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.inner.lock().connections.keys().cloned().collect();
        names.sort();
        names
    }

    /// Whether the connection of `server` ended; `None` without a connection.
    ///
    /// `RunningService::is_closed` only reports a cancelled or closed
    /// service: rmcp does not cancel it when the transport ends (a stdio
    /// child that exited), so the peer's transport is asked as well.
    pub fn is_closed(&self, server: &str) -> Option<bool> {
        self.inner
            .lock()
            .connections
            .get(server)
            .map(|connection| connection.is_closed() || connection.peer().is_transport_closed())
    }

    /// The peer of `server`'s connection, to observe it from a test.
    #[cfg(test)]
    pub fn peer(&self, server: &str) -> Option<rmcp::service::Peer<RoleClient>> {
        self.inner
            .lock()
            .connections
            .get(server)
            .map(|connection| connection.peer().clone())
    }

    /// Store the connection of `server`, returning the one it replaces (the
    /// caller closes it).
    pub fn insert_connection(
        &self,
        server: String,
        connection: McpConnection,
    ) -> Option<McpConnection> {
        self.inner.lock().connections.insert(server, connection)
    }

    /// Take the connection of `server` out of the set (the caller closes it).
    pub fn take_connection(&self, server: &str) -> Option<McpConnection> {
        self.inner.lock().connections.remove(server)
    }
}

/// Names of `servers`.
pub fn client_names(servers: &[McpServer]) -> HashSet<String> {
    servers
        .iter()
        .map(|server| get_mcp_server_name(server).to_string())
        .collect()
}

/// The session's server list: a client server replaces a base server of the
/// same name in place, else it is appended after the base servers.
pub fn effective_servers(base: &[McpServer], client: &[McpServer]) -> Vec<McpServer> {
    let mut servers = base.to_vec();
    for server in client {
        let name = get_mcp_server_name(server);
        match servers
            .iter()
            .position(|existing| get_mcp_server_name(existing) == name)
        {
            Some(at) => servers[at] = server.clone(),
            None => servers.push(server.clone()),
        }
    }
    servers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::protocol::{McpServerHttp, McpServerStdio};

    fn stdio(name: &str, command: &str) -> McpServer {
        McpServer::Stdio(McpServerStdio::new(name, command))
    }

    fn http(name: &str, url: &str) -> McpServer {
        McpServer::Http(McpServerHttp::new(name, url))
    }

    fn described(servers: &[McpServer]) -> Vec<String> {
        servers
            .iter()
            .map(|s| match s {
                McpServer::Stdio(s) => format!("{}={}", s.name, s.command.display()),
                McpServer::Http(s) => format!("{}={}", s.name, s.url),
                _ => unreachable!(),
            })
            .collect()
    }

    /// Session server order (session-tool-inventory / Tool names are claimed
    /// in a fixed order): agent-provided servers first, then client-supplied
    /// ones in request order. A client server that overrides an
    /// agent-provided one takes its place.
    #[test]
    fn effective_servers_puts_agent_provided_before_client_supplied() {
        let base = [stdio("a", "base-a"), http("b", "http://b"), stdio("c", "c")];
        let client = [
            stdio("new1", "n1"),
            http("b", "http://client-b"),
            stdio("new2", "n2"),
        ];
        assert_eq!(
            described(&effective_servers(&base, &client)),
            ["a=base-a", "b=http://client-b", "c=c", "new1=n1", "new2=n2"]
        );
        assert_eq!(described(&effective_servers(&base, &[])), described(&base));
        assert_eq!(
            described(&effective_servers(&[], &client)),
            described(&client)
        );
    }

    #[test]
    fn set_records_sources_and_derives_the_effective_list() {
        let set = McpServerSet::default();
        set.set_sources(vec![stdio("a", "base")], vec![stdio("a", "client")]);
        assert_eq!(described(&set.effective()), ["a=client"]);
        assert_eq!(described(&set.base()), ["a=base"]);
        assert_eq!(set.client_names(), HashSet::from(["a".to_string()]));
        set.set_client(Vec::new());
        assert_eq!(described(&set.effective()), ["a=base"]);
    }
}
