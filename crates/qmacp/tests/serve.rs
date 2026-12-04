//! `qmacp serve` driven through its own stdin and stdout, and through a WebSocket listener.

use std::process::Stdio;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio_tungstenite::tungstenite::Message;

fn script_file(text: &str) -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("qmacp-serve-{}-{n}.toml", std::process::id()));
    std::fs::write(&path, text).unwrap();
    path
}

fn serve_command(script: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qmacp"));
    command
        .args(["--quiet", "serve", "--script"])
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("QMACP_CONFIG_DIR", std::env::temp_dir())
        .env_remove("QMACP_AGENT");
    command
}

struct Served {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl Served {
    fn start(script: &str) -> Self {
        let path = script_file(script);
        let mut child = serve_command(&path).spawn().unwrap();
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    async fn send(&mut self, frame: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
        stdin.flush().await.unwrap();
    }

    /// The next stdout line, or `None` at EOF.
    async fn line(&mut self) -> Option<String> {
        let mut line = String::new();
        let read = tokio::time::timeout(Duration::from_secs(5), self.stdout.read_line(&mut line))
            .await
            .expect("timed out waiting for serve output")
            .unwrap();
        (read > 0).then(|| line.trim_end().to_owned())
    }

    async fn frame(&mut self) -> Value {
        let line = self.line().await.expect("serve closed stdout");
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("not JSON: {line}"))
    }

    async fn status(mut self) -> Option<i32> {
        drop(self.stdin.take());
        tokio::time::timeout(Duration::from_secs(5), self.child.wait())
            .await
            .expect("serve did not exit")
            .unwrap()
            .code()
    }
}

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

#[tokio::test]
async fn serve_answers_a_scripted_method() {
    let mut served = Served::start(
        "version = 1\n[[rule]]\nmethod = \"session/new\"\nresult = {sessionId = \"s1\"}\n",
    );
    served.send(request(7, "session/new", json!({}))).await;
    assert_eq!(
        served.frame().await,
        json!({"jsonrpc": "2.0", "id": 7, "result": {"sessionId": "s1"}})
    );
    assert_eq!(served.status().await, Some(0));
}

#[tokio::test]
async fn serve_answers_initialize_by_default() {
    let mut served = Served::start("version = 1\n");
    served
        .send(request(1, "initialize", json!({"protocolVersion": 1})))
        .await;
    let reply = served.frame().await;
    assert_eq!(reply["result"]["protocolVersion"], 1);
    assert_eq!(reply["result"]["agentInfo"]["name"], "qmacp-serve");
}

#[tokio::test]
async fn invalid_script_is_rejected_before_listening() {
    let path = script_file(
        "version = 1\n[[rule]]\nmethod = \"a\"\nresult = 1\nerror = {code = 1, message = \"m\"}\n",
    );
    let output = serve_command(&path)
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "stdout must stay clean");
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["kind"], "usage");
    assert!(
        error["error"].as_str().unwrap().contains("exactly one"),
        "{error}"
    );
}

#[tokio::test]
async fn first_matching_rule_wins() {
    let mut served = Served::start(
        "version = 1\n\
         [[rule]]\nmethod = \"session/prompt\"\nresult = \"first\"\n\
         [[rule]]\nmethod = \"session/prompt\"\nresult = \"second\"\n[rule.match]\n\"/sessionId\" = \"s2\"\n",
    );
    served
        .send(request(1, "session/prompt", json!({"sessionId": "s2"})))
        .await;
    assert_eq!(served.frame().await["result"], "first");
}

#[tokio::test]
async fn match_tables_select_among_rules_with_the_same_method() {
    let mut served = Served::start(
        "version = 1\n\
         [[rule]]\nmethod = \"session/prompt\"\nresult = \"second\"\n[rule.match]\n\"/sessionId\" = \"s2\"\n\
         [[rule]]\nmethod = \"session/prompt\"\nresult = \"other\"\n",
    );
    served
        .send(request(1, "session/prompt", json!({"sessionId": "s2"})))
        .await;
    served
        .send(request(2, "session/prompt", json!({"sessionId": "s3"})))
        .await;
    assert_eq!(served.frame().await["result"], "second");
    assert_eq!(served.frame().await["result"], "other");
}

#[tokio::test]
async fn prefix_rule_matches_a_method_family() {
    let mut served = Served::start(
        "version = 1\n[[rule]]\nmethod = \"_querymt/*\"\nerror = {code = -32601, message = \"scripted\"}\n",
    );
    served
        .send(request(1, "_querymt/profiles", json!({})))
        .await;
    let reply = served.frame().await;
    assert_eq!(reply["error"]["code"], -32601);
    assert_eq!(reply["error"]["message"], "scripted");
}

