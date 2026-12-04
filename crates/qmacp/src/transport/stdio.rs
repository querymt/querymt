//! qmacp's own stdin and stdout as a transport (`serve` and `proxy` with `--listen -`).
//!
//! Stdin is read on a dedicated OS thread that feeds a channel. `tokio::io::stdin` is not used:
//! it reads with a blocking call that cannot be cancelled, and runtime shutdown waits for it, so
//! a command whose peer has gone would hang until its client wrote or closed stdin.

use std::io::{BufRead, Write};

use futures_util::future::BoxFuture;
use tokio::sync::mpsc;

use super::{FrameSink, FrameStream, Inbound, Transport};

/// Newline-delimited frames on stdin and stdout. Blank lines are skipped.
pub fn stdio_self() -> Transport {
    Transport {
        name: "stdio",
        sink: Box::new(StdoutSink),
        stream: Box::new(LineStream(stdin_lines())),
    }
}

/// The non-blank lines of stdin, read on a dedicated OS thread (see the module docs). `pipe`
/// uses the text of each line as it was written.
pub fn stdin_lines() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel::<String>();
    std::thread::Builder::new()
        .name("qmacp-stdin".into())
        .spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                if tx.send(line).is_err() {
                    break;
                }
            }
        })
        .expect("spawn stdin thread");
    rx
}

/// Reads lines handed over by a reader thread.
pub struct LineStream(pub mpsc::UnboundedReceiver<String>);

impl FrameStream for LineStream {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Inbound>, crate::rpc::RpcError>> {
        Box::pin(async move { Ok(self.0.recv().await.map(|line| Inbound::parse(&line))) })
    }
}

/// One line per frame on stdout, flushed after each. A frame whose text holds a newline is
/// re-serialized compactly, never rejected.
pub struct StdoutSink;

/// The error [`StdoutSink`] reports when the reader of stdout has gone (`EPIPE`), so a caller
/// can exit as for any closed output.
pub const STDOUT_CLOSED: &str = "stdout was closed by the reader";

/// One-line form of a frame's text.
pub fn one_line(text: String) -> Result<String, String> {
    if !text.contains(['\n', '\r']) {
        return Ok(text);
    }
    serde_json::from_str::<serde_json::Value>(&text)
        .map(|value| value.to_string())
        .map_err(|_| "cannot write a non-JSON frame that contains a newline".to_owned())
}

impl FrameSink for StdoutSink {
    fn send(&mut self, text: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let line = one_line(text)?;
            let mut stdout = std::io::stdout().lock();
            stdout
                .write_all(line.as_bytes())
                .and_then(|()| stdout.write_all(b"\n"))
                .and_then(|()| stdout.flush())
                .map_err(|error| {
                    if error.kind() == std::io::ErrorKind::BrokenPipe {
                        STDOUT_CLOSED.to_owned()
                    } else {
                        format!("stdout write failed: {error}")
                    }
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_with_newlines_are_reserialized_on_one_line() {
        assert_eq!(one_line("{\"a\":1}".into()).unwrap(), "{\"a\":1}");
        assert_eq!(one_line("{\n  \"a\": 1\n}".into()).unwrap(), "{\"a\":1}");
        assert!(one_line("not\njson".into()).is_err());
    }
}
