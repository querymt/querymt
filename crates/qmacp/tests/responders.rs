//! Responders (`--reply*`), `--reply-exec` and `--permission ask` against an agent that sends
//! requests to the client.

use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio_tungstenite::{accept_async, tungstenite::Message};

/// What the agent saw of its inbound requests.
struct Outcome {
    /// The client's responses to the agent's requests, in arrival order.
    answers: Vec<Value>,
    /// From sending the requests to receiving the last answer.
    elapsed: Duration,
}

/// A WebSocket agent. When the client sends `_x/m` it sends `requests`, waits for one answer
/// each, then answers `_x/m`, so a `call _x/m` command stays open until its replies are in.
struct InboundServer {
    url: String,
    task: JoinHandle<Outcome>,
}

impl InboundServer {
    async fn start(requests: Vec<Value>) -> Self {
        Self::start_on(requests, "_x/m").await
    }

    /// Like `start`, but the requests are sent when the client sends `trigger`; with
    /// `"initialize"`, right after the `initialize` result.
    async fn start_on(requests: Vec<Value>, trigger: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            let mut answers = Vec::new();
            let mut elapsed = Duration::ZERO;
            while let Some(Ok(message)) = socket.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                let message: Value = serde_json::from_str(&text).unwrap();
                if message.get("method").is_none() {
                    continue;
                }
                let method = message["method"].as_str().unwrap();
                if method == "initialize" {
                    let result = json!({"protocolVersion": 1, "agentCapabilities": {}});
                    let reply = json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
                    socket
                        .send(Message::Text(reply.to_string().into()))
                        .await
                        .unwrap();
                }
                let result = match method {
                    "initialize" if trigger != "initialize" => continue,
                    "initialize" => {
                        let started = Instant::now();
                        for request in &requests {
                            socket
                                .send(Message::Text(request.to_string().into()))
                                .await
                                .unwrap();
                        }
                        while answers.len() < requests.len() {
                            let Some(Ok(Message::Text(text))) = socket.next().await else {
                                break;
                            };
                            let frame: Value = serde_json::from_str(&text).unwrap();
                            if frame.get("method").is_none() {
                                answers.push(frame);
                            }
                        }
                        elapsed = started.elapsed();
                        continue;
                    }
                    "_x/m" => {
                        let started = Instant::now();
                        for request in &requests {
                            socket
                                .send(Message::Text(request.to_string().into()))
                                .await
                                .unwrap();
                        }
                        while answers.len() < requests.len() {
                            let Some(Ok(Message::Text(text))) = socket.next().await else {
                                break;
                            };
                            let frame: Value = serde_json::from_str(&text).unwrap();
                            if frame.get("method").is_none() {
                                answers.push(frame);
                            }
                        }
                        elapsed = started.elapsed();
                        json!({"done": true})
                    }
                    _ => json!({}),
                };
                let reply = json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
                socket
                    .send(Message::Text(reply.to_string().into()))
                    .await
                    .unwrap();
            }
            Outcome { answers, elapsed }
        });
        Self { url, task }
    }

    async fn finish(self) -> Outcome {
        tokio::time::timeout(Duration::from_secs(10), self.task)
            .await
            .unwrap()
            .unwrap()
    }
}

fn cli() -> Command {
    let dir = std::env::temp_dir().join(format!("qmacp-responders-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_qmacp"));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("QMACP_CONFIG_DIR", dir)
        .env_remove("QMACP_AGENT")
        .env_remove("QMACP_EXT_PATH");
    command
}

async fn run(command: &mut Command) -> Output {
    tokio::time::timeout(Duration::from_secs(20), command.output())
        .await
        .expect("qmacp timed out")
        .unwrap()
}

fn request(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `qmacp [--quiet] --url URL <extra> call _x/m`, expecting a clean exit.
async fn call_with(server: &InboundServer, extra: &[&str], quiet: bool) -> Output {
    let mut command = cli();
    if quiet {
        command.arg("--quiet");
    }
    command.args(["--url", &server.url]).args(extra);
    command.args(["call", "_x/m"]);
    run(&mut command).await
}

fn permission_request(id: i64) -> Value {
    request(
        id,
        "session/request_permission",
        json!({
            "sessionId": "s1",
            "toolCall": {"toolCallId": "t1"},
            "options": [{"optionId": "yes", "name": "Yes", "kind": "allow_once"}],
        }),
    )
}

fn temp_file(name: &str, content: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("qmacp-responders-{}-{name}", std::process::id()));
    std::fs::write(&path, content).unwrap();
    path
}

