//! The stream commands that are not a client: `serve`, `pipe` and `proxy`. They work on raw
//! transports and never run an `rpc::Peer`.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qmacp::error::CliError;
use qmacp::listen::Listen;
use qmacp::policy::PermissionPolicy;
use qmacp::rpc::{Diagnostics, Responder, RpcError};
use qmacp::serve::{ConnectionEnd, Script, serve_connection};
use qmacp::trace::{TraceSink, traced};
use qmacp::transport::stdio_child::{self, AgentStderr, ChildGuard};
use qmacp::transport::websocket::WebSocketOptions;
use qmacp::transport::{FrameSink, FrameStream, Inbound, Transport, stdio, websocket};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::Instant;

/// Run `serve`. Returns the process exit status. The script and the listen address are checked
/// before anything is bound or read.
pub async fn serve(
    script: &Path,
    listen: &str,
    listen_public: bool,
    quiet: bool,
    trace: Option<std::sync::Arc<TraceSink>>,
) -> Result<i32, CliError> {
    let origin = script.display().to_string();
    let text = std::fs::read_to_string(script)
        .map_err(|error| CliError::Usage(format!("read script {origin}: {error}")))?;
    let script = Script::parse(&text, &origin)?;
    let listen = Listen::parse(listen, listen_public)?;
    match listen {
        Listen::Stdio => {
            let transport = match &trace {
                Some(sink) => traced(stdio::stdio_self(), sink.conn("client", None)),
                None => stdio::stdio_self(),
            };
            let end = serve_connection(&script, transport).await;
            Ok(exit_status(end))
        }
        Listen::WebSocket { addr, path } => {
            let listener = websocket::Listener::bind(addr)
                .await
                .map_err(|error| CliError::Connection(format!("listen on {addr}: {error}")))?;
            let bound = listener
                .local_addr()
                .map_err(|error| CliError::Connection(format!("listen on {addr}: {error}")))?;
            if !quiet {
                eprintln!("listening ws://{bound}{path}");
            }
            let script = std::sync::Arc::new(script);
            let (exit_tx, mut exit_rx) = tokio::sync::mpsc::unbounded_channel::<u8>();
            let mut accepted_clients = 0u64;
            loop {
                tokio::select! {
                    Some(code) = exit_rx.recv() => return Ok(i32::from(code)),
                    accepted = listener.accept_client() => match accepted {
                        Ok(client) => {
                            accepted_clients += 1;
                            let number = accepted_clients;
                            let trace = trace.clone();
                            let script = script.clone();
                            let exit_tx = exit_tx.clone();
                            // The handshake runs on the client's task, so a client that never
                            // finishes it does not hold up the next one.
                            tokio::spawn(async move {
                                let transport = match client.handshake().await {
                                    Ok(transport) => transport,
                                    Err(error) => {
                                        eprintln!("{error:#}");
                                        return;
                                    }
                                };
                                let transport = match &trace {
                                    Some(sink) => traced(transport, sink.conn("client", Some(number))),
                                    None => transport,
                                };
                                if let ConnectionEnd::Exit(code) =
                                    serve_connection(&script, transport).await
                                {
                                    let _ = exit_tx.send(code);
                                }
                            });
                        }
                        Err(error) => eprintln!("{error:#}"),
                    },
                }
            }
        }
    }
}

fn exit_status(end: ConnectionEnd) -> i32 {
    match end {
        ConnectionEnd::Closed => 0,
        ConnectionEnd::Exit(code) => i32::from(code),
    }
}

/// The agent processes `pipe` and `proxy` started.
struct Agents {
    /// Set by [`stop_agents`]: no agent is started after it, so none escapes the signal.
    stopping: bool,
    /// Every agent still running, so a signal can stop all of them (a WebSocket listener starts
    /// one per client). An agent is removed once it is stopped ([`forget_agent`]): a
    /// long-running listener does not keep one entry per past client, and a signal never targets
    /// a process group id that may have been reused.
    live: Vec<ChildGuard>,
}

