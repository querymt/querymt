//! `qmacp pipe` and `qmacp proxy`, driven through their own stdin and stdout against a
//! hand-written WebSocket agent and against `qmacp serve` as a stdio agent.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio_tungstenite::tungstenite::Message;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_qmacp")
}

fn script_file(text: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("qmacp-pipe-{}-{n}.toml", std::process::id()));
    std::fs::write(&path, text).unwrap();
    path
}

fn serve_address(script: &str) -> String {
    // Single quotes keep a path with spaces in one argument (`argv::split`).
    format!(
        "'{}' serve --script '{}'",
        bin(),
        script_file(script).display()
    )
}

fn config_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qmacp-pipe-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// What the mock agent does for one received frame.
enum Out {
    Text(String),
    Delay(u64),
    Close,
}

struct Ws {
    url: String,
    /// `(connection number, text)` of every frame the agent received.
    received: Arc<Mutex<Vec<(usize, String)>>>,
}

impl Ws {
    async fn start(handler: impl Fn(&str) -> Vec<Out> + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
        let received: Arc<Mutex<Vec<(usize, String)>>> = Arc::default();
        let handler = Arc::new(handler);
        let log = received.clone();
        tokio::spawn(async move {
            let mut count = 0;
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                count += 1;
                let (number, log, handler) = (count, log.clone(), handler.clone());
                tokio::spawn(async move {
                    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    while let Some(Ok(message)) = socket.next().await {
                        let Message::Text(text) = message else {
                            continue;
                        };
                        log.lock().unwrap().push((number, text.to_string()));
                        for out in handler(&text) {
                            match out {
                                Out::Text(text) => {
                                    socket.send(Message::Text(text.into())).await.unwrap()
                                }
                                Out::Delay(ms) => {
                                    tokio::time::sleep(Duration::from_millis(ms)).await
                                }
                                Out::Close => {
                                    let _ = socket.close(None).await;
                                    return;
                                }
                            }
                        }
                    }
                });
            }
        });
        Self { url, received }
    }

    fn texts(&self) -> Vec<String> {
        self.received
            .lock()
            .unwrap()
            .iter()
            .map(|(_, text)| text.clone())
            .collect()
    }
}

/// A mock agent that answers every request with `{"ok":true}`.
async fn answering_agent() -> Ws {
    Ws::start(|text| {
        let frame: Value = serde_json::from_str(text).unwrap();
        match (frame.get("method"), frame.get("id")) {
            (Some(_), Some(id)) => vec![Out::Text(
                json!({"jsonrpc": "2.0", "id": id, "result": {"ok": true}}).to_string(),
            )],
            _ => vec![],
        }
    })
    .await
}

struct Proc {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr: Option<ChildStderr>,
    started: Instant,
}

impl Proc {
    fn start(args: &[&str]) -> Self {
        let mut child = Command::new(bin())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env("QMACP_CONFIG_DIR", config_dir())
            .env_remove("QMACP_AGENT")
            .env_remove("QMACP_EXT_PATH")
            .spawn()
            .unwrap();
        Self {
            stdin: child.stdin.take(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            stderr: child.stderr.take(),
            child,
            started: Instant::now(),
        }
    }

    async fn send(&mut self, text: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(text.as_bytes()).await.unwrap();
        stdin.write_all(b"\n").await.unwrap();
        stdin.flush().await.unwrap();
    }

    fn close_stdin(&mut self) {
        drop(self.stdin.take());
    }

    /// The next stdout line, or `None` at EOF.
    async fn line(&mut self) -> Option<String> {
        let mut line = String::new();
        let read = tokio::time::timeout(Duration::from_secs(10), self.stdout.read_line(&mut line))
            .await
            .expect("timed out waiting for stdout")
            .unwrap();
        (read > 0).then(|| line.trim_end().to_owned())
    }

    async fn frame(&mut self) -> Value {
        let line = self.line().await.expect("stdout closed");
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("not JSON: {line}"))
    }

    /// Wait for the exit: `(status, seconds since start, the rest of stdout, all of stderr)`.
    async fn finish(mut self) -> (Option<i32>, Duration, String, String) {
        let status = tokio::time::timeout(Duration::from_secs(20), self.child.wait())
            .await
            .expect("qmacp did not exit")
            .unwrap();
        let elapsed = self.started.elapsed();
        let mut stdout = String::new();
        self.stdout.read_to_string(&mut stdout).await.unwrap();
        let mut stderr = String::new();
        if let Some(mut handle) = self.stderr.take() {
            handle.read_to_string(&mut stderr).await.unwrap();
        }
        (status.code(), elapsed, stdout, stderr)
    }
}