#[tokio::test]
async fn unscripted_method_gets_method_not_found() {
    let mut served = Served::start("version = 1\n");
    served.send(request(1, "nope/never", json!({}))).await;
    assert_eq!(served.frame().await["error"]["code"], -32601);
    // A notification nobody handles is ignored: the next answer is for the next request.
    served
        .send(json!({"jsonrpc": "2.0", "method": "nope/note"}))
        .await;
    served.send(request(2, "nope/again", json!({}))).await;
    assert_eq!(served.frame().await["id"], 2);
}

#[tokio::test]
async fn no_reply_rule_leaves_the_request_unanswered() {
    let mut served = Served::start(
        "version = 1\n[[rule]]\nmethod = \"_x/slow\"\nno_reply = true\n\
         [[rule]]\nmethod = \"_x/other\"\nresult = 1\n",
    );
    served.send(request(1, "_x/slow", json!({}))).await;
    served.send(request(2, "_x/other", json!({}))).await;
    assert_eq!(served.frame().await["id"], 2);
}

#[tokio::test]
async fn close_rule_drops_the_connection() {
    let mut served = Served::start("version = 1\n[[rule]]\nmethod = \"_x/bye\"\nclose = true\n");
    served.send(request(1, "_x/bye", json!({}))).await;
    assert_eq!(
        served.line().await,
        None,
        "stdout is closed without a response"
    );
    assert_eq!(served.status().await, Some(0));
}

#[tokio::test]
async fn exit_rule_ends_serve_with_a_status() {
    let mut served = Served::start("version = 1\n[[rule]]\nmethod = \"initialize\"\nexit = 1\n");
    served.send(request(1, "initialize", json!({}))).await;
    assert_eq!(served.line().await, None);
    assert_eq!(served.status().await, Some(1));
}

#[tokio::test]
async fn serve_sends_rule_notifications_before_the_result() {
    let mut served = Served::start(
        "version = 1\n[[rule]]\nmethod = \"session/prompt\"\nresult = {stopReason = \"end_turn\"}\n\
         notifications = [{method = \"session/update\", params = {sessionId = \"s1\"}}]\n",
    );
    served.send(request(3, "session/prompt", json!({}))).await;
    let first = served.frame().await;
    assert_eq!(first["method"], "session/update");
    assert_eq!(first["jsonrpc"], "2.0");
    assert_eq!(served.frame().await["id"], 3);
}

#[tokio::test]
async fn delay_rule_answers_late() {
    let mut served =
        Served::start("version = 1\n[[rule]]\nmethod = \"_x/late\"\nresult = 1\ndelay_ms = 500\n");
    let started = Instant::now();
    served.send(request(1, "_x/late", json!({}))).await;
    served.frame().await;
    assert!(started.elapsed() >= Duration::from_millis(500));
}

#[tokio::test]
async fn raw_rule_writes_a_non_json_line() {
    let mut served = Served::start(
        "version = 1\n[[rule]]\nmethod = \"initialize\"\nraw = [\"starting...\"]\nresult = {protocolVersion = 1}\n",
    );
    served.send(request(1, "initialize", json!({}))).await;
    assert_eq!(served.line().await.as_deref(), Some("starting..."));
    assert_eq!(served.frame().await["id"], 1);
}

