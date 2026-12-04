//! `--trace`: one NDJSON record per frame sent or received (design D7).
//!
//! A record is `{"conn","dir","ts","frame"}`, or `"raw"` (the text) in place of `frame` for
//! received text that is not JSON, plus `"n"` under a WebSocket listener. Nothing here ever
//! writes to stdout, and transport headers never reach it.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

use crate::rpc::{Direction, RpcError, Trace};
use crate::transport::{FrameSink, FrameStream, Inbound, Transport};

/// Where trace records go. Each record is flushed as it is written.
pub struct TraceSink {
    out: Mutex<Box<dyn Write + Send>>,
}

impl TraceSink {
    /// `-` is standard error; anything else is a file opened for appending.
    pub fn open(target: &str) -> std::io::Result<Arc<Self>> {
        let out: Box<dyn Write + Send> = if target == "-" {
            Box::new(std::io::stderr())
        } else {
            Box::new(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(target)?,
            )
        };
        Ok(Arc::new(Self {
            out: Mutex::new(out),
        }))
    }

    /// A trace for one connection: `conn` is `"agent"` or `"client"`, `n` the number of the
    /// accepted client under a WebSocket listener.
    pub fn conn(self: &Arc<Self>, conn: &'static str, n: Option<u64>) -> Arc<dyn Trace> {
        Arc::new(ConnTrace {
            sink: self.clone(),
            conn,
            n,
        })
    }

    fn write(&self, conn: &str, n: Option<u64>, direction: Direction, key: &str, value: Value) {
        let mut record = Map::new();
        record.insert("conn".into(), conn.into());
        if let Some(n) = n {
            record.insert("n".into(), n.into());
        }
        record.insert(
            "dir".into(),
            match direction {
                Direction::In => "in",
                Direction::Out => "out",
            }
            .into(),
        );
        record.insert("ts".into(), rfc3339_now().into());
        record.insert(key.into(), value);
        let mut line = Value::Object(record).to_string();
        line.push('\n');
        let mut out = self.out.lock().expect("trace lock");
        // A trace that cannot be written must not fail the command.
        let _ = out.write_all(line.as_bytes()).and_then(|()| out.flush());
    }
}

struct ConnTrace {
    sink: Arc<TraceSink>,
    conn: &'static str,
    n: Option<u64>,
}

impl Trace for ConnTrace {
    fn record(&self, direction: Direction, frame: &Value) {
        self.sink
            .write(self.conn, self.n, direction, "frame", frame.clone());
    }

    fn record_raw(&self, direction: Direction, text: &str) {
        self.sink.write(
            self.conn,
            self.n,
            direction,
            "raw",
            Value::String(text.into()),
        );
    }
}

/// The current time as RFC 3339 in UTC, with milliseconds.
pub fn rfc3339_now() -> String {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    rfc3339(since.as_secs() as i64, since.subsec_millis())
}

fn rfc3339(secs: i64, millis: u32) -> String {
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    // Civil date from a day count (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_part + 2) / 5 + 1;
    let month = if month_part < 10 {
        month_part + 3
    } else {
        month_part - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

/// Wrap `transport` so every frame it carries is traced, for code (`serve`, `pipe`, `proxy`)
/// that does not run a [`crate::rpc::Peer`], which traces on its own.
pub fn traced(transport: Transport, trace: Arc<dyn Trace>) -> Transport {
    let Transport { name, sink, stream } = transport;
    Transport {
        name,
        sink: Box::new(TracedSink {
            inner: sink,
            trace: trace.clone(),
        }),
        stream: Box::new(TracedStream {
            inner: stream,
            trace,
        }),
    }
}

struct TracedSink {
    inner: Box<dyn FrameSink>,
    trace: Arc<dyn Trace>,
}

impl FrameSink for TracedSink {
    fn send(&mut self, text: String) -> BoxFuture<'_, Result<(), String>> {
        match serde_json::from_str::<Value>(&text) {
            Ok(frame) => self.trace.record(Direction::Out, &frame),
            Err(_) => self.trace.record_raw(Direction::Out, &text),
        }
        self.inner.send(text)
    }
}

struct TracedStream {
    inner: Box<dyn FrameStream>,
    trace: Arc<dyn Trace>,
}

impl FrameStream for TracedStream {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Inbound>, RpcError>> {
        Box::pin(async move {
            let item = self.inner.next().await;
            match &item {
                Ok(Some(Inbound::Frame { value: frame, .. })) => {
                    self.trace.record(Direction::In, frame)
                }
                Ok(Some(Inbound::Raw { text, .. })) => self.trace.record_raw(Direction::In, text),
                _ => {}
            }
            item
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_rfc3339_utc() {
        assert_eq!(rfc3339(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339(951_782_400, 7), "2000-02-29T00:00:00.007Z");
        assert_eq!(rfc3339(1_700_000_000, 123), "2023-11-14T22:13:20.123Z");
        let now = rfc3339_now();
        assert_eq!(now.len(), 24, "{now}");
        assert!(now.ends_with('Z'));
    }
}
