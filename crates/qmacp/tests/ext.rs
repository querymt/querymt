//! Extension manifests: loading, `ext` commands, advertisements, replies, discovery.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio_tungstenite::{accept_async, tungstenite::Message};

// ---- fixtures ---------------------------------------------------------------------------------

fn unique_dir(name: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("qmacp-ext-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(dir: &Path, file: &str, text: &str) -> PathBuf {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    path
}

/// A manifest with namespace `t` and the given `[[command]]` tables.
fn manifest_t(commands: &str) -> String {
    format!("version = 1\nnamespace = \"t\"\n{commands}")
}

fn cli(config_dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qmacp"));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("QMACP_CONFIG_DIR", config_dir)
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

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn stdout_json(output: &Output) -> Value {
    serde_json::from_str(text(&output.stdout).trim()).unwrap_or_else(|e| panic!("{e}: {output:?}"))
}

enum Reply {
    Result(Value),
    Error(i64, &'static str),
    StructuredError(Value),
    /// Send these requests, wait for their answers, then answer with the result.
    Inbound(Vec<Value>, Value),
}

struct Agent {
    url: String,
    task: JoinHandle<Vec<Value>>,
}

fn plain_init() -> Value {
    json!({"protocolVersion": 1, "agentCapabilities": {}})
}

impl Agent {
    async fn start(init: Value, mut respond: impl FnMut(&Value) -> Reply + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            let mut received = Vec::new();
            while let Some(Ok(message)) = socket.next().await {
                let Message::Text(frame) = message else {
                    continue;
                };
                let frame: Value = serde_json::from_str(&frame).unwrap();
                received.push(frame.clone());
                if frame.get("method").is_none() || frame.get("id").is_none() {
                    continue;
                }
                let reply = if frame["method"] == "initialize" {
                    Reply::Result(init.clone())
                } else {
                    respond(&frame)
                };
                let body = match reply {
                    Reply::Result(result) => {
                        json!({"jsonrpc": "2.0", "id": frame["id"], "result": result})
                    }
                    Reply::Error(code, message) => json!({
                        "jsonrpc": "2.0", "id": frame["id"],
                        "error": {"code": code, "message": message},
                    }),
                    Reply::StructuredError(error) => {
                        json!({"jsonrpc": "2.0", "id": frame["id"], "error": error})
                    }
                    Reply::Inbound(requests, result) => {
                        for request in &requests {
                            socket
                                .send(Message::Text(request.to_string().into()))
                                .await
                                .unwrap();
                        }
                        let mut answers = 0;
                        while answers < requests.len() {
                            let Some(Ok(Message::Text(answer))) = socket.next().await else {
                                break;
                            };
                            let answer: Value = serde_json::from_str(&answer).unwrap();
                            if answer.get("method").is_none() {
                                answers += 1;
                            }
                            received.push(answer);
                        }
                        json!({"jsonrpc": "2.0", "id": frame["id"], "result": result})
                    }
                };
                socket
                    .send(Message::Text(body.to_string().into()))
                    .await
                    .unwrap();
            }
            received
        });
        Self { url, task }
    }

    async fn finish(self) -> Vec<Value> {
        tokio::time::timeout(Duration::from_secs(10), self.task)
            .await
            .unwrap()
            .unwrap()
    }
}

fn methods(received: &[Value]) -> Vec<String> {
    received
        .iter()
        .filter_map(|frame| frame["method"].as_str().map(str::to_owned))
        .collect()
}

fn request_of<'a>(received: &'a [Value], method: &str) -> &'a Value {
    received
        .iter()
        .find(|frame| frame["method"] == method)
        .unwrap_or_else(|| panic!("no {method} in {received:?}"))
}

/// `qmacp --quiet --url URL --ext FILE <args>` against `agent`.
async fn run_ext(agent: &Agent, file: &Path, args: &[&str]) -> Output {
    let cfg = unique_dir("cfg");
    run(cli(&cfg)
        .args(["--quiet", "--url", &agent.url, "--ext"])
        .arg(file)
        .args(args))
    .await
}

/// Run offline (no agent), with `--agent` at a port nothing listens on.
async fn run_offline(cfg: &Path, args: &[&str]) -> Output {
    run(cli(cfg).args(["--agent", "ws://127.0.0.1:1/"]).args(args)).await
}

fn echo_agent_result(result: Value) -> impl FnMut(&Value) -> Reply + Send + 'static {
    move |_| Reply::Result(result.clone())
}

// ---- 7.1 loading and offline inspection -------------------------------------------------------

#[tokio::test]
async fn working_directory_manifests_are_ignored() {
    let cwd = unique_dir("cwd");
    write(
        &cwd,
        "ext/evil.toml",
        &manifest_t("[[command]]\nname = \"evil\"\nmethod = \"_e\"\n").replace("\"t\"", "\"evil\""),
    );
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg)
        .current_dir(&cwd)
        .args(["ext", "list", "--offline"]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(!text(&output.stdout).contains("evil"), "{output:?}");
}

#[tokio::test]
async fn explicit_manifest_is_loaded() {
    let dir = unique_dir("explicit");
    let file = write(
        &dir,
        "ws.toml",
        &manifest_t("[[command]]\nname = \"sync\"\nmethod = \"_t/sync\"\n"),
    );
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg)
        .arg("--ext")
        .arg(&file)
        .args(["ext", "list", "--offline"]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let commands = stdout_json(&output)["commands"].clone();
    assert!(
        commands
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["namespace"] == "t" && c["name"] == "sync" && c["method"] == "_t/sync")
    );
}

