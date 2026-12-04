use std::io::{self, Write};

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};

use crate::error::{CliError, ExitCode};

/// A failed write to stdout or stderr, as a typed cause inside the returned `anyhow::Error`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputError {
    /// The reader has gone (`BrokenPipe`).
    Closed,
}

impl std::fmt::Display for OutputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => f.write_str("output closed by the reader"),
        }
    }
}

impl std::error::Error for OutputError {}

/// Where a JSON line goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

fn io_failure(error: io::Error, what: &'static str) -> anyhow::Error {
    if error.kind() == io::ErrorKind::BrokenPipe {
        anyhow::Error::new(OutputError::Closed)
    } else {
        anyhow::Error::new(error).context(what)
    }
}

fn write_text(stream: Stream, text: &str) -> Result<()> {
    fn write_to(mut out: impl Write, text: &str) -> Result<()> {
        out.write_all(text.as_bytes())
            .map_err(|error| io_failure(error, "write JSON"))?;
        out.write_all(b"\n")
            .map_err(|error| io_failure(error, "write JSON newline"))?;
        out.flush().map_err(|error| io_failure(error, "flush JSON"))
    }
    match stream {
        Stream::Stdout => write_to(io::stdout().lock(), text),
        Stream::Stderr => write_to(io::stderr().lock(), text),
    }
}

fn render(value: &impl Serialize, pretty: bool) -> Result<String> {
    if pretty {
        serde_json::to_string_pretty(value).context("serialize JSON")
    } else {
        serde_json::to_string(value).context("serialize JSON")
    }
}

/// Write one JSON value to stdout. A closed reader is reported as [`OutputError::Closed`].
pub fn write_json(value: &impl Serialize, pretty: bool) -> Result<()> {
    write_text(Stream::Stdout, &render(value, pretty)?)
}

/// Write one frame's text to stdout as one line (a text with a newline is re-serialized
/// compactly). A closed reader is reported as [`OutputError::Closed`].
pub fn write_frame_line(text: String) -> Result<()> {
    let line = crate::transport::stdio::one_line(text).map_err(anyhow::Error::msg)?;
    write_text(Stream::Stdout, &line)
}

pub fn write_event(value: &impl Serialize) -> Result<()> {
    write_json(value, false)
}

/// Whether a write failure means the reader of stdout has gone.
pub fn is_closed(error: &anyhow::Error) -> bool {
    error.downcast_ref::<OutputError>() == Some(&OutputError::Closed)
}

/// The error JSON object for `error`.
pub fn error_value(error: &CliError) -> Value {
    let mut value = json!({
        "ok": false,
        "error": error.to_string(),
        "code": error.exit_code().as_i32(),
        "kind": error.kind(),
    });
    if let Some(rpc_error) = error.rpc_error() {
        value["rpcError"] = rpc_error.clone();
    }
    if let Some(exit) = error.agent_exit() {
        value["agentExit"] = exit.clone();
    }
    if let Some(recovery) = error.recovery() {
        value["recovery"] = recovery.clone();
    }
    value
}

/// Write the error JSON object to the chosen stream.
///
/// Stream commands and a closed stdout use stderr; every other command stays on stdout.
pub fn write_error(error: &CliError, pretty: bool, stream: Stream) -> Result<()> {
    write_text(stream, &render(&error_value(error), pretty)?)
}

pub fn ok(mut value: Value) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.insert("ok".to_string(), Value::Bool(true));
    }
    value
}

pub fn exit_for_stop_reason(stop_reason: &str) -> ExitCode {
    match stop_reason {
        "cancelled" => ExitCode::Timeout,
        _ => ExitCode::Ok,
    }
}

/// The stream an error goes to: stderr for stream commands and for a closed stdout.
pub fn error_stream(stream_command: bool, error: &CliError) -> Stream {
    if stream_command || error.kind() == "output_closed" {
        Stream::Stderr
    } else {
        Stream::Stdout
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn error_value_carries_kind_rpc_error_and_exit_details_through_recovery() {
        let error = CliError::RpcResponse {
            message: "conflict".into(),
            error: json!({"code": -32000, "message": "conflict", "data": {"code": "x"}}),
        }
        .with_recovery(json!({"stage": "create"}));
        let value = error_value(&error);
        assert_eq!(value["kind"], "rpc");
        assert_eq!(value["code"], 3);
        assert_eq!(value["rpcError"]["data"]["code"], "x");
        assert_eq!(value["recovery"]["stage"], "create");

        let error = CliError::Connection("closed".into());
        let value = error_value(&error);
        assert_eq!(value["kind"], "connection");
        assert!(value.get("rpcError").is_none());
        assert!(value.get("agentExit").is_none());
    }

    #[test]
    fn stream_commands_report_errors_on_stderr() {
        // The caller picks the stream; stream commands and a closed stdout choose stderr.
        assert_eq!(
            error_stream(false, &CliError::Connection("x".into())),
            Stream::Stdout
        );
        assert_eq!(
            error_stream(true, &CliError::Connection("x".into())),
            Stream::Stderr
        );
        assert_eq!(error_stream(false, &CliError::OutputClosed), Stream::Stderr);
    }
}