static AGENTS: Mutex<Agents> = Mutex::new(Agents {
    stopping: false,
    live: Vec::new(),
});

/// Remove a stopped agent from [`AGENTS`].
fn forget_agent(guard: &ChildGuard) {
    AGENTS
        .lock()
        .expect("agents lock")
        .live
        .retain(|live| !live.is_same(guard));
}

/// Stop every agent started by `pipe` or `proxy` (for the signal handler). Agents are started
/// and registered under the same lock, so a client that connects meanwhile gets no agent.
pub async fn stop_agents() {
    let guards: Vec<ChildGuard> = {
        let mut agents = AGENTS.lock().expect("agents lock");
        agents.stopping = true;
        agents.live.clone()
    };
    for guard in guards {
        guard.stop_now().await;
    }
}

/// How to reach the agent, for as many connections as the command needs.
pub struct AgentTarget {
    /// The log and error label of the address.
    pub endpoint: String,
    pub kind: TargetKind,
    /// Add the `qmtcode --acp-ws` hint to a refused connection.
    pub querymt_hint: bool,
    pub trace: Option<Arc<TraceSink>>,
}

pub enum TargetKind {
    WebSocket {
        url: String,
        options: WebSocketOptions,
    },
    Stdio {
        program: String,
        args: Vec<String>,
        stderr: AgentStderr,
    },
}

impl AgentTarget {
    /// Open one agent connection. `n` numbers the client under a WebSocket listener.
    pub async fn open(&self, n: Option<u64>) -> Result<(Transport, Option<ChildGuard>), CliError> {
        let (transport, guard) = match &self.kind {
            TargetKind::WebSocket { url, options } => {
                let transport = websocket::connect(url, &self.endpoint, options)
                    .await
                    .map_err(|error| {
                        CliError::connection_failed(&self.endpoint, self.querymt_hint, error)
                    })?;
                (transport, None)
            }
            TargetKind::Stdio {
                program,
                args,
                stderr,
            } => {
                // Started under the lock, so `stop_agents` either sees the agent or stops it
                // from being started.
                let mut agents = AGENTS.lock().expect("agents lock");
                if agents.stopping {
                    return Err(CliError::Connection(format!(
                        "start {}: qmacp is stopping",
                        self.endpoint
                    )));
                }
                let (transport, guard) =
                    stdio_child::spawn(program, args, *stderr).map_err(|error| {
                        CliError::Connection(format!("start {}: {error}", self.endpoint))
                    })?;
                agents.live.push(guard.clone());
                (transport, Some(guard))
            }
        };
        let transport = match &self.trace {
            Some(sink) => traced(transport, sink.conn("agent", n)),
            None => transport,
        };
        Ok((transport, guard))
    }
}

/// `pipe --auto-reply`: how inbound requests are answered.
pub struct AutoReply {
    pub responders: Vec<Arc<dyn Responder>>,
    pub permission: PermissionPolicy,
}

pub struct PipeConfig {
    pub rpc: bool,
    /// The `--init` handshake requests, `(method, params)`; empty without `--init`.
    pub handshake: Vec<(String, Value)>,
    pub meta: Option<Map<String, Value>>,
    pub linger: Duration,
    pub request_timeout: Duration,
    pub auto_reply: Option<AutoReply>,
    pub diagnostics: Diagnostics,
}

/// Run `pipe` against the agent: open it, run the loops, stop the agent.
pub async fn run_pipe(target: &AgentTarget, config: PipeConfig) -> Result<(), CliError> {
    let (transport, guard) = target.open(None).await?;
    let result = pipe(transport, config).await;
    // The transport is gone, so the agent's stdin is closed.
    if let Some(guard) = guard {
        match &result {
            Ok(()) => guard.clone().finish().await,
            Err(_) => guard.stop_now().await,
        }
        forget_agent(&guard);
    }
    result
}

/// One stdin line, ready to send.
#[derive(Debug, PartialEq)]
struct Line {
    text: String,
    /// The id of the request it carries, which stays outstanding until it is answered.
    request_id: Option<String>,
}

