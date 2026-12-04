//! Frame transports under [`crate::rpc::Peer`].
//!
//! A transport moves JSON-RPC text frames. It is object-safe, so the CLI can choose one at
//! runtime: [`websocket`] today; the stdio and listener transports of the later groups use the
//! same pair of traits.

pub mod stdio;
pub mod stdio_child;
pub mod websocket;

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::rpc::RpcError;

/// One item read from a transport.
#[derive(Debug)]
pub enum Inbound {
    /// A text frame that parsed as JSON, with the text as received (`pipe` and `proxy` forward
    /// it when it is one line).
    Frame { value: Value, text: String },
    /// A text frame that did not parse. Callers report it; it never ends the connection.
    Raw { text: String, error: String },
}

impl Inbound {
    /// Parse one received text frame.
    pub fn parse(text: &str) -> Self {
        match serde_json::from_str(text) {
            Ok(value) => Self::Frame {
                value,
                text: text.to_owned(),
            },
            Err(error) => Self::Raw {
                text: text.to_owned(),
                error: error.to_string(),
            },
        }
    }
}

/// The write half of a transport. `send` resolves once the frame is written (flushed).
pub trait FrameSink: Send {
    /// Write one frame. The error text is shown to the user as is.
    fn send(&mut self, text: String) -> BoxFuture<'_, Result<(), String>>;
}

/// The read half of a transport.
pub trait FrameStream: Send {
    /// The next item: `Ok(None)` is a clean close, `Err` a failed end: a read error, or the
    /// exit of a spawned agent ([`RpcError::AgentExited`]).
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Inbound>, RpcError>>;
}

/// A connected transport, ready to be split between a reader and a writer task.
pub struct Transport {
    /// Names the transport in error messages, for example `"WebSocket"`.
    pub name: &'static str,
    pub sink: Box<dyn FrameSink>,
    pub stream: Box<dyn FrameStream>,
}
