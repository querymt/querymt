use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCode {
    Ok,
    Usage,
    Connection,
    Rpc,
    Timeout,
}

impl ExitCode {
    pub fn as_i32(self) -> i32 {
        match self {
            Self::Ok => 0,
            Self::Usage => 1,
            Self::Connection => 2,
            Self::Rpc => 3,
            Self::Timeout => 4,
        }
    }
}

#[derive(Debug)]
#[non_exhaustive]
pub enum CliError {
    Usage(String),
    Connection(String),
    Rpc(String),
    Timeout(String),
    /// The peer answered with a JSON-RPC error object.
    RpcResponse {
        message: String,
        error: serde_json::Value,
    },
    /// The agent lacks something the command needs (`-32601`, a missing capability or a failed gate).
    Unsupported {
        message: String,
        error: Option<serde_json::Value>,
    },
    /// A spawned agent process ended before it answered.
    AgentExited {
        message: String,
        exit: serde_json::Value,
    },
    /// A response did not have the expected shape.
    Decode(String),
    /// The reader of stdout has gone.
    OutputClosed,
    /// An operation failed after acquiring identifiers needed for safe recovery.
    Recovery {
        source: Box<CliError>,
        context: serde_json::Value,
    },
}

impl CliError {
    /// Attach recovery data without changing the error's message or exit code.
    pub fn with_recovery(self, mut context: serde_json::Value) -> Self {
        match self {
            Self::Recovery {
                source,
                context: known,
            } => {
                if let (Some(context), Some(known)) = (context.as_object_mut(), known.as_object()) {
                    context.extend(known.clone());
                }
                Self::Recovery { source, context }
            }
            source => Self::Recovery {
                source: Box::new(source),
                context,
            },
        }
    }

    /// Identifiers and delivery state available after a partial operation.
    pub fn recovery(&self) -> Option<&serde_json::Value> {
        match self {
            Self::Recovery { context, .. } => Some(context),
            _ => None,
        }
    }

    /// A capability the agent lacks, found without sending anything.
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::Unsupported {
            message: message.into(),
            error: None,
        }
    }

    /// Append a hint to an `Unsupported` error's message (looking through recovery data).
    pub fn with_hint(self, hint: &str) -> Self {
        match self {
            Self::Unsupported { message, error } => Self::Unsupported {
                message: format!("{message}; {hint}"),
                error,
            },
            Self::Recovery { source, context } => Self::Recovery {
                source: Box::new(source.with_hint(hint)),
                context,
            },
            other => other,
        }
    }

    pub fn rpc(error: impl ToString) -> Self {
        Self::Rpc(error.to_string())
    }

    /// Classify a failed write to stdout: a closed reader stops the command (exit 4).
    pub fn from_output(error: anyhow::Error) -> Self {
        if crate::output::is_closed(&error) {
            Self::OutputClosed
        } else {
            Self::rpc(format!("{error:#}"))
        }
    }

    /// Classify notification write failures without changing non-timeout RPC errors.
    pub fn from_notification(error: anyhow::Error) -> Self {
        if error.is::<tokio::time::error::Elapsed>() {
            Self::Timeout(error.to_string())
        } else {
            Self::rpc(error)
        }
    }

    pub fn from_request(error: anyhow::Error) -> Self {
        // A client-side failure (bad `--meta`, unknown auth method) travels as a `CliError`.
        let error = match error.downcast::<CliError>() {
            Ok(error) => return error,
            Err(error) => error,
        };
        let message = format!("{error:#}");
        if let Some(rpc_error) = crate::rpc::peer_error(&error) {
            return if rpc_error.get("code").and_then(serde_json::Value::as_i64) == Some(-32601) {
                Self::Unsupported {
                    message,
                    error: Some(rpc_error),
                }
            } else {
                Self::RpcResponse {
                    message,
                    error: rpc_error,
                }
            };
        }
        if crate::output::is_closed(&error) {
            return Self::OutputClosed;
        }
        match error.downcast_ref::<crate::rpc::RpcError>() {
            // Peer errors in either representation were classified by `peer_error` above.
            Some(crate::rpc::RpcError::Response { .. }) => Self::Rpc(message),
            Some(crate::rpc::RpcError::Timeout { .. }) => Self::Timeout(message),
            Some(crate::rpc::RpcError::Transport(_)) => Self::Connection(message),
            Some(crate::rpc::RpcError::AgentExited {
                status,
                signal,
                stderr_tail,
            }) => Self::AgentExited {
                exit: serde_json::json!({
                    "status": status, "signal": signal, "stderrTail": stderr_tail,
                }),
                message,
            },
            Some(crate::rpc::RpcError::Decode { .. }) => Self::Decode(message),
            // Errors from outside the RPC layer (TLS setup, connecting) keep a text fallback.
            None if error.is::<tokio::time::error::Elapsed>() || message.contains("timed out") => {
                Self::Timeout(message)
            }
            None if message.contains("connect ")
                || message.contains("Connection refused")
                || message.contains("Network is unreachable")
                || message.contains("Name or service not known")
                || message.contains("WebSocket") =>
            {
                Self::Connection(message)
            }
            None => Self::Rpc(message),
        }
    }

    /// The JSON-RPC error object behind this failure, looking through recovery data.
    pub fn rpc_error(&self) -> Option<&serde_json::Value> {
        match self {
            Self::RpcResponse { error, .. } => Some(error),
            Self::Unsupported { error, .. } => error.as_ref(),
            Self::Recovery { source, .. } => source.rpc_error(),
            _ => None,
        }
    }

    /// The agent exit details, looking through recovery data.
    pub fn agent_exit(&self) -> Option<&serde_json::Value> {
        match self {
            Self::AgentExited { exit, .. } => Some(exit),
            Self::Recovery { source, .. } => source.agent_exit(),
            _ => None,
        }
    }

    /// The `kind` string of the CLI contract.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Usage(_) => "usage",
            Self::Connection(_) => "connection",
            Self::AgentExited { .. } => "agent_exited",
            Self::Rpc(_) | Self::RpcResponse { .. } => "rpc",
            Self::Unsupported { .. } => "unsupported",
            Self::Decode(_) => "decode",
            Self::Timeout(_) => "timeout",
            Self::OutputClosed => "output_closed",
            Self::Recovery { source, .. } => source.kind(),
        }
    }

    /// A connection failure with the `qmtcode --acp-ws` hint, for callers (qmcp) whose address
    /// is always a QueryMT WebSocket server.
    pub fn connection_with_cause(endpoint: &str, error: impl std::fmt::Display) -> Self {
        Self::connection_failed(endpoint, true, error)
    }

    /// A connection failure. The `qmtcode --acp-ws` hint is added only when `querymt_hint` is
    /// set, which qmacp does for the default shorthand address alone.
    pub fn connection_failed(
        endpoint: &str,
        querymt_hint: bool,
        error: impl std::fmt::Display,
    ) -> Self {
        let message = error.to_string();
        let hint = if message.contains("Connection refused") && !querymt_hint {
            ""
        } else if message.contains("Connection refused") {
            "; is qmtcode --acp-ws running? loopback is 127.0.0.1, not 172.0.0.1"
        } else if message.contains("timed out") {
            "; connection timed out"
        } else {
            ""
        };
        Self::Connection(format!("connect {endpoint}: {message}{hint}"))
    }

    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Usage(_) => ExitCode::Usage,
            Self::Connection(_) | Self::AgentExited { .. } => ExitCode::Connection,
            Self::Rpc(_)
            | Self::RpcResponse { .. }
            | Self::Unsupported { .. }
            | Self::Decode(_) => ExitCode::Rpc,
            Self::Timeout(_) | Self::OutputClosed => ExitCode::Timeout,
            Self::Recovery { source, .. } => source.exit_code(),
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message)
            | Self::Connection(message)
            | Self::Rpc(message)
            | Self::Timeout(message)
            | Self::Decode(message)
            | Self::RpcResponse { message, .. }
            | Self::Unsupported { message, .. }
            | Self::AgentExited { message, .. } => f.write_str(message),
            Self::OutputClosed => f.write_str("stdout was closed by the reader"),
            Self::Recovery { source, .. } => source.fmt(f),
        }
    }
}