/// Parse one stdin line. `Ok(None)` is a line to ignore; `Err` is the diagnostic for a line that
/// is skipped. `next_id` is consumed only by a line that is sent.
fn parse_line(
    line: &str,
    rpc: bool,
    next_id: &mut i64,
    meta: Option<&Map<String, Value>>,
) -> Result<Option<Line>, String> {
    let line = line.trim();
    if rpc && line.starts_with('#') {
        return Ok(None);
    }
    if rpc && !line.starts_with('{') {
        let (method, rest) = match line.split_once(char::is_whitespace) {
            Some((method, rest)) => (method, rest.trim()),
            None => (line, ""),
        };
        let params: Value = if rest.is_empty() {
            json!({})
        } else {
            serde_json::from_str(rest).map_err(|error| format!("PARAMS is not JSON: {error}"))?
        };
        let params = match meta {
            Some(meta) if !meta.is_empty() => {
                qmacp::rpc::apply_meta(params, meta).map_err(|error| error.to_string())?
            }
            _ => params,
        };
        let id = *next_id;
        *next_id += 1;
        let frame = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        return Ok(Some(Line {
            text: frame.to_string(),
            request_id: Some(id.to_string()),
        }));
    }
    let value: Value =
        serde_json::from_str(line).map_err(|error| format!("line is not JSON: {error}"))?;
    if !value.is_object() {
        return Err("line is not a JSON object".to_owned());
    }
    let request_id = value
        .get("method")
        .and(value.get("id"))
        .map(|id| id.to_string());
    Ok(Some(Line {
        text: line.to_owned(),
        request_id,
    }))
}

/// The text to forward for a received frame: as received when it is one line, else the value
/// re-serialized compactly (design D9).
fn frame_text(value: &Value, text: String) -> String {
    if text.contains(['\n', '\r']) {
        value.to_string()
    } else {
        text
    }
}

fn print_frame(frame: &Value, text: String) -> Result<(), CliError> {
    qmacp::output::write_frame_line(frame_text(frame, text)).map_err(CliError::from_output)
}

fn send_text(tx: &mpsc::UnboundedSender<String>, text: String) -> Result<(), CliError> {
    tx.send(text)
        .map_err(|_| CliError::Connection("the agent connection's writer stopped".into()))
}

/// The two loops of `pipe` over `agent`: stdin to the agent, the agent to stdout. Returns `Ok`
/// for exit 0; every other end is the error that sets the exit status.
async fn pipe(agent: Transport, config: PipeConfig) -> Result<(), CliError> {
    let Transport {
        mut sink, stream, ..
    } = agent;
    // The writer has its own task: a send that waits for a full pipe never stops the reader.
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let (failed_tx, failed_rx) = oneshot::channel::<String>();
    let mut writer = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            if let Err(error) = sink.send(text).await {
                let _ = failed_tx.send(error.clone());
                return Err(error);
            }
        }
        Ok(())
    });
    let mut jobs = JoinSet::new();
    let result = pipe_loop(stream, &tx, failed_rx, &config, &mut jobs).await;
    match result {
        Ok(PipeEnd::StdinDone) => {
            // Replies of answers still being produced, then everything queued.
            while jobs.join_next().await.is_some() {}
            drop(tx);
            match tokio::time::timeout(Duration::from_secs(5), &mut writer).await {
                Ok(Ok(Ok(()))) => Ok(()),
                Ok(Ok(Err(error))) => Err(CliError::Connection(error)),
                Ok(Err(_)) => Err(CliError::Connection(
                    "the agent connection's writer stopped".into(),
                )),
                Err(_) => {
                    writer.abort();
                    let _ = writer.await;
                    Err(CliError::Connection(
                        "could not write the last frames to the agent within 5 s".into(),
                    ))
                }
            }
        }
        // The agent is gone: an answer still being produced (a `--permission ask` prompt, say)
        // has nobody to go to, so it is not waited for.
        Ok(PipeEnd::AgentClosed) | Err(_) => {
            jobs.abort_all();
            writer.abort();
            let _ = writer.await;
            result.map(|_| ())
        }
    }
}

