//! Settings of one [`crate::client::AcpClient`] connection.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};

use crate::policy::PermissionPolicy;
use crate::rpc::{DEFAULT_REQUEST_TIMEOUT, Diagnostics, Responder, Trace};

/// Default bound on a WebSocket connect.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Cap on assistant text captured for a channel consumer.
pub const CHANNEL_TEXT_LIMIT: usize = 1024 * 1024;

/// Where compact events go.
#[derive(Clone, Debug, Default)]
pub enum Events {
    /// Not written anywhere (the CLI without `--stream`).
    #[default]
    Quiet,
    /// One JSON line per event on stdout (the CLI with streaming).
    Stdout,
    /// A bounded channel the caller must drain; assistant text is capped at
    /// [`CHANNEL_TEXT_LIMIT`].
    Channel(mpsc::Sender<Value>),
}

/// Plain settings with the defaults the legacy constructors use.
///
/// `meta`, `protocol_version`, `client_capabilities`, `advertise`, `client_info`,
/// `authenticate`, `trace` and `extension_events` are carried here and applied by the later
/// tasks that own them (5.3, 5.4, 6.2 and 6.3).
#[derive(Clone)]
pub struct ClientOptions {
    /// Wait for one request, and for a notification to be flushed.
    pub request_timeout: Duration,
    /// Bound on a WebSocket connect.
    pub connect_timeout: Duration,
    pub permission: PermissionPolicy,
    pub events: Events,
    pub protocol_version: u16,
    pub meta: Option<Map<String, Value>>,
    pub client_capabilities: Option<Value>,
    pub advertise: Map<String, Value>,
    /// Client name and version for `initialize`.
    pub client_info: Option<(String, String)>,
    pub authenticate: Option<String>,
    pub responders: Vec<Arc<dyn Responder>>,
    pub trace: Option<Arc<dyn Trace>>,
    /// Where qmacp's own diagnostics go (`inbound error`, non-JSON lines, the unhandled-request
    /// note). The CLI maps `--quiet` to `Discard` (D7); a spawned agent's stderr is separate.
    pub diagnostics: Diagnostics,
    pub extension_events: bool,
    /// Extra WebSocket handshake headers (`-H`). Values are never formatted.
    pub headers: Vec<(HeaderName, HeaderValue)>,
    /// Extra DER root certificates for `wss://` (`--cacert`).
    pub extra_roots: Vec<Vec<u8>>,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            permission: PermissionPolicy::default(),
            events: Events::default(),
            protocol_version: 1,
            meta: None,
            client_capabilities: None,
            advertise: Map::new(),
            client_info: None,
            authenticate: None,
            responders: Vec::new(),
            trace: None,
            diagnostics: Diagnostics::Stderr,
            extension_events: false,
            headers: Vec::new(),
            extra_roots: Vec::new(),
        }
    }
}

impl ClientOptions {
    pub fn request_timeout(mut self, value: Duration) -> Self {
        self.request_timeout = value;
        self
    }

    pub fn connect_timeout(mut self, value: Duration) -> Self {
        self.connect_timeout = value;
        self
    }

    pub fn permission(mut self, value: PermissionPolicy) -> Self {
        self.permission = value;
        self
    }

    pub fn events(mut self, value: Events) -> Self {
        self.events = value;
        self
    }

    pub fn diagnostics(mut self, value: Diagnostics) -> Self {
        self.diagnostics = value;
        self
    }

    pub fn extension_events(mut self, value: bool) -> Self {
        self.extension_events = value;
        self
    }

    pub fn headers(mut self, value: Vec<(HeaderName, HeaderValue)>) -> Self {
        self.headers = value;
        self
    }

    pub fn extra_roots(mut self, value: Vec<Vec<u8>>) -> Self {
        self.extra_roots = value;
        self
    }

    pub fn responder(mut self, value: Arc<dyn Responder>) -> Self {
        self.responders.push(value);
        self
    }

    pub fn trace(mut self, value: Arc<dyn Trace>) -> Self {
        self.trace = Some(value);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_client_options_match_the_legacy_constructors() {
        let options = ClientOptions::default();
        assert_eq!(options.request_timeout, Duration::from_secs(30));
        assert_eq!(options.connect_timeout, Duration::from_secs(10));
        assert_eq!(options.protocol_version, 1);
        assert!(options.meta.is_none());
        assert!(options.responders.is_empty());
        assert_eq!(options.diagnostics, Diagnostics::Stderr);
        assert!(!options.extension_events);
        assert!(options.trace.is_none());
        assert!(matches!(options.events, Events::Quiet));
        assert!(matches!(options.permission, PermissionPolicy::AllowOnce));
    }
}