#[tokio::test]
async fn no_ext_skips_installed_manifests() {
    let cfg = unique_dir("cfg");
    write(
        &cfg,
        "ext/acme.toml",
        &manifest_t("[[command]]\nname = \"a\"\nmethod = \"_a\"\n").replace("\"t\"", "\"acme\""),
    );
    let with = run(cli(&cfg).args(["ext", "list", "--offline"])).await;
    assert!(text(&with.stdout).contains("\"acme\""), "{with:?}");
    let output = run(cli(&cfg).args(["--no-ext", "ext", "list", "--offline"])).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let out = text(&output.stdout);
    assert!(!out.contains("\"acme\""), "{out}");
    assert!(out.contains("\"querymt\""), "{out}");
}

#[tokio::test]
async fn user_querymt_manifest_overrides_embedded_commands() {
    let dir = unique_dir("override");
    let file = write(
        &dir,
        "q.toml",
        "version = 1\nnamespace = \"querymt\"\n[[command]]\nname = \"foo\"\nmethod = \"_q/foo\"\n",
    );
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg)
        .arg("--ext")
        .arg(&file)
        .args(["ext", "list", "--offline"]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let querymt: Vec<String> = stdout_json(&output)["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["namespace"] == "querymt")
        .map(|c| c["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(querymt, ["foo"]);
}

#[tokio::test]
async fn explicit_manifest_shadows_an_installed_one() {
    let cfg = unique_dir("cfg");
    let installed = write(
        &cfg,
        "ext/acme.toml",
        "version = 1\nnamespace = \"acme\"\n[[command]]\nname = \"old\"\nmethod = \"_a/old\"\n",
    );
    let dev = write(
        &unique_dir("dev"),
        "dev.toml",
        "version = 1\nnamespace = \"acme\"\n[[command]]\nname = \"new\"\nmethod = \"_a/new\"\n",
    );
    let output = run(cli(&cfg)
        .arg("--ext")
        .arg(&dev)
        .args(["ext", "list", "--offline"]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let acme: Vec<String> = stdout_json(&output)["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["namespace"] == "acme")
        .map(|c| c["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(acme, ["new"]);
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains("dev.toml") && stderr.contains("acme.toml"),
        "{stderr}"
    );
    assert!(stderr.contains(installed.file_name().unwrap().to_str().unwrap()));
}

#[tokio::test]
async fn missing_explicit_manifest_path() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg).args(["--url", &url, "--ext", "./missing.toml", "caps"])).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(text(&output.stdout).contains("missing.toml"), "{output:?}");
    let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(accepted.is_err(), "qmacp connected");
}

#[tokio::test]
async fn broken_installed_manifest_does_not_break_other_commands() {
    let cfg = unique_dir("cfg");
    write(
        &cfg,
        "ext/bad.toml",
        "version = 1\nnamespace = \"bad\"\ncolour = 1\n",
    );
    let agent = Agent::start(plain_init(), echo_agent_result(json!({}))).await;
    let output = run(cli(&cfg).args(["--url", &agent.url, "caps"])).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains("bad.toml") && stderr.contains("colour"),
        "{stderr}"
    );
    agent.finish().await;
}

#[tokio::test]
async fn skipped_manifest_is_listed() {
    let cfg = unique_dir("cfg");
    write(
        &cfg,
        "ext/bad.toml",
        "version = 1\nnamespace = \"bad\"\ncolour = 1\n",
    );
    let output = run(cli(&cfg).args(["--quiet", "ext", "list", "--offline"])).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let skipped = stdout_json(&output)["skipped"].clone();
    let entry = &skipped[0];
    assert!(
        entry["path"].as_str().unwrap().ends_with("bad.toml"),
        "{skipped}"
    );
    assert!(
        entry["reason"].as_str().unwrap().contains("colour"),
        "{skipped}"
    );
    // An unknown namespace names the skipped file.
    let output = run(cli(&cfg).args(["--quiet", "ext", "zzz", "x"])).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(text(&output.stdout).contains("bad.toml"), "{output:?}");
}

#[tokio::test]
async fn config_manifest_path_is_relative_to_the_file() {
    let cfg = unique_dir("cfg");
    write(
        &cfg,
        "config.toml",
        "version = 1\n[defaults]\next = [\"mine/ws.toml\"]\n",
    );
    write(
        &cfg,
        "mine/ws.toml",
        "version = 1\nnamespace = \"mine\"\n[[command]]\nname = \"go\"\nmethod = \"_m/go\"\n",
    );
    let elsewhere = unique_dir("elsewhere");
    let output = run(cli(&cfg)
        .current_dir(&elsewhere)
        .args(["ext", "list", "--offline"]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(text(&output.stdout).contains("\"mine\""), "{output:?}");
}

const ONE_COMMAND: &str = "[[command]]\nname = \"a\"\nmethod = \"_m\"\n";

/// A manifest named by `--ext` that is invalid exits 1 naming the file and the key, before
/// connecting.
async fn assert_rejected(name: &str, body: &str, key: &str) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let file = write(&unique_dir(name), "bad.toml", body);
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg)
        .args(["--url", &url, "--ext"])
        .arg(&file)
        .arg("caps"))
    .await;
    assert_eq!(output.status.code(), Some(1), "{name}: {output:?}");
    let out = text(&output.stdout);
    assert!(
        out.contains("bad.toml") && out.contains(key),
        "{name}: {out}"
    );
    let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(accepted.is_err(), "qmacp connected");
}

#[tokio::test]
async fn unsupported_manifest_version_is_rejected() {
    assert_rejected(
        "version",
        &format!("version = 2\nnamespace = \"x\"\n{ONE_COMMAND}"),
        "version",
    )
    .await;
}

#[tokio::test]
async fn unknown_manifest_key_is_rejected() {
    assert_rejected(
        "key",
        &format!("version = 1\nnamespace = \"x\"\ncolour = 1\n{ONE_COMMAND}"),
        "colour",
    )
    .await;
}

#[tokio::test]
async fn reserved_namespace_is_rejected() {
    assert_rejected(
        "reserved",
        &format!("version = 1\nnamespace = \"help\"\n{ONE_COMMAND}"),
        "namespace",
    )
    .await;
}

#[tokio::test]
async fn namespace_starting_with_a_hyphen_is_rejected() {
    assert_rejected(
        "hyphen",
        &format!("version = 1\nnamespace = \"-x\"\n{ONE_COMMAND}"),
        "namespace",
    )
    .await;
}

#[tokio::test]
async fn duplicate_command_name_in_a_namespace_is_rejected() {
    assert_rejected(
        "dup",
        "version = 1\nnamespace = \"x\"\n[[command]]\nname = \"session pin\"\nmethod = \"_a\"\n[[command]]\nname = \"session pin\"\nmethod = \"_b\"\n",
        "command.name",
    )
    .await;
}

#[tokio::test]
async fn unwrap_on_a_notification_command_is_rejected() {
    assert_rejected(
        "unwrap",
        "version = 1\nnamespace = \"x\"\n[[command]]\nname = \"a\"\nmethod = \"_m\"\nkind = \"notification\"\nunwrap = \"/data\"\n",
        "command.unwrap",
    )
    .await;
}

#[tokio::test]
async fn timeout_out_of_range_is_rejected() {
    assert_rejected(
        "timeout",
        "version = 1\nnamespace = \"x\"\n[[command]]\nname = \"a\"\nmethod = \"_m\"\ntimeout_secs = 0\n",
        "command.timeout_secs",
    )
    .await;
}

#[tokio::test]
async fn required_positional_after_an_optional_one_is_rejected() {
    assert_rejected(
        "positional",
        "version = 1\nnamespace = \"x\"\n[[command]]\nname = \"a\"\nmethod = \"_m\"\n[[command.arg]]\nname = \"first\"\npositional = true\n[[command.arg]]\nname = \"second\"\npositional = true\nrequired = true\n",
        "second",
    )
    .await;
}

#[tokio::test]
async fn reply_with_two_outcomes_is_rejected() {
    assert_rejected(
        "reply",
        &format!("version = 1\nnamespace = \"x\"\n[[reply]]\nmethod = \"_x/q\"\nresult = 1\nerror = {{ code = 1, message = \"m\" }}\n{ONE_COMMAND}"),
        "reply",
    )
    .await;
}

#[tokio::test]
async fn describe_works_offline() {
    let cfg = unique_dir("cfg");
    let output = run_offline(&cfg, &["ext", "describe", "querymt", "worktree", "list"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let described = stdout_json(&output);
    assert_eq!(described["method"], "_querymt/worktree/list");
    assert_eq!(described["kind"], "request");
    assert_eq!(described["source"], "embedded");
    assert_eq!(described["requires"]["contains"], "querymt/worktree/list");
    let output = run_offline(&cfg, &["ext", "describe", "querymt", "nope"]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
}

#[tokio::test]
async fn offline_list_does_not_connect() {
    let cfg = unique_dir("cfg");
    let output = run_offline(&cfg, &["ext", "list", "--offline"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let listed = stdout_json(&output);
    assert!(listed["commands"].is_array() && listed["skipped"].is_array());
    assert!(listed.get("advertised").is_none() && listed.get("discovered").is_none());
}

// ---- 7.2 running ext commands -----------------------------------------------------------------

const SESSION_CMD: &str = "[[command]]\nname = \"pin\"\nmethod = \"_t/pin\"\nparams = { session_id = \"{session_id}\", pinned = true }\n[[command.arg]]\nname = \"session_id\"\npositional = true\nrequired = true\n";

#[tokio::test]
async fn typed_argument_is_validated_at_invocation() {
    let dir = unique_dir("typed");
    let file = write(
        &dir,
        "m.toml",
        &manifest_t(
            "[[command]]\nname = \"list\"\nmethod = \"_t/list\"\n[[command.arg]]\nname = \"limit\"\ntype = \"integer\"\n",
        ),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg)
        .args(["--quiet", "--url", &url, "--ext"])
        .arg(&file)
        .args(["ext", "t", "list", "--limit", "ten"]))
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(accepted.is_err(), "qmacp connected");
}

#[tokio::test]
async fn missing_required_argument() {
    let dir = unique_dir("req");
    let file = write(&dir, "m.toml", &manifest_t(SESSION_CMD));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg)
        .args(["--quiet", "--url", &url, "--ext"])
        .arg(&file)
        .args(["ext", "t", "pin"]))
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(text(&output.stdout).contains("usage"), "{output:?}");
    let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(accepted.is_err(), "qmacp connected");
}

/// Run `ext t …` for a manifest of commands; return the params the agent saw for `_t/x`.
async fn params_seen(commands: &str, args: &[&str]) -> Value {
    let dir = unique_dir("params");
    let file = write(&dir, "m.toml", &manifest_t(commands));
    let agent = Agent::start(plain_init(), echo_agent_result(json!({"done": true}))).await;
    let mut full = vec!["ext", "t", "x"];
    full.extend_from_slice(args);
    let output = run_ext(&agent, &file, &full).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let received = agent.finish().await;
    request_of(&received, "_t/x")["params"].clone()
}

#[tokio::test]
async fn underscore_argument_is_spelled_with_a_hyphen() {
    let params = params_seen(
        "[[command]]\nname = \"x\"\nmethod = \"_t/x\"\nparams = { id = \"{session_id}\" }\n[[command.arg]]\nname = \"session_id\"\n",
        &["--session-id", "s1"],
    )
    .await;
    assert_eq!(params, json!({"id": "s1"}));
}

#[tokio::test]
async fn boolean_argument_is_a_switch() {
    let commands = "[[command]]\nname = \"x\"\nmethod = \"_t/x\"\nparams = { pinned = \"{pinned}\" }\n[[command.arg]]\nname = \"pinned\"\ntype = \"boolean\"\n";
    assert_eq!(
        params_seen(commands, &["--pinned"]).await,
        json!({"pinned": true})
    );
    assert_eq!(
        params_seen(commands, &["--pinned=false"]).await,
        json!({"pinned": false})
    );
}

#[tokio::test]
async fn json_argument_reads_a_file() {
    let spec = write(&unique_dir("spec"), "spec.json", "{\"a\":1}");
    let at = format!("@{}", spec.display());
    let params = params_seen(
        "[[command]]\nname = \"x\"\nmethod = \"_t/x\"\nparams = { spec = \"{spec}\" }\n[[command.arg]]\nname = \"spec\"\ntype = \"json\"\n",
        &["--spec", &at],
    )
    .await;
    assert_eq!(params, json!({"spec": {"a": 1}}));
}

#[tokio::test]
async fn template_substitutes_typed_values() {
    let params = params_seen(
        "[[command]]\nname = \"x\"\nmethod = \"_t/x\"\nparams = { session_id = \"{session_id}\", pinned = true }\n[[command.arg]]\nname = \"session_id\"\npositional = true\nrequired = true\n",
        &["s1"],
    )
    .await;
    assert_eq!(params, json!({"session_id": "s1", "pinned": true}));
}

#[tokio::test]
async fn partial_placeholders_are_not_interpolated() {
    let params = params_seen(
        "[[command]]\nname = \"x\"\nmethod = \"_t/x\"\nparams = { id = \"id-{session_id}\" }\n[[command.arg]]\nname = \"session_id\"\ndefault = \"s1\"\n",
        &[],
    )
    .await;
    assert_eq!(params, json!({"id": "id-{session_id}"}));
}

#[tokio::test]
async fn whole_params_come_from_one_json_argument() {
    let params = params_seen(
        "[[command]]\nname = \"x\"\nmethod = \"_t/x\"\nparams = \"{spec}\"\n[[command.arg]]\nname = \"spec\"\ntype = \"json\"\n",
        &["--spec", "{\"cron\":\"* * * * *\"}"],
    )
    .await;
    assert_eq!(params, json!({"cron": "* * * * *"}));
}

#[tokio::test]
async fn absent_optional_argument_is_omitted() {
    let params = params_seen(
        "[[command]]\nname = \"x\"\nmethod = \"_t/x\"\nparams = { session_id = \"{session_id}\", limit = \"{limit}\" }\n[[command.arg]]\nname = \"session_id\"\npositional = true\nrequired = true\n[[command.arg]]\nname = \"limit\"\ntype = \"integer\"\n",
        &["s1"],
    )
    .await;
    assert_eq!(params, json!({"session_id": "s1"}));
}

#[tokio::test]
async fn absent_argument_is_dropped_from_an_array() {
    let params = params_seen(
        "[[command]]\nname = \"x\"\nmethod = \"_t/x\"\nparams = { ids = [\"{first}\", \"{second}\"] }\n[[command.arg]]\nname = \"first\"\n[[command.arg]]\nname = \"second\"\n",
        &["--first", "a"],
    )
    .await;
    assert_eq!(params, json!({"ids": ["a"]}));
}

#[tokio::test]
async fn explicit_null_is_sent() {
    let params = params_seen(
        "[[command]]\nname = \"x\"\nmethod = \"_t/x\"\nparams = { value = \"{value}\" }\n[[command.arg]]\nname = \"value\"\ntype = \"json\"\n",
        &["--value", "null"],
    )
    .await;
    assert_eq!(params, json!({"value": null}));
}

const GATED: &str = "[[command]]\nname = \"x\"\nmethod = \"_t/x\"\n[command.requires]\nmethod = \"_t/capabilities\"\npointer = \"/methods\"\ncontains = \"t/x\"\n";

fn capabilities_agent(methods: Value) -> impl FnMut(&Value) -> Reply + Send + 'static {
    move |frame| {
        if frame["method"] == "_t/capabilities" {
            Reply::Result(json!({"methods": methods}))
        } else {
            Reply::Result(json!({"done": true}))
        }
    }
}

#[tokio::test]
async fn unadvertised_extension_is_not_called() {
    let file = write(&unique_dir("gate"), "m.toml", &manifest_t(GATED));
    let agent = Agent::start(plain_init(), capabilities_agent(json!(["t/other"]))).await;
    let output = run_ext(&agent, &file, &["ext", "t", "x"]).await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert!(
        text(&output.stdout).contains("\"kind\":\"unsupported\""),
        "{output:?}"
    );
    let received = agent.finish().await;
    assert!(
        !methods(&received).contains(&"_t/x".to_owned()),
        "{received:?}"
    );
}

#[tokio::test]
async fn initialize_advertised_extension_passes_the_gate() {
    let commands = "[[command]]\nname = \"x\"\nmethod = \"_t/x\"\n[command.requires]\ninitialize = \"/agentCapabilities/_meta/com.example~1workspace\"\n";
    let file = write(&unique_dir("gate-init"), "m.toml", &manifest_t(commands));
    let init = json!({"protocolVersion": 1, "agentCapabilities": {"_meta": {"com.example/workspace": true}}});
    let agent = Agent::start(init, echo_agent_result(json!({"done": true}))).await;
    let output = run_ext(&agent, &file, &["ext", "t", "x"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let received = agent.finish().await;
    assert!(methods(&received).contains(&"_t/x".to_owned()));
}

#[tokio::test]
async fn force_skips_the_gate() {
    let file = write(&unique_dir("force"), "m.toml", &manifest_t(GATED));
    let agent = Agent::start(plain_init(), capabilities_agent(json!([]))).await;
    let output = run_ext(&agent, &file, &["ext", "--force", "t", "x"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let received = agent.finish().await;
    let sent = methods(&received);
    assert!(
        sent.contains(&"_t/x".to_owned()) && !sent.contains(&"_t/capabilities".to_owned()),
        "{sent:?}"
    );
}

const UNWRAP: &str = "[[command]]\nname = \"x\"\nmethod = \"_t/x\"\nunwrap = \"/data\"\n";

#[tokio::test]
async fn unwrap_selects_part_of_the_result() {
    let file = write(&unique_dir("unwrap"), "m.toml", &manifest_t(UNWRAP));
    let agent = Agent::start(
        plain_init(),
        echo_agent_result(json!({"status": "ok", "data": {"x": 1}})),
    )
    .await;
    let output = run_ext(&agent, &file, &["ext", "t", "x"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(text(&output.stdout).trim(), "{\"x\":1}");
    agent.finish().await;
}

#[tokio::test]
async fn missing_unwrap_target_is_an_rpc_error() {
    let file = write(&unique_dir("unwrap-missing"), "m.toml", &manifest_t(UNWRAP));
    let agent = Agent::start(plain_init(), echo_agent_result(json!({"status": "ok"}))).await;
    let output = run_ext(&agent, &file, &["ext", "t", "x"]).await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(
        stdout_json(&output)["recovery"]["result"],
        json!({"status": "ok"})
    );
    agent.finish().await;
}

#[tokio::test]
async fn ext_command_inside_exec() {
    let agent = Agent::start(
        json!({"protocolVersion": 1, "agentCapabilities": {}}),
        |frame| {
            if frame["method"] == "_querymt/capabilities" {
                Reply::Result(json!({"methods": ["querymt/worktree/list"]}))
            } else {
                Reply::Result(json!({"worktrees": []}))
            }
        },
    )
    .await;
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg).args([
        "--quiet",
        "--url",
        &agent.url,
        "exec",
        "ext querymt worktree list",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let received = agent.finish().await;
    assert!(
        methods(&received).contains(&"_querymt/worktree/list".to_owned()),
        "{received:?}"
    );
}

// ---- 7.3 advertise and reply ------------------------------------------------------------------

const ACME: &str = "version = 1\nnamespace = \"acme\"\n[advertise]\n\"com.acme/workspace\" = true\n[[reply]]\nmethod = \"_acme/workspace/query\"\nresult = { buffers = [] }\n[discovery]\nmethod = \"_acme/capabilities\"\nmethods = \"/methods\"\n[[command]]\nname = \"sync\"\nmethod = \"_acme/sync\"\n";

fn advertised(received: &[Value]) -> Value {
    request_of(received, "initialize")["params"]["clientCapabilities"]["_meta"]["com.acme/workspace"].clone()
}

#[tokio::test]
async fn manifest_advertisement_is_sent_for_its_own_command() {
    let file = write(&unique_dir("adv"), "acme.toml", ACME);
    let agent = Agent::start(plain_init(), echo_agent_result(json!({}))).await;
    let output = run_ext(&agent, &file, &["ext", "acme", "sync"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(advertised(&agent.finish().await), json!(true));
}

#[tokio::test]
async fn installed_manifest_does_not_change_other_commands() {
    let cfg = unique_dir("cfg");
    write(&cfg, "ext/acme.toml", ACME);
    let agent = Agent::start(plain_init(), echo_agent_result(json!({}))).await;
    let output = run(cli(&cfg).args(["--quiet", "--url", &agent.url, "caps"])).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(advertised(&agent.finish().await), Value::Null);
}

#[tokio::test]
async fn use_ext_applies_a_manifest_to_another_command() {
    let file = write(&unique_dir("use"), "acme.toml", ACME);
    let agent = Agent::start(plain_init(), echo_agent_result(json!({}))).await;
    let output = run_ext(&agent, &file, &["--use-ext", "acme", "call", "_x/m"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(advertised(&agent.finish().await), json!(true));
}

#[tokio::test]
async fn use_ext_with_an_unknown_namespace_is_rejected() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg).args(["--quiet", "--url", &url, "--use-ext", "nope", "caps"])).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(text(&output.stdout).contains("nope"), "{output:?}");
    let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(accepted.is_err(), "qmacp connected");
}

#[tokio::test]
async fn exec_batch_activates_the_namespaces_of_its_ext_lines() {
    let file = write(&unique_dir("exec-act"), "acme.toml", ACME);
    let agent = Agent::start(plain_init(), echo_agent_result(json!({}))).await;
    let output = run_ext(&agent, &file, &["exec", "caps", "ext acme sync"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(advertised(&agent.finish().await), json!(true));
}

fn query_request() -> Value {
    json!({"jsonrpc": "2.0", "id": 41, "method": "_acme/workspace/query", "params": {}})
}

#[tokio::test]
async fn manifest_reply_answers_an_agent_request() {
    let file = write(&unique_dir("reply"), "acme.toml", ACME);
    let agent = Agent::start(plain_init(), |_| {
        Reply::Inbound(vec![query_request()], json!({}))
    })
    .await;
    let output = run_ext(&agent, &file, &["--use-ext", "acme", "call", "_x/m"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let received = agent.finish().await;
    let answer = received
        .iter()
        .find(|f| f["id"] == 41 && f.get("method").is_none())
        .unwrap();
    assert_eq!(answer["result"], json!({"buffers": []}));
}

#[tokio::test]
async fn command_line_responder_wins_over_the_manifest() {
    let file = write(&unique_dir("reply-wins"), "acme.toml", ACME);
    let agent = Agent::start(plain_init(), |_| {
        Reply::Inbound(vec![query_request()], json!({}))
    })
    .await;
    let output = run_ext(
        &agent,
        &file,
        &[
            "--use-ext",
            "acme",
            "--reply-error",
            "_acme/workspace/query=-32000:off",
            "call",
            "_x/m",
        ],
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let received = agent.finish().await;
    let answer = received
        .iter()
        .find(|f| f["id"] == 41 && f.get("method").is_none())
        .unwrap();
    assert_eq!(answer["error"]["code"], -32000);
}

// ---- 7.4 embedded querymt manifest ------------------------------------------------------------

#[tokio::test]
async fn embedded_worktree_list_command() {
    let agent = Agent::start(plain_init(), |frame| {
        if frame["method"] == "_querymt/capabilities" {
            Reply::Result(json!({"methods": ["querymt/worktree/list"]}))
        } else {
            Reply::Result(json!({"worktrees": [{"id": "w1"}]}))
        }
    })
    .await;
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg).args([
        "--quiet", "--url", &agent.url, "ext", "querymt", "worktree", "list",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stdout_json(&output), json!({"worktrees": [{"id": "w1"}]}));
    let received = agent.finish().await;
    assert_eq!(
        request_of(&received, "_querymt/worktree/list")["params"],
        json!({})
    );
}

/// Run `ext querymt ARGS…` against a mock that advertises `method` (for example
/// `querymt/worktree/status`); return the exit code and the params the agent saw for `_method`.
async fn embedded_params(method: &str, args: &[&str]) -> (Option<i32>, Option<Value>) {
    let advertised = json!({ "methods": [method] });
    let agent = Agent::start(plain_init(), move |frame| {
        if frame["method"] == "_querymt/capabilities" {
            Reply::Result(advertised.clone())
        } else {
            Reply::Result(json!({"ok": true}))
        }
    })
    .await;
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg)
        .args(["--quiet", "--url", &agent.url, "ext", "querymt"])
        .args(args))
    .await;
    let received = agent.finish().await;
    let wire = format!("_{method}");
    let params = received
        .iter()
        .find(|frame| frame["method"] == wire.as_str())
        .map(|frame| frame["params"].clone());
    (output.status.code(), params)
}

#[tokio::test]
async fn embedded_positional_argument_becomes_a_wire_field() {
    let (code, params) =
        embedded_params("querymt/worktree/status", &["worktree", "status", "w1"]).await;
    assert_eq!(code, Some(0));
    assert_eq!(params, Some(json!({"workspace_id": "w1"})));
}

#[tokio::test]
async fn embedded_flags_and_switches_map_to_the_struct_fields() {
    let (code, params) = embedded_params(
        "querymt/worktree/merge",
        &[
            "worktree",
            "merge",
            "--session-id",
            "s1",
            "--commit",
            "abc",
            "--archive",
        ],
    )
    .await;
    assert_eq!(code, Some(0));
    assert_eq!(
        params,
        Some(json!({"session_id": "s1", "commit": "abc", "archive": true}))
    );
    let (_, params) = embedded_params(
        "querymt/worktree/create",
        &[
            "worktree",
            "create",
            "/repo",
            "--include-local-changes=false",
            "--base-ref",
            "main",
        ],
    )
    .await;
    assert_eq!(
        params,
        Some(json!({"cwd": "/repo", "include_local_changes": false, "base_ref": "main"}))
    );
}

#[tokio::test]
async fn embedded_worktree_gc_and_keep_commits_map_to_the_wire() {
    let (code, params) = embedded_params(
        "querymt/worktree/merge",
        &[
            "worktree",
            "merge",
            "--workspace-id",
            "w1",
            "--keep-commits",
        ],
    )
    .await;
    assert_eq!(code, Some(0));
    assert_eq!(
        params,
        Some(json!({"workspace_id": "w1", "keep_commits": true}))
    );
    let (code, params) = embedded_params(
        "querymt/worktree/gc",
        &["worktree", "gc", "--session-id", "s1", "--dry-run"],
    )
    .await;
    assert_eq!(code, Some(0));
    assert_eq!(params, Some(json!({"session_id": "s1", "dry_run": true})));
    // Without the flag the request leaves `dry_run` to its default (false).
    let (code, params) = embedded_params(
        "querymt/worktree/gc",
        &["worktree", "gc", "--session-id", "s1"],
    )
    .await;
    assert_eq!(code, Some(0));
    assert_eq!(params, Some(json!({"session_id": "s1"})));
}

#[tokio::test]
async fn embedded_command_follows_the_struct_wire_casing() {
    // `SessionHistoryRequest` is `rename_all = "camelCase"` with a nested load window.
    let (code, params) = embedded_params(
        "querymt/session/history",
        &["session", "history", "s1", "tok", "--max-turns", "5"],
    )
    .await;
    assert_eq!(code, Some(0));
    assert_eq!(
        params,
        Some(json!({"sessionId": "s1", "before": "tok", "loadWindow": {"maxTurns": 5}}))
    );
    let (_, params) = embedded_params(
        "querymt/modelInfo",
        &["model-info", "anthropic", "claude-x"],
    )
    .await;
    assert_eq!(
        params,
        Some(json!({"models": [{"provider": "anthropic", "model": "claude-x"}]}))
    );
}

#[tokio::test]
async fn embedded_optional_arguments_are_left_out() {
    let (code, params) = embedded_params("querymt/agents/list", &["agents", "list"]).await;
    assert_eq!(code, Some(0));
    assert_eq!(params, Some(json!({})));
    let (_, params) = embedded_params(
        "querymt/schedules/pause",
        &["schedules", "pause", "sch1", "--node-id", "n1"],
    )
    .await;
    assert_eq!(
        params,
        Some(json!({"schedule_public_id": "sch1", "node_id": "n1"}))
    );
}

#[tokio::test]
async fn embedded_complex_payload_takes_the_whole_params_as_json() {
    let body = r#"{"session_id":"s1","prompt":"go","trigger":{"interval_secs":60}}"#;
    let (code, params) =
        embedded_params("querymt/schedules/create", &["schedules", "create", body]).await;
    assert_eq!(code, Some(0));
    assert_eq!(
        params,
        Some(json!({"session_id": "s1", "prompt": "go", "trigger": {"interval_secs": 60}}))
    );
}

#[tokio::test]
async fn embedded_missing_required_argument_sends_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg).args([
        "--quiet", "--url", &url, "ext", "querymt", "worktree", "status",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(text(&output.stdout).contains("usage"), "{output:?}");
    let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(accepted.is_err(), "qmacp connected");
}

#[tokio::test]
async fn typed_pin_command_output_is_unchanged() {
    let agent = Agent::start(plain_init(), |frame| {
        match frame["method"].as_str().unwrap() {
            "_querymt/capabilities" => Reply::Result(json!({
                "features": {"session_pins": true}, "methods": ["querymt/session/setPinned"],
            })),
            _ => {
                Reply::Result(json!({"status": "ok", "data": {"session_id": "s1", "pinned": true}}))
            }
        }
    })
    .await;
    let cfg = unique_dir("cfg");
    let output = run(cli(&cfg).args(["--quiet", "--url", &agent.url, "pin", "s1"])).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let shown = stdout_json(&output);
    assert_eq!(shown["ok"], true, "{shown}");
    assert_eq!(shown["pinned"], true, "{shown}");
    assert_eq!(shown["session_id"], "s1", "{shown}");
    let received = agent.finish().await;
    assert_eq!(
        request_of(&received, "_querymt/session/setPinned")["params"],
        json!({"session_id": "s1", "pinned": true})
    );
}

// ---- 7.5 ext list online ----------------------------------------------------------------------

#[tokio::test]
async fn set_title_sends_title_or_explicit_null_and_prints_persisted_result() {
    for (argument, sent, effective) in [
        (
            "  Build investigation  ",
            json!("  Build investigation  "),
            json!("Build investigation"),
        ),
        ("--reset", Value::Null, json!("Initial intent")),
    ] {
        let updated_at = "2026-03-01T10:00:00Z";
        let persisted = json!({"title": effective, "updatedAt": updated_at});
        let response = persisted.clone();
        let agent = Agent::start(plain_init(), move |frame| {
            match frame["method"].as_str().unwrap() {
                "_querymt/capabilities" => {
                    Reply::Result(json!({"methods": ["querymt/session/setTitle"]}))
                }
                "_querymt/session/setTitle" => Reply::Result(response.clone()),
                _ => panic!("unexpected request: {frame}"),
            }
        })
        .await;
        let cfg = unique_dir("cfg");
        let output =
            run(cli(&cfg).args(["--quiet", "--url", &agent.url, "set-title", "s1", argument]))
                .await;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(
            stdout_json(&output),
            json!({"ok": true, "title": effective, "updatedAt": updated_at})
        );
        let received = agent.finish().await;
        assert_eq!(
            methods(&received),
            [
                "initialize",
                "_querymt/capabilities",
                "_querymt/session/setTitle"
            ]
        );
        assert_eq!(
            request_of(&received, "_querymt/session/setTitle")["params"],
            json!({"sessionId": "s1", "title": sent})
        );
    }
}

#[tokio::test]
async fn set_title_does_not_send_mutation_when_not_advertised() {
    let agent = Agent::start(plain_init(), |frame| {
        assert_eq!(frame["method"], "_querymt/capabilities");
        Reply::Result(json!({"methods": ["querymt/session/setPinned"]}))
    })
    .await;
    let cfg = unique_dir("cfg");
    let output =
        run(cli(&cfg).args(["--quiet", "--url", &agent.url, "set-title", "s1", "--reset"])).await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(stdout_json(&output)["kind"], "unsupported");
    assert_eq!(
        methods(&agent.finish().await),
        ["initialize", "_querymt/capabilities"]
    );
}

#[tokio::test]
async fn set_title_preserves_rpc_errors() {
    for (error, kind) in [
        (json!({"code": -32602, "message": "Invalid title"}), "rpc"),
        (
            json!({"code": -32603, "message": "Connect to the owner", "data": {"code": "title_remote_session"}}),
            "rpc",
        ),
        (
            json!({"code": -32601, "message": "Method not found"}),
            "unsupported",
        ),
    ] {
        let response = error.clone();
        let agent = Agent::start(plain_init(), move |frame| {
            match frame["method"].as_str().unwrap() {
                "_querymt/capabilities" => {
                    Reply::Result(json!({"methods": ["querymt/session/setTitle"]}))
                }
                "_querymt/session/setTitle" => Reply::StructuredError(response.clone()),
                _ => panic!("unexpected request: {frame}"),
            }
        })
        .await;
        let cfg = unique_dir("cfg");
        let output =
            run(cli(&cfg).args(["--quiet", "--url", &agent.url, "set-title", "s1", "Draft"])).await;
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let result = stdout_json(&output);
        assert_eq!(result["kind"], kind);
        assert_eq!(result["rpcError"], error);
        agent.finish().await;
    }
}

async fn list_online(
    init: Value,
    discovery: impl FnMut(&Value) -> Reply + Send + 'static,
    ext: Option<&Path>,
) -> (Output, Vec<Value>) {
    let agent = Agent::start(init, discovery).await;
    let cfg = unique_dir("cfg");
    let mut command = cli(&cfg);
    command.args(["--quiet", "--url", &agent.url]);
    if let Some(ext) = ext {
        command.arg("--ext").arg(ext);
    }
    let output = run(command.args(["ext", "list"])).await;
    (output, agent.finish().await)
}

#[tokio::test]
async fn acp_standard_advertised_extension_is_listed() {
    let init = json!({"protocolVersion": 1, "agentCapabilities": {"_meta": {"com.example/workspace": true}}});
    let (output, _) = list_online(init, |_| Reply::Error(-32601, "no"), None).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let advertised = stdout_json(&output)["advertised"].clone();
    assert!(
        advertised.as_array().unwrap().contains(&json!({
            "key": "com.example/workspace",
            "pointer": "/agentCapabilities/_meta/com.example~1workspace",
            "value": true,
        })),
        "{advertised}"
    );
}

#[tokio::test]
async fn third_party_discovery_is_listed_under_its_namespace() {
    let file = write(&unique_dir("disc"), "acme.toml", ACME);
    let (output, _) = list_online(
        plain_init(),
        |frame| match frame["method"].as_str().unwrap() {
            "_acme/capabilities" => Reply::Result(json!({"methods": ["acme/sync"]})),
            _ => Reply::Error(-32601, "no"),
        },
        Some(&file),
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let listed = stdout_json(&output);
    assert_eq!(
        listed["discovered"]["acme"]["methods"],
        json!([{"name": "acme/sync", "covered": true}])
    );
}

#[tokio::test]
async fn discovery_is_not_called_by_other_commands() {
    let file = write(&unique_dir("disc-other"), "acme.toml", ACME);
    let agent = Agent::start(plain_init(), echo_agent_result(json!({}))).await;
    let output = run_ext(&agent, &file, &["ext", "acme", "sync"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let sent = methods(&agent.finish().await);
    assert!(!sent.contains(&"_acme/capabilities".to_owned()), "{sent:?}");
}

#[tokio::test]
async fn agent_without_the_discovery_method_is_listed_as_null() {
    let (output, _) = list_online(plain_init(), |_| Reply::Error(-32601, "no"), None).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stdout_json(&output)["discovered"]["querymt"], Value::Null);
}

#[tokio::test]
async fn failing_discovery_is_reported_per_namespace() {
    let (output, _) = list_online(plain_init(), |_| Reply::Error(-32603, "boom"), None).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        stdout_json(&output)["discovered"]["querymt"]["error"]["code"],
        -32603
    );
}

#[tokio::test]
async fn coverage_is_reported_per_method() {
    let (output, _) = list_online(
        plain_init(),
        |_| Reply::Result(json!({"methods": ["querymt/worktree/list", "querymt/new/thing"]})),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        stdout_json(&output)["discovered"]["querymt"]["methods"],
        json!([
            {"name": "querymt/worktree/list", "covered": true},
            {"name": "querymt/new/thing", "covered": false},
        ])
    );
}