/// How `pipe_loop` ended without an error.
enum PipeEnd {
    /// Stdin ended and nothing is outstanding: deliver what is queued.
    StdinDone,
    /// The agent closed the connection cleanly with nothing outstanding.
    AgentClosed,
}

async fn pipe_loop(
    mut stream: Box<dyn FrameStream>,
    tx: &mpsc::UnboundedSender<String>,
    mut failed: oneshot::Receiver<String>,
    config: &PipeConfig,
    jobs: &mut JoinSet<()>,
) -> Result<PipeEnd, CliError> {
    let auto_reply = config.auto_reply.as_ref();
    // The ids of the requests sent and not answered yet. A list, not a set: a raw line may reuse
    // an id that is still outstanding, and each request waits for its own response.
    let mut outstanding: Vec<String> = Vec::new();
    let mut next_id: i64 = 1;
    let mut handshake: VecDeque<(String, Value)> = config.handshake.iter().cloned().collect();
    // The id and the deadline of the handshake request that is being waited for.
    let mut waiting: Option<(String, Instant)> = None;
    let mut stdin_rx = stdio::stdin_lines();
    let mut stdin_done = false;
    let mut linger_deadline: Option<Instant> = None;
    loop {
        if waiting.is_none()
            && let Some((method, params)) = handshake.pop_front()
        {
            let params = match &config.meta {
                Some(meta) if !meta.is_empty() => qmacp::rpc::apply_meta(params, meta)
                    .map_err(|error| CliError::Usage(error.to_string()))?,
                _ => params,
            };
            let id = next_id;
            next_id += 1;
            let frame = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
            send_text(tx, frame.to_string())?;
            outstanding.push(id.to_string());
            // A timeout too large for a deadline means no deadline.
            let at = Instant::now()
                .checked_add(config.request_timeout)
                .unwrap_or_else(far_future);
            waiting = Some((id.to_string(), at));
        }
        if stdin_done && outstanding.is_empty() {
            return Ok(PipeEnd::StdinDone);
        }
        let reading = waiting.is_none() && handshake.is_empty() && !stdin_done;
        let deadline = waiting.as_ref().map(|(_, at)| *at).or(linger_deadline);
        tokio::select! {
            item = stream.next() => match item {
                Ok(Some(Inbound::Frame { value: frame, text })) => {
                    print_frame(&frame, text)?;
                    let id = frame.get("id");
                    if frame.get("method").is_some() {
                        if let (Some(id), Some(auto)) = (id, auto_reply) {
                            spawn_auto_reply(jobs, auto, &frame, id.clone(), tx, config.diagnostics);
                        }
                    } else if let Some(id) = id {
                        let key = id.to_string();
                        if let Some(at) = outstanding.iter().position(|sent| *sent == key) {
                            outstanding.swap_remove(at);
                        }
                        if waiting.as_ref().is_some_and(|(wanted, _)| *wanted == key) {
                            waiting = None;
                            if let Some(error) = frame.get("error") {
                                return Err(CliError::RpcResponse {
                                    message: error
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("the agent refused the handshake")
                                        .to_owned(),
                                    error: error.clone(),
                                });
                            }
                        }
                    }
                }
                Ok(Some(Inbound::Raw { text, .. })) => {
                    config.diagnostics.report(&format!(
                        "skipped a line from the agent that is not JSON: {text}"
                    ));
                }
                Ok(None) => {
                    return if outstanding.is_empty() {
                        Ok(PipeEnd::AgentClosed)
                    } else {
                        Err(CliError::Connection(format!(
                            "the agent closed the connection with {} request(s) unanswered",
                            outstanding.len()
                        )))
                    };
                }
                Err(error) => return Err(CliError::from_request(anyhow::Error::new(error))),
            },
            line = stdin_rx.recv(), if reading => match line {
                Some(line) => match parse_line(&line, config.rpc, &mut next_id, config.meta.as_ref()) {
                    Ok(Some(line)) => {
                        send_text(tx, line.text)?;
                        outstanding.extend(line.request_id);
                    }
                    Ok(None) => {}
                    Err(message) => config
                        .diagnostics
                        .report(&format!("skipped a stdin line: {message}")),
                },
                None => {
                    // `--linger 0` expires at once: nothing outstanding exits 0 (checked at the
                    // top of the loop), an unanswered request exits 4.
                    stdin_done = true;
                    linger_deadline =
                        Some(Instant::now().checked_add(config.linger).unwrap_or_else(far_future));
                }
            },
            // Reap finished auto-replies, so a long session does not keep one entry per request.
            Some(_) = jobs.join_next(), if !jobs.is_empty() => {}
            Ok(message) = &mut failed => return Err(CliError::Connection(message)),
            () = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => {
                return Err(if waiting.is_some() {
                    CliError::Timeout("the agent did not answer the handshake in time".into())
                } else {
                    CliError::Timeout(format!(
                        "{} request(s) still unanswered after the linger of {}s",
                        outstanding.len(),
                        config.linger.as_secs()
                    ))
                });
            }
        }
    }
}