/// Run to the end with `input` as all of stdin.
async fn run_with_input(args: &[&str], input: &str) -> (Option<i32>, Duration, String, String) {
    let mut process = Proc::start(args);
    if !input.is_empty() {
        process.send(input.trim_end()).await;
    }
    process.close_stdin();
    process.finish().await
}

const INIT: &str =
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}"#;

#[tokio::test]
async fn pipe_forwards_frames_both_ways() {
    let agent = answering_agent().await;
    let (code, _, stdout, _) = run_with_input(&["--agent", &agent.url, "pipe"], INIT).await;
    assert_eq!(code, Some(0));
    assert_eq!(agent.texts(), vec![INIT.to_owned()], "sent verbatim");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "{stdout}");
    assert_eq!(
        serde_json::from_str::<Value>(lines[0]).unwrap(),
        json!({"jsonrpc": "2.0", "id": 1, "result": {"ok": true}})
    );
}

#[tokio::test]
async fn pipe_does_not_answer_inbound_requests_by_default() {
    let permission = json!({
        "jsonrpc": "2.0", "id": "p1", "method": "session/request_permission",
        "params": {"sessionId": "s", "toolCall": {"toolCallId": "t"}, "options": []},
    });
    let agent = {
        let permission = permission.to_string();
        Ws::start(move |_| vec![Out::Text(permission.clone())]).await
    };
    let mut process = Proc::start(&["--quiet", "--agent", &agent.url, "pipe"]);
    process
        .send(r#"{"jsonrpc":"2.0","method":"_x/hello","params":{}}"#)
        .await;
    assert_eq!(process.frame().await, permission);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(agent.texts().len(), 1, "qmacp sent nothing of its own");
    process.close_stdin();
    let (code, ..) = process.finish().await;
    assert_eq!(code, Some(0));
}

#[tokio::test]
async fn pipe_answers_inbound_requests_with_auto_reply() {
    let permission = json!({
        "jsonrpc": "2.0", "id": "p1", "method": "session/request_permission",
        "params": {
            "sessionId": "s",
            "toolCall": {"toolCallId": "t"},
            "options": [{"optionId": "yes", "name": "Yes", "kind": "allow_once"}],
        },
    });
    let agent = {
        let permission = permission.to_string();
        Ws::start(move |text| {
            // Only the notification triggers the request, not qmacp's reply to it.
            if text.contains("_x/hello") {
                vec![Out::Text(permission.clone())]
            } else {
                vec![]
            }
        })
        .await
    };
    let mut process = Proc::start(&["--quiet", "--agent", &agent.url, "pipe", "--auto-reply"]);
    process
        .send(r#"{"jsonrpc":"2.0","method":"_x/hello","params":{}}"#)
        .await;
    assert_eq!(process.frame().await, permission, "still printed");
    for _ in 0..50 {
        if agent.texts().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let texts = agent.texts();
    assert_eq!(texts.len(), 2, "{texts:?}");
    let reply: Value = serde_json::from_str(&texts[1]).unwrap();
    assert_eq!(reply["id"], "p1");
    assert_eq!(reply["result"]["outcome"]["optionId"], "yes", "{reply}");
    process.close_stdin();
    let (code, ..) = process.finish().await;
    assert_eq!(code, Some(0));
}

/// Once the agent has closed, an answer still being produced has nobody to go to: `pipe` does
/// not wait for it.
#[cfg(unix)]
#[tokio::test]
async fn pipe_does_not_wait_for_an_answer_after_the_agent_closed() {
    let agent = Ws::start(|text| {
        if text.contains("_x/hello") {
            vec![
                Out::Text(r#"{"jsonrpc":"2.0","id":"r1","method":"_x/slow","params":{}}"#.into()),
                Out::Close,
            ]
        } else {
            vec![]
        }
    })
    .await;
    let mut process = Proc::start(&[
        "--quiet",
        "--agent",
        &agent.url,
        "--reply-exec",
        "_x/slow=sleep 30",
        "pipe",
        "--auto-reply",
    ]);
    process
        .send(r#"{"jsonrpc":"2.0","method":"_x/hello","params":{}}"#)
        .await;
    let (code, elapsed, stdout, stderr) = process.finish().await;
    assert_eq!(code, Some(0), "{stderr}");
    assert!(elapsed < Duration::from_secs(6), "{elapsed:?}");
    assert!(stdout.contains("_x/slow"), "{stdout}");
}

/// A raw line may reuse an id that is still outstanding; each request waits for its own
/// response.
#[tokio::test]
async fn a_reused_request_id_waits_for_both_responses() {
    let answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let agent = Ws::start(move |text| {
        let frame: Value = serde_json::from_str(text).unwrap();
        if answered.swap(true, std::sync::atomic::Ordering::SeqCst) {
            vec![]
        } else {
            vec![Out::Text(
                json!({"jsonrpc": "2.0", "id": frame["id"], "result": {}}).to_string(),
            )]
        }
    })
    .await;
    let (code, _, stdout, stderr) = run_with_input(
        &[
            "--quiet", "--agent", &agent.url, "pipe", "--rpc", "--linger", "1",
        ],
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"a\"}\nb",
    )
    .await;
    assert_eq!(agent.texts().len(), 2, "both sent");
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    assert_eq!(code, Some(4), "the second request is unanswered: {stderr}");
}

#[tokio::test]
async fn invalid_stdin_line_is_skipped() {
    let agent = answering_agent().await;
    let mut process = Proc::start(&["--agent", &agent.url, "pipe"]);
    process.send("not json").await;
    process.send("").await;
    process.send(INIT).await;
    assert_eq!(process.frame().await["id"], 1);
    process.close_stdin();
    let (code, _, _, stderr) = process.finish().await;
    assert_eq!(code, Some(0));
    assert_eq!(agent.texts(), vec![INIT.to_owned()]);
    assert!(stderr.contains("not JSON"), "{stderr}");
}

#[tokio::test]
async fn pretty_printed_frame_is_printed_on_one_line() {
    let agent = Ws::start(|_| {
        vec![Out::Text(
            "{\n  \"zeta\": 1,\n  \"alpha\": [1,\n 2]\n}".into(),
        )]
    })
    .await;
    let mut process = Proc::start(&["--quiet", "--agent", &agent.url, "pipe"]);
    process
        .send(r#"{"jsonrpc":"2.0","method":"_x/hello"}"#)
        .await;
    assert_eq!(
        process.line().await.as_deref(),
        Some(r#"{"zeta":1,"alpha":[1,2]}"#)
    );
    process.close_stdin();
    let (code, ..) = process.finish().await;
    assert_eq!(code, Some(0));
}

#[tokio::test]
async fn pipe_waits_for_the_last_response() {
    let agent = Ws::start(|text| {
        let frame: Value = serde_json::from_str(text).unwrap();
        vec![
            Out::Delay(1000),
            Out::Text(json!({"jsonrpc": "2.0", "id": frame["id"], "result": {}}).to_string()),
        ]
    })
    .await;
    let (code, elapsed, stdout, _) =
        run_with_input(&["--quiet", "--agent", &agent.url, "pipe"], INIT).await;
    assert_eq!(code, Some(0));
    assert!(elapsed >= Duration::from_millis(900), "{elapsed:?}");
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
}

#[tokio::test]
async fn linger_expiry_with_an_unanswered_request() {
    let agent = Ws::start(|_| vec![]).await;
    let (code, elapsed, stdout, stderr) = run_with_input(
        &["--quiet", "--agent", &agent.url, "pipe", "--linger", "1"],
        INIT,
    )
    .await;
    assert_eq!(code, Some(4), "{stderr}");
    assert!((900..4000).contains(&elapsed.as_millis()), "{elapsed:?}");
    assert_eq!(stdout, "", "stdout carries frames only");
    let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(error["kind"], "timeout", "{stderr}");
}

/// `--linger 0` does not wait, so an unanswered request is reported at once (exit 4).
#[tokio::test]
async fn linger_zero_with_an_unanswered_request() {
    let agent = Ws::start(|_| vec![]).await;
    let (code, elapsed, _, stderr) = run_with_input(
        &["--quiet", "--agent", &agent.url, "pipe", "--linger", "0"],
        INIT,
    )
    .await;
    assert_eq!(code, Some(4), "{stderr}");
    assert!(elapsed < Duration::from_millis(900), "{elapsed:?}");
}

#[tokio::test]
async fn agent_close_with_nothing_outstanding_is_success() {
    let agent = Ws::start(|text| {
        let frame: Value = serde_json::from_str(text).unwrap();
        vec![
            Out::Text(json!({"jsonrpc": "2.0", "id": frame["id"], "result": {}}).to_string()),
            Out::Close,
        ]
    })
    .await;
    let mut process = Proc::start(&["--quiet", "--agent", &agent.url, "pipe"]);
    process.send(INIT).await;
    // Stdin stays open: the agent's close ends the command.
    assert_eq!(process.frame().await["id"], 1);
    let (code, elapsed, ..) = process.finish().await;
    assert_eq!(code, Some(0));
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}

#[tokio::test]
async fn agent_close_with_a_pending_request_fails() {
    let agent = Ws::start(|_| vec![Out::Close]).await;
    let mut process = Proc::start(&["--quiet", "--agent", &agent.url, "pipe"]);
    process.send(INIT).await;
    let (code, _, stdout, stderr) = process.finish().await;
    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stdout, "");
    let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(error["kind"], "connection", "{stderr}");
}

#[tokio::test]
async fn pipe_failure_leaves_stdout_clean() {
    let (code, _, stdout, stderr) =
        run_with_input(&["--agent", "ws://127.0.0.1:1/", "pipe"], "").await;
    assert_eq!(code, Some(2));
    assert_eq!(stdout, "", "no error JSON on stdout");
    let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(error["ok"], false, "{stderr}");
    assert_eq!(error["kind"], "connection");
}

#[tokio::test]
async fn exec_rejects_a_pipe_line() {
    let agent = answering_agent().await;
    for rejected in ["pipe", "proxy", "serve --script x.toml"] {
        let (code, _, stdout, _) = run_with_input(
            &["--quiet", "--agent", &agent.url, "exec", "caps", rejected],
            "",
        )
        .await;
        assert_eq!(code, Some(1), "{rejected}: {stdout}");
        let error: Value = serde_json::from_str(stdout.trim()).unwrap();
        assert_eq!(error["kind"], "usage");
    }
    assert!(agent.texts().is_empty(), "no line ran: {:?}", agent.texts());
}

#[tokio::test]
async fn line_mode_assigns_ids() {
    let agent = answering_agent().await;
    let (code, _, stdout, _) = run_with_input(
        &["--quiet", "--agent", &agent.url, "pipe", "--rpc"],
        "initialize {\"protocolVersion\":1}\n# a comment\nsession/list\n",
    )
    .await;
    assert_eq!(code, Some(0));
    let sent: Vec<Value> = agent
        .texts()
        .iter()
        .map(|text| serde_json::from_str(text).unwrap())
        .collect();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(
        (sent[0]["id"].clone(), sent[0]["method"].clone()),
        (json!(1), json!("initialize"))
    );
    assert_eq!(sent[0]["params"], json!({"protocolVersion": 1}));
    assert_eq!(
        (sent[1]["id"].clone(), sent[1]["method"].clone()),
        (json!(2), json!("session/list"))
    );
    assert_eq!(sent[1]["params"], json!({}));
    assert_eq!(stdout.lines().count(), 2, "{stdout}");
}

#[tokio::test]
async fn line_mode_passes_raw_frames_through() {
    let agent = answering_agent().await;
    let raw = r#"{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s1"}}"#;
    let (code, ..) =
        run_with_input(&["--quiet", "--agent", &agent.url, "pipe", "--rpc"], raw).await;
    assert_eq!(code, Some(0));
    assert_eq!(agent.texts(), vec![raw.to_owned()]);
}

#[tokio::test]
async fn line_mode_rejects_bad_params() {
    let agent = answering_agent().await;
    let (code, _, stdout, stderr) = run_with_input(
        &["--agent", &agent.url, "pipe", "--rpc"],
        "session/new {bad\nsession/list\n",
    )
    .await;
    assert_eq!(code, Some(0));
    let sent = agent.texts();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let frame: Value = serde_json::from_str(&sent[0]).unwrap();
    assert_eq!(
        (frame["method"].clone(), frame["id"].clone()),
        (json!("session/list"), json!(1))
    );
    assert!(stderr.contains("PARAMS is not JSON"), "{stderr}");
    assert_eq!(stdout.lines().count(), 1);
}

#[tokio::test]
async fn init_then_a_line_mode_session() {
    let address = serve_address(
        "version = 1\n[[rule]]\nmethod = \"session/new\"\nresult = { sessionId = \"s1\" }\n",
    );
    let (code, _, stdout, stderr) = run_with_input(
        &["--quiet", "--spawn", &address, "pipe", "--init", "--rpc"],
        "session/new {\"cwd\":\"/w\",\"mcpServers\":[]}",
    )
    .await;
    assert_eq!(code, Some(0), "{stderr}");
    let frames: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 2, "{stdout}");
    assert_eq!(frames[0]["id"], 1);
    assert_eq!(frames[0]["result"]["protocolVersion"], 1);
    assert_eq!(frames[1]["id"], 2);
    assert_eq!(frames[1]["result"]["sessionId"], "s1");
}

#[tokio::test]
async fn pipe_init_with_a_failed_handshake_fails() {
    let address = serve_address(
        "version = 1\n[[rule]]\nmethod = \"initialize\"\nerror = { code = -32000, message = \"no\" }\n",
    );
    let (code, _, stdout, stderr) =
        run_with_input(&["--quiet", "--spawn", &address, "pipe", "--init"], "").await;
    assert_eq!(code, Some(3), "{stderr}");
    assert_eq!(
        stdout.lines().count(),
        1,
        "the error response is printed: {stdout}"
    );
    let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(error["kind"], "rpc");
}

#[tokio::test]
async fn stdio_to_websocket_proxy_relays_a_call() {
    let agent = answering_agent().await;
    let mut process = Proc::start(&["--quiet", "--agent", &agent.url, "proxy"]);
    process.send(INIT).await;
    assert_eq!(
        process.frame().await,
        json!({"jsonrpc": "2.0", "id": 1, "result": {"ok": true}})
    );
    assert_eq!(agent.texts(), vec![INIT.to_owned()]);
    process.close_stdin();
    let (code, ..) = process.finish().await;
    assert_eq!(code, Some(0));
}

/// Design D9: a one-line frame is forwarded as received, so number spelling and string
/// escapes that a re-serialization would change survive `pipe` and `proxy`.
#[tokio::test]
async fn one_line_frames_are_forwarded_as_received() {
    const REPLY: &str = r#"{"jsonrpc": "2.0", "id": 1, "result": {"n": 1.0, "s": "caf\u00e9"}}"#;
    const CLIENT: &str =
        r#"{"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"v":1e2, "s":"\u00e9"}}"#;
    for command in ["pipe", "proxy"] {
        let agent = Ws::start(|_| vec![Out::Text(REPLY.into())]).await;
        let mut process = Proc::start(&["--quiet", "--agent", &agent.url, command]);
        process.send(CLIENT).await;
        assert_eq!(process.line().await.as_deref(), Some(REPLY), "{command}");
        assert_eq!(agent.texts(), vec![CLIENT.to_owned()], "{command}");
        process.close_stdin();
        let (code, ..) = process.finish().await;
        assert_eq!(code, Some(0), "{command}");
    }
}

#[tokio::test]
async fn public_listener_requires_an_explicit_flag() {
    let (code, _, stdout, stderr) = run_with_input(
        &[
            "--agent",
            "ws://127.0.0.1:1/",
            "proxy",
            "--listen",
            "ws://0.0.0.0:9000/acp",
        ],
        "",
    )
    .await;
    assert_eq!(code, Some(1), "{stderr}");
    assert_eq!(stdout, "");
    assert!(stderr.contains("--listen-public"), "{stderr}");
    assert!(!stderr.contains("listening ws://"), "{stderr}");
}

/// Wait for the `listening ws://…` line on stderr; returns the URL.
async fn listening_url(stderr: &mut ChildStderr) -> (String, BufReader<&mut ChildStderr>) {
    let mut reader = BufReader::new(stderr);
    loop {
        let mut line = String::new();
        let read = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line))
            .await
            .expect("no listening line")
            .unwrap();
        assert!(read > 0, "stderr closed before the listening line");
        if let Some(url) = line.trim().strip_prefix("listening ") {
            return (url.to_owned(), reader);
        }
    }
}

async fn client(
    url: &str,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    tokio_tungstenite::connect_async(url).await.unwrap().0
}

async fn next_text(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> String {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("no frame")
            .expect("closed")
            .unwrap();
        if let Message::Text(text) = message {
            return text.to_string();
        }
    }
}

/// The agent is a `sh` script, so this runs where a Unix shell is.
#[cfg(unix)]
#[tokio::test]
async fn websocket_clients_get_separate_agents() {
    let pids = std::env::temp_dir().join(format!("qmacp-pipe-pids-{}", std::process::id()));
    let _ = std::fs::remove_file(&pids);
    // The agent records its pid and echoes every frame, so a frame shows which agent got it.
    let agent = format!("sh -c 'echo $$ >> {}; exec cat'", pids.display());
    let mut process = Proc::start(&[
        "--spawn",
        &agent,
        "proxy",
        "--listen",
        "ws://127.0.0.1:0/acp",
    ]);
    let mut stderr = process.stderr.take().unwrap();
    let (url, _reader) = listening_url(&mut stderr).await;
    let mut first = client(&url).await;
    let mut second = client(&url).await;
    first
        .send(Message::Text(
            r#"{"jsonrpc":"2.0","method":"from-first"}"#.into(),
        ))
        .await
        .unwrap();
    second
        .send(Message::Text(
            r#"{"jsonrpc":"2.0","method":"from-second"}"#.into(),
        ))
        .await
        .unwrap();
    assert!(next_text(&mut first).await.contains("from-first"));
    assert!(next_text(&mut second).await.contains("from-second"));
    let recorded = std::fs::read_to_string(&pids).unwrap();
    let distinct: std::collections::BTreeSet<&str> = recorded.lines().collect();
    assert_eq!(distinct.len(), 2, "two agent processes: {recorded:?}");
}

const SCRIPT_BYE: &str = "version = 1\n[[rule]]\nmethod = \"_x/bye\"\nclose = true\n";

#[tokio::test]
async fn proxy_closes_downstream_when_upstream_closes() {
    let address = serve_address(SCRIPT_BYE);
    let mut process = Proc::start(&["--quiet", "--spawn", &address, "proxy"]);
    // The client side keeps its stdin open throughout.
    process
        .send(r#"{"jsonrpc":"2.0","id":1,"method":"_x/bye"}"#)
        .await;
    let (code, elapsed, stdout, stderr) = process.finish().await;
    assert_eq!(code, Some(2), "{stderr}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    assert_eq!(stdout, "", "closed without a response");
    let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(error["kind"], "connection", "{stderr}");
}

#[tokio::test]
async fn proxy_exits_when_the_client_side_ends() {
    let address = serve_address("version = 1\n");
    let mut process = Proc::start(&["--quiet", "--spawn", &address, "proxy"]);
    process.send(INIT).await;
    assert_eq!(process.frame().await["id"], 1);
    process.close_stdin();
    let (code, elapsed, _, stderr) = process.finish().await;
    assert_eq!(code, Some(0), "{stderr}");
    assert!(elapsed < Duration::from_secs(8), "{elapsed:?}");
}

#[tokio::test]
async fn listener_survives_one_client_leaving() {
    let address = serve_address("version = 1\n");
    let mut process = Proc::start(&[
        "--spawn",
        &address,
        "proxy",
        "--listen",
        "ws://127.0.0.1:0/acp",
    ]);
    let mut stderr = process.stderr.take().unwrap();
    let (url, _reader) = listening_url(&mut stderr).await;
    let mut first = client(&url).await;
    let mut second = client(&url).await;
    for socket in [&mut first, &mut second] {
        socket.send(Message::Text(INIT.into())).await.unwrap();
        let reply: Value = serde_json::from_str(&next_text(socket).await).unwrap();
        assert_eq!(reply["id"], 1);
    }
    drop(first);
    tokio::time::sleep(Duration::from_millis(300)).await;
    second.send(Message::Text(INIT.into())).await.unwrap();
    let reply: Value = serde_json::from_str(&next_text(&mut second).await).unwrap();
    assert_eq!(reply["id"], 1, "the other client keeps working");
    let mut third = client(&url).await;
    third.send(Message::Text(INIT.into())).await.unwrap();
    let reply: Value = serde_json::from_str(&next_text(&mut third).await).unwrap();
    assert_eq!(reply["id"], 1, "a third client can connect");
    assert!(
        process.child.try_wait().unwrap().is_none(),
        "still listening"
    );
}
