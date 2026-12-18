use super::super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Endpoint {
    /// Local process speaking ACP over stdio (native only).
    Process { command: String },
    /// `host:port` of an ACP WebSocket server (`/acp/ws`).
    WebSocket { address: String, secure: bool },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentConfig {
    pub id: String,
    pub name: String,
    pub endpoint: Endpoint,
    pub auto_start: bool,
    /// The server that serves this web UI. It cannot be edited or deleted.
    #[serde(default)]
    pub host_managed: bool,
}

impl AgentConfig {
    pub fn is_websocket(&self) -> bool {
        matches!(self.endpoint, Endpoint::WebSocket { .. })
    }

    pub fn endpoint_label(&self) -> String {
        match &self.endpoint {
            Endpoint::Process { command } => command.clone(),
            Endpoint::WebSocket {
                address,
                secure: true,
            } => format!("wss://{address}"),
            Endpoint::WebSocket { address, .. } => address.clone(),
        }
    }

    pub fn transport_label(&self) -> &'static str {
        if self.is_websocket() {
            "WebSocket endpoint"
        } else {
            "Local process"
        }
    }

    /// What to connect to. `telemetry`: whether a local agent process may
    /// report to QueryMT (it is started with `QMT_NO_TELEMETRY=1` when not).
    pub(crate) fn target(&self, telemetry: bool) -> Target {
        match &self.endpoint {
            Endpoint::Process { command } => Target::Command {
                command_line: command.clone(),
                telemetry,
            },
            Endpoint::WebSocket { address, secure } => Target::WebSocket(format!(
                "{}://{address}/acp/ws",
                if *secure { "wss" } else { "ws" }
            )),
        }
    }
}

/// Port of `normalizeAcpWebSocketEndpoint`: accepts `host:port`, `ws://host:port`,
/// `wss://host:port/acp/ws`, … and returns `(host:port, secure)`.
pub fn normalize_address(input: &str) -> Result<(String, bool), String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Enter a server address as host:port.".into());
    }
    let (rest, secure) = if let Some(rest) = trimmed.strip_prefix("wss://") {
        (rest, true)
    } else if let Some(rest) = trimmed.strip_prefix("ws://") {
        (rest, false)
    } else if trimmed.contains("://") {
        return Err("Enter a server address as host:port.".into());
    } else {
        (trimmed, false)
    };
    if rest.contains('@') {
        return Err("Server addresses must not contain credentials.".into());
    }
    if rest.contains('?') || rest.contains('#') {
        return Err("Server addresses must not contain query parameters or fragments.".into());
    }
    let (host, path) = match rest.find('/') {
        Some(ix) => (&rest[..ix], &rest[ix..]),
        None => (rest, ""),
    };
    if !matches!(path, "" | "/" | "/ws" | "/acp/ws") {
        return Err("Enter only the server host and port.".into());
    }
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err("Enter a server address as host:port.".into());
    }
    Ok((host.to_string(), secure))
}

/// Whether two endpoints mean the same agent. A local command line is
/// compared without the mesh argument the app adds itself
/// ([`mesh_toggle`]), so turning mesh on never seeds a second local agent.
pub(in super::super) fn same_endpoint(a: &Endpoint, b: &Endpoint) -> bool {
    #[cfg(not(target_family = "wasm"))]
    if let (Endpoint::Process { command: a }, Endpoint::Process { command: b }) = (a, b) {
        return crate::local_agent::with_mesh(a, false) == crate::local_agent::with_mesh(b, false);
    }
    a == b
}