/// A deadline that is never reached in practice (about 30 years ahead), for a timeout or a
/// linger too large to add to `Instant::now()`.
fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(86_400 * 365 * 30)
}

/// Answer one inbound request on its own task: the first responder that matches, else the
/// built-in permission and elicitation replies. Events stay off stdout, which carries frames
/// only.
fn spawn_auto_reply(
    jobs: &mut JoinSet<()>,
    auto: &AutoReply,
    frame: &Value,
    id: Value,
    tx: &mpsc::UnboundedSender<String>,
    diagnostics: Diagnostics,
) {
    let responders = auto.responders.clone();
    let permission = auto.permission;
    let frame = frame.clone();
    let tx = tx.clone();
    jobs.spawn(async move {
        let method = frame["method"].as_str().unwrap_or_default().to_owned();
        let reply = match responders.iter().find(|r| r.matches(&method)) {
            Some(responder) => responder.answer(&frame).await.answer.into_reply(id),
            None => {
                let params = frame.get("params").cloned().unwrap_or(Value::Null);
                let (reply, _event) =
                    qmacp::client::inbound_request_reply(id, &method, &params, permission);
                if reply["error"]["code"] == -32601 {
                    diagnostics.report(&format!("unhandled request {method}: answered -32601"));
                }
                reply
            }
        };
        if tx.send(reply.to_string()).is_err() {
            diagnostics.report(&format!("cannot reply to {method}: writer is closed"));
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Client,
    Agent,
}

/// How a proxied pair ended: the side that ended, and why.
struct PairEnd {
    side: Side,
    /// The failed end of a read, when it was not a clean close.
    error: Option<RpcError>,
    /// A write to the other side failed.
    write_error: Option<String>,
}

async fn forward(
    from_side: Side,
    mut from: Box<dyn FrameStream>,
    mut to: Box<dyn FrameSink>,
    diagnostics: Diagnostics,
) -> PairEnd {
    let to_side = match from_side {
        Side::Client => Side::Agent,
        Side::Agent => Side::Client,
    };
    loop {
        match from.next().await {
            Ok(Some(Inbound::Frame { value, text })) => {
                if let Err(error) = to.send(frame_text(&value, text)).await {
                    return PairEnd {
                        side: to_side,
                        error: None,
                        write_error: Some(error),
                    };
                }
            }
            Ok(Some(Inbound::Raw { text, .. })) => {
                diagnostics.report(&format!("skipped a line that is not JSON: {text}"));
            }
            Ok(None) => {
                return PairEnd {
                    side: from_side,
                    error: None,
                    write_error: None,
                };
            }
            Err(error) => {
                return PairEnd {
                    side: from_side,
                    error: Some(error),
                    write_error: None,
                };
            }
        }
    }
}

/// Forward frames both ways until either side ends. Both transports are dropped on return.
async fn pair(client: Transport, agent: Transport, diagnostics: Diagnostics) -> PairEnd {
    let Transport {
        sink: client_sink,
        stream: client_stream,
        ..
    } = client;
    let Transport {
        sink: agent_sink,
        stream: agent_stream,
        ..
    } = agent;
    let mut up = tokio::spawn(forward(
        Side::Client,
        client_stream,
        agent_sink,
        diagnostics,
    ));
    let mut down = tokio::spawn(forward(Side::Agent, agent_stream, client_sink, diagnostics));
    let (first, other) = tokio::select! {
        end = &mut up => (end, down),
        end = &mut down => (end, up),
    };
    other.abort();
    let _ = other.await;
    first.unwrap_or(PairEnd {
        side: Side::Client,
        error: None,
        write_error: None,
    })
}

/// The failure a proxied agent's end is reported as.
fn agent_end_error(end: PairEnd) -> CliError {
    match (end.error, end.write_error) {
        (Some(error), _) => CliError::from_request(anyhow::Error::new(error)),
        (None, Some(message)) => CliError::Connection(message),
        (None, None) => CliError::Connection("the agent closed the connection".into()),
    }
}

/// Run `proxy`. With `--listen -` it returns when the pair ends (`Ok` when the client ended,
/// the agent's end otherwise); with a WebSocket listener it only returns on a bind failure.
pub async fn proxy(
    target: Arc<AgentTarget>,
    listen: &str,
    listen_public: bool,
    quiet: bool,
    diagnostics: Diagnostics,
    trace: Option<Arc<TraceSink>>,
) -> Result<(), CliError> {
    let listen = Listen::parse(listen, listen_public)?;
    match listen {
        Listen::Stdio => {
            let (agent, guard) = target.open(None).await?;
            let client = match &trace {
                Some(sink) => traced(stdio::stdio_self(), sink.conn("client", None)),
                None => stdio::stdio_self(),
            };
            let end = pair(client, agent, diagnostics).await;
            let client_ended = end.side == Side::Client;
            if let Some(guard) = guard {
                if client_ended {
                    guard.clone().finish().await;
                } else {
                    guard.stop_now().await;
                }
                forget_agent(&guard);
            }
            match (client_ended, end.write_error) {
                // Stdin ended.
                (true, None) => Ok(()),
                // Writing to stdout failed: a closed reader exits 4 (design D9).
                (true, Some(message)) if message == stdio::STDOUT_CLOSED => {
                    Err(CliError::OutputClosed)
                }
                (true, Some(message)) => Err(CliError::rpc(message)),
                (false, write_error) => Err(agent_end_error(PairEnd { write_error, ..end })),
            }
        }
        Listen::WebSocket { addr, path } => {
            let listener = websocket::Listener::bind(addr)
                .await
                .map_err(|error| CliError::Connection(format!("listen on {addr}: {error}")))?;
            let bound = listener
                .local_addr()
                .map_err(|error| CliError::Connection(format!("listen on {addr}: {error}")))?;
            if !quiet {
                eprintln!("listening ws://{bound}{path}");
            }
            let mut accepted_clients = 0u64;
            loop {
                match listener.accept_client().await {
                    Ok(client) => {
                        accepted_clients += 1;
                        let number = accepted_clients;
                        let target = target.clone();
                        let trace = trace.clone();
                        // Each client has its own task: a handshake that never finishes, or a
                        // slow agent start, does not hold up the next client.
                        tokio::spawn(async move {
                            let client = match client.handshake().await {
                                Ok(client) => client,
                                Err(error) => {
                                    diagnostics.report(&format!("{error:#}"));
                                    return;
                                }
                            };
                            let client = match &trace {
                                Some(sink) => traced(client, sink.conn("client", Some(number))),
                                None => client,
                            };
                            let (agent, guard) = match target.open(Some(number)).await {
                                Ok(opened) => opened,
                                Err(error) => {
                                    diagnostics.report(&error.to_string());
                                    return;
                                }
                            };
                            let end = pair(client, agent, diagnostics).await;
                            if let Some(guard) = guard {
                                guard.stop_now().await;
                                forget_agent(&guard);
                            }
                            if let Some(error) = end.error {
                                diagnostics.report(&error.to_string());
                            }
                            // A failed write to the agent; one to a client that left is not
                            // reported.
                            if end.side == Side::Agent
                                && let Some(error) = end.write_error
                            {
                                diagnostics.report(&error);
                            }
                        });
                    }
                    Err(error) => diagnostics.report(&format!("{error:#}")),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_mode_numbers_requests_and_skips_comments() {
        let mut next = 1;
        let line = parse_line("initialize {\"protocolVersion\":1}", true, &mut next, None)
            .unwrap()
            .unwrap();
        assert_eq!(line.request_id.as_deref(), Some("1"));
        let frame: Value = serde_json::from_str(&line.text).unwrap();
        assert_eq!(frame["params"]["protocolVersion"], 1);
        let line = parse_line("session/list", true, &mut next, None)
            .unwrap()
            .unwrap();
        assert_eq!(line.request_id.as_deref(), Some("2"));
        assert_eq!(
            serde_json::from_str::<Value>(&line.text).unwrap()["params"],
            json!({})
        );
        assert_eq!(parse_line("# note", true, &mut next, None), Ok(None));
        assert!(parse_line("session/new {bad", true, &mut next, None).is_err());
        assert_eq!(next, 3, "a skipped line consumes no id");
    }

    /// A stopped agent leaves `AGENTS`, so a long-running listener does not keep one entry per
    /// past client and a signal never targets a stale process group id. Once `stop_agents` has
    /// run, no agent is started. One test, as both use the process-wide registry.
    #[cfg(unix)]
    #[tokio::test]
    async fn stopped_agents_are_forgotten() {
        let target = AgentTarget {
            endpoint: "stdio:cat".into(),
            kind: TargetKind::Stdio {
                program: "cat".into(),
                args: vec![],
                stderr: AgentStderr::Null,
            },
            querymt_hint: false,
            trace: None,
        };
        let (first, first_guard) = target.open(None).await.unwrap();
        let (_second, second_guard) = target.open(None).await.unwrap();
        let (first_guard, second_guard) = (first_guard.unwrap(), second_guard.unwrap());
        assert_eq!(AGENTS.lock().unwrap().live.len(), 2);
        drop(first);
        first_guard.stop_now().await;
        forget_agent(&first_guard);
        {
            let agents = AGENTS.lock().unwrap();
            assert_eq!(agents.live.len(), 1);
            assert!(agents.live[0].is_same(&second_guard));
        }
        second_guard.stop_now().await;
        forget_agent(&second_guard);
        assert!(AGENTS.lock().unwrap().live.is_empty());
        stop_agents().await;
        assert!(target.open(None).await.is_err(), "started while stopping");
        assert!(AGENTS.lock().unwrap().live.is_empty());
        AGENTS.lock().unwrap().stopping = false;
    }

    #[test]
    fn raw_lines_are_sent_as_written_and_tracked_when_requests() {
        let mut next = 1;
        let text = "{\"jsonrpc\":\"2.0\", \"id\": 7, \"method\":\"x\"}";
        let line = parse_line(text, false, &mut next, None).unwrap().unwrap();
        assert_eq!(line.text, text);
        assert_eq!(line.request_id.as_deref(), Some("7"));
        let notification = parse_line("{\"method\":\"x\"}", false, &mut next, None)
            .unwrap()
            .unwrap();
        assert_eq!(notification.request_id, None);
        let response = parse_line("{\"id\":1,\"result\":{}}", false, &mut next, None)
            .unwrap()
            .unwrap();
        assert_eq!(response.request_id, None);
        assert!(parse_line("not json", false, &mut next, None).is_err());
        assert!(parse_line("[1]", false, &mut next, None).is_err());
    }
}