#[tokio::test]
async fn serve_sends_an_agent_to_client_request_and_waits() {
    let mut served = Served::start(
        "version = 1\n[[rule]]\nmethod = \"session/prompt\"\nresult = {stopReason = \"end_turn\"}\n\
         requests = [{method = \"session/request_permission\", params = {sessionId = \"{params:/sessionId}\"}}]\n",
    );
    served
        .send(request(5, "session/prompt", json!({"sessionId": "s1"})))
        .await;
    let ask = served.frame().await;
    assert_eq!(ask["id"], "serve-1");
    assert_eq!(ask["method"], "session/request_permission");
    // The response waits for the client's answer.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), served.line())
            .await
            .is_err()
    );
    served
        .send(json!({"jsonrpc": "2.0", "id": "serve-1", "result": {"outcome": {"outcome": "cancelled"}}}))
        .await;
    let reply = served.frame().await;
    assert_eq!(reply["id"], 5);
    assert_eq!(reply["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn params_placeholder_is_substituted() {
    let mut served = Served::start(
        "version = 1\n[[rule]]\nmethod = \"session/prompt\"\nresult = {echo = \"{id}\"}\n\
         notifications = [{method = \"session/update\", params = {sessionId = \"{params:/sessionId}\", other = \"{params:/missing}\"}}]\n",
    );
    served
        .send(request(9, "session/prompt", json!({"sessionId": "s9"})))
        .await;
    let note = served.frame().await;
    assert_eq!(note["params"], json!({"sessionId": "s9", "other": null}));
    assert_eq!(served.frame().await["result"]["echo"], 9);
}

#[tokio::test]
async fn listener_reports_the_chosen_port() {
    let path = script_file(
        "version = 1\n[[rule]]\nmethod = \"session/new\"\nresult = {sessionId = \"s1\"}\n",
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_qmacp"))
        .args(["serve", "--listen", "ws://127.0.0.1:0/acp", "--script"])
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("QMACP_CONFIG_DIR", std::env::temp_dir())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), stderr.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let address = line
        .trim()
        .strip_prefix("listening ")
        .unwrap_or_else(|| panic!("unexpected line: {line}"));
    assert!(address.starts_with("ws://127.0.0.1:"), "{address}");
    assert!(!address.starts_with("ws://127.0.0.1:0/"), "{address}");

    let (mut socket, _) = tokio_tungstenite::connect_async(address).await.unwrap();
    socket
        .send(Message::Text(
            request(1, "session/new", json!({})).to_string().into(),
        ))
        .await
        .unwrap();
    let Message::Text(reply) = socket.next().await.unwrap().unwrap() else {
        panic!("expected a text frame");
    };
    let reply: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(reply["result"], json!({"sessionId": "s1"}));
}

#[tokio::test]
async fn listener_trace_numbers_each_client() {
    let path = script_file(
        "version = 1\n[[rule]]\nmethod = \"session/new\"\nresult = {sessionId = \"s1\"}\n",
    );
    let trace = std::env::temp_dir().join(format!("qmacp-serve-n-{}.ndjson", std::process::id()));
    let _ = std::fs::remove_file(&trace);
    let mut child = Command::new(env!("CARGO_BIN_EXE_qmacp"))
        .arg("--trace")
        .arg(&trace)
        .args(["serve", "--listen", "ws://127.0.0.1:0/acp", "--script"])
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("QMACP_CONFIG_DIR", std::env::temp_dir())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), stderr.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let address = line.trim().strip_prefix("listening ").unwrap().to_owned();
    for id in 1..=2 {
        let (mut socket, _) = tokio_tungstenite::connect_async(&address).await.unwrap();
        socket
            .send(Message::Text(
                request(id, "session/new", json!({})).to_string().into(),
            ))
            .await
            .unwrap();
        let Message::Text(_) = socket.next().await.unwrap().unwrap() else {
            panic!("expected a text frame");
        };
    }
    let records: Vec<Value> = std::fs::read_to_string(&trace)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let seen: Vec<_> = records
        .iter()
        .map(|record| {
            (
                record["conn"].as_str().unwrap(),
                record["n"].as_u64().unwrap(),
                record["dir"].as_str().unwrap(),
                record["frame"]["id"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("client", 1, "in", 1),
            ("client", 1, "out", 1),
            ("client", 2, "in", 2),
            ("client", 2, "out", 2),
        ],
        "{records:?}"
    );
    let _ = std::fs::remove_file(trace);
}

#[tokio::test]
async fn listener_keeps_accepting_while_a_client_stalls_its_handshake() {
    let path = script_file(
        "version = 1\n[[rule]]\nmethod = \"session/new\"\nresult = {sessionId = \"s1\"}\n",
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_qmacp"))
        .args(["serve", "--listen", "ws://127.0.0.1:0/acp", "--script"])
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("QMACP_CONFIG_DIR", std::env::temp_dir())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), stderr.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let address = line.trim().strip_prefix("listening ").unwrap().to_owned();
    // A TCP client that never sends its WebSocket handshake, kept open.
    let host_port = address
        .strip_prefix("ws://")
        .and_then(|rest| rest.split('/').next())
        .unwrap();
    let _stalled = tokio::net::TcpStream::connect(host_port).await.unwrap();
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(&address),
    )
    .await
    .expect("a stalled client must not block the next one")
    .unwrap();
    socket
        .send(Message::Text(
            request(1, "session/new", json!({})).to_string().into(),
        ))
        .await
        .unwrap();
    let Message::Text(reply) = socket.next().await.unwrap().unwrap() else {
        panic!("expected a text frame");
    };
    let reply: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(reply["result"], json!({"sessionId": "s1"}));
}
