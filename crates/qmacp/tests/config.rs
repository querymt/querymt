//! The config file, driven through the binary.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use serde_json::Value;
use tokio::net::TcpListener;
use tokio::process::Command;

fn temp_dir(tag: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("qmacp-cfg-{}-{tag}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A config directory holding `config.toml`.
fn config_dir(text: &str) -> PathBuf {
    let dir = temp_dir("dir");
    std::fs::write(dir.join("config.toml"), text).unwrap();
    dir
}

fn cli(dir: &Path) -> Command {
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
        .expect("qmacp did not finish")
        .unwrap()
}

fn error_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {output:?}"))
}

/// `PROGRAM serve --script FILE` for a script with no rules.
fn serve_command() -> String {
    let script = temp_dir("script").join("agent.toml");
    std::fs::write(&script, "version = 1\n").unwrap();
    format!(
        "{} serve --script {}",
        env!("CARGO_BIN_EXE_qmacp"),
        script.display()
    )
}

async fn assert_usage_error(output: &Output, needles: &[&str]) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error = error_json(output);
    assert_eq!(error["kind"], "usage", "{error}");
    let message = error["error"].as_str().unwrap();
    for needle in needles {
        assert!(message.contains(needle), "{needle}: {message}");
    }
}

#[tokio::test]
async fn unknown_config_key_is_rejected() {
    let dir = config_dir("version = 1\ncolour = \"red\"\n");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let output = run(cli(&dir).args(["--agent", &url, "caps"])).await;
    assert_usage_error(&output, &["config.toml", "colour"]).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err(),
        "nothing may connect"
    );
}

#[tokio::test]
async fn no_config_ignores_a_broken_file() {
    let dir = config_dir("version = 1\ncolour = \"red\"\n");
    let output = run(cli(&dir).args([
        "--quiet",
        "--no-config",
        "--spawn",
        &serve_command(),
        "caps",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

#[tokio::test]
async fn missing_explicit_config_path() {
    let dir = temp_dir("empty");
    let output = run(cli(&dir).args(["--config", "./missing.toml", "caps"])).await;
    assert_usage_error(&output, &["missing.toml"]).await;
}

#[tokio::test]
async fn unsupported_config_version_is_rejected() {
    let dir = config_dir("version = 2\n");
    let output = run(cli(&dir).args(["caps"])).await;
    assert_usage_error(&output, &["config.toml", "version"]).await;
}

#[tokio::test]
async fn default_agent_names_a_missing_entry() {
    let dir = config_dir("version = 1\ndefault_agent = \"lab\"\n");
    let output = run(cli(&dir).args(["caps"])).await;
    assert_usage_error(&output, &["config.toml", "default_agent"]).await;
}

#[tokio::test]
async fn named_agent_supplies_the_address() {
    let dir = config_dir(&format!(
        "version = 1\n[agent.lab]\naddress = 'stdio:{}'\n",
        serve_command()
    ));
    let output = run(cli(&dir).args(["--quiet", "--agent", "@lab", "caps"])).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    // `default_agent` selects the same entry.
    let dir = config_dir(&format!(
        "version = 1\ndefault_agent = \"lab\"\n[agent.lab]\naddress = 'stdio:{}'\n",
        serve_command()
    ));
    let output = run(cli(&dir).args(["--quiet", "caps"])).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

#[tokio::test]
async fn agent_entry_without_an_address_is_rejected() {
    let dir = config_dir("version = 1\n[agent.lab]\npermission = \"cancel\"\n");
    let output = run(cli(&dir).args(["caps"])).await;
    assert_usage_error(&output, &["config.toml", "agent.lab.address"]).await;
}

#[tokio::test]
async fn config_timeout_out_of_range_is_rejected() {
    let dir = config_dir("version = 1\n[defaults]\nrequest_timeout_secs = 0\n");
    let output = run(cli(&dir).args(["caps"])).await;
    assert_usage_error(&output, &["config.toml", "defaults.request_timeout_secs"]).await;
}

#[tokio::test]
async fn unknown_agent_name_is_rejected() {
    let dir = config_dir("version = 1\n");
    let output = run(cli(&dir).args(["--agent", "@nope", "caps"])).await;
    assert_usage_error(&output, &["nope"]).await;
    // Also without any config file.
    let output = run(cli(&temp_dir("none")).args(["--agent", "@nope", "caps"])).await;
    assert_usage_error(&output, &["nope"]).await;
}

#[tokio::test]
async fn help_works_with_an_invalid_config_file() {
    let dir = config_dir("this is = not [ toml\n");
    for flag in ["--help", "--version"] {
        let output = run(cli(&dir).arg(flag)).await;
        assert_eq!(output.status.code(), Some(0), "{flag}: {output:?}");
    }
}

#[tokio::test]
async fn header_from_the_command_line_replaces_the_saved_one() {
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut seen = (Vec::new(), Vec::new());
        #[allow(clippy::result_large_err)]
        let callback = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
            let values = |name: &str| {
                request
                    .headers()
                    .get_all(name)
                    .iter()
                    .map(|value| value.to_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            };
            seen = (values("x-team"), values("x-env"));
            Ok(response)
        };
        if let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(stream, callback).await {
            let _ = socket.close(None).await;
        }
        seen
    });
    let dir = config_dir(&format!(
        "version = 1\n[agent.lab]\naddress = '{url}'\nheaders = [\"X-Team: a\", \"X-Env: dev\"]\n"
    ));
    let output =
        run(cli(&dir).args(["--quiet", "--agent", "@lab", "-H", "x-team: b", "caps"])).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let (team, env) = server.await.unwrap();
    assert_eq!(team, ["b"]);
    assert_eq!(env, ["dev"]);
}
