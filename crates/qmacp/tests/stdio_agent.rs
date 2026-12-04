//! Spawned stdio agents. The agent is `qmacp serve` with a script.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use serde_json::Value;
use tokio::process::Command;

fn script_file(text: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("qmacp-stdio-{}-{n}.toml", std::process::id()));
    std::fs::write(&path, text).unwrap();
    path
}

fn config_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qmacp-stdio-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_qmacp")
}

/// `stdio:` address that runs `qmacp serve --script FILE`.
fn serve_address(script: &Path) -> String {
    format!("{} serve --script {}", bin(), script.display())
}

fn cli() -> Command {
    let mut command = Command::new(bin());
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("QMACP_CONFIG_DIR", config_dir())
        .env_remove("QMACP_AGENT")
        .env_remove("QMACP_EXT_PATH");
    command
}

async fn run(command: &mut Command) -> Output {
    tokio::time::timeout(Duration::from_secs(20), command.output())
        .await
        .expect("qmacp did not finish")
        .unwrap()
}

fn stdout_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {output:?}"))
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

const NO_QUERYMT: &str = "version = 1\n";

#[tokio::test]
async fn agent_flag_with_a_stdio_address() {
    let script = script_file(NO_QUERYMT);
    let address = format!("stdio:{}", serve_address(&script));
    let output = run(cli().args(["--quiet", "--agent", &address, "caps"])).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

#[tokio::test]
async fn caps_over_a_spawned_stdio_agent() {
    let script = script_file(
        "version = 1\n[initialize]\nprotocolVersion = 1\n[initialize.agentInfo]\nname = \"scripted\"\nversion = \"9\"\n",
    );
    let output = run(cli().args(["--quiet", "--spawn", &serve_address(&script), "caps"])).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let caps = stdout_json(&output);
    assert_eq!(caps["agent"]["name"], "scripted", "{caps}");
}

#[tokio::test]
async fn environment_address_is_used_when_no_flag_is_given() {
    let script = script_file(NO_QUERYMT);
    let output = run(cli()
        .env("QMACP_AGENT", format!("stdio:{}", serve_address(&script)))
        .args(["--quiet", "caps"]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

#[tokio::test]
async fn flag_overrides_the_environment_address() {
    // The environment names a port nobody listens on; the flag must win.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let script = script_file(NO_QUERYMT);
    let output = run(cli().env("QMACP_AGENT", &url).args([
        "--quiet",
        "--spawn",
        &serve_address(&script),
        "caps",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err(),
        "no WebSocket may be opened"
    );
}

#[tokio::test]
async fn spawn_arguments_stay_out_of_logs() {
    // `sh` ignores the extra arguments and fails, so nothing but qmacp can echo them.
    let output = run(cli().args(["--spawn", "sh -c 'exit 3' x --token s3cret", "caps"])).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        stderr(&output)
    );
    assert!(all.contains("stdio:sh"), "{all}");
    assert!(!all.contains("s3cret"), "{all}");
}

#[tokio::test]
async fn non_json_stdout_line_is_skipped() {
    let script = script_file(
        "version = 1\n[[rule]]\nmethod = \"initialize\"\nraw = [\"starting...\"]\nresult = {protocolVersion = 1}\n",
    );
    // Not `--quiet`: the skipped line is one of qmacp's own diagnostics, which `--quiet`
    // discards (D7).
    let output = run(cli().args(["--spawn", &serve_address(&script), "caps"])).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        stderr(&output).contains("starting..."),
        "{}",
        stderr(&output)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("starting..."));
}

#[tokio::test]
async fn child_exits_before_answering() {
    let output = run(cli().args([
        "--quiet",
        "--spawn",
        "sh -c 'echo boom >&2; exit 1'",
        "caps",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let error = stdout_json(&output);
    assert_eq!(error["kind"], "agent_exited", "{error}");
    assert_eq!(error["agentExit"]["status"], 1, "{error}");
    assert!(
        error["agentExit"]["stderrTail"]
            .as_str()
            .unwrap()
            .contains("boom"),
        "{error}"
    );
}

#[tokio::test]
async fn quiet_keeps_agent_stderr() {
    let script = script_file(NO_QUERYMT);
    // A wrapper that writes `warn` to stderr and then becomes the mock agent.
    let spawn = format!(
        "sh -c 'echo warn >&2; exec {} serve --script {}'",
        bin(),
        script.display()
    );
    let output = run(cli().args(["--quiet", "--spawn", &spawn, "caps"])).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let text = stderr(&output);
    assert!(text.contains("warn"), "{text}");
    assert!(!text.contains("connecting"), "{text}");
    // `--agent-stderr null` silences it.
    let output = run(cli().args([
        "--quiet",
        "--agent-stderr",
        "null",
        "--spawn",
        &spawn,
        "caps",
    ]))
    .await;
    assert!(!stderr(&output).contains("warn"), "{}", stderr(&output));
}

#[cfg(unix)]
mod lifetime {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::time::Instant;

    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    async fn gone(pid: i32) -> bool {
        for _ in 0..80 {
            if !alive(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    fn read_pid(path: &Path) -> i32 {
        std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
            .trim()
            .parse()
            .unwrap()
    }

    /// A shell agent that answers `initialize` and the capabilities probe, then ignores stdin
    /// EOF and SIGTERM. It records its pid, and (with `grandchild`) that of a background sleep.
    fn stubborn_agent(grandchild: bool) -> (String, PathBuf, PathBuf) {
        let dir = std::env::temp_dir();
        let n = std::process::id();
        let tag = if grandchild { "g" } else { "c" };
        let pid_file = dir.join(format!("qmacp-agent-{n}-{tag}.pid"));
        let grandchild_file = dir.join(format!("qmacp-agent-{n}-{tag}.gpid"));
        let background = if grandchild {
            format!("sleep 300 &\necho $! > {}\n", grandchild_file.display())
        } else {
            String::new()
        };
        let script = format!(
            "trap '' TERM\necho $$ > {pid}\n{background}read l\n\
             echo '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":1}}}}'\nread l\n\
             echo '{{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{{\"code\":-32601,\"message\":\"x\"}}}}'\n\
             while :; do sleep 1; done\n",
            pid = pid_file.display()
        );
        let path = dir.join(format!("qmacp-agent-{n}-{tag}.sh"));
        std::fs::write(&path, script).unwrap();
        (format!("sh {}", path.display()), pid_file, grandchild_file)
    }

    #[tokio::test]
    async fn child_is_terminated_after_the_command() {
        let (spawn, pid_file, _) = stubborn_agent(false);
        let started = Instant::now();
        let output = run(cli().args(["--quiet", "--spawn", &spawn, "caps"])).await;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "{:?}",
            started.elapsed()
        );
        assert!(
            gone(read_pid(&pid_file)).await,
            "the agent is still running"
        );
    }

    #[tokio::test]
    async fn grandchild_is_terminated_with_the_agent() {
        let (spawn, pid_file, grandchild_file) = stubborn_agent(true);
        let output = run(cli().args(["--quiet", "--spawn", &spawn, "caps"])).await;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(
            gone(read_pid(&pid_file)).await,
            "the wrapper is still running"
        );
        assert!(
            gone(read_pid(&grandchild_file)).await,
            "the grandchild is still running"
        );
    }

    #[tokio::test]
    async fn interrupt_stops_the_agent() {
        let dir = std::env::temp_dir();
        let pid_file = dir.join(format!("qmacp-agent-{}-int.pid", std::process::id()));
        let script = dir.join(format!("qmacp-agent-{}-int.sh", std::process::id()));
        std::fs::write(
            &script,
            format!("echo $$ > {}\nexec sleep 300\n", pid_file.display()),
        )
        .unwrap();
        let spawn = format!("sh {}", script.display());
        let mut child = cli()
            .args(["--quiet", "--spawn", &spawn, "caps"])
            .spawn()
            .unwrap();
        for _ in 0..100 {
            if pid_file.exists() && std::fs::read_to_string(&pid_file).is_ok_and(|s| !s.is_empty())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let agent = read_pid(&pid_file);
        // SAFETY: signalling our own child process.
        unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGINT) };
        let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("qmacp did not end")
            .unwrap();
        assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
        assert!(gone(agent).await, "the agent is still running");
    }
}

// ---- Agents without QueryMT extensions (D10) ----

/// A scripted agent that answers every `_querymt/*` method with `-32601`. `exit = 9` rules mark
/// requests that must never arrive: the agent would end with status 9 and qmacp would exit 2.
fn plain_agent(capabilities: &str, rules: &str) -> PathBuf {
    script_file(&format!(
        "version = 1\n[initialize]\nprotocolVersion = 1\n[initialize.agentCapabilities]\n{capabilities}\n\
         [[rule]]\nmethod = \"_querymt/*\"\nerror = {{code = -32601, message = \"Method not found\"}}\n{rules}"
    ))
}

const NEW_AND_PROMPT: &str = "[[rule]]\nmethod = \"session/new\"\nresult = {sessionId = \"s1\"}\n\
     [[rule]]\nmethod = \"session/prompt\"\nresult = {stopReason = \"end_turn\"}\n";

fn last_json_line(output: &Output) -> Value {
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().rev().find(|line| !line.trim().is_empty());
    serde_json::from_str(line.expect("no output"))
        .unwrap_or_else(|error| panic!("last stdout line is not JSON ({error}): {output:?}"))
}

#[tokio::test]
async fn new_prompt_on_an_agent_without_runtime_state() {
    let script = plain_agent("", NEW_AND_PROMPT);
    let output = run(cli().args([
        "--spawn",
        &serve_address(&script),
        "prompt",
        "--new",
        "--cwd",
        "/tmp",
        "hi",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let done = last_json_line(&output);
    assert_eq!(done["type"], "done", "{done}");
    assert_eq!(done["observationState"], "prompt_returned", "{done}");
    assert_eq!(done["stopReason"], "endTurn", "{done}");
}

#[tokio::test]
async fn prompt_to_an_existing_session_falls_back_to_plain_delivery() {
    // `session/resume` is never advertised, so it must not be sent (it would end the agent).
    let script = plain_agent(
        "loadSession = true",
        "[[rule]]\nmethod = \"session/resume\"\nexit = 9\n\
         [[rule]]\nmethod = \"session/load\"\nresult = {}\n\
         [[rule]]\nmethod = \"session/prompt\"\nresult = {stopReason = \"end_turn\"}\n",
    );
    let output = run(cli().args(["--spawn", &serve_address(&script), "prompt", "s1", "hi"])).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let done = last_json_line(&output);
    assert_eq!(done["observationState"], "prompt_returned", "{done}");
}

#[tokio::test]
async fn explicit_steer_on_an_agent_without_it_is_unsupported() {
    let script = plain_agent(
        "loadSession = true",
        "[[rule]]\nmethod = \"session/prompt\"\nexit = 9\n",
    );
    let output = run(cli().args([
        "--spawn",
        &serve_address(&script),
        "prompt",
        "--delivery",
        "steer",
        "s1",
        "hi",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let error = last_json_line(&output);
    assert_eq!(error["kind"], "unsupported", "{error}");
}

#[tokio::test]
async fn agent_that_can_neither_load_nor_resume() {
    let script = plain_agent(
        "",
        "[[rule]]\nmethod = \"session/load\"\nexit = 9\n\
         [[rule]]\nmethod = \"session/resume\"\nexit = 9\n",
    );
    let output = run(cli().args(["--spawn", &serve_address(&script), "prompt", "s1", "hi"])).await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let error = last_json_line(&output);
    assert_eq!(error["kind"], "unsupported", "{error}");
}

#[tokio::test]
async fn follow_on_an_agent_without_runtime_state() {
    let script = plain_agent(
        "loadSession = true",
        "[[rule]]\nmethod = \"session/load\"\nresult = {}\n",
    );
    let output = run(cli().args(["--spawn", &serve_address(&script), "follow", "s1"])).await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let error = last_json_line(&output);
    assert_eq!(error["kind"], "unsupported", "{error}");
    let message = error["error"].as_str().unwrap_or_default();
    assert!(message.contains("querymt/session/runtimeState"), "{error}");
    assert!(message.contains("listen --attach"), "{error}");
}

// ---- trace (task 6.2) ----

fn trace_file(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("qmacp-{}-{name}.ndjson", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

fn records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn trace_keeps_a_non_json_line() {
    let script = script_file(
        "version = 1\n[[rule]]\nmethod = \"initialize\"\nraw = [\"starting...\"]\nresult = {protocolVersion = 1}\n",
    );
    let trace = trace_file("raw");
    let output = run(cli().args([
        "--quiet",
        "--trace",
        &trace.display().to_string(),
        "--spawn",
        &serve_address(&script),
        "caps",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let raw = records(&trace)
        .into_iter()
        .find(|record| record.get("raw").is_some())
        .expect("a raw record");
    assert_eq!(raw["conn"], "agent");
    assert_eq!(raw["dir"], "in");
    assert_eq!(raw["raw"], "starting...");
    assert!(raw.get("frame").is_none());
}

#[tokio::test]
async fn serve_trace_marks_the_client_side() {
    use tokio::io::AsyncWriteExt;
    let script = script_file("version = 1\n");
    let trace = trace_file("serve");
    let mut child = cli()
        .args([
            "--trace",
            &trace.display().to_string(),
            "serve",
            "--script",
            &script.display().to_string(),
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n")
        .await
        .unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let records = records(&trace);
    let dirs: Vec<_> = records.iter().map(|r| r["dir"].as_str().unwrap()).collect();
    assert_eq!(dirs, ["in", "out"], "{records:?}");
    assert!(records.iter().all(|record| record["conn"] == "client"));
}