impl std::error::Error for CliError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Recovery { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_preserves_known_delivery_state_ids_and_exit_code() {
        let error = CliError::Timeout("wait timed out".into())
            .with_recovery(serde_json::json!({
                "clientInputId": "input-1", "deliveryState": "accepted", "stage": "observe",
            }))
            .with_recovery(serde_json::json!({
                "sessionId": "session-1", "deliveryState": "not_submitted", "stage": "configure",
            }));
        assert_eq!(error.exit_code(), ExitCode::Timeout);
        assert_eq!(error.to_string(), "wait timed out");
        let recovery = error.recovery().unwrap();
        assert_eq!(recovery["sessionId"], "session-1");
        assert_eq!(recovery["clientInputId"], "input-1");
        assert_eq!(recovery["deliveryState"], "accepted");
        assert_eq!(recovery["stage"], "observe");
    }

    #[test]
    fn structured_peer_errors_keep_their_kind_and_error_object() {
        let unsupported =
            CliError::from_request(anyhow::Error::new(crate::rpc::RpcError::Response {
                code: -32601,
                message: "method not found".into(),
                data: None,
            }));
        assert_eq!(unsupported.kind(), "unsupported");
        assert_eq!(unsupported.rpc_error().unwrap()["code"], -32601);
        let failed = CliError::from_request(anyhow::Error::new(crate::rpc::RpcError::Response {
            code: -32000,
            message: "request timed out upstream".into(),
            data: None,
        }));
        assert_eq!(failed.kind(), "rpc");
        assert_eq!(failed.exit_code(), ExitCode::Rpc);
        assert_eq!(failed.rpc_error().unwrap()["code"], -32000);
    }

    #[test]
    fn notification_errors_preserve_existing_rpc_classification() {
        for message in [
            "WebSocket writer is closed",
            "WebSocket writer stopped before flushing notification",
            "WebSocket write failed: connection reset",
            "WebSocket write failed: operation timed out",
            "remote service reported a timeout",
        ] {
            let error = CliError::from_notification(anyhow::anyhow!(message));
            assert!(matches!(error, CliError::Rpc(_)));
            assert_eq!(error.exit_code().as_i32(), 3);
            assert_eq!(error.to_string(), message);
        }
    }
}
