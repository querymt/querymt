//! The JSON-RPC peer ([`Peer`]) and the typed failures of one request.
//!
//! [`RpcError`] is what the client puts inside the `anyhow::Error` it returns, so callers classify
//! a failure by type (`downcast_ref`), never by message text.

mod peer;

pub use peer::{
    Answer, Answered, DEFAULT_REQUEST_TIMEOUT, Diagnostics, Direction, InboundHandler, Outgoing,
    Peer, PeerConfig, RejectAll, Responder, Trace, apply_meta, error_reply,
};

use std::fmt;
use std::time::Duration;

use serde_json::Value;

/// A JSON-RPC error returned by the peer, distinct from a lost connection.
///
/// This is the downcast type for peer errors: [`RpcError::Response`] is its structured form.
#[derive(Debug, Clone)]
pub struct RpcResponseError(pub(crate) Value);

impl RpcResponseError {
    /// The JSON-RPC `error` object exactly as the peer sent it.
    pub fn error(&self) -> &Value {
        &self.0
    }

    /// The JSON-RPC error code, when the peer sent an integer one.
    pub fn code(&self) -> Option<i64> {
        self.0.get("code").and_then(Value::as_i64)
    }

    /// Structured JSON-RPC error data supplied by the server.
    pub fn data(&self) -> Option<&Value> {
        self.0.get("data")
    }

    /// Whether the peer answered "method not found".
    pub fn is_method_not_found(&self) -> bool {
        self.code() == Some(-32601)
    }

    /// Whether the protocol error establishes that the request was rejected.
    pub fn is_rejection(&self) -> bool {
        matches!(self.code(), Some(-32700 | -32600 | -32601 | -32602))
    }

    /// The same failure as an [`RpcError::Response`].
    pub fn to_rpc_error(&self) -> RpcError {
        RpcError::Response {
            code: self.code().unwrap_or_default(),
            message: self
                .0
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            data: self.data().cloned(),
        }
    }
}

impl fmt::Display for RpcResponseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for RpcResponseError {}

/// Why one request did not produce a result.
#[derive(Debug, Clone)]
pub enum RpcError {
    /// The peer answered with a JSON-RPC error.
    Response {
        code: i64,
        message: String,
        data: Option<Value>,
    },
    /// The connection failed or closed before the request was answered.
    Transport(String),
    /// A spawned agent process ended before the request was answered.
    AgentExited {
        status: Option<i32>,
        signal: Option<i32>,
        stderr_tail: String,
    },
    /// The request was not answered within its deadline.
    Timeout { method: String, after: Duration },
    /// The result did not have the shape the typed request expects.
    Decode { method: String, source: String },
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Response { code, message, .. } => write!(f, "JSON-RPC error {code}: {message}"),
            Self::Transport(message) => f.write_str(message),
            Self::AgentExited {
                status,
                signal,
                stderr_tail,
            } => {
                f.write_str("agent process exited")?;
                if let Some(status) = status {
                    write!(f, " with status {status}")?;
                }
                if let Some(signal) = signal {
                    write!(f, " on signal {signal}")?;
                }
                if !stderr_tail.is_empty() {
                    write!(f, ": {stderr_tail}")?;
                }
                Ok(())
            }
            Self::Timeout { method, after } => {
                write!(f, "request {method} timed out after {}s", after.as_secs())
            }
            Self::Decode { method, source } => {
                write!(f, "invalid {method} response: {source}")
            }
        }
    }
}

impl std::error::Error for RpcError {}

/// The JSON-RPC error object a peer answered with, whichever representation carries it.
///
/// The client returns peer errors as [`RpcResponseError`] (the object verbatim); an
/// [`RpcError::Response`] is rebuilt into the same `{code, message, data}` shape.
pub fn peer_error(error: &anyhow::Error) -> Option<Value> {
    if let Some(response) = error.downcast_ref::<RpcResponseError>() {
        return Some(response.error().clone());
    }
    match error.downcast_ref::<RpcError>() {
        Some(RpcError::Response {
            code,
            message,
            data,
        }) => {
            let mut value = serde_json::json!({ "code": code, "message": message });
            if let Some(data) = data {
                value["data"] = data.clone();
            }
            Some(value)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn peer_error_reads_both_representations() {
        let raw = json!({"code": -32601, "message": "nope", "extra": 1});
        let wrapped = anyhow::Error::new(RpcResponseError(raw.clone()));
        assert_eq!(peer_error(&wrapped), Some(raw));
        let structured = anyhow::Error::new(RpcError::Response {
            code: -32000,
            message: "busy".into(),
            data: Some(json!({"retry": true})),
        });
        assert_eq!(
            peer_error(&structured),
            Some(json!({"code": -32000, "message": "busy", "data": {"retry": true}}))
        );
        let transport = anyhow::Error::new(RpcError::Transport("closed".into()));
        assert_eq!(peer_error(&transport), None);
    }
}