#[tokio::test]
async fn custom_client_method_is_answered_from_a_file() {
    let file = temp_file("ws.json", r#"{"files":["a.rs"]}"#);
    let server = InboundServer::start(vec![request(11, "_workspace/query", json!({}))]).await;
    let reply = format!("_workspace/query=@{}", file.display());
    let output = call_with(&server, &["--reply", &reply], true).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let outcome = server.finish().await;
    assert_eq!(outcome.answers[0]["id"], 11);
    assert_eq!(outcome.answers[0]["result"], json!({"files": ["a.rs"]}));
}

#[tokio::test]
async fn responder_overrides_permission_policy() {
    let server = InboundServer::start(vec![permission_request(12)]).await;
    let output = call_with(
        &server,
        &["--reply-error", "session/request_permission=-32000:denied"],
        true,
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let answer = &server.finish().await.answers[0];
    assert_eq!(answer["error"]["code"], -32000);
    assert_eq!(answer["error"]["message"], "denied");
    assert!(answer.get("result").is_none());
}

#[tokio::test]
async fn prefix_responder_answers_a_method_family() {
    let server = InboundServer::start(vec![request(13, "fs/read_text_file", json!({}))]).await;
    let output = call_with(&server, &["--reply", r#"fs/*={"content":""}"#], true).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        server.finish().await.answers[0]["result"],
        json!({"content": ""})
    );
}

#[tokio::test]
async fn exact_responder_wins_over_a_prefix() {
    let server = InboundServer::start(vec![request(14, "fs/write_text_file", json!({}))]).await;
    let output = call_with(
        &server,
        &[
            "--reply",
            r#"fs/*={"content":""}"#,
            "--reply-error",
            "fs/write_text_file=-32000:read only",
        ],
        true,
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let answer = &server.finish().await.answers[0];
    assert_eq!(answer["error"]["code"], -32000);
    assert_eq!(answer["error"]["message"], "read only");
}

#[tokio::test]
async fn reply_echoes_a_request_field() {
    let server = InboundServer::start(vec![request(15, "_x/ask", json!({"q": 7}))]).await;
    let output = call_with(
        &server,
        &[
            "--reply",
            r#"_x/ask={"echo":"{params:/q}","note":"q={params:/q}"}"#,
        ],
        true,
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        server.finish().await.answers[0]["result"],
        json!({"echo": 7, "note": "q={params:/q}"})
    );
}

#[tokio::test]
async fn unhandled_client_request_still_gets_method_not_found() {
    let server = InboundServer::start(vec![request(16, "fs/read_text_file", json!({}))]).await;
    let output = call_with(&server, &[], true).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(server.finish().await.answers[0]["error"]["code"], -32601);
    assert!(text(&output.stderr).is_empty(), "{output:?}");
}

#[tokio::test]
async fn unhandled_request_is_reported_on_stderr() {
    let server = InboundServer::start(vec![request(17, "fs/read_text_file", json!({}))]).await;
    let output = call_with(&server, &[], false).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    server.finish().await;
    assert!(
        text(&output.stderr).contains("fs/read_text_file"),
        "{output:?}"
    );
    assert!(!text(&output.stdout).contains("fs/read_text_file"));
}

#[tokio::test]
async fn responder_flags_with_a_duplicate_method_are_rejected_before_connecting() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let output = run(cli().args([
        "--url",
        &url,
        "--reply",
        "_x/m=1",
        "--reply-error",
        "_x/m=-1",
        "call",
        "_x/m",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(text(&output.stdout).contains("\"kind\":\"usage\""));
    let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(accepted.is_err(), "qmacp connected");
}

#[cfg(unix)]
mod exec {
    use super::*;

    #[tokio::test]
    async fn program_output_becomes_the_result() {
        let server = InboundServer::start(vec![request(21, "_x/ask", json!({"q": 1}))]).await;
        let output = call_with(&server, &["--reply-exec", "_x/ask=cat"], true).await;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(
            server.finish().await.answers[0]["result"],
            json!({"method": "_x/ask", "params": {"q": 1}})
        );
    }

    /// `--reply-exec` for `_x/ask` that writes its pid to `pid_file` and then sleeps.
    fn sleeping_program(pid_file: &std::path::Path) -> String {
        format!(
            "_x/ask=sh -c \"echo $$ > {}; exec sleep 30.7\"",
            pid_file.display()
        )
    }

    /// The pid the reply program wrote, once it has started.
    async fn program_pid(pid_file: &std::path::Path) -> i32 {
        for _ in 0..100 {
            if let Some(pid) = std::fs::read_to_string(pid_file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the reply program did not start");
    }

    /// Wait until `pid` no longer runs (gone, or a zombie waiting to be reaped).
    async fn assert_stopped(pid: i32) {
        let mut state = String::new();
        for _ in 0..30 {
            let ps = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .unwrap();
            state = text(&ps.stdout).trim().to_owned();
            if state.is_empty() || state.starts_with('Z') {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the reply program {pid} outlived qmacp: {state}");
    }

    /// The signal-path scenario: SIGTERM sent to qmacp's pid alone, while a reply program runs.
    #[tokio::test]
    async fn running_program_is_stopped_when_qmacp_is_terminated() {
        let pid_file = temp_file("signal.pid", "");
        std::fs::remove_file(&pid_file).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
        let agent = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            while let Some(Ok(message)) = socket.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                let message: Value = serde_json::from_str(&text).unwrap();
                match message["method"].as_str() {
                    Some("initialize") => {
                        let reply = json!({"jsonrpc": "2.0", "id": message["id"],
                            "result": {"protocolVersion": 1, "agentCapabilities": {}}});
                        socket
                            .send(Message::Text(reply.to_string().into()))
                            .await
                            .unwrap();
                    }
                    // Ask the client and never answer its call.
                    Some("_x/m") => {
                        let ask = request(27, "_x/ask", json!({}));
                        socket
                            .send(Message::Text(ask.to_string().into()))
                            .await
                            .unwrap();
                    }
                    _ => {}
                }
            }
        });
        let program = sleeping_program(&pid_file);
        let mut qmacp = cli()
            .args(["--quiet", "--url", &url, "--reply-exec", &program])
            .args(["call", "_x/m"])
            .spawn()
            .unwrap();
        let pid = program_pid(&pid_file).await;
        let qmacp_pid = qmacp.id().unwrap() as i32;
        // SAFETY: sending SIGTERM to the qmacp child this test started.
        unsafe {
            libc::kill(qmacp_pid, libc::SIGTERM);
        }
        let status = tokio::time::timeout(Duration::from_secs(20), qmacp.wait())
            .await
            .expect("qmacp did not exit")
            .unwrap();
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGTERM),
            "{status:?}"
        );
        agent.abort();
        assert_stopped(pid).await;
        let _ = std::fs::remove_file(&pid_file);
    }

    /// The command ends while a reply program is still running: qmacp stops the program before
    /// it exits instead of leaving it behind.
    #[tokio::test]
    async fn running_program_is_stopped_when_the_command_ends() {
        let pid_file = temp_file("ends.pid", "");
        std::fs::remove_file(&pid_file).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
        let agent = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            while let Some(Ok(message)) = socket.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                let message: Value = serde_json::from_str(&text).unwrap();
                let Some(method) = message["method"].as_str() else {
                    continue;
                };
                let mut frames = Vec::new();
                match method {
                    "initialize" => {
                        frames.push(json!({"protocolVersion": 1, "agentCapabilities": {}}))
                    }
                    // Ask the client, then answer its call at once, without waiting.
                    "_x/m" => {
                        let ask = request(26, "_x/ask", json!({}));
                        socket
                            .send(Message::Text(ask.to_string().into()))
                            .await
                            .unwrap();
                        // Long enough for the program to start, far shorter than it runs.
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        frames.push(json!({"done": true}));
                    }
                    _ => continue,
                }
                for result in frames {
                    let reply = json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
                    socket
                        .send(Message::Text(reply.to_string().into()))
                        .await
                        .unwrap();
                }
            }
        });
        let program = sleeping_program(&pid_file);
        let output = run(cli().args([
            "--quiet",
            "--url",
            &url,
            "--reply-exec",
            &program,
            "call",
            "_x/m",
        ]))
        .await;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        agent.abort();
        // Killed before qmacp exited; give the system a moment to reap it.
        assert_stopped(program_pid(&pid_file).await).await;
        let _ = std::fs::remove_file(&pid_file);
    }

    #[tokio::test]
    async fn failing_program_yields_internal_error() {
        let server = InboundServer::start(vec![request(22, "_x/ask", json!({}))]).await;
        let output = call_with(&server, &["--reply-exec", "_x/ask=false"], true).await;
        // The command continues and finishes.
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(text(&output.stdout).trim(), r#"{"done":true}"#);
        assert_eq!(server.finish().await.answers[0]["error"]["code"], -32603);
    }

    #[tokio::test]
    async fn slow_program_is_cut_off_by_the_reply_timeout() {
        let server = InboundServer::start(vec![request(23, "_x/ask", json!({}))]).await;
        let output = call_with(
            &server,
            &["--reply-timeout", "1", "--reply-exec", "_x/ask=sleep 30.5"],
            true,
        )
        .await;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let outcome = server.finish().await;
        assert_eq!(outcome.answers[0]["error"]["code"], -32603);
        assert!(
            outcome.elapsed >= Duration::from_millis(900)
                && outcome.elapsed < Duration::from_secs(5),
            "{:?}",
            outcome.elapsed
        );
        let ps = std::process::Command::new("ps")
            .args(["-eo", "args"])
            .output()
            .unwrap();
        assert!(
            !text(&ps.stdout).contains("sleep 30.5"),
            "the program is still running"
        );
    }

    #[tokio::test]
    async fn two_requests_run_their_programs_at_the_same_time() {
        let server = InboundServer::start(vec![
            request(24, "_x/ask", json!({})),
            request(25, "_x/ask", json!({})),
        ])
        .await;
        let output = call_with(
            &server,
            &["--reply-exec", "_x/ask=sh -c 'sleep 1; echo null'"],
            true,
        )
        .await;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let outcome = server.finish().await;
        assert_eq!(outcome.answers.len(), 2);
        assert!(outcome.answers.iter().all(|a| a["result"].is_null()));
        assert!(
            outcome.elapsed >= Duration::from_millis(900)
                && outcome.elapsed < Duration::from_millis(1800),
            "{:?}",
            outcome.elapsed
        );
    }
}

/// `listen --count 1` exits only after the reply of a slow responder was written.
#[cfg(unix)]
#[tokio::test]
async fn listen_waits_for_a_spawned_reply_before_exiting() {
    let server =
        InboundServer::start_on(vec![request(31, "_x/ask", json!({}))], "initialize").await;
    let output = run(cli().args([
        "--quiet",
        "--url",
        &server.url,
        "--reply-exec",
        "_x/ask=sh -c 'sleep 1; echo 7'",
        "listen",
        "--count",
        "1",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(text(&output.stdout).contains("_x/ask"), "{output:?}");
    let outcome = server.finish().await;
    assert_eq!(outcome.answers[0]["result"], json!(7));
}

/// Runs `qmacp` in a new session, so it has no controlling terminal.
#[cfg(unix)]
async fn run_without_terminal(command: &mut Command) -> Output {
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    run(command).await
}

#[cfg(unix)]
#[tokio::test]
async fn ask_without_a_terminal_is_a_usage_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let output =
        run_without_terminal(cli().args(["--url", &url, "--permission", "ask", "call", "_x/m"]))
            .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        text(&output.stdout).contains("\"kind\":\"usage\""),
        "{output:?}"
    );
    assert!(
        text(&output.stdout).contains("needs a terminal"),
        "{output:?}"
    );
    let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(accepted.is_err(), "qmacp connected");
}

#[cfg(unix)]
#[tokio::test]
async fn ask_from_the_config_file_takes_the_same_path() {
    let dir = std::env::temp_dir().join(format!("qmacp-ask-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.toml"),
        "version = 1\n[defaults]\npermission = \"ask\"\n",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let output = run_without_terminal(
        cli()
            .env("QMACP_CONFIG_DIR", &dir)
            .args(["--url", &url, "call", "_x/m"]),
    )
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        text(&output.stdout).contains("needs a terminal"),
        "{output:?}"
    );
    let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(accepted.is_err(), "qmacp connected");
}
