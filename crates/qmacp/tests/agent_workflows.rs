//! All write-like RPCs in these tests go to disposable in-memory mock servers.

use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio_tungstenite::{accept_async, tungstenite::Message};

enum Reply {
    Result(Value),
    WithNotifications(Vec<Value>, Value),
    Error(i64, &'static str),
    ErrorWithData(Value),
    Disconnect,
    /// Send a WebSocket close frame, then stop.
    Close,
    Pending,
    /// Send the notifications and leave the request unanswered.
    PendingWithNotifications(Vec<Value>),
}

struct MockServer {
    url: String,
    task: JoinHandle<Vec<Value>>,
}

impl MockServer {
    async fn start(respond: impl FnMut(&Value) -> Reply + Send + 'static) -> Self {
        // Like a QueryMT server: load and resume are both advertised (D10).
        Self::start_with_init(
            json!({
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": true,
                    "sessionCapabilities": {"resume": {}},
                },
                "agentInfo": {"name": "mock", "version": "1"},
            }),
            respond,
        )
        .await
    }

    /// A server whose `initialize` result is `init`.
    async fn start_with_init(
        init: Value,
        mut respond: impl FnMut(&Value) -> Reply + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            let mut requests = Vec::new();
            while let Some(Ok(message)) = socket.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                let reply = if request["method"] == "initialize" {
                    Reply::Result(init.clone())
                } else {
                    respond(&request)
                };
                let response = match reply {
                    Reply::Result(result) => json!({
                        "jsonrpc": "2.0", "id": request["id"], "result": result,
                    }),
                    Reply::WithNotifications(notifications, result) => {
                        for notification in notifications {
                            socket
                                .send(Message::Text(notification.to_string().into()))
                                .await
                                .unwrap();
                        }
                        json!({"jsonrpc": "2.0", "id": request["id"], "result": result})
                    }
                    Reply::Error(code, message) => json!({
                        "jsonrpc": "2.0", "id": request["id"],
                        "error": {"code": code, "message": message},
                    }),
                    Reply::ErrorWithData(error) => json!({
                        "jsonrpc": "2.0", "id": request["id"], "error": error,
                    }),
                    Reply::Disconnect => {
                        requests.push(request);
                        break;
                    }
                    Reply::Close => {
                        requests.push(request);
                        let _ = socket.send(Message::Close(None)).await;
                        break;
                    }
                    Reply::Pending => {
                        requests.push(request);
                        continue;
                    }
                    Reply::PendingWithNotifications(notifications) => {
                        for notification in notifications {
                            socket
                                .send(Message::Text(notification.to_string().into()))
                                .await
                                .unwrap();
                        }
                        requests.push(request);
                        continue;
                    }
                };
                requests.push(request);
                socket
                    .send(Message::Text(response.to_string().into()))
                    .await
                    .unwrap();
            }
            requests
        });
        Self { url, task }
    }

    async fn finish(self) -> Vec<Value> {
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .unwrap()
            .unwrap()
    }
}

fn cli() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qmacp"));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("QMACP_CONFIG_DIR", test_config_dir())
        .env_remove("QMACP_AGENT")
        .env_remove("QMACP_EXT_PATH");
    command
}

/// An empty config directory, so a test never reads the user's real settings.
fn test_config_dir() -> std::path::PathBuf {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("qmacp-test-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    })
    .clone()
}

async fn invoke(command: &mut Command, input: Option<&str>) -> Output {
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().unwrap();
    if let Some(input) = input {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).await.unwrap();
        drop(stdin);
    }
    tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .unwrap()
        .unwrap()
}

fn events(output: &Output) -> Vec<Value> {
    let text = std::str::from_utf8(&output.stdout).unwrap();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn mesh_capabilities() -> Value {
    json!({
        "mesh_access_version": 1,
        "methods": ["querymt/mesh/nodes", "querymt/mesh/getPeerAccess", "querymt/mesh/setPeerAccess",
                    "querymt/mesh/clearPeerAccess", "querymt/mesh/setPeerQuota", "querymt/mesh/resetPeerQuota"],
        "notifications": ["querymt/mesh/peerAccessChanged"],
    })
}

#[tokio::test]
async fn mesh_commands_require_advertised_support() {
    for operation in [
        vec!["nodes"],
        vec!["get", "peer"],
        vec![
            "reset-quota",
            "peer",
            "--expected-revision",
            "r1",
            "--provider",
            "test",
        ],
    ] {
        let server = MockServer::start(|request| match request["method"].as_str() {
            Some("_querymt/capabilities") => {
                Reply::Result(json!({"methods": ["querymt/mesh/nodes"]}))
            }
            Some("_querymt/mesh/nodes") => Reply::Result(json!({"nodes": []})),
            _ => unexpected(request),
        })
        .await;
        let out = invoke(
            cli()
                .args(["--quiet", "--url", &server.url, "mesh"])
                .args(&operation),
            None,
        )
        .await;
        let should_succeed = operation[0] == "nodes";
        assert_eq!(out.status.success(), should_succeed);
        assert_eq!(events(&out)[0]["ok"], should_succeed);
        assert_eq!(
            server.finish().await.len(),
            if should_succeed { 3 } else { 2 }
        );
    }
}

#[tokio::test]
async fn mesh_grant_replacements_forward_full_and_custom_with_an_explicit_revision() {
    let missing = invoke(
        cli().args(["mesh", "set", "peer", "--grant", r#"{"mode":"full"}"#]),
        None,
    )
    .await;
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("--expected-revision"));

    for grant in [
        json!({"mode": "full"}),
        json!({"mode": "custom", "sessions": true, "filesystem": true, "providers": []}),
        json!({"mode": "custom", "sessions": true, "filesystem": true, "shell": true, "providers": []}),
    ] {
        let server = MockServer::start(|request| match request["method"].as_str() {
            Some("_querymt/capabilities") => Reply::Result(mesh_capabilities()),
            Some("_querymt/mesh/setPeerAccess") => Reply::Result(
                json!({"version": 1, "peer_id": "peer", "outgoing": {"revision": "r2"}}),
            ),
            _ => unexpected(request),
        })
        .await;
        let out = invoke(
            cli().args([
                "--quiet",
                "--url",
                &server.url,
                "mesh",
                "set",
                "peer",
                "--expected-revision",
                "r1",
                "--grant",
                &grant.to_string(),
            ]),
            None,
        )
        .await;
        assert!(out.status.success(), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        let requests = server.finish().await;
        let writes: Vec<_> = requests
            .iter()
            .filter(|req| req["method"] == "_querymt/mesh/setPeerAccess")
            .map(|req| &req["params"])
            .collect();
        assert_eq!(
            writes,
            [&json!({"version": 1, "peer_id": "peer", "expected_revision": "r1", "grant": grant})]
        );
    }
}

#[tokio::test]
async fn mesh_custom_grant_rejects_invalid_capability_combinations_before_writing() {
    for (grant, message) in [
        (
            json!({"mode": "custom", "sessions": true, "filesystem": false, "shell": true, "providers": []}),
            "shell requires filesystem access",
        ),
        (
            json!({"mode": "custom", "sessions": false, "filesystem": true, "providers": []}),
            "filesystem requires session access",
        ),
        (
            json!({"mode": "custom", "sessions": true, "filesystem": true, "shell": "true", "providers": []}),
            "custom grant shell must be a boolean",
        ),
    ] {
        let server = MockServer::start(unexpected).await;
        let out = invoke(
            cli().args([
                "--quiet",
                "--url",
                &server.url,
                "mesh",
                "set",
                "peer",
                "--expected-revision",
                "r1",
                "--grant",
                &grant.to_string(),
            ]),
            None,
        )
        .await;
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(events(&out)[0]["error"].as_str().unwrap().contains(message));
        let requests = server.finish().await;
        assert!(requests.is_empty(), "{requests:?}");
    }
}

#[tokio::test]
async fn mesh_quota_requests_retain_exact_scoped_limits() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_querymt/capabilities") => Reply::Result(mesh_capabilities()),
        Some(method @ ("_querymt/mesh/setPeerQuota" | "_querymt/mesh/resetPeerQuota")) => {
            let mut expected = json!({"version": 1, "peer_id": "peer", "scope": {"provider_id": "test", "model_id": "model"}});
            if method == "_querymt/mesh/setPeerQuota" {
                expected["expected_revision"] = json!("r1");
                expected["operation"] = json!("reconfigure");
                expected["limit"] = json!({"kind": "finite", "limit_tokens": "2000001", "window": "daily"});
            } else {
                expected["expected_revision"] = json!("r2");
            }
            assert_eq!(request["params"], expected);
            Reply::Result(json!({"version": 1, "peer_id": "peer", "outgoing": {"revision": "r2"}}))
        }
        _ => unexpected(request),
    }).await;
    let out = invoke(cli().args([
        "--quiet", "--url", &server.url, "exec",
        "mesh set-quota peer --expected-revision r1 --provider test --model model --tokens 2.000001M --window daily --operation reconfigure",
        "mesh reset-quota peer --expected-revision r2 --provider test --model model",
    ]), None).await;
    assert!(out.status.success(), "{:?}", events(&out));
    let requests = server.finish().await;
    assert_eq!(
        requests
            .iter()
            .filter(|req| req["method"] == "_querymt/mesh/resetPeerQuota")
            .count(),
        1
    );
}

#[tokio::test]
async fn mesh_account_usage_reads_one_providers_host_account() {
    let usage = json!({"fetched_at": 1795739430, "plan": "plus",
        "limits": [{"id": "weekly", "used_percent": 12.0, "resets_at": 1795798468, "reached": false}]});
    let answer = usage.clone();
    let server = MockServer::start(move |request| match request["method"].as_str() {
        Some("_querymt/capabilities") => {
            Reply::Result(json!({"methods": ["querymt/mesh/providerAccountUsage"]}))
        }
        Some("_querymt/mesh/providerAccountUsage") => {
            assert_eq!(
                request["params"],
                json!({"node_id": "peer", "provider_id": "codex", "model_id": "gpt"})
            );
            Reply::Result(
                json!({"node_id": "peer", "provider_id": "codex", "model_id": "gpt",
                "usage": answer}),
            )
        }
        _ => unexpected(request),
    })
    .await;
    let args = [
        "mesh",
        "account-usage",
        "peer",
        "--provider",
        "codex",
        "--model",
        "gpt",
    ];
    let out = invoke(
        cli().args(["--quiet", "--url", &server.url]).args(args),
        None,
    )
    .await;
    assert!(out.status.success(), "{:?}", events(&out));
    assert_eq!(events(&out)[0]["usage"], usage);
    server.finish().await;

    // An answer about another model is not passed on.
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_querymt/capabilities") => {
            Reply::Result(json!({"methods": ["querymt/mesh/providerAccountUsage"]}))
        }
        Some("_querymt/mesh/providerAccountUsage") => {
            Reply::Result(json!({"node_id": "peer", "provider_id": "codex", "model_id": "other"}))
        }
        _ => unexpected(request),
    })
    .await;
    let out = invoke(
        cli().args(["--quiet", "--url", &server.url]).args(args),
        None,
    )
    .await;
    assert!(!out.status.success());
    assert_eq!(events(&out)[0]["ok"], false);
    server.finish().await;

    // A server that does not advertise the method is not asked.
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_querymt/capabilities") => Reply::Result(json!({"methods": []})),
        _ => unexpected(request),
    })
    .await;
    let out = invoke(
        cli().args(["--quiet", "--url", &server.url]).args(args),
        None,
    )
    .await;
    assert!(!out.status.success());
    assert_eq!(server.finish().await.len(), 2);
}

fn usage_models() -> Value {
    json!({"models": [
        {"id": "local/a", "provider": "local", "model": "a"},
        {"id": "codex/x", "provider": "codex", "model": "x", "node_id": "peer"},
        {"id": "codex/y", "provider": "codex", "model": "y", "node_id": "peer"},
    ]})
}

fn quota(model: Option<&str>) -> Value {
    let mut scope = json!({"provider_id": "codex"});
    if let Some(model) = model {
        scope["model_id"] = json!(model);
    }
    json!({"scope": scope, "active": true,
        "limit": {"kind": "finite", "limit_tokens": "100", "window": "daily"},
        "usage": {"known_tokens": "10", "estimated_tokens": "0", "has_unknown_usage": false}})
}

/// Provider usage is listed once per provider (and peer); a model carries only
/// a quota set on it. The host account is read once per peer provider.
fn inventory_fixture() -> Value {
    json!({"models": [
        {"id":"codex/x", "provider":"codex", "model":"x"},
        {"id":"codex/x", "provider":"codex", "model":"x", "node_id":"peer"},
        {"id":"codex/y", "provider":"codex", "model":"y", "node_id":"peer"},
        {"id":"other/x", "provider":"other", "model":"x", "node_id":"peer"},
    ]})
}

fn discovery_reply(request: &Value) -> Reply {
    match request["method"].as_str() {
        Some("_querymt/capabilities") => Reply::Result(json!({
            "methods":["querymt/mesh/nodes", "querymt/mesh/status"],
        })),
        Some("_querymt/mesh/status") => Reply::Result(json!({"peer_id":"server-id"})),
        Some("_querymt/mesh/nodes") => Reply::Result(json!({"nodes":[
            {"id":"peer", "label":"Shelf"}, {"id":"peer", "label":"Shelf"},
            {"id":"label-collision", "label":"peer"}, {"id":"reserved", "label":"local"},
            {"id":"p2", "label":"Common"}, {"id":"p1", "label":"Common"},
        ]})),
        Some("_querymt/models") => Reply::Result(inventory_fixture()),
        Some("_querymt/refreshModels") => {
            assert_eq!(request["params"]["wait_for_completion"], true);
            Reply::Result(inventory_fixture())
        }
        _ => unexpected(request),
    }
}

#[tokio::test]
async fn node_labels_and_peer_ids_resolve_deterministically() {
    for (selector, expected) in [
        ("Shelf", "peer"),
        ("peer", "peer"),
        ("local", "server-id"),
        ("server-id", "server-id"),
    ] {
        let server = MockServer::start(discovery_reply).await;
        let out = invoke(
            cli().args([
                "--quiet",
                "--url",
                &server.url,
                "models",
                "--node",
                selector,
            ]),
            None,
        )
        .await;
        assert!(out.status.success(), "{:?}", events(&out));
        let rows = events(&out)[0]["models"].as_array().unwrap().clone();
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|model| model["node_id"] == expected));
        server.finish().await;
    }
    for (selector, error) in [("Common", "p1, p2"), ("shelf", "qmacp mesh nodes")] {
        let server = MockServer::start(discovery_reply).await;
        let out = invoke(
            cli().args([
                "--quiet",
                "--url",
                &server.url,
                "models",
                "--node",
                selector,
            ]),
            None,
        )
        .await;
        assert_eq!(out.status.code(), Some(1));
        assert!(events(&out)[0].to_string().contains(error));
        let requests = server.finish().await;
        assert_eq!(requests.last().unwrap()["method"], "_querymt/mesh/nodes");
    }
}

#[tokio::test]
async fn inventory_lists_labeled_copies_and_combines_filters() {
    for filtered in [false, true] {
        let server = MockServer::start(discovery_reply).await;
        let mut command = cli();
        command.args(["--quiet", "--url", &server.url, "models"]);
        if filtered {
            command.args([
                "--node",
                "Shelf",
                "--query",
                "/x",
                "--provider",
                "codex",
                "--refresh",
            ]);
        }
        let out = invoke(&mut command, None).await;
        assert!(out.status.success(), "{:?}", events(&out));
        let records = events(&out);
        let models = records[0]["models"].as_array().unwrap();
        assert_eq!(models.len(), if filtered { 1 } else { 4 });
        if !filtered {
            assert_eq!(models[0]["id"], "codex/x");
            assert_eq!(models[0]["node_label"], "local");
        }
        let peer = &models[usize::from(!filtered)];
        assert_eq!(peer["id"], "codex/x");
        assert_eq!(peer["node_label"], "Shelf");
        assert_eq!(peer["local"], false);
        server.finish().await;
    }
}

fn pin_entry(id: &str, node: Option<&str>, recipe: Option<&str>) -> Value {
    let (provider, model) = id.split_once('/').unwrap();
    json!({"id": id, "provider": provider, "model": model, "label": model,
        "source": if recipe.is_some() { "cached" } else { "catalog" },
        "node_id": node, "default_recipe": recipe})
}

async fn pin_fixture(
    catalog: Value,
    profile_model: Option<&'static str>,
    readback: Option<(&'static str, Option<&'static str>)>,
) -> MockServer {
    use std::sync::atomic::{AtomicBool, Ordering};
    let written = AtomicBool::new(false);
    MockServer::start(move |request| match request["method"].as_str() {
        Some("_querymt/capabilities") => Reply::Result(json!({
            "strict_model_routing_version": 1,
            "methods":["querymt/mesh/nodes", "querymt/mesh/status", "querymt/refreshModels"],
        })),
        Some("_querymt/refreshModels") => {
            assert_eq!(request["params"]["wait_for_completion"], true);
            Reply::Result(catalog.clone())
        }
        Some("session/set_config_option") => {
            assert!(readback.is_some(), "preflight must fail before a write");
            assert!(!written.swap(true, Ordering::SeqCst), "a write may never be retried");
            Reply::Result(json!({"configOptions": []}))
        }
        Some("session/resume") => {
            let (model, node) = if written.load(Ordering::SeqCst) {
                readback.expect("test configured a readback")
            } else {
                ("test/previous", None)
            };
            Reply::Result(json!({"configOptions":[{
                "id":"model", "name":"Model", "type":"select", "currentValue":model,
                "options":[{"value":model,"name":model}],
                "_meta":{"querymt":{"modelEntry":{"node_id": node}, "profileModelId": profile_model}},
            }]}))
        }
        _ => discovery_reply(request),
    }).await
}

#[tokio::test]
async fn omitted_node_selects_the_acp_server() {
    let model = "test/thing@variant";
    let server = pin_fixture(
        json!({"models":[pin_entry(model, None, None), pin_entry(model, Some("peer"), None)]}),
        None,
        Some((model, None)),
    )
    .await;
    let out = invoke(
        cli().args([
            "--quiet",
            "--url",
            &server.url,
            "set-model",
            "session",
            model,
        ]),
        None,
    )
    .await;
    assert!(out.status.success(), "{:?}", events(&out));
    let reply = &events(&out)[0];
    assert_eq!(reply["model"], model);
    assert_eq!(
        reply["node"],
        json!({"id":"server-id", "label":"local", "local":true})
    );
    let requests = server.finish().await;
    let write = &requests[requests.len() - 2];
    assert_eq!(write["method"], "session/set_config_option");
    assert_eq!(write["params"]["value"], model);
    assert_eq!(
        write["params"]["_meta"]["querymt"]["modelEntry"]["node_id"],
        "local"
    );
    assert_eq!(requests.last().unwrap()["method"], "session/resume");
}

#[tokio::test]
async fn provider_wide_advertisement_does_not_match_a_concrete_model() {
    let server = pin_fixture(
        json!({"models":[pin_entry("test/*", None, None)]}),
        None,
        None,
    )
    .await;
    let out = invoke(
        cli().args([
            "--quiet",
            "--url",
            &server.url,
            "set-model",
            "session",
            "test/specific",
        ]),
        None,
    )
    .await;
    assert_eq!(out.status.code(), Some(3));
    assert!(
        events(&out)[0]
            .to_string()
            .contains("not advertised on node local")
    );
    assert_eq!(
        server.finish().await.last().unwrap()["method"],
        "_querymt/refreshModels"
    );
}

#[tokio::test]
async fn pin_preflight_uses_a_completed_catalog_refresh() {
    for available in [false, true] {
        let server = pin_fixture(json!({
            "models":[pin_entry("test/model", Some("peer"), None)],
            "meta":{"remote_node_availability":{"peer":if available { "available" } else { "unavailable" }}},
        }), None, available.then_some(("test/model", Some("peer")))).await;
        let out = invoke(
            cli().args([
                "--quiet",
                "--url",
                &server.url,
                "set-model",
                "session",
                "test/model",
                "--node",
                "Shelf",
            ]),
            None,
        )
        .await;
        assert_eq!(
            out.status.code(),
            Some(if available { 0 } else { 3 }),
            "{:?}",
            events(&out)
        );
        let requests = server.finish().await;
        if available {
            let tail = &requests[requests.len() - 3..];
            assert_eq!(tail[0]["method"], "_querymt/refreshModels");
            assert_eq!(tail[1]["method"], "session/set_config_option");
            assert_eq!(
                tail[1]["params"]["_meta"]["querymt"]["modelEntry"]["node_id"],
                "peer"
            );
            assert_eq!(tail[2]["method"], "session/resume");
            assert_eq!(
                events(&out)[0]["node"],
                json!({"id":"peer", "label":"Shelf", "local":false})
            );
        } else {
            assert_eq!(requests.last().unwrap()["method"], "_querymt/refreshModels");
            assert!(
                events(&out)[0]
                    .to_string()
                    .contains("peer is unavailable for model test/model")
            );
        }
    }
}

#[tokio::test]
async fn a_cached_file_selects_its_default_recipe() {
    const FILE: &str = "test/hf:fixture:file.gguf";
    const RECIPE: &str = "test/recipe:fixture";
    for (profile, observed, success) in [
        (None, RECIPE, true),
        (Some(FILE), FILE, true),
        (None, FILE, false),
    ] {
        let server = pin_fixture(
            json!({"models":[pin_entry(FILE, None, Some(RECIPE))]}),
            profile,
            Some((observed, None)),
        )
        .await;
        let out = invoke(
            cli().args([
                "--quiet",
                "--url",
                &server.url,
                "set-model",
                "session",
                FILE,
            ]),
            None,
        )
        .await;
        let reply = &events(&out)[0];
        assert_eq!(
            out.status.code(),
            Some(if success { 0 } else { 3 }),
            "{reply:?}"
        );
        if success {
            assert_eq!(reply["model"], observed);
        } else {
            assert_eq!(reply["recovery"]["expected"]["model"], RECIPE);
            assert_eq!(reply["recovery"]["observed"]["model"], observed);
        }
        let requests = server.finish().await;
        let tail = &requests[requests.len() - 3..];
        assert_eq!(tail[0]["method"], "session/resume");
        assert_eq!(tail[1]["params"]["value"], FILE);
        assert_eq!(tail[2]["method"], "session/resume");
    }
}

#[tokio::test]
async fn inventory_labels_local_and_remote_copies() {
    let host = json!({"fetched_at": 1, "plan": "plus",
        "limits": [{"id": "weekly", "used_percent": 12.0, "reached": false}]});
    let host_reply = host.clone();
    let server = MockServer::start(move |request| match request["method"].as_str() {
        Some("_querymt/models") => {
            let mut catalog = usage_models();
            catalog["models"][0] = json!({"id":"codex/x", "provider":"codex", "model":"x"});
            Reply::Result(catalog)
        }
        Some("_querymt/mesh/status") => Reply::Result(json!({"peer_id": "server-id"})),
        Some("_querymt/capabilities") => Reply::Result(json!({
            "features": {"auth_account": true},
            "mesh_access_version": 1,
            "methods": ["querymt/auth/account", "querymt/mesh/getPeerAccess",
                        "querymt/mesh/providerAccountUsage", "querymt/mesh/status"],
        })),
        Some("_querymt/auth/account") => Reply::Result(json!({"accounts": [
            {"provider": "codex", "status": "ok", "account": {"limits": []}},
            {"provider": "unlisted", "status": "ok"},
        ]})),
        Some("_querymt/mesh/getPeerAccess") => Reply::Result(json!({
            "version": 1, "peer_id": "peer",
            "incoming": {"status": "granted", "quotas": [
                quota(None), quota(Some("x")),
                {"scope": {"provider_id": "codex"}, "active": false},
            ]},
        })),
        Some("_querymt/mesh/providerAccountUsage") => {
            assert_eq!(request["params"]["model_id"], "x", "the first listed model");
            Reply::Result(
                json!({"node_id": "peer", "provider_id": "codex", "model_id": "x",
                "usage": host_reply}),
            )
        }
        _ => unexpected(request),
    })
    .await;
    let out = invoke(
        cli().args(["--quiet", "--url", &server.url, "models", "--usage"]),
        None,
    )
    .await;
    assert!(out.status.success(), "{:?}", events(&out));
    let result = &events(&out)[0];
    assert_eq!(
        result["providerUsage"],
        json!([
            {"provider": "codex", "account": {"provider": "codex", "status": "ok", "account": {"limits": []}}},
            {"provider": "codex", "nodeId": "peer", "hostAccount": host, "grantQuotas": [quota(None)]},
        ])
    );
    assert_eq!(result["models"][0]["id"], result["models"][1]["id"]);
    assert_eq!(result["models"][0]["node_id"], "server-id");
    assert_eq!(result["models"][0]["node_label"], "local");
    assert_eq!(result["models"][0]["local"], true);
    assert_eq!(result["models"][1]["node_label"], "peer");
    assert_eq!(result["models"][1]["local"], false);
    assert_eq!(
        result["models"][1]["modelUsage"],
        json!({"grantQuotas": [quota(Some("x"))]})
    );
    assert!(result["models"][2].get("modelUsage").is_none());
    assert_eq!(result["usageUnavailable"], json!([]));
    let requests = server.finish().await;
    let host_reads = requests
        .iter()
        .filter(|r| r["method"] == "_querymt/mesh/providerAccountUsage")
        .count();
    assert_eq!(host_reads, 1);
}

/// An older server lists models as before; what it cannot answer is noted and
/// never asked for.
#[tokio::test]
async fn models_usage_tolerates_servers_without_usage_support() {
    for capabilities in [Some(json!({"methods": []})), None] {
        let server = MockServer::start(move |request| match request["method"].as_str() {
            Some("_querymt/models") => Reply::Result(usage_models()),
            Some("_querymt/capabilities") => match &capabilities {
                Some(caps) => Reply::Result(caps.clone()),
                None => Reply::Error(-32601, "Method not found"),
            },
            _ => unexpected(request),
        })
        .await;
        let out = invoke(
            cli().args(["--quiet", "--url", &server.url, "models", "--usage"]),
            None,
        )
        .await;
        assert!(out.status.success(), "{:?}", events(&out));
        let result = &events(&out)[0];
        assert_eq!(result["models"].as_array().unwrap().len(), 3);
        assert_eq!(result["providerUsage"], json!([]));
        let sources: Vec<_> = result["usageUnavailable"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["source"].as_str().unwrap().to_owned())
            .collect();
        assert!(sources.contains(&"localAccounts".to_owned()), "{sources:?}");
        assert!(sources.contains(&"meshGrant".to_owned()), "{sources:?}");
        assert!(sources.contains(&"hostAccount".to_owned()), "{sources:?}");
        server.finish().await;
    }
}

/// A peer that fails or answers about something else costs only its usage.
#[tokio::test]
async fn models_usage_drops_failed_and_mismatched_peer_answers() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_querymt/models") => Reply::Result(usage_models()),
        Some("_querymt/capabilities") => Reply::Result(json!({
            "mesh_access_version": 1,
            "methods": ["querymt/mesh/getPeerAccess", "querymt/mesh/providerAccountUsage"],
        })),
        Some("_querymt/mesh/getPeerAccess") => Reply::Error(-32603, "peer unreachable"),
        Some("_querymt/mesh/providerAccountUsage") => Reply::Result(
            json!({"node_id": "peer", "provider_id": "codex", "model_id": "other", "usage": {}}),
        ),
        _ => unexpected(request),
    })
    .await;
    let out = invoke(
        cli().args(["--quiet", "--url", &server.url, "models", "--usage"]),
        None,
    )
    .await;
    assert!(out.status.success(), "{:?}", events(&out));
    let result = &events(&out)[0];
    assert_eq!(result["providerUsage"], json!([]));
    assert_eq!(
        result["usageUnavailable"],
        json!([
            {"source": "localAccounts", "reason": "not_supported"},
            {"source": "meshGrant", "reason": "request_failed", "nodeId": "peer"},
            {"source": "hostAccount", "reason": "invalid_response", "nodeId": "peer", "provider": "codex"},
        ])
    );
    server.finish().await;
}

#[tokio::test]
async fn models_usage_distinguishes_unavailable_and_empty_grants() {
    for (incoming, reason) in [
        (json!({"status": "unavailable"}), Some("request_failed")),
        (json!({"status": "legacy"}), Some("not_supported")),
        (json!({"status": "denied"}), Some("denied")),
        (json!({"status": "granted", "quotas": []}), None),
    ] {
        let server = MockServer::start(move |request| match request["method"].as_str() {
            Some("_querymt/models") => Reply::Result(usage_models()),
            Some("_querymt/capabilities") => Reply::Result(json!({
                "mesh_access_version": 1,
                "methods": ["querymt/mesh/getPeerAccess"],
            })),
            Some("_querymt/mesh/getPeerAccess") => Reply::Result(json!({
                "version": 1, "peer_id": "peer", "incoming": incoming,
            })),
            _ => unexpected(request),
        })
        .await;
        let out = invoke(
            cli().args(["--quiet", "--url", &server.url, "models", "--usage"]),
            None,
        )
        .await;
        assert!(out.status.success(), "{:?}", events(&out));
        let result = &events(&out)[0];
        let mut expected = usage_models();
        for (index, row) in expected["models"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            row["node_id"] = if index == 0 {
                Value::Null
            } else {
                json!("peer")
            };
            row["node_label"] = if index == 0 {
                json!("local")
            } else {
                json!("peer")
            };
            row["local"] = json!(index == 0);
        }
        assert_eq!(result["models"], expected["models"]);
        assert_eq!(result["providerUsage"], json!([]));
        let grant = result["usageUnavailable"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["source"] == "meshGrant");
        assert_eq!(
            grant.cloned(),
            reason.map(|r| json!({
                "source": "meshGrant", "reason": r, "nodeId": "peer",
            }))
        );
        server.finish().await;
    }
}

#[tokio::test]
async fn mesh_clear_returns_a_peer_to_the_host_defaults() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_querymt/capabilities") => Reply::Result(mesh_capabilities()),
        Some("_querymt/mesh/clearPeerAccess") => {
            assert_eq!(
                request["params"],
                json!({"version": 1, "peer_id": "peer", "expected_revision": "r1"})
            );
            Reply::Result(json!({"version": 1, "peer_id": "peer", "outgoing": {
                "revision": "r2", "grant": {"mode": "full"},
                "source": {"kind": "default", "defaults": ["lan"]}
            }}))
        }
        _ => unexpected(request),
    })
    .await;
    let out = invoke(
        cli().args([
            "--quiet",
            "--url",
            &server.url,
            "mesh",
            "clear",
            "peer",
            "--expected-revision",
            "r1",
        ]),
        None,
    )
    .await;
    assert!(out.status.success(), "{:?}", events(&out));
    let output = events(&out);
    assert!(
        output
            .iter()
            .any(|event| event.to_string().contains("\"defaults\":[\"lan\"]")),
        "{output:?}"
    );
    server.finish().await;
}

#[tokio::test]
async fn mesh_amount_only_update_uses_the_scoped_window_and_original_revision() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_querymt/capabilities") => Reply::Result(mesh_capabilities()),
        Some("_querymt/mesh/getPeerAccess") => {
            assert_eq!(request["params"], json!({"version": 1, "peer_id": "peer"}));
            Reply::Result(json!({"version": 1, "peer_id": "peer", "outgoing": {
                "revision": "newer",
                "quotas": [
                    {"scope": {"provider_id": "test"}, "limit": {"kind": "finite", "window": "weekly"}},
                    {"scope": {"provider_id": "test", "model_id": "model"}, "limit": {"kind": "finite", "window": "daily"}},
                ]
            }}))
        }
        Some("_querymt/mesh/setPeerQuota") => {
            assert_eq!(request["params"], json!({
                "version": 1, "peer_id": "peer", "expected_revision": "original",
                "scope": {"provider_id": "test", "model_id": "model"},
                "operation": "update", "limit": {"kind": "finite", "limit_tokens": "100", "window": "daily"},
            }));
            Reply::ErrorWithData(json!({"code": "mesh_access_conflict"}))
        }
        _ => unexpected(request),
    }).await;
    let out = invoke(
        cli().args([
            "--quiet",
            "--url",
            &server.url,
            "mesh",
            "set-quota",
            "peer",
            "--expected-revision",
            "original",
            "--provider",
            "test",
            "--model",
            "model",
            "--tokens",
            "100",
            "--operation",
            "update",
        ]),
        None,
    )
    .await;
    assert!(!out.status.success());
    let requests = server.finish().await;
    assert_eq!(
        requests
            .iter()
            .filter(|r| r["method"] == "_querymt/mesh/getPeerAccess")
            .count(),
        1
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r["method"] == "_querymt/mesh/setPeerQuota")
            .count(),
        1
    );
}

#[tokio::test]
async fn mesh_invalid_token_count_is_a_usage_error_without_a_quota_write() {
    for input in ["0.0001k", "9223372036854.775808M"] {
        let server = MockServer::start(unexpected).await;
        let out = invoke(
            cli().args([
                "--quiet",
                "--url",
                &server.url,
                "mesh",
                "set-quota",
                "peer",
                "--expected-revision",
                "r1",
                "--provider",
                "test",
                "--tokens",
                input,
                "--operation",
                "reconfigure",
            ]),
            None,
        )
        .await;
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            events(&out)[0]["error"]
                .as_str()
                .unwrap()
                .contains("--tokens")
        );
        let requests = server.finish().await;
        assert!(requests.is_empty(), "{requests:?}");
    }
}

#[tokio::test]
async fn mesh_mutation_rejection_is_not_automatically_retried() {
    for disconnect in [false, true] {
        let server = MockServer::start(move |request| match request["method"].as_str() {
            Some("_querymt/capabilities") => Reply::Result(mesh_capabilities()),
            Some("_querymt/mesh/setPeerAccess") if disconnect => Reply::Disconnect,
            Some("_querymt/mesh/setPeerAccess") => Reply::ErrorWithData(json!({"code": -32000, "message": "conflict", "data": {"code": "mesh_access_conflict", "actual_revision": "r2"}})),
            _ => unexpected(request),
        }).await;
        let out = invoke(
            cli().args([
                "--quiet",
                "--url",
                &server.url,
                "mesh",
                "set",
                "peer",
                "--expected-revision",
                "r1",
                "--grant",
                "{\"mode\":\"none\"}",
            ]),
            None,
        )
        .await;
        assert!(!out.status.success());
        let values = events(&out);
        let recovery = &values[0]["recovery"];
        assert_eq!(
            recovery["deliveryState"],
            if disconnect { "unknown" } else { "rejected" }
        );
        assert_eq!(recovery["expectedRevision"], "r1");
        assert_eq!(recovery["peerId"], "peer");
        if !disconnect {
            assert_eq!(recovery["rpcData"]["code"], "mesh_access_conflict");
        }
        assert_eq!(server.finish().await.len(), 3);
    }
}

#[tokio::test]
async fn mesh_watch_filters_notifications_without_a_session() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_querymt/capabilities") => {
            let notices = (0..70).map(|_| "other").chain(["peer"]).map(|peer|
                json!({"jsonrpc": "2.0", "method": "querymt/mesh/peerAccessChanged",
                    "params": {"version": 1, "peer_id": peer, "direction": "incoming", "reason": "quota"}})
            ).collect();
            Reply::WithNotifications(notices, mesh_capabilities())
        }
        _ => unexpected(request),
    }).await;
    let out = invoke(
        cli().args([
            "--quiet",
            "--url",
            &server.url,
            "mesh",
            "watch",
            "peer",
            "--timeout",
            "2",
        ]),
        None,
    )
    .await;
    assert!(out.status.success(), "{:?}", events(&out));
    let values = events(&out);
    assert_eq!(
        values,
        vec![
            json!({"ok": true, "type": "mesh_peer_access_changed", "version": 1, "peer_id": "peer", "direction": "incoming", "reason": "quota"})
        ]
    );
    assert_eq!(server.finish().await.len(), 2);
}

#[tokio::test]
async fn mesh_watch_times_out_without_a_match() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_querymt/capabilities") => Reply::Result(mesh_capabilities()),
        _ => unexpected(request),
    })
    .await;
    let out = invoke(
        cli().args([
            "--quiet",
            "--url",
            &server.url,
            "mesh",
            "watch",
            "peer",
            "--timeout",
            "1",
        ]),
        None,
    )
    .await;
    assert_eq!(out.status.code(), Some(4));
    assert_eq!(events(&out)[0]["ok"], false);
    assert_eq!(server.finish().await.len(), 2);
}

fn runtime(phase: &str, steerable: bool) -> Reply {
    Reply::Result(json!({
        "phase": phase, "steerable": steerable, "active_run_id": "run-1",
        "observation": {"availability": "live", "epoch": "actor-1", "revision": 1},
    }))
}

fn accepted(request: &Value) -> Reply {
    Reply::Result(json!({
        "status": if request["method"] == "_querymt/session/steer" { "steered" } else { "queued" },
        "data": { "input_id": request["params"]["client_input_id"], "position": 1, "run_id": "run-1" },
    }))
}

fn unexpected(request: &Value) -> Reply {
    panic!("unexpected RPC: {}", request["method"])
}

fn assistant_chunk(text: &str) -> Value {
    json!({"jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": "session-1", "update": {"sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": text}},
    }})
}

#[tokio::test]
async fn prompt_keeps_prefix_when_idle_barrier_delivers_more_text() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("session/resume" | "session/load") => Reply::Result(json!({})),
        Some("session/prompt") => Reply::WithNotifications(
            vec![assistant_chunk("prefix ")],
            json!({"stopReason": "end_turn"}),
        ),
        Some("_querymt/session/runtimeState") => {
            assert_eq!(request["params"]["wait_for_updates"], true);
            let Reply::Result(idle) = runtime("idle", false) else {
                unreachable!()
            };
            Reply::WithNotifications(vec![assistant_chunk("suffix")], idle)
        }
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "prompt",
            "--delivery",
            "prompt",
            "session-1",
            "text",
        ]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(events(&output).last().unwrap()["text"], "prefix suffix");
    server.finish().await;
}

#[tokio::test]
async fn follow_timeout_bounds_stalled_resume_and_load() {
    for stalled in ["session/resume", "session/load"] {
        let server = MockServer::start(move |request| match request["method"].as_str() {
            Some(method) if method == stalled => Reply::Pending,
            Some("session/resume") => Reply::Result(json!({})),
            _ => unexpected(request),
        })
        .await;
        let output = invoke(
            cli().args([
                "--url",
                &server.url,
                "--quiet",
                "follow",
                "session-1",
                "--timeout",
                "1",
            ]),
            None,
        )
        .await;
        assert_eq!(output.status.code(), Some(4), "{output:?}");
        let error = events(&output).pop().unwrap();
        assert_eq!(error["recovery"]["stage"], "open");
        assert_eq!(error["recovery"]["sessionId"], "session-1");
        assert!(
            server
                .finish()
                .await
                .iter()
                .any(|request| request["method"] == stalled)
        );
    }
}

#[tokio::test]
async fn follow_collects_live_text_during_attachment_and_before_idle() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("session/resume") => Reply::Result(json!({})),
        Some("session/load") => {
            let mut replay = assistant_chunk("history");
            replay["params"]["_meta"]["querymtReplay"] = json!(true);
            Reply::WithNotifications(vec![assistant_chunk("live "), replay], json!({}))
        }
        Some("_querymt/session/runtimeState") => {
            assert_eq!(request["params"]["wait_for_updates"], true);
            let Reply::Result(idle) = runtime("idle", false) else {
                unreachable!()
            };
            Reply::WithNotifications(vec![assistant_chunk("final")], idle)
        }
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args(["--url", &server.url, "--quiet", "follow", "session-1"]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(events(&output).last().unwrap()["text"], "live final");
    server.finish().await;
}

#[tokio::test]
async fn queue_and_steer_preserve_explicit_stdin_payloads_without_loading_history() {
    for method in ["queue", "steer"] {
        let wire = format!("_querymt/session/{method}");
        let server = MockServer::start(move |request| {
            if request["method"] == wire {
                accepted(request)
            } else if request["method"] == "_querymt/session/runtimeState" {
                runtime("tools", true)
            } else {
                unexpected(request)
            }
        })
        .await;
        let payload = "---\ncallback_id: test\n---\nLiteral $HOME and 'quotes'\n";
        let output = invoke(
            cli().args(["--url", &server.url, "--quiet", method, "session-1", "-"]),
            Some(payload),
        )
        .await;
        assert!(output.status.success(), "{output:?}");
        let result = events(&output).pop().unwrap();
        assert_eq!(result["deliveryState"], "accepted");
        let requests = server.finish().await;
        let submit = requests.last().unwrap();
        assert_eq!(submit["params"]["session_id"], "session-1");
        assert_eq!(submit["params"]["prompt"][0]["text"], payload);
        assert_eq!(submit["params"]["client_input_id"], result["clientInputId"]);
        if method == "steer" {
            assert_eq!(submit["params"]["expected_run_id"], "run-1");
        }
    }
}

#[tokio::test]
async fn nonwaiting_prompts_emit_receipts_without_resume_load_or_prompt_rpcs() {
    for method in ["queue", "steer"] {
        let wire = format!("_querymt/session/{method}");
        let server = MockServer::start(move |request| {
            if request["method"] == wire {
                accepted(request)
            } else if request["method"] == "_querymt/session/runtimeState" {
                runtime("tools", true)
            } else {
                unexpected(request)
            }
        })
        .await;
        let output = invoke(
            cli().args([
                "--url",
                &server.url,
                "--quiet",
                "prompt",
                "--delivery",
                method,
                "--until-idle",
                "false",
                "session-1",
                "-",
            ]),
            Some("-"),
        )
        .await;
        assert!(output.status.success(), "{output:?}");
        let events = events(&output);
        let receipt = events.iter().find(|e| e["type"] == "submitted").unwrap();
        let done = events.last().unwrap();
        assert_eq!(done["type"], "done");
        assert_eq!(done["observationState"], "not_waited");
        assert_eq!(
            done["stopReason"],
            if method == "steer" {
                "steered"
            } else {
                "queued"
            }
        );
        assert_eq!(receipt["clientInputId"], done["clientInputId"]);
        let requests = server.finish().await;
        assert_eq!(requests.last().unwrap()["params"]["prompt"][0]["text"], "-");
    }
}

#[tokio::test]
async fn auto_delivery_to_a_busy_session_also_avoids_history_loading() {
    let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
        "_querymt/session/runtimeState" => runtime("tools", true),
        "_querymt/session/steer" => accepted(request),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "prompt",
            "--until-idle",
            "false",
            "session-1",
            "callback",
        ]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(events(&output).last().unwrap()["delivery"], "steer");
    server.finish().await;
}

#[tokio::test]
async fn rejected_and_uncertain_submissions_keep_the_generated_input_id() {
    for (reply, state, code) in [
        (0, "unknown", 2),
        (-32602, "rejected", 3),
        (-32603, "unknown", 3),
    ] {
        let server = MockServer::start(move |request| {
            assert_eq!(request["method"], "_querymt/session/queue");
            if reply == 0 {
                Reply::Disconnect
            } else {
                Reply::Error(reply, "submit failed")
            }
        })
        .await;
        let output = invoke(
            cli().args([
                "--url",
                &server.url,
                "--quiet",
                "queue",
                "session-1",
                "work",
            ]),
            None,
        )
        .await;
        assert_eq!(output.status.code(), Some(code));
        let result = events(&output).pop().unwrap();
        assert_eq!(result["recovery"]["deliveryState"], state);
        assert_eq!(result["recovery"]["stage"], "submit");
        let requests = server.finish().await;
        assert_eq!(
            result["recovery"]["clientInputId"],
            requests.last().unwrap()["params"]["client_input_id"]
        );
    }
}

fn delegate_state() -> Arc<std::sync::Mutex<Value>> {
    Arc::new(std::sync::Mutex::new(json!({
        "version":1, "session_id":"delegating-session", "profile_id":"quorum", "durable":true, "editable":true, "revision":4,
        "assignments":[
            {"agent_id":"coder", "source":"override", "model":{"model_id":"test/unadvertised", "node_id":"old-peer"}, "configured_default_model_id":"test/coder", "reasoning_effort":"auto"},
            {"agent_id":"reviewer", "source":"profile_default", "model":null, "configured_default_model_id":"test/reviewer", "reasoning_effort":null},
        ],
        "orphaned_overrides":[{"agent_id":"retired", "model":{"model_id":"test/retired"}, "reasoning_effort":null}],
    })))
}

#[derive(Clone, Copy, PartialEq)]
enum DelegateReply {
    Normal,
    OldServer,
    Conflict,
    LostReply,
    BadReadback,
    Batch,
    BatchMissing,
    BatchPartial,
}

async fn delegate_fixture(state: Arc<std::sync::Mutex<Value>>, reply: DelegateReply) -> MockServer {
    delegate_fixture_with_file(state, reply, None).await
}

async fn delegate_fixture_with_file(
    state: Arc<std::sync::Mutex<Value>>,
    reply: DelegateReply,
    file: Option<std::path::PathBuf>,
) -> MockServer {
    let mut writes = 0;
    let batch = matches!(
        reply,
        DelegateReply::Batch | DelegateReply::BatchMissing | DelegateReply::BatchPartial
    );
    MockServer::start(move |request| {
        let mut state = state.lock().unwrap();
        let params = &request["params"];
        match request["method"].as_str().unwrap() {
            "_querymt/capabilities" => Reply::Result(json!({
                "strict_model_routing_version": if reply == DelegateReply::OldServer { Value::Null } else { json!(1) },
                "methods": ["querymt/session/delegateModels", "querymt/session/setDelegateModel", "querymt/refreshModels", "querymt/mesh/status", "querymt/mesh/nodes"],
            })),
            "_querymt/refreshModels" => {
                assert_eq!(params["wait_for_completion"], true);
                let mut models = vec![pin_entry("test/next",None,None), pin_entry("test/reviewer",None,None)];
                if batch {
                    models.extend([pin_entry("test/next",Some("peer"),None), pin_entry("test/unadvertised",Some("peer"),None)]);
                    if reply != DelegateReply::BatchMissing { models.push(pin_entry("test/reviewer",Some("peer"),None)); }
                }
                Reply::Result(json!({"models":models,"meta":{"remote_node_availability":{"peer":"available"}}}))
            }
            "session/new" if batch => Reply::Result(json!({"sessionId":state["session_id"]})),
            "session/resume" if batch => Reply::Result(json!({"configOptions":[{
                "id":"model","name":"Model","type":"select","currentValue":"test/main","options":[],
                "_meta":{"querymt":{"modelEntry":{"node_id":"main-peer"}}},
            }]})),
            "session/prompt" if batch => Reply::Result(json!({"stopReason":"end_turn"})),
            "_querymt/session/delegateModels" => {
                assert_eq!(params["sessionId"], state["session_id"]);
                let mut snapshot = state.clone();
                if writes > 0 && reply == DelegateReply::BadReadback { snapshot["revision"] = json!(999); }
                Reply::Result(snapshot)
            }
            "_querymt/session/setDelegateModel" => {
                assert!(writes < if batch { 2 } else { 1 }, "not retried");
                writes += 1;
                assert_eq!(params["expectedRevision"], state["revision"]);
                if reply == DelegateReply::Conflict {
                    return Reply::ErrorWithData(json!({"code":-32020,"message":"revision conflict","data":{"code":"delegate_assignment_conflict","actual_revision":5}}));
                }
                let assignment = state["assignments"].as_array_mut().unwrap().iter_mut().find(|row| row["agent_id"] == params["agentId"]).unwrap();
                if let Some(model) = params.get("modelId") {
                    assignment["model"] = if model.is_null() { Value::Null } else { json!({"model_id":model,"node_id":params["nodeId"]}) };
                    assignment["source"] = if model.is_null() { json!("profile_default") } else { json!("override") };
                }
                if let Some(effort) = params.get("reasoningEffort") { assignment["reasoning_effort"] = effort.clone(); }
                let next_rev = state["revision"].as_u64().unwrap() + 1;
                state["revision"] = json!(next_rev);
                if let Some(file) = &file {
                    std::fs::write(file, serde_json::to_vec(&*state).unwrap()).unwrap();
                }
                if reply == DelegateReply::LostReply || reply == DelegateReply::BatchPartial && writes == 2 { return Reply::Disconnect; }
                Reply::Result(json!({"version":1,"durable":true,"session_id":params["sessionId"],"agent_id":params["agentId"],"revision":next_rev}))
            }
            _ => discovery_reply(request),
        }
    }).await
}

async fn invoke_delegate(server: &MockServer, agent: &str, flags: &[&str]) -> Output {
    invoke(
        cli()
            .args([
                "--quiet",
                "--url",
                &server.url,
                "set-delegate-model",
                "delegating-session",
                agent,
            ])
            .args(flags),
        None,
    )
    .await
}

fn delegate_requests(requests: &[Value]) -> Vec<&Value> {
    requests
        .iter()
        .filter(|request| {
            matches!(
                request["method"].as_str(),
                Some("_querymt/session/delegateModels" | "_querymt/session/setDelegateModel")
            )
        })
        .collect()
}

#[tokio::test]
async fn standalone_effort_update_leaves_the_delegate_route_unchanged() {
    let state = delegate_state();
    for (agent, effort, expected_effort) in [
        ("coder", "high", json!("high")),
        ("reviewer", "auto", json!("auto")),
        ("coder", "inherit", Value::Null),
    ] {
        let server = delegate_fixture(state.clone(), DelegateReply::Normal).await;
        let out = invoke_delegate(&server, agent, &["--effort", effort]).await;
        assert!(out.status.success(), "{:?}", events(&out));
        let record = &events(&out)[0];
        assert_eq!(
            record["assignment"]["model"]["node_id"],
            if agent == "coder" {
                json!("old-peer")
            } else {
                Value::Null
            }
        );
        assert_eq!(record["assignment"]["reasoning_effort"], expected_effort);
        let requests = server.finish().await;
        assert_eq!(requests.len(), 5, "no discovery or catalog requests");
        let calls = delegate_requests(&requests);
        assert_eq!(calls[0]["method"], "_querymt/session/delegateModels");
        assert_eq!(calls[1]["method"], "_querymt/session/setDelegateModel");
        assert!(calls[1]["params"].get("modelId").is_none());
        assert!(calls[1]["params"].get("nodeId").is_none());
        assert_eq!(calls[2]["method"], "_querymt/session/delegateModels");
    }
    let server = delegate_fixture(state, DelegateReply::OldServer).await;
    let out = invoke_delegate(&server, "coder", &["--effort", "low"]).await;
    assert_eq!(out.status.code(), Some(3));
    assert!(delegate_requests(&server.finish().await).is_empty());
}

#[tokio::test]
async fn delegate_model_selection_defaults_to_local() {
    let server = delegate_fixture(delegate_state(), DelegateReply::Normal).await;
    let out = invoke_delegate(&server, "coder", &["test/next"]).await;
    assert!(out.status.success(), "{:?}", events(&out));
    let assignment = &events(&out)[0]["assignment"];
    assert_eq!(
        assignment["model"],
        json!({"model_id":"test/next","node_id":"server-id"})
    );
    assert_eq!(assignment["reasoning_effort"], "auto");
    let requests = server.finish().await;
    let calls = delegate_requests(&requests);
    assert_eq!(calls[1]["params"]["nodeId"], "server-id");
    assert!(calls[1]["params"].get("reasoningEffort").is_none());
}

#[tokio::test]
async fn delegate_listing_distinguishes_defaults_from_overrides() {
    let server = delegate_fixture(delegate_state(), DelegateReply::OldServer).await;
    let out = invoke(
        cli().args([
            "--quiet",
            "--url",
            &server.url,
            "delegates",
            "delegating-session",
        ]),
        None,
    )
    .await;
    assert!(out.status.success(), "{:?}", events(&out));
    let snapshot = &events(&out)[0];
    assert_eq!(snapshot["revision"], 4);
    assert_eq!(snapshot["durable"], true);
    assert_eq!(snapshot["editable"], true);
    assert_eq!(snapshot["assignments"][0]["source"], "override");
    assert_eq!(snapshot["assignments"][0]["reasoning_effort"], "auto");
    assert_eq!(snapshot["assignments"][1]["source"], "profile_default");
    assert_eq!(snapshot["assignments"][1]["reasoning_effort"], Value::Null);
    assert_eq!(snapshot["orphaned_overrides"][0]["agent_id"], "retired");
    assert_eq!(delegate_requests(&server.finish().await).len(), 1);
}

#[tokio::test]
async fn delegate_update_and_reset_verify_persistent_state() {
    let state = delegate_state();
    let file = test_config_dir().join("delegate-assignments.json");
    std::fs::write(&file, serde_json::to_vec(&*state.lock().unwrap()).unwrap()).unwrap();
    for (flags, prior) in [
        (&["test/next", "--effort", "high"][..], 4),
        (&["--reset"][..], 5),
    ] {
        let stored = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let server = delegate_fixture_with_file(
            Arc::new(std::sync::Mutex::new(stored)),
            DelegateReply::Normal,
            Some(file.clone()),
        )
        .await;
        let out = invoke_delegate(&server, "coder", flags).await;
        assert!(out.status.success(), "{:?}", events(&out));
        let requests = server.finish().await;
        let calls = delegate_requests(&requests);
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[1]["params"]["expectedRevision"], prior);
        assert_eq!(events(&out)[0]["revision"], prior + 1);
        if prior == 5 {
            let assignment = &events(&out)[0]["assignment"];
            assert_eq!(assignment["configured_default_model_id"], "test/coder");
            assert_eq!(assignment["model"], Value::Null);
            assert_eq!(assignment["reasoning_effort"], Value::Null);
            assert_eq!(calls[1]["params"].get("modelId"), Some(&Value::Null));
            assert_eq!(
                calls[1]["params"].get("reasoningEffort"),
                Some(&Value::Null)
            );
            assert!(calls[1]["params"].get("nodeId").is_none());
        }
    }
    std::fs::remove_file(file).unwrap();
    // A reset is a verified null write: it needs the delegate methods, not strict routing.
    let server = delegate_fixture(delegate_state(), DelegateReply::OldServer).await;
    let out = invoke_delegate(&server, "coder", &["--reset"]).await;
    assert!(out.status.success(), "{:?}", events(&out));
    assert_eq!(delegate_requests(&server.finish().await).len(), 3);
    for invalid in [
        &["--reset", "test/next"][..],
        &["--reset", "--node", "local"][..],
        &["--reset", "--effort", "high"][..],
    ] {
        let server = delegate_fixture(state.clone(), DelegateReply::Normal).await;
        let out = invoke_delegate(&server, "coder", invalid).await;
        assert_eq!(out.status.code(), Some(1), "{:?}", events(&out));
        assert!(delegate_requests(&server.finish().await).is_empty());
    }
}

#[tokio::test]
async fn delegate_write_needs_an_editable_revision() {
    for (agent, field, value, exit) in [
        ("coder", "editable", json!(false), 3),
        ("coder", "revision", Value::Null, 3),
        ("unknown", "editable", json!(true), 1),
    ] {
        let state = delegate_state();
        state.lock().unwrap()[field] = value;
        let server = delegate_fixture(state, DelegateReply::Normal).await;
        let out = invoke_delegate(&server, agent, &["--effort", "high"]).await;
        assert_eq!(out.status.code(), Some(exit), "{:?}", events(&out));
        assert_eq!(delegate_requests(&server.finish().await).len(), 1);
    }
}

#[tokio::test]
async fn conflicting_or_uncertain_delegate_write_is_not_retried() {
    for (reply, class, exit, count) in [
        (DelegateReply::Conflict, "rejected", 3, 2),
        (DelegateReply::LostReply, "unknown", 2, 2),
        (DelegateReply::BadReadback, "acknowledged_unverified", 3, 3),
    ] {
        let server = delegate_fixture(delegate_state(), reply).await;
        let out = invoke_delegate(&server, "coder", &["--effort", "low"]).await;
        let error = &events(&out)[0];
        assert_eq!(out.status.code(), Some(exit), "{error}");
        assert_eq!(error["recovery"]["expectedRevision"], 4);
        assert_eq!(error["recovery"]["agentId"], "coder");
        assert_eq!(error["recovery"]["configWriteState"], class);
        assert_eq!(delegate_requests(&server.finish().await).len(), count);
    }
}

fn assert_verified_batch(requests: &[Value], count: usize) {
    let calls = delegate_requests(requests);
    assert_eq!(calls.len(), 1 + count * 2);
    for (index, pair) in calls[1..].as_chunks::<2>().0.iter().enumerate() {
        assert_eq!(pair[0]["method"], "_querymt/session/setDelegateModel");
        assert_eq!(pair[0]["params"]["expectedRevision"], 4 + index);
        assert_eq!(pair[1]["method"], "_querymt/session/delegateModels");
    }
    let last = requests
        .iter()
        .rev()
        .take(2)
        .map(|request| request["method"].as_str().unwrap())
        .collect::<Vec<_>>();
    // Discovery for receipt labels can follow the final model read. The prompt
    // must still come after both the delegate readbacks and the model read.
    assert_eq!(last[0], "session/prompt");
    let model_read = requests
        .iter()
        .position(|request| request["method"] == "session/resume")
        .unwrap();
    let delegate_read = requests
        .iter()
        .rposition(|request| request["method"] == "_querymt/session/delegateModels")
        .unwrap();
    assert!(delegate_read < model_read);
}

#[tokio::test]
async fn creation_effort_alone_leaves_delegate_routes_unchanged() {
    for (flags, count, pins) in [
        (&["--delegate-effort", "coder=high"][..], 1, false),
        (&["--delegate-effort", "*=high"][..], 2, false),
        (
            &[
                "--delegate-effort",
                "*=high",
                "--delegate-model",
                "reviewer=test/next",
            ][..],
            2,
            true,
        ),
    ] {
        let server = delegate_fixture(delegate_state(), DelegateReply::Batch).await;
        let out = invoke_creation(&server, true, "quorum", flags).await;
        assert!(out.status.success(), "{:?}", events(&out));
        let status = created_status(&out);
        let assignments = status["delegates"].as_array().unwrap();
        assert_eq!(assignments[0]["model"]["node_id"], "old-peer");
        assert_eq!(assignments[0]["reasoning_effort"], "high");
        if count == 2 {
            assert_eq!(
                assignments[1]["model"]["node_id"],
                if pins {
                    json!("server-id")
                } else {
                    Value::Null
                }
            );
        }
        let requests = server.finish().await;
        assert_verified_batch(&requests, count);
        assert_eq!(
            requests
                .iter()
                .filter(|request| request["method"] == "_querymt/refreshModels")
                .count(),
            usize::from(pins)
        );
        assert!(
            delegate_requests(&requests)[1]["params"]
                .get("modelId")
                .is_none()
        );
    }
}

#[tokio::test]
async fn wildcard_node_keeps_each_delegate_model() {
    let server = delegate_fixture(delegate_state(), DelegateReply::Batch).await;
    let out = invoke_creation(
        &server,
        true,
        "quorum",
        &[
            "--delegate-node",
            "*=Shelf",
            "--delegate-effort",
            "reviewer=max",
        ],
    )
    .await;
    assert!(out.status.success(), "{:?}", events(&out));
    let status = created_status(&out);
    assert_eq!(
        status["delegates"][0]["model"],
        json!({"model_id":"test/unadvertised","node_id":"peer"})
    );
    assert_eq!(
        status["delegates"][1]["model"],
        json!({"model_id":"test/reviewer","node_id":"peer"})
    );
    assert_eq!(status["delegates"][1]["reasoning_effort"], "max");
    assert_verified_batch(&server.finish().await, 2);
}

#[tokio::test]
async fn explicit_delegate_fields_override_wildcard_fields() {
    let server = delegate_fixture(delegate_state(), DelegateReply::Batch).await;
    let out = invoke_creation(
        &server,
        false,
        "quorum",
        &[
            "--delegate-model",
            "*=test/next",
            "--delegate-node",
            "*=Shelf",
            "--delegate-effort",
            "*=medium",
            "--delegate-model",
            "reviewer=test/reviewer",
            "--delegate-node",
            "reviewer=local",
            "--delegate-effort",
            "coder=inherit",
        ],
    )
    .await;
    assert!(out.status.success(), "{:?}", events(&out));
    let status = created_status(&out);
    assert_eq!(
        status["delegates"][0]["model"],
        json!({"model_id":"test/next","node_id":"peer"})
    );
    assert_eq!(status["delegates"][0]["reasoning_effort"], Value::Null);
    assert_eq!(
        status["delegates"][1]["model"],
        json!({"model_id":"test/reviewer","node_id":"server-id"})
    );
    assert_eq!(status["delegates"][1]["reasoning_effort"], "medium");
    server.finish().await;
}

#[tokio::test]
async fn invalid_delegate_batch_cannot_submit_a_prompt() {
    for (flags, error, code) in [
        (&["--delegate-effort", "retired=high"][..], "retired", 1),
        (
            &[
                "--delegate-model",
                "coder=test/next",
                "--delegate-model",
                "coder=test/next",
            ][..],
            "duplicate",
            1,
        ),
        (&["--delegate-node", "*=Shelf"][..], "test/reviewer", 3),
    ] {
        let server = delegate_fixture(delegate_state(), DelegateReply::BatchMissing).await;
        let out = invoke_creation(&server, true, "quorum", flags).await;
        assert_eq!(out.status.code(), Some(code), "{:?}", events(&out));
        assert!(events(&out).last().unwrap().to_string().contains(error));
        let requests = server.finish().await;
        assert!(!requests.iter().any(|request| matches!(
            request["method"].as_str(),
            Some("_querymt/session/setDelegateModel" | "session/prompt")
        )));
    }
}

#[tokio::test]
async fn partial_delegate_batch_preserves_recovery_information() {
    let server = delegate_fixture(delegate_state(), DelegateReply::BatchPartial).await;
    let out = invoke_creation(&server, true, "quorum", &["--delegate-effort", "*=max"]).await;
    assert_eq!(out.status.code(), Some(2), "{:?}", events(&out));
    let records = events(&out);
    let recovery = &records.last().unwrap()["recovery"];
    assert_eq!(recovery["sessionId"], "delegating-session");
    assert_eq!(recovery["creationState"], "created");
    assert_eq!(recovery["deliveryState"], "not_submitted");
    assert_eq!(recovery["agentId"], "reviewer");
    assert_eq!(recovery["expectedRevision"], 5);
    assert_eq!(recovery["configWriteState"], "unknown");
    assert_eq!(recovery["confirmedDelegates"].as_array().unwrap().len(), 1);
    assert_eq!(recovery["confirmedDelegates"][0]["agent_id"], "coder");
    assert_eq!(recovery["confirmedDelegates"][0]["reasoning_effort"], "max");
    let requests = server.finish().await;
    assert_eq!(
        requests.last().unwrap()["method"],
        "_querymt/session/setDelegateModel"
    );
    assert_eq!(delegate_requests(&requests).len(), 4);
}

#[tokio::test]
async fn existing_session_prompt_rejects_creation_routing_flags() {
    let cwd = std::env::current_dir().unwrap();
    for (flag, value) in [
        ("--node", "local"),
        ("--delegate-model", "coder=test/model"),
        ("--delegate-node", "coder=local"),
        ("--delegate-effort", "coder=high"),
    ] {
        for with_cwd in [false, true] {
            for batch in [false, true] {
                let server = MockServer::start(unexpected).await;
                let mut command = cli();
                command.args(["--url", &server.url, "--quiet"]);
                let directory = if with_cwd {
                    format!("--cwd '{}'", cwd.display())
                } else {
                    String::new()
                };
                if batch {
                    command.args([
                        "exec",
                        &format!("prompt {directory} {flag} {value} existing work"),
                    ]);
                } else {
                    command.arg("prompt");
                    if with_cwd {
                        command.arg("--cwd").arg(&cwd);
                    }
                    command.args([flag, value, "existing", "work"]);
                }
                let out = invoke(&mut command, None).await;
                assert_eq!(out.status.code(), Some(1), "{:?}", events(&out));
                assert!(
                    events(&out)
                        .last()
                        .unwrap()
                        .to_string()
                        .contains("require prompt --new")
                );
                assert!(
                    server
                        .finish()
                        .await
                        .iter()
                        .all(|request| request["method"] == "initialize")
                );
            }
        }
    }
}

#[tokio::test]
async fn existing_session_prompt_uses_cwd_to_reopen_in_direct_and_exec_modes() {
    let cwd = std::env::current_dir().unwrap();
    for batch in [false, true] {
        let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
            "session/resume" | "session/load" => Reply::Result(json!({})),
            "session/prompt" => Reply::Result(json!({"stopReason":"end_turn"})),
            _ => unexpected(request),
        })
        .await;
        let mut command = cli();
        command.args(["--url", &server.url, "--quiet"]);
        if batch {
            command.args([
                "exec",
                &format!(
                    "prompt --cwd '{}' --delivery prompt --until-idle=false existing work",
                    cwd.display()
                ),
            ]);
        } else {
            command.args(["prompt", "--cwd"]).arg(&cwd).args([
                "--delivery",
                "prompt",
                "--until-idle=false",
                "existing",
                "work",
            ]);
        }
        let out = invoke(&mut command, None).await;
        assert!(out.status.success(), "{:?}", events(&out));
        let requests = server.finish().await;
        assert_eq!(requests[1]["method"], "session/resume");
        assert_eq!(requests[1]["params"]["cwd"], json!(cwd));
        assert_eq!(requests.last().unwrap()["method"], "session/prompt");
    }
}

#[tokio::test]
async fn older_servers_do_not_get_unverified_writes() {
    for (args, version, methods, missing) in [
        (
            &["set-model", "s", "test/model"][..],
            None,
            vec!["querymt/refreshModels"],
            "strict model routing",
        ),
        (
            &["new", "--model", "test/model"][..],
            Some(1),
            vec![],
            "querymt/refreshModels",
        ),
        (
            &["prompt", "--new", "--node", "peer", "work"][..],
            Some(1),
            vec!["querymt/refreshModels"],
            "mesh node discovery",
        ),
        (
            &["set-delegate-model", "s", "coder", "--reset"][..],
            Some(1),
            vec!["querymt/session/setDelegateModel"],
            "delegateModels",
        ),
        (
            &["new", "--delegate-effort", "*=auto"][..],
            Some(1),
            vec!["querymt/session/delegateModels"],
            "setDelegateModel",
        ),
        (
            &["models", "--node", "peer"][..],
            None,
            vec![],
            "mesh node discovery",
        ),
    ] {
        let server = MockServer::start(move |request| match request["method"].as_str().unwrap() {
            "_querymt/capabilities" => {
                Reply::Result(json!({"strict_model_routing_version":version, "methods":methods}))
            }
            _ => unexpected(request),
        })
        .await;
        let out = invoke(
            cli().args(["--quiet", "--url", &server.url]).args(args),
            None,
        )
        .await;
        assert_eq!(out.status.code(), Some(3), "{:?}", events(&out));
        let error = &events(&out)[0];
        assert_eq!(error["kind"], "unsupported");
        assert!(
            error["error"].as_str().unwrap().contains(missing),
            "{error}"
        );
        assert_eq!(server.finish().await.len(), 2);
    }
    for mode in ["status", "models"] {
        let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
            "_querymt/capabilities" => Reply::Error(-32601, "method not found"),
            "_querymt/models" => Reply::Result(json!({"models":[pin_entry("test/model",None,None)]})),
            "session/resume" => Reply::Result(json!({"configOptions":[{"id":"model","name":"Model","type":"select","currentValue":"test/model","options":[], "_meta":{"querymt":{"modelEntry":{"node_id":null}}}}]})),
            _ => unexpected(request),
        }).await;
        let mut command = cli();
        command.args(["--quiet", "--url", &server.url, mode]);
        if mode == "status" {
            command.arg("s");
        }
        let out = invoke(&mut command, None).await;
        assert!(out.status.success(), "{:?}", events(&out));
        if mode == "status" {
            let status = &events(&out)[0];
            assert_eq!(status["model"], "test/model");
            assert_eq!(status.get("node"), Some(&Value::Null));
        }
        server.finish().await;
    }
}

const PROFILE_MODEL: &str = "test/profile-model";
const EXPLICIT_MODEL: &str = "test/explicit-model";

struct CreationBinding {
    profile: String,
    model: String,
    node: String,
    mode: String,
    effort: String,
}

impl Default for CreationBinding {
    fn default() -> Self {
        Self {
            profile: String::new(),
            model: PROFILE_MODEL.into(),
            node: "profile-peer".into(),
            mode: "build".into(),
            effort: "auto".into(),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum CreationScenario {
    Valid,
    NoModel,
    NoAdvertisement,
    Offline,
    WrongNode,
    NoNode,
}

type CreationState = Arc<std::sync::Mutex<CreationBinding>>;

async fn creation_fixture(state: CreationState, scenario: CreationScenario) -> MockServer {
    MockServer::start(move |request| {
        let mut state = state.lock().unwrap();
        let params = &request["params"];
        match request["method"].as_str().unwrap() {
            "_querymt/capabilities" => Reply::Result(json!({
                "strict_model_routing_version": 1,
                "methods": ["querymt/mesh/status", "querymt/mesh/nodes", "querymt/refreshModels"],
            })),
            "_querymt/refreshModels" => {
                assert_eq!(params["wait_for_completion"], true);
                let mut models = vec![pin_entry(EXPLICIT_MODEL, None, None), pin_entry(PROFILE_MODEL, None, None)];
                if scenario != CreationScenario::NoAdvertisement {
                    models.extend([pin_entry(EXPLICIT_MODEL, Some("peer"), None), pin_entry(PROFILE_MODEL, Some("peer"), None)]);
                }
                Reply::Result(json!({"models": models, "meta":{"remote_node_availability":{"peer":if scenario == CreationScenario::Offline { "unavailable" } else { "available" }}}}))
            }
            "session/new" => {
                state.profile = params["_meta"]["querymt"]["profile_id"].as_str().unwrap().into();
                Reply::Result(json!({"sessionId": "created-session", "modes": {"currentModeId":"build","availableModes":[]}}))
            }
            "session/set_mode" => {
                state.mode = params["modeId"].as_str().unwrap().into();
                // The target mode has its own saved binding.
                state.model = "test/saved-plan-model".into();
                state.node = "different-peer".into();
                Reply::Result(json!({}))
            }
            "session/set_config_option" => {
                match params["configId"].as_str().unwrap() {
                    "model" => {
                        state.model = params["value"].as_str().unwrap().into();
                        state.node = params["_meta"]["querymt"]["modelEntry"]["node_id"].as_str().unwrap().into();
                    }
                    "reasoning_effort" => state.effort = params["value"].as_str().unwrap().into(),
                    other => panic!("unexpected config ID {other}"),
                }
                Reply::Result(json!({"configOptions":[]}))
            }
            "session/resume" => {
                let mut querymt = json!({"profileModelId":PROFILE_MODEL, "modelEntry":{}});
                if scenario != CreationScenario::NoNode {
                    querymt["modelEntry"]["node_id"] = if scenario == CreationScenario::WrongNode { json!("wrong-peer") } else { json!(state.node) };
                }
                let select = |id: &str, value: &str| json!({"id":id,"name":id,"type":"select","currentValue":value,"options":[{"value":value,"name":value}]});
                let mut model = select("model", &state.model);
                model["_meta"] = json!({"querymt":querymt});
                let mut config = vec![select("profile", &state.profile), select("reasoning_effort", &state.effort)];
                if scenario != CreationScenario::NoModel { config.push(model); }
                Reply::Result(json!({"configOptions":config, "modes":{"currentModeId":state.mode,"availableModes":[]}}))
            }
            "session/prompt" => Reply::Result(json!({"stopReason":"end_turn"})),
            _ => discovery_reply(request),
        }
    }).await
}

async fn invoke_creation(
    server: &MockServer,
    prompt: bool,
    profile: &str,
    flags: &[&str],
) -> Output {
    let mut command = cli();
    command.args(["--url", &server.url, "--quiet"]);
    if prompt {
        command.args(["prompt", "--new", "--until-idle=false"]);
    } else {
        command.arg("new");
    }
    command.args(["--profile", profile]).args(flags);
    if prompt {
        command.arg("work");
    }
    invoke(&mut command, None).await
}

fn created_status(out: &Output) -> Value {
    events(out)
        .into_iter()
        .find_map(|event| event.get("status").cloned())
        .expect("configured status in receipt")
}

fn creation_requests(requests: &[Value]) -> Vec<&str> {
    requests
        .iter()
        .map(|request| request["method"].as_str().unwrap())
        .filter(|method| method.starts_with("session/") || *method == "_querymt/refreshModels")
        .collect()
}

#[tokio::test]
async fn creation_without_routing_flags_leaves_the_profile_route_alone() {
    for prompt in [false, true] {
        let server = creation_fixture(CreationState::default(), CreationScenario::Valid).await;
        let out = invoke_creation(&server, prompt, "quorum", &[]).await;
        assert!(out.status.success(), "{:?}", events(&out));
        let status = created_status(&out);
        assert_eq!(status["model"], PROFILE_MODEL);
        assert_eq!(status["node"]["id"], "profile-peer");
        let requests = server.finish().await;
        let mut expected = vec!["session/new", "session/resume"];
        if prompt {
            expected.push("session/prompt");
        }
        assert_eq!(creation_requests(&requests), expected);
    }
}

#[tokio::test]
async fn missing_or_unavailable_model_does_not_fall_back() {
    for prompt in [false, true] {
        for (scenario, reason) in [
            (CreationScenario::NoAdvertisement, "not advertised"),
            (CreationScenario::Offline, "unavailable"),
        ] {
            let server = creation_fixture(CreationState::default(), scenario).await;
            let out = invoke_creation(
                &server,
                prompt,
                "solo",
                &["--model", EXPLICIT_MODEL, "--node", "Shelf"],
            )
            .await;
            assert_eq!(out.status.code(), Some(3), "{:?}", events(&out));
            let error = events(&out).pop().unwrap();
            assert!(error.to_string().contains(reason));
            assert!(error.to_string().contains(EXPLICIT_MODEL));
            assert!(error.to_string().contains("peer"));
            assert_eq!(error["recovery"]["deliveryState"], "not_submitted");
            assert_eq!(
                creation_requests(&server.finish().await),
                ["session/new", "_querymt/refreshModels"]
            );
        }
    }
}

#[tokio::test]
async fn node_only_creation_pins_the_profile_model() {
    for prompt in [false, true] {
        for scenario in [
            CreationScenario::Valid,
            CreationScenario::NoModel,
            CreationScenario::NoAdvertisement,
        ] {
            let server = creation_fixture(CreationState::default(), scenario).await;
            let out = invoke_creation(
                &server,
                prompt,
                "solo",
                &["--node", "Shelf", "--mode", "plan"],
            )
            .await;
            let requests = server.finish().await;
            let methods = creation_requests(&requests);
            let prefix = ["session/new", "session/resume"];
            assert_eq!(methods[..2], prefix);
            if scenario == CreationScenario::Valid {
                assert!(out.status.success(), "{:?}", events(&out));
                assert_eq!(created_status(&out)["model"], PROFILE_MODEL);
                assert_eq!(created_status(&out)["node"]["id"], "peer");
                assert_eq!(
                    &methods[2..7],
                    &[
                        "_querymt/refreshModels",
                        "session/set_config_option",
                        "session/set_mode",
                        "session/set_config_option",
                        "session/resume"
                    ]
                );
                assert_eq!(methods.get(7), prompt.then_some(&"session/prompt"));
            } else {
                assert_eq!(out.status.code(), Some(3), "{:?}", events(&out));
                assert_eq!(
                    methods.len(),
                    if scenario == CreationScenario::NoModel {
                        2
                    } else {
                        3
                    }
                );
            }
        }
    }
}

#[tokio::test]
async fn explicit_model_survives_profile_and_mode_selection() {
    for (profile, prompt) in [("solo", false), ("quorum", true)] {
        let server = creation_fixture(CreationState::default(), CreationScenario::Valid).await;
        let out = invoke_creation(
            &server,
            prompt,
            profile,
            &[
                "--model",
                EXPLICIT_MODEL,
                "--node",
                "Shelf",
                "--mode",
                "plan",
                "--effort",
                "high",
            ],
        )
        .await;
        assert!(out.status.success(), "{:?}", events(&out));
        let status = created_status(&out);
        assert_eq!(status["profile"], profile);
        assert_eq!(status["mode"], "plan");
        assert_eq!(status["model"], EXPLICIT_MODEL);
        assert_eq!(status["node"]["id"], "peer");
        assert_eq!(status["reasoningEffort"], "high");
        let requests = server.finish().await;
        let mut expected = vec![
            "session/new",
            "_querymt/refreshModels",
            "session/set_config_option",
            "session/set_mode",
            "session/set_config_option",
            "session/set_config_option",
            "session/resume",
        ];
        if prompt {
            expected.push("session/prompt");
        }
        assert_eq!(creation_requests(&requests), expected);
        let configs: Vec<_> = requests
            .iter()
            .filter(|request| request["method"] == "session/set_config_option")
            .map(|request| &request["params"])
            .collect();
        assert_eq!(configs[0], configs[1]);
        assert_eq!(configs[2]["configId"], "reasoning_effort");
    }
}

#[tokio::test]
async fn receipts_agree_with_independent_status() {
    let state = CreationState::default();
    let server = creation_fixture(state.clone(), CreationScenario::Valid).await;
    let out = invoke_creation(
        &server,
        false,
        "solo",
        &["--model", EXPLICIT_MODEL, "--node", "Shelf"],
    )
    .await;
    assert!(out.status.success(), "{:?}", events(&out));
    let receipt = created_status(&out);
    server.finish().await;
    let server = creation_fixture(state, CreationScenario::Valid).await;
    let out = invoke(
        cli().args(["--quiet", "--url", &server.url, "status", "created-session"]),
        None,
    )
    .await;
    assert!(out.status.success(), "{:?}", events(&out));
    assert_eq!(receipt["node"], events(&out)[0]["node"]);
    assert_eq!(receipt["model"], events(&out)[0]["model"]);
    server.finish().await;
}

#[tokio::test]
async fn an_unverified_or_different_pair_fails() {
    for scenario in [CreationScenario::WrongNode, CreationScenario::NoNode] {
        let server = creation_fixture(CreationState::default(), scenario).await;
        let out = invoke_creation(
            &server,
            true,
            "quorum",
            &["--model", EXPLICIT_MODEL, "--node", "Shelf"],
        )
        .await;
        assert_eq!(out.status.code(), Some(3), "{:?}", events(&out));
        let error = events(&out).pop().unwrap();
        assert_eq!(
            error["recovery"]["configWriteState"],
            "acknowledged_unverified"
        );
        assert_eq!(error["recovery"]["expected"]["node"]["id"], "peer");
        assert_eq!(
            error["recovery"]["observed"]["node"]["id"],
            if scenario == CreationScenario::NoNode {
                Value::Null
            } else {
                json!("wrong-peer")
            }
        );
        assert_eq!(
            creation_requests(&server.finish().await).last(),
            Some(&"session/resume")
        );
    }
}

#[tokio::test]
async fn configuration_failure_retains_the_created_session_id() {
    for prompt in [false, true] {
        let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
            "session/new" => Reply::Result(json!({"sessionId": "created-session"})),
            "session/set_mode" => Reply::Error(-32602, "invalid mode"),
            _ => unexpected(request),
        })
        .await;
        let mut command = cli();
        command.args(["--url", &server.url, "--quiet"]);
        if prompt {
            command.args(["prompt", "--new"]);
        } else {
            command.arg("new");
        }
        command.args(["--mode", "invalid"]);
        if prompt {
            command.arg("work");
        }
        let output = invoke(&mut command, None).await;
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let events = events(&output);
        if prompt {
            assert_eq!(events[0]["type"], "session");
            assert_eq!(events[0]["sessionId"], "created-session");
        } else {
            assert_eq!(events.len(), 1);
        }
        let recovery = &events.last().unwrap()["recovery"];
        assert_eq!(recovery["sessionId"], "created-session");
        assert_eq!(recovery["creationState"], "created");
        assert_eq!(recovery["deliveryState"], "not_submitted");
        assert_eq!(recovery["stage"], "configure");
        server.finish().await;
    }
}

#[tokio::test]
async fn a_lost_creation_response_is_not_reported_as_no_session_created() {
    let server = MockServer::start(|request| {
        assert_eq!(request["method"], "session/new");
        Reply::Disconnect
    })
    .await;
    let output = invoke(cli().args(["--url", &server.url, "--quiet", "new"]), None).await;
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        events(&output).last().unwrap()["recovery"]["creationState"],
        "unknown"
    );
    server.finish().await;
}

#[tokio::test]
async fn stdin_exec_batches_reject_payload_reads_before_any_earlier_write() {
    for commands in [
        "queue worker-a first\nqueue worker-b -\n",
        "queue worker-a first\nexec 'queue worker-b -'\n",
    ] {
        let server = MockServer::start(unexpected).await;
        let output = invoke(
            cli().args(["--url", &server.url, "--quiet", "exec"]),
            Some(commands),
        )
        .await;
        assert_eq!(output.status.code(), Some(1));
        assert!(server.finish().await.is_empty());
    }
}

#[tokio::test]
async fn exec_checks_cwd_before_any_mutation_including_nested_commands() {
    for invalid in [
        "new --cwd relative",
        "exec 'new --cwd relative'",
        "prompt --cwd relative worker-b work",
        "prompt --profile beta worker-b work",
    ] {
        let server = MockServer::start(unexpected).await;
        let output = invoke(
            cli().args(["--url", &server.url, "--quiet", "exec"]),
            Some(&format!("queue worker-a first\n{invalid}\n")),
        )
        .await;
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(server.finish().await.is_empty());
    }
}

#[tokio::test]
async fn follow_can_capture_without_stdout_streaming() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("session/resume") => {
            Reply::WithNotifications(vec![assistant_chunk("live")], json!({}))
        }
        Some("session/load") => Reply::Result(json!({})),
        Some("_querymt/session/runtimeState") => runtime("idle", false),
        _ => unexpected(request),
    })
    .await;
    let client = qmacp::client::AcpClient::connect(
        &server.url,
        &server.url,
        qmacp::policy::PermissionPolicy::Cancel,
        false,
    )
    .await
    .unwrap();
    let result = qmacp::session::follow(
        &client,
        "session-1",
        Default::default(),
        Duration::from_secs(5),
        Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert_eq!(result.text, "live");
    assert!(!result.truncated);
    drop(client);
    server.finish().await;
}

#[tokio::test]
async fn blank_payloads_are_usage_errors_without_submission() {
    for (args, input) in [
        (vec!["queue", "session-1", "-"], Some(" \n")),
        (vec!["prompt", "session-1", " \n"], None),
    ] {
        let server = MockServer::start(unexpected).await;
        let output = invoke(
            cli().args(["--url", &server.url, "--quiet"]).args(args),
            input,
        )
        .await;
        assert_eq!(output.status.code(), Some(1));
        let error = events(&output).pop().unwrap();
        assert_eq!(error["code"], 1);
        assert!(server.finish().await.is_empty());
    }
}

fn listed(id: &str) -> Value {
    json!({"sessionId": id, "cwd": "/workspace", "title": id})
}

#[tokio::test]
async fn sessions_limit_never_advances_past_a_partial_page() {
    for (limit, expected_cursor) in [
        ("3", Value::Null),
        ("2", json!("second")),
        ("0", Value::Null),
    ] {
        let server = MockServer::start(|request| {
            assert_eq!(request["method"], "session/list");
            if request["params"]["cursor"] == "second" {
                Reply::Result(
                    json!({"sessions": [listed("c"), listed("d")], "nextCursor": "third"}),
                )
            } else {
                assert!(request["params"]["cursor"].is_null());
                Reply::Result(
                    json!({"sessions": [listed("a"), listed("b")], "nextCursor": "second"}),
                )
            }
        })
        .await;
        let output = invoke(
            cli().args([
                "--url",
                &server.url,
                "--quiet",
                "sessions",
                "--all",
                "--limit",
                limit,
            ]),
            None,
        )
        .await;
        assert!(output.status.success(), "{output:?}");
        let result = events(&output).pop().unwrap();
        assert_eq!(
            result["sessions"].as_array().unwrap().len(),
            limit.parse::<usize>().unwrap()
        );
        assert_eq!(result["nextCursor"], expected_cursor);
        assert_eq!(result["truncated"], true);
        server.finish().await;
    }
}

#[tokio::test]
async fn started_receipt_is_reported_as_started() {
    let server = MockServer::start(|request| {
        assert_eq!(request["method"], "_querymt/session/queue");
        Reply::Result(json!({"status": "started", "data": {"input_id": request["params"]["client_input_id"]}}))
    }).await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "prompt",
            "--delivery",
            "queue",
            "--until-idle",
            "false",
            "target",
            "work",
        ]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let done = events(&output).pop().unwrap();
    assert_eq!(done["delivery"], "queue");
    assert_eq!(done["stopReason"], "started");
    server.finish().await;
}

#[tokio::test]
async fn find_reports_the_page_cap_instead_of_silent_not_found() {
    let mut page = 0;
    let server = MockServer::start(move |request| {
        assert_eq!(request["method"], "session/list");
        if page > 0 {
            assert_eq!(request["params"]["cursor"], page.to_string());
        }
        page += 1;
        Reply::Result(json!({"sessions": [], "nextCursor": page.to_string()}))
    })
    .await;
    let output = invoke(
        cli().args(["--url", &server.url, "--quiet", "find", "--query", "absent"]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let result = events(&output).pop().unwrap();
    assert_eq!(result["sessions"], json!([]));
    assert_eq!(result["pagesScanned"], qmacp::session::find_page_cap());
    assert_eq!(result["pageCapReached"], true);
    assert_eq!(result["truncated"], true);
    assert_eq!(result["stopReason"], "page_cap");
    let requests = server.finish().await;
    let pages = requests
        .iter()
        .filter(|request| request["method"] == "session/list")
        .count();
    assert_eq!(result["pagesScanned"], pages);
}

#[tokio::test]
async fn new_returns_one_result_or_an_opt_in_creation_stream() {
    for stream in [false, true] {
        let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
            "session/new" => Reply::Result(json!({"sessionId": "created-session"})),
            "session/resume" | "session/load" => Reply::Result(json!({})),
            _ => unexpected(request),
        })
        .await;
        let mut command = cli();
        command.args(["--url", &server.url, "--quiet", "new"]);
        if stream {
            command.arg("--stream");
        }
        let output = invoke(&mut command, None).await;
        assert!(output.status.success(), "{output:?}");
        let result = if stream {
            let events = events(&output);
            assert_eq!(events[0]["type"], "session");
            assert_eq!(events.last().unwrap()["type"], "done");
            events.last().unwrap().clone()
        } else {
            serde_json::from_slice::<Value>(&output.stdout).expect("exactly one JSON value")
        };
        assert_eq!(result["sessionId"], "created-session");
        assert_eq!(result["ok"], true);
        server.finish().await;
    }
}

#[tokio::test]
async fn idle_auto_delivery_opens_the_session_before_prompting() {
    let mut opened = false;
    let server = MockServer::start(move |request| match request["method"].as_str().unwrap() {
        "_querymt/session/runtimeState" => runtime("idle", false),
        "session/resume" | "session/load" => {
            opened = true;
            Reply::Result(json!({}))
        }
        "session/prompt" => {
            assert!(opened, "idle delivery must open its target session");
            Reply::Result(json!({"stopReason": "end_turn"}))
        }
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "prompt",
            "--until-idle",
            "false",
            "session-1",
            "work",
        ]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let done = events(&output).pop().unwrap();
    assert_eq!(done["delivery"], "prompt");
    assert_eq!(done["observationState"], "prompt_returned");
    server.finish().await;
}

#[tokio::test]
async fn creation_and_submission_receipts_are_flushed_before_pending_work_finishes() {
    for creation in [false, true] {
        let server = MockServer::start(move |request| match request["method"].as_str().unwrap() {
            "session/new" if creation => Reply::Result(json!({"sessionId": "created-session"})),
            "session/set_mode" if creation => Reply::Pending,
            "_querymt/session/queue" if !creation => accepted(request),
            "_querymt/session/runtimeState" if !creation => Reply::Pending,
            _ => unexpected(request),
        })
        .await;
        let mut command = cli();
        command.args(["--url", &server.url, "--quiet"]);
        if creation {
            command.args(["new", "--stream", "--mode", "build"]);
        } else {
            command.args(["prompt", "--delivery", "queue", "session-1", "work"]);
        }
        let mut child = command.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let expected = if creation { "session" } else { "submitted" };
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let line = lines.next_line().await.unwrap().expect("early event");
                let event: Value = serde_json::from_str(&line).unwrap();
                if event["type"] == expected {
                    break;
                }
            }
        })
        .await
        .expect("receipt must arrive before the blocked operation completes");
        assert!(child.try_wait().unwrap().is_none());
        child.kill().await.unwrap();
        child.wait().await.unwrap();
        server.finish().await;
    }
}

#[tokio::test]
async fn prompt_new_preserves_creation_when_prompt_delivery_becomes_uncertain() {
    let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
        "session/new" => Reply::Result(json!({"sessionId": "created-session"})),
        "session/resume" | "session/load" => Reply::Result(json!({})),
        "session/prompt" => Reply::Disconnect,
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args(["--url", &server.url, "--quiet", "prompt", "--new", "work"]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(2));
    let error = events(&output).pop().unwrap();
    assert_eq!(error["recovery"]["sessionId"], "created-session");
    assert_eq!(error["recovery"]["creationState"], "created");
    assert_eq!(error["recovery"]["deliveryState"], "unknown");
    assert_eq!(error["recovery"]["stage"], "submit");
    server.finish().await;
}

#[tokio::test]
async fn find_reports_exhaustion_after_following_the_next_cursor() {
    let mut page = 0;
    let server = MockServer::start(move |request| {
        assert_eq!(request["method"], "session/list");
        page += 1;
        if page == 1 {
            Reply::Result(json!({"sessions": [listed("other")], "nextCursor": page.to_string()}))
        } else {
            Reply::Result(json!({"sessions": [listed("wanted")]}))
        }
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "find",
            "--query",
            "wanted",
            "--limit",
            "1",
        ]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let result = events(&output).pop().unwrap();
    assert_eq!(result["sessions"][0]["sessionId"], "wanted");
    assert_eq!(result["pagesScanned"], 2);
    assert_eq!(result["pageCapReached"], false);
    assert_eq!(result["truncated"], false);
    assert_eq!(result["stopReason"], "exhausted");
    server.finish().await;
}

#[tokio::test]
async fn malformed_runtime_never_defaults_to_idle_and_sends_a_prompt() {
    for state in [json!({}), json!({"phase": "tools"})] {
        let server = MockServer::start(move |request| {
            assert_eq!(request["method"], "_querymt/session/runtimeState");
            Reply::Result(state.clone())
        })
        .await;
        let output = invoke(
            cli().args([
                "--url",
                &server.url,
                "--quiet",
                "prompt",
                "--until-idle",
                "false",
                "target",
                "work",
            ]),
            None,
        )
        .await;
        assert_eq!(output.status.code(), Some(3));
        let error = events(&output).pop().unwrap();
        assert_eq!(error["recovery"]["deliveryState"], "not_submitted");
        assert_eq!(server.finish().await.len(), 2);
    }
}

#[tokio::test]
async fn steer_without_an_active_run_does_not_submit() {
    let server = MockServer::start(|request| {
        assert_eq!(request["method"], "_querymt/session/runtimeState");
        Reply::Result(json!({"phase": "idle", "steerable": false, "active_run_id": null}))
    })
    .await;
    let output = invoke(
        cli().args(["--url", &server.url, "--quiet", "steer", "target", "work"]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(
        events(&output).last().unwrap()["recovery"]["deliveryState"],
        "not_submitted"
    );
    server.finish().await;
}

#[tokio::test]
async fn malformed_mismatched_or_failed_receipts_are_not_acceptance() {
    for variant in 0..4 {
        let server = MockServer::start(move |request| {
            assert_eq!(request["method"], "_querymt/session/queue");
            Reply::Result(match variant {
                0 => Value::Null,
                1 => json!({"status": "queued", "data": {"input_id": "another-input"}}),
                2 => json!({"status": "failed", "data": {"input_id": request["params"]["client_input_id"]}}),
                _ => json!({"data": {"input_id": request["params"]["client_input_id"]}}),
            })
        }).await;
        let output = invoke(
            cli().args([
                "--url",
                &server.url,
                "--quiet",
                "prompt",
                "--delivery",
                "queue",
                "--until-idle",
                "false",
                "target",
                "work",
            ]),
            None,
        )
        .await;
        assert_eq!(output.status.code(), Some(3));
        let events = events(&output);
        let error = events.last().unwrap();
        assert_eq!(error["recovery"]["deliveryState"], "unknown");
        assert!(error["recovery"]["clientInputId"].is_string());
        assert!(
            events
                .iter()
                .all(|event| event["type"] != "submitted" && event["type"] != "done")
        );
        server.finish().await;
    }
}

#[tokio::test]
async fn a_stalled_observation_times_out_with_the_accepted_receipt_intact() {
    let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
        "_querymt/session/queue" => accepted(request),
        "_querymt/session/runtimeState" => Reply::Pending,
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "prompt",
            "--delivery",
            "queue",
            "--timeout",
            "1",
            "target",
            "work",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(4));
    let events = events(&output);
    let submitted = events
        .iter()
        .find(|event| event["type"] == "submitted")
        .unwrap();
    let recovery = &events.last().unwrap()["recovery"];
    assert_eq!(recovery["stage"], "observe");
    assert_eq!(recovery["deliveryState"], "accepted");
    assert_eq!(recovery["sessionId"], "target");
    assert_eq!(recovery["clientInputId"], submitted["clientInputId"]);
    assert_eq!(recovery["receipt"], submitted["receipt"]);
    server.finish().await;
}

#[tokio::test]
async fn idle_observation_does_not_replay_history_or_claim_task_completion() {
    let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
        "_querymt/session/queue" => accepted(request),
        "_querymt/session/runtimeState" => runtime("idle", false),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "prompt",
            "--delivery",
            "queue",
            "target",
            "work",
        ]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let done = events(&output).pop().unwrap();
    assert_eq!(done["observationState"], "idle");
    assert_eq!(done["text"], "");
    server.finish().await;
}

fn subagent(child: &str, state: &str, stage: Option<&str>) -> Value {
    let mut querymt = json!({"delegationId": format!("delegation-{child}"), "requestedAt": 1});
    if let Some(stage) = stage {
        querymt["stage"] = json!(stage);
    }
    json!({
        "sessionUpdate": "subagent_update",
        "sessionId": child, "title": "coder", "description": "fixture task",
        "state": {"state": state},
        "capabilities": if state == "running" { json!({"cancel": {}}) } else { Value::Null },
        "_meta": {"querymt": querymt},
    })
}

fn subagent_notification(parent: &str, update: &Value) -> Value {
    json!({"jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": parent, "update": update,
    }})
}

fn assert_subagent_event(event: &Value, parent: &str, child: &str, state: &str) {
    assert_eq!(event["type"], "delegation", "{event}");
    assert_eq!(event["sessionId"], parent);
    assert_eq!(event["childSessionId"], child);
    assert_eq!(event["title"], "coder");
    assert_eq!(event["description"], "fixture task");
    assert_eq!(event["state"], state);
    assert_eq!(event["delegationId"], format!("delegation-{child}"));
}

#[tokio::test]
async fn live_subagent_update_is_reported() {
    let running = subagent("child-1", "running", Some("verifying"));
    let idle = subagent("child-1", "idle", None);
    let (first, second) = (running.clone(), idle.clone());
    let server = MockServer::start(move |request| match request["method"].as_str().unwrap() {
        "session/resume" => Reply::Error(-32601, "resume unsupported"),
        "session/load" => Reply::WithNotifications(
            vec![
                // The dispatch tool call completes on its own; the child's
                // lifecycle is reported separately from it.
                json!({"jsonrpc": "2.0", "method": "session/update", "params": {
                    "sessionId": "parent", "update": {"sessionUpdate": "tool_call_update", "toolCallId": "dispatch-1", "status": "completed"},
                }}),
                subagent_notification("parent", &first),
                subagent_notification("parent", &second),
            ],
            json!({}),
        ),
        "_querymt/session/runtimeState" => runtime("idle", false),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args(["--url", &server.url, "--quiet", "follow", "parent"]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let events = events(&output);
    let tool = events.iter().find(|event| event["type"] == "tool").unwrap();
    assert_eq!(tool["id"], "dispatch-1");
    assert_eq!(tool["status"], "completed");
    let updates: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "delegation")
        .collect();
    assert_eq!(updates.len(), 2, "{events:?}");
    assert_subagent_event(updates[0], "parent", "child-1", "running");
    assert_eq!(updates[0]["stage"], "verifying");
    assert_eq!(updates[0]["cancellable"], true);
    assert_subagent_event(updates[1], "parent", "child-1", "idle");
    assert!(updates[1].get("stage").is_none());
    assert_eq!(updates[1]["cancellable"], false);
    assert_eq!(events.last().unwrap()["observationState"], "idle");
    server.finish().await;
}

#[tokio::test]
async fn delegate_tool_call_references_the_child_session() {
    let server = MockServer::start(move |request| match request["method"].as_str().unwrap() {
        "session/resume" => Reply::Error(-32601, "resume unsupported"),
        "session/load" => Reply::WithNotifications(
            vec![
                json!({"jsonrpc": "2.0", "method": "session/update", "params": {
                    "sessionId": "parent", "update": {
                        "sessionUpdate": "tool_call_update", "toolCallId": "dispatch-1",
                        "content": [{"type": "session", "sessionId": "child-1"}],
                    },
                }}),
            ],
            json!({}),
        ),
        "_querymt/session/runtimeState" => runtime("idle", false),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args(["--url", &server.url, "--quiet", "follow", "parent"]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let events = events(&output);
    let tool = events.iter().find(|event| event["type"] == "tool").unwrap();
    assert_eq!(tool["id"], "dispatch-1");
    assert_eq!(tool["childSessionId"], "child-1");
    server.finish().await;
}

#[tokio::test]
async fn exported_event_channel_delivers_terminal_subagent_update_buffered_during_load() {
    let historical = subagent("child-1", "running", None);
    let terminal = subagent("child-1", "idle", None);
    let notification = subagent_notification("parent", &terminal);
    let server = MockServer::start(move |request| {
        assert_eq!(request["method"], "session/load");
        Reply::WithNotifications(
            vec![notification.clone()],
            json!({"_meta": {"querymt/sessionLoadSnapshot.v1": {"subagentUpdates": [historical]}}}),
        )
    })
    .await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let client = qmacp::client::AcpClient::connect_with_events(
        &server.url,
        "fixture",
        qmacp::policy::PermissionPolicy::Cancel,
        tx,
    )
    .await
    .unwrap();
    client.initialize().await.unwrap();
    let (_, raw) = client
        .load_session("parent".into(), "/tmp".into())
        .await
        .unwrap();
    assert_eq!(
        raw["_meta"]["querymt/sessionLoadSnapshot.v1"]["subagentUpdates"][0]["state"]["state"],
        "running"
    );
    let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_subagent_event(&event, "parent", "child-1", "idle");
    drop(client);
    server.finish().await;
}

fn enriched_remote_load(updates: &[Value]) -> Value {
    json!({"_meta": {
        "location": "remote", "nodeId": "fixture-peer",
        "querymt/sessionLoadSnapshot.v1": {
            "runtimeStatus": {
                "phase": "idle", "steerable": false, "active_run_id": null,
                "observation": {"availability": "live", "epoch": "remote-actor", "revision": 9},
                "delegation_activity": [],
            },
            "subagentUpdates": updates,
            "audit": {"events": [{"kind": {"type": "tool_call_end", "data": {
                "tool_call_id": "dispatch-1", "tool_name": "delegate", "is_error": false, "result": "dispatched",
            }}}]},
        },
    }})
}

#[tokio::test]
async fn exported_load_preserves_enriched_initial_snapshot_without_notifications() {
    let expected = enriched_remote_load(&[subagent("child-1", "running", Some("verifying"))]);
    let response = expected.clone();
    let server = MockServer::start(move |request| {
        assert_eq!(request["method"], "session/load");
        Reply::Result(response.clone())
    })
    .await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let client = qmacp::client::AcpClient::connect_with_events(
        &server.url,
        "fixture",
        qmacp::policy::PermissionPolicy::Cancel,
        tx,
    )
    .await
    .unwrap();
    client.initialize().await.unwrap();
    let (loaded, raw) = tokio::time::timeout(
        Duration::from_secs(5),
        client.load_session("parent".into(), "/tmp".into()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(loaded.meta.is_some());
    assert_eq!(raw, expected);
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    drop(client);
    let requests = server.finish().await;
    assert_eq!(
        requests.len(),
        2,
        "only initialize and load, no runtime query"
    );
}

#[tokio::test]
async fn load_snapshot_delegations_come_from_subagent_updates() {
    let updates = [
        subagent("child-1", "running", Some("verifying")),
        subagent("child-2", "idle", None),
    ];
    let expected = enriched_remote_load(&updates);
    for full in [false, true] {
        let response = expected.clone();
        let server = MockServer::start(move |request| {
            assert_eq!(request["method"], "session/load");
            Reply::Result(response.clone())
        })
        .await;
        let mut command = cli();
        command.args(["--url", &server.url, "--quiet", "inspect", "parent"]);
        if full {
            command.arg("--full");
        }
        let output = invoke(&mut command, None).await;
        assert!(output.status.success(), "{output:?}");
        let result_events = events(&output);
        assert_eq!(
            result_events.len(),
            1,
            "snapshot only, no live notifications"
        );
        let result = &result_events[0];
        if full {
            assert_eq!(result["raw"], expected);
        } else {
            assert_eq!(result["tools"][0]["id"], "dispatch-1");
            assert_eq!(result["tools"][0]["status"], "ok");
            let delegations = result["delegations"]
                .as_array()
                .expect("compact delegation snapshot");
            assert_eq!(delegations.len(), 2);
            assert_subagent_event(&delegations[0], "parent", "child-1", "running");
            assert_eq!(delegations[0]["stage"], "verifying");
            assert_subagent_event(&delegations[1], "parent", "child-2", "idle");
        }
        assert_eq!(server.finish().await.len(), 2, "no catchup runtime query");
    }
}

#[tokio::test]
async fn unavailable_runtime_prevents_auto_delivery() {
    for state in [
        json!({"phase": "unknown", "steerable": false, "observation": {"availability": "unavailable", "reason": "owner_unavailable"}}),
        json!({"phase": "idle", "steerable": false, "observation": {"availability": "unavailable"}}),
        json!({"phase": "idle", "steerable": false}),
    ] {
        let server = MockServer::start(move |request| match request["method"].as_str().unwrap() {
            "_querymt/session/runtimeState" => Reply::Result(state.clone()),
            "session/resume" | "session/load" => Reply::Result(json!({})),
            "session/prompt" => Reply::Result(json!({"stopReason": "end_turn"})),
            "_querymt/session/queue" => accepted(request),
            _ => unexpected(request),
        })
        .await;
        let output = invoke(
            cli().args([
                "--url",
                &server.url,
                "--quiet",
                "prompt",
                "--until-idle",
                "false",
                "target",
                "work",
            ]),
            None,
        )
        .await;
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let error = events(&output).pop().unwrap();
        assert_eq!(error["recovery"]["deliveryState"], "not_submitted");
        assert_eq!(error["recovery"]["observationState"], "unavailable");
        assert_eq!(server.finish().await.len(), 2, "must not open or submit");
    }
}

#[tokio::test]
async fn unavailable_observation_fails_follow_and_watch_instead_of_reporting_completion() {
    for command in ["follow", "watch"] {
        let state = json!({"phase": "unknown", "steerable": false, "observation": {
            "availability": "unavailable", "reason": "owner_unavailable",
        }});
        let expected = state.clone();
        let server = MockServer::start(move |request| match request["method"].as_str().unwrap() {
            "session/resume" | "session/load" => Reply::Result(json!({})),
            "_querymt/session/runtimeState" => Reply::Result(state.clone()),
            _ => unexpected(request),
        })
        .await;
        let mut cli = cli();
        cli.args([
            "--url",
            &server.url,
            "--quiet",
            command,
            "target",
            "--timeout",
            "1",
        ]);
        if command == "watch" {
            cli.args(["--idle", "false"]);
        }
        let output = invoke(&mut cli, None).await;
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let events = events(&output);
        assert!(events.iter().all(|event| event["type"] != "done"));
        let recovery = &events.last().unwrap()["recovery"];
        assert_eq!(recovery["sessionId"], "target");
        assert_eq!(recovery["stage"], "observe");
        assert_eq!(recovery["observationState"], "unavailable");
        assert_eq!(recovery["runtime"], expected);
        server.finish().await;
    }
}

#[tokio::test]
async fn self_idle_waits_preserve_dependency_activity_without_waiting_for_children() {
    for command in ["prompt", "follow", "watch"] {
        let state = json!({
            "phase": "idle", "steerable": false, "active_run_id": null,
            "observation": {"availability": "inactive"},
            "delegation_activity": [{"delegationId": "delegate-1", "stage": "verifying", "activity": "live", "sourceEpoch": "workflow-epoch", "sessionSeq": 4}],
        });
        let expected = state.clone();
        let server = MockServer::start(move |request| match request["method"].as_str().unwrap() {
            "session/resume" | "session/load" => Reply::Result(json!({})),
            "_querymt/session/queue" => accepted(request),
            "_querymt/session/runtimeState" => Reply::Result(state.clone()),
            _ => unexpected(request),
        })
        .await;
        let mut cli = cli();
        cli.args(["--url", &server.url, "--quiet", command]);
        if command == "prompt" {
            cli.args(["--delivery", "queue", "--timeout", "1", "target", "work"]);
        } else {
            cli.args(["target", "--timeout", "1"]);
        }
        let output = invoke(&mut cli, None).await;
        assert!(output.status.success(), "{output:?}");
        let done = events(&output).pop().unwrap();
        assert_eq!(done["runtime"], expected);
        if command != "watch" {
            assert_eq!(done["observationState"], "idle");
        }
        server.finish().await;
    }
}

#[tokio::test]
async fn watch_timeout_bounds_a_stalled_runtime_request() {
    let server = MockServer::start(|request| {
        assert_eq!(request["method"], "_querymt/session/runtimeState");
        Reply::Pending
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "watch",
            "target",
            "--timeout",
            "1",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert_eq!(
        events(&output).last().unwrap()["recovery"]["sessionId"],
        "target"
    );
    server.finish().await;
}

#[tokio::test]
async fn accepted_prompt_observation_disconnect_preserves_receipt_without_replaying() {
    let mut observed = false;
    let server = MockServer::start(move |request| match request["method"].as_str().unwrap() {
        "_querymt/session/queue" => accepted(request),
        "_querymt/session/runtimeState" if !observed => {
            observed = true;
            runtime("tools", false)
        }
        "_querymt/session/runtimeState" => Reply::Disconnect,
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "prompt",
            "--delivery",
            "queue",
            "target",
            "work",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let events = events(&output);
    let submitted = events
        .iter()
        .find(|event| event["type"] == "submitted")
        .unwrap();
    let recovery = &events.last().unwrap()["recovery"];
    assert_eq!(recovery["deliveryState"], "accepted");
    assert_eq!(recovery["clientInputId"], submitted["clientInputId"]);
    assert_eq!(recovery["receipt"], submitted["receipt"]);
    assert_eq!(recovery["observationState"], "unavailable");
    assert_eq!(recovery["runtime"]["active_run_id"], "run-1");
    assert_eq!(recovery["runtime"]["phase"], "tools");
    assert!(events.iter().all(|event| event["type"] != "done"));
    assert_eq!(server.finish().await.len(), 4);
}

#[tokio::test]
async fn accepted_queue_and_steer_recovery_does_not_claim_prompt_outcome() {
    for delivery in ["queue", "steer"] {
        let mut submitted = false;
        let server = MockServer::start(move |request| match request["method"].as_str().unwrap() {
            "_querymt/session/queue" | "_querymt/session/steer" => {
                submitted = true;
                accepted(request)
            }
            "_querymt/session/runtimeState" if !submitted => runtime("tools", true),
            "_querymt/session/runtimeState" => Reply::Result(json!({
                "phase": "unknown", "observation": {"availability": "unavailable", "reason": "owner_unavailable"},
            })),
            _ => unexpected(request),
        }).await;
        let output = invoke(
            cli().args([
                "--url",
                &server.url,
                "--quiet",
                "prompt",
                "--delivery",
                delivery,
                "--timeout",
                "1",
                "target",
                "work",
            ]),
            None,
        )
        .await;
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let events = events(&output);
        let submitted = events
            .iter()
            .find(|event| event["type"] == "submitted")
            .unwrap();
        let recovery = &events.last().unwrap()["recovery"];
        assert_eq!(recovery["sessionId"], "target");
        assert_eq!(recovery["stage"], "observe");
        assert_eq!(recovery["delivery"], delivery);
        assert_eq!(recovery["deliveryState"], "accepted");
        assert_eq!(recovery["clientInputId"], submitted["clientInputId"]);
        assert_eq!(recovery["receipt"], submitted["receipt"]);
        assert_eq!(recovery["observationState"], "unavailable");
        assert_eq!(
            recovery["runtime"]["observation"]["reason"],
            "owner_unavailable"
        );
        assert!(events.iter().all(|event| event["type"] != "done"));
        assert!(
            recovery.get("stopReason").is_none(),
            "{delivery}: {recovery}"
        );
        let requests = server.finish().await;
        assert!(
            requests
                .iter()
                .all(|request| request["method"] != "session/prompt")
        );
        assert_eq!(requests.len(), if delivery == "steer" { 4 } else { 3 });
    }
}

#[tokio::test]
async fn cancelled_prompt_returns_its_text_without_an_idle_poll() {
    let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
        "session/new" => Reply::Result(json!({"sessionId": "created-session"})),
        "session/resume" | "session/load" => Reply::Result(json!({})),
        "session/prompt" => {
            let mut chunk = assistant_chunk("partial answer");
            chunk["params"]["sessionId"] = json!("created-session");
            Reply::WithNotifications(vec![chunk], json!({"stopReason": "cancelled"}))
        }
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args(["--url", &server.url, "--quiet", "prompt", "--new", "work"]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let events = events(&output);
    let done = events.last().unwrap();
    assert_eq!(done["type"], "done");
    assert_eq!(done["sessionId"], "created-session");
    assert_eq!(done["deliveryState"], "accepted");
    assert_eq!(done["stopReason"], "cancelled");
    assert_eq!(done["observationState"], "prompt_returned");
    assert_eq!(done["text"], "partial answer");
    server.finish().await;
}

#[tokio::test]
async fn discovery_preserves_unknown_observations_and_filters_only_known_phases() {
    let remote_runtime = json!({
        "phase": "tools", "active_run_id": "remote-run",
        "observation": {"availability": "live", "epoch": "remote-actor", "revision": 9},
    });
    let listed = vec![
        json!({"sessionId": "missing", "cwd": "/tmp"}),
        json!({"sessionId": "offline", "cwd": "/tmp", "_meta": {"runtimeStatus": {
            "phase": "unknown", "observation": {"availability": "unavailable", "reason": "owner_unavailable"},
        }}}),
        json!({"sessionId": "unobserved", "cwd": "/tmp", "_meta": {"runtimeStatus": {"phase": "idle"}}}),
        json!({"sessionId": "parent", "cwd": "/tmp", "_meta": {"runtimeStatus": {
            "phase": "idle", "observation": {"availability": "inactive"},
            "delegation_activity": [{"stage": "verifying", "activity": "live"}],
        }}}),
        json!({"sessionId": "busy", "cwd": "/tmp", "_meta": {"runtimeStatus": {
            "phase": "tools", "active_run_id": "run-B", "observation": {"availability": "live", "epoch": "actor-1", "revision": 8},
        }}}),
        json!({"sessionId": "null-phase", "cwd": "/tmp", "_meta": {"runtimeStatus": {"phase": null}}}),
        json!({"sessionId": "remote-busy", "cwd": "/tmp", "_meta": {"runtimeStatus": remote_runtime}}),
    ];
    for phase in [None, Some("idle"), Some("unknown"), Some("tools")] {
        let listed = listed.clone();
        let server = MockServer::start(move |request| {
            assert_eq!(request["method"], "session/list");
            Reply::Result(json!({"sessions": listed}))
        })
        .await;
        let mut cli = cli();
        cli.args(["--url", &server.url, "--quiet"]);
        if let Some(phase) = phase {
            cli.args(["find", "--phase", phase]);
        } else {
            cli.arg("sessions");
        }
        let output = invoke(&mut cli, None).await;
        assert!(output.status.success(), "{output:?}");
        let result = events(&output).pop().unwrap();
        let sessions = result["sessions"].as_array().unwrap();
        let ids: Vec<_> = sessions
            .iter()
            .map(|session| session["sessionId"].as_str().unwrap())
            .collect();
        match phase {
            Some("idle") => assert_eq!(ids, ["parent"]),
            Some("unknown") => assert_eq!(ids, ["offline", "unobserved"]),
            Some("tools") => assert_eq!(ids, ["busy", "remote-busy"]),
            None => {
                assert!(sessions[0]["phase"].is_null());
                assert_eq!(
                    sessions[1]["runtime"]["observation"]["availability"],
                    "unavailable"
                );
                assert_eq!(
                    sessions[3]["runtime"]["delegation_activity"][0]["stage"],
                    "verifying"
                );
                assert_eq!(sessions[4]["runtime"]["active_run_id"], "run-B");
                assert_eq!(sessions[4]["runtime"]["observation"]["revision"], 8);
                assert!(sessions[5]["phase"].is_null());
                assert_eq!(sessions[5]["runtime"], json!({"phase": null}));
                assert_eq!(sessions[6]["phase"], "tools");
                assert!(sessions[6]["messageCount"].is_null());
                assert_eq!(sessions[6]["runtime"], remote_runtime);
            }
            _ => unreachable!(),
        }
        assert_eq!(
            server.finish().await.len(),
            2,
            "listing must not issue per-session runtime queries"
        );
    }
}

#[tokio::test]
async fn cancel_reports_only_a_sent_notification_without_waiting_for_termination() {
    let server = MockServer::start(|request| {
        assert_eq!(request["method"], "session/cancel");
        assert!(
            request.get("id").is_none(),
            "cancel must remain a notification"
        );
        assert_eq!(request["params"], json!({"sessionId": "target"}));
        Reply::Pending
    })
    .await;
    let output = invoke(
        cli().args(["--url", &server.url, "--quiet", "cancel", "target"]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let result = events(&output).pop().unwrap();
    assert_eq!(result["cancellationState"], "notification_sent");
    assert_eq!(result["sessionId"], "target");
    assert_eq!(result["ok"], true);
    assert!(result.get("cancelled").is_none());
    assert_eq!(server.finish().await.len(), 2);
}

#[tokio::test]
async fn follow_does_not_report_done_when_opening_the_session_fails() {
    let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
        "session/resume" => Reply::Error(-32601, "resume unsupported"),
        "session/load" => Reply::Error(-32603, "session observation failed"),
        "_querymt/session/runtimeState" => runtime("idle", false),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "follow",
            "target",
            "--timeout",
            "1",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let events = events(&output);
    assert!(events.iter().all(|event| event["type"] != "done"));
    let recovery = &events.last().unwrap()["recovery"];
    assert_eq!(recovery["sessionId"], "target");
    assert_eq!(recovery["stage"], "open");
    assert_eq!(recovery["observationState"], "unavailable");
    let requests = server.finish().await;
    assert!(
        requests
            .iter()
            .all(|request| request["method"] != "_querymt/session/runtimeState")
    );
}

#[tokio::test]
async fn find_distinguishes_the_result_limit_from_the_page_cap() {
    let cap = qmacp::session::find_page_cap();
    let mut page = 0;
    let server = MockServer::start(move |request| {
        assert_eq!(request["method"], "session/list");
        page += 1;
        Reply::Result(json!({
            "sessions": if page < cap { vec![listed("other")] }
                else { vec![listed("wanted"), listed("unscanned")] },
            "nextCursor": page.to_string(),
        }))
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "find",
            "--query",
            "wanted",
            "--limit",
            "1",
        ]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let result = events(&output).pop().unwrap();
    assert_eq!(result["pagesScanned"], cap);
    assert_eq!(result["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(result["truncated"], true);
    assert_eq!(result["stopReason"], "limit");
    assert_eq!(result["pageCapReached"], false);
    server.finish().await;
}

/// Runs `qmacp prompt` against an agent whose `session/prompt` response is
/// `prompt_result`, and returns the final `done` event.
async fn prompt_done(prompt_result: Value) -> Value {
    let server = MockServer::start(move |request| match request["method"].as_str() {
        Some("session/resume" | "session/load") => Reply::Result(json!({})),
        Some("session/prompt") => Reply::Result(prompt_result.clone()),
        Some("_querymt/session/runtimeState") => runtime("idle", false),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "prompt",
            "--delivery",
            "prompt",
            "session-1",
            "text",
        ]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    server.finish().await;
    events(&output).last().unwrap().clone()
}

#[tokio::test]
async fn prompt_result_shows_turn_usage() {
    let done = prompt_done(json!({
        "stopReason": "end_turn",
        "usage": {
            "totalTokens": 1500, "inputTokens": 1200, "outputTokens": 300,
            "cachedReadTokens": 40,
        },
    }))
    .await;
    assert_eq!(done["type"], "done");
    assert_eq!(
        done["usage"],
        json!({
            "available": true,
            "totalTokens": 1500, "inputTokens": 1200, "outputTokens": 300,
            "cachedReadTokens": 40,
        })
    );
}

#[tokio::test]
async fn prompt_result_without_usage() {
    let done = prompt_done(json!({"stopReason": "end_turn"})).await;
    assert_eq!(done["type"], "done");
    // Absent, not zero counts.
    assert_eq!(done["usage"], json!({"available": false}));
}

fn cursor_notification(session: &str, cursor: &str, forkable: bool) -> Value {
    let mut update = json!({
        "sessionUpdate": "cursor_update", "cursorId": cursor,
        "anchor": {"type": "agent_message", "messageId": "msg-1", "position": "after"},
    });
    if forkable {
        update["capabilities"] = json!({"fork": {}});
    }
    json!({"jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": session, "update": update,
    }})
}

#[tokio::test]
async fn announced_cursors_are_reported_and_recorded() {
    let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
        "session/load" => Reply::WithNotifications(
            vec![
                cursor_notification("s", "cur-1", true),
                // The same anchor announced again is recorded once.
                cursor_notification("s", "cur-1", true),
                cursor_notification("s", "cur-2", false),
            ],
            json!({}),
        ),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args(["--url", &server.url, "--quiet", "inspect", "s"]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let result = events(&output).pop().unwrap();
    let cursors = result["cursors"].as_array().expect("recorded cursors");
    assert_eq!(cursors.len(), 2, "{cursors:?}");
    assert_eq!(cursors[0]["type"], "cursor");
    assert_eq!(cursors[0]["sessionId"], "s");
    assert_eq!(cursors[0]["cursorId"], "cur-1");
    assert_eq!(cursors[0]["forkable"], true);
    assert_eq!(cursors[0]["anchor"]["messageId"], "msg-1");
    assert_eq!(cursors[1]["cursorId"], "cur-2");
    assert_eq!(cursors[1]["forkable"], false);
    server.finish().await;
}

#[tokio::test]
async fn fork_at_a_cursor() {
    let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
        "session/fork" => {
            assert_eq!(request["params"]["sessionId"], "s");
            assert_eq!(request["params"]["cursorId"], "cur-1");
            Reply::Result(json!({"sessionId": "forked-1"}))
        }
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "fork",
            "s",
            "--cursor",
            "cur-1",
            "--cwd",
            "/tmp",
        ]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let result = events(&output).pop().unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["sessionId"], "forked-1");
    assert_eq!(result["forkedFrom"], "s");
    assert_eq!(result["cursorId"], "cur-1");
    let requests = server.finish().await;
    assert!(
        requests
            .iter()
            .any(|request| request["method"] == "session/fork")
    );
}

#[tokio::test]
async fn fork_without_a_cursor_sends_none() {
    let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
        "session/fork" => {
            assert!(request["params"].get("cursorId").is_none(), "{request}");
            Reply::Result(json!({"sessionId": "forked-2"}))
        }
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "fork",
            "s",
            "--cwd",
            "/tmp",
        ]),
        None,
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(events(&output).pop().unwrap()["sessionId"], "forked-2");
    server.finish().await;
}

#[tokio::test]
async fn invalid_cursor_error_is_surfaced() {
    let server = MockServer::start(|request| match request["method"].as_str().unwrap() {
        "session/fork" => Reply::Error(-32602, "cursor is not forkable"),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--url",
            &server.url,
            "--quiet",
            "fork",
            "s",
            "--cursor",
            "bad",
            "--cwd",
            "/tmp",
        ]),
        None,
    )
    .await;
    // The RPC error classification, with the agent's code in the report.
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let report = events(&output).pop().unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["code"], 3);
    let message = report["error"].as_str().unwrap();
    assert!(message.contains("-32602"), "{message}");
    assert!(message.contains("cursor is not forkable"), "{message}");
    server.finish().await;
}

fn account_capabilities() -> Value {
    json!({
        "features": {"auth_account": true},
        "methods": ["querymt/auth/account"],
    })
}

#[tokio::test]
async fn account_command_prints_the_server_payload() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_querymt/capabilities") => Reply::Result(account_capabilities()),
        Some("_querymt/auth/account") => Reply::Result(json!({
            "accounts": [{"provider": "codex", "status": "ok", "fetched_at": 1,
                          "account": {"limits": [{"id": "primary", "used_percent": 99.0, "reached": false}]}}],
        })),
        _ => unexpected(request),
    })
    .await;

    let out = invoke(
        cli().args([
            "--quiet",
            "--url",
            &server.url,
            "account",
            "--provider",
            "codex",
        ]),
        None,
    )
    .await;

    assert!(out.status.success(), "{out:?}");
    let printed = &events(&out)[0];
    assert_eq!(printed["ok"], true);
    assert_eq!(printed["accounts"][0]["provider"], "codex");
    assert_eq!(
        printed["accounts"][0]["account"]["limits"][0]["id"],
        "primary"
    );
    let requests = server.finish().await;
    let call = requests
        .iter()
        .find(|request| request["method"] == "_querymt/auth/account")
        .expect("account request");
    assert_eq!(call["params"], json!({"provider": "codex"}));
}

#[tokio::test]
async fn account_command_refuses_an_older_server() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_querymt/capabilities") => {
            Reply::Result(json!({"features": {"auth": true}, "methods": ["querymt/auth/status"]}))
        }
        _ => unexpected(request),
    })
    .await;

    let out = invoke(
        cli().args(["--quiet", "--url", &server.url, "account"]),
        None,
    )
    .await;

    assert!(!out.status.success());
    let printed = &events(&out)[0];
    assert_eq!(printed["ok"], false);
    assert!(
        printed.to_string().contains("querymt/auth/account"),
        "{printed}"
    );
    let requests = server.finish().await;
    assert!(
        requests
            .iter()
            .all(|request| request["method"] != "_querymt/auth/account")
    );
}

// ---- CLI contract: errors, kinds and exit codes ----

fn error_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("stdout is not one JSON object ({error}): {output:?}"))
}

async fn run_profiles(reply: Reply) -> (Output, Vec<Value>) {
    let mut reply = Some(reply);
    let server = MockServer::start(move |request| match request["method"].as_str() {
        Some("_querymt/profiles") => reply.take().unwrap(),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args(["--quiet", "--url", &server.url, "profiles"]),
        None,
    )
    .await;
    (output, server.finish().await)
}

#[tokio::test]
async fn an_rpc_error_mentioning_a_timeout_exits_as_an_rpc_error() {
    let (output, _) = run_profiles(Reply::Error(-32000, "upstream WebSocket timed out")).await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let error = error_json(&output);
    assert_eq!(error["kind"], "rpc");
    assert_eq!(error["code"], 3);
}

#[tokio::test]
async fn undecodable_response_exits_as_an_rpc_error() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("session/new") => Reply::Result(json!({"sessionId": 5, "note": "WebSocket"})),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(cli().args(["--quiet", "--url", &server.url, "new"]), None).await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(error_json(&output)["kind"], "decode");
    server.finish().await;
}

#[tokio::test(flavor = "current_thread")]
async fn request_deadline_exits_as_timeout() {
    use qmacp::{client::AcpClient, error::CliError, policy::PermissionPolicy};
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("session/prompt") => Reply::Pending,
        _ => unexpected(request),
    })
    .await;
    let client = AcpClient::connect(&server.url, "mock", PermissionPolicy::AllowOnce, false)
        .await
        .unwrap();
    client.initialize().await.unwrap();
    // The connection is up; from here on the clock only moves when the runtime is idle.
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let error = client
        .prompt("s1".into(), "hi".into(), Some(Duration::from_secs(90)))
        .await
        .unwrap_err();
    assert!(started.elapsed() >= Duration::from_secs(90));
    let error = CliError::from_request(error);
    assert_eq!(error.exit_code().as_i32(), 4);
    assert_eq!(error.kind(), "timeout");
    assert!(error.to_string().contains("session/prompt"), "{error}");
    drop(client);
    server.finish().await;
}

#[tokio::test]
async fn server_error_data_is_preserved_in_error_output() {
    let error =
        json!({"code": -32000, "message": "conflict", "data": {"code": "mesh_access_conflict"}});
    let (output, _) = run_profiles(Reply::ErrorWithData(error.clone())).await;
    assert_eq!(output.status.code(), Some(3));
    let out = error_json(&output);
    assert_eq!(out["ok"], false);
    assert_eq!(out["rpcError"], error);
}

#[tokio::test]
async fn transport_failures_carry_no_rpc_error() {
    let (output, _) = run_profiles(Reply::Disconnect).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let out = error_json(&output);
    assert!(out.get("rpcError").is_none(), "{out}");
    assert_eq!(out["kind"], "connection");
}

#[tokio::test]
async fn peer_error_carries_kind_rpc() {
    let (output, _) = run_profiles(Reply::Error(-32000, "busy")).await;
    assert_eq!(output.status.code(), Some(3));
    let out = error_json(&output);
    assert_eq!(out["kind"], "rpc");
    assert_eq!(out["code"], 3);
    assert_eq!(out["rpcError"]["code"], -32000);
}

#[tokio::test]
async fn profiles_on_an_agent_without_the_extension_is_unsupported() {
    let (output, _) = run_profiles(Reply::Error(-32601, "Method not found")).await;
    assert_eq!(output.status.code(), Some(3));
    let out = error_json(&output);
    assert_eq!(out["kind"], "unsupported");
    assert_eq!(out["rpcError"]["code"], -32601);
}

#[tokio::test]
async fn typed_profiles_output_keeps_the_ok_field() {
    let (output, _) = run_profiles(Reply::Result(json!({"profiles": []}))).await;
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        std::str::from_utf8(&output.stdout).unwrap().trim_end(),
        r#"{"profiles":[],"ok":true}"#
    );
}

async fn run_caps(reply: Reply) -> Output {
    let mut reply = Some(reply);
    let server = MockServer::start(move |request| match request["method"].as_str() {
        Some("_querymt/capabilities") => reply.take().unwrap(),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(cli().args(["--quiet", "--url", &server.url, "caps"]), None).await;
    server.finish().await;
    output
}

#[tokio::test]
async fn caps_against_a_non_querymt_agent() {
    let output = run_caps(Reply::Error(-32601, "Method not found")).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let out = error_json(&output);
    assert!(out["querymt"].is_null());
    assert!(out.get("querymtError").is_none());
}

#[tokio::test]
async fn caps_reports_a_failing_querymt_capability_request() {
    let output = run_caps(Reply::Error(-32603, "internal")).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let out = error_json(&output);
    assert!(out["querymt"].is_null());
    assert_eq!(out["querymtError"]["code"], -32603);
}

#[tokio::test]
async fn caps_fails_when_the_connection_drops_during_discovery() {
    let output = run_caps(Reply::Disconnect).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(error_json(&output)["kind"], "connection");
}

#[tokio::test]
async fn follow_stops_after_the_reader_closes_stdout() {
    let mut revision = 0;
    let server = MockServer::start(move |request| match request["method"].as_str() {
        Some("session/resume" | "session/load") => Reply::Result(json!({})),
        // Every poll also streams an event, so the next write after the reader left fails.
        Some("_querymt/session/runtimeState") => {
            revision += 1;
            Reply::WithNotifications(
                vec![assistant_chunk("tick")],
                json!({
                    "phase": "model", "steerable": true, "active_run_id": "run-1",
                    "observation": {"availability": "live", "epoch": "actor-1", "revision": revision},
                }),
            )
        }
        _ => unexpected(request),
    })
    .await;
    let mut child = cli()
        .args(["--quiet", "--url", &server.url, "follow", "session-1"])
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    stdout.read_line(&mut first).await.unwrap();
    assert!(first.contains("\"type\""), "{first}");
    drop(stdout);
    let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let last = stderr.lines().last().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(last).unwrap()["kind"],
        "output_closed",
        "{stderr}"
    );
    let requests = server.finish().await;
    assert!(
        requests.iter().all(|r| r["method"] != "session/cancel"),
        "{requests:?}"
    );
}

#[tokio::test]
async fn follow_stops_on_closed_stdout_during_a_pending_runtime_poll() {
    let mut polls = 0;
    let server = MockServer::start(move |request| match request["method"].as_str() {
        Some("session/resume" | "session/load") => Reply::Result(json!({})),
        Some("_querymt/session/runtimeState") => {
            polls += 1;
            if polls == 1 {
                Reply::WithNotifications(
                    vec![assistant_chunk("tick")],
                    json!({
                        "phase": "model", "steerable": true, "active_run_id": "run-1",
                        "observation": {"availability": "live", "epoch": "actor-1", "revision": 1},
                    }),
                )
            } else {
                // The long-poll stays open while events keep streaming.
                Reply::PendingWithNotifications(vec![assistant_chunk("tock")])
            }
        }
        _ => unexpected(request),
    })
    .await;
    let mut child = cli()
        .args(["--quiet", "--url", &server.url, "follow", "session-1"])
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    stdout.read_line(&mut first).await.unwrap();
    assert!(first.contains("\"type\""), "{first}");
    drop(stdout);
    let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .expect("follow kept waiting on the pending runtime poll")
        .unwrap();
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let last = stderr.lines().last().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(last).unwrap()["kind"],
        "output_closed",
        "{stderr}"
    );
    let requests = server.finish().await;
    assert!(
        requests.iter().all(|r| r["method"] != "session/cancel"),
        "{requests:?}"
    );
}

#[tokio::test]
async fn malformed_permission_request_gets_invalid_params() {
    use qmacp::{client::AcpClient, policy::PermissionPolicy};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        let read = |message: Message| match message {
            Message::Text(text) => serde_json::from_str::<Value>(&text).unwrap(),
            other => panic!("unexpected {other:?}"),
        };
        let init = read(socket.next().await.unwrap().unwrap());
        let result = json!({"protocolVersion": 1, "agentCapabilities": {}});
        socket
            .send(Message::Text(
                json!({"jsonrpc": "2.0", "id": init["id"], "result": result})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let valid = json!({
            "sessionId": "s1",
            "toolCall": {"toolCallId": "t1"},
            "options": [{"optionId": "yes", "name": "Yes", "kind": "allow_once"}],
        });
        for (id, params) in [(7, json!({"sessionId": 1})), (8, valid)] {
            socket
                .send(Message::Text(
                    json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission", "params": params})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
        }
        let first = read(socket.next().await.unwrap().unwrap());
        let second = read(socket.next().await.unwrap().unwrap());
        (first, second)
    });
    let client = AcpClient::connect(&url, "mock", PermissionPolicy::AllowOnce, false)
        .await
        .unwrap();
    client.initialize().await.unwrap();
    let (first, second) = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first["id"], 7);
    assert_eq!(first["error"]["code"], -32602);
    assert_eq!(second["id"], 8);
    assert_eq!(second["result"]["outcome"]["optionId"], "yes");
}

#[tokio::test]
async fn unterminated_quote_rejects_the_whole_batch() {
    // The batch is parsed before connecting (the namespaces of its `ext` lines decide the
    // handshake), so nothing at all reaches the agent: not even `initialize`.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let output = invoke(
        cli().args([
            "--url",
            &url,
            "--quiet",
            "exec",
            "caps",
            "prompt --new \"hi",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(error_json(&output)["kind"], "usage");
    let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(accepted.is_err(), "qmacp connected");
}

// ---- addresses (task 4.1) ----

#[tokio::test]
async fn spawn_and_url_together_are_rejected() {
    let output = invoke(
        cli().args([
            "--spawn",
            "does-not-exist",
            "--url",
            "ws://127.0.0.1:1/",
            "caps",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error = error_json(&output);
    assert_eq!(error["kind"], "usage");
    assert!(
        error["error"].as_str().unwrap().contains("only one of"),
        "{error}"
    );
}

#[tokio::test]
async fn unknown_scheme_is_rejected() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    let output = invoke(cli().args(["--agent", &address, "caps"]), None).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(error_json(&output)["kind"], "usage");
    // Nothing connected.
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn full_url_keeps_its_root_path() {
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut path = String::new();
        #[allow(clippy::result_large_err)]
        let callback = |request: &Request, response: Response| {
            path = request.uri().path().to_owned();
            Ok(response)
        };
        let mut socket = tokio_tungstenite::accept_hdr_async(stream, callback)
            .await
            .unwrap();
        // Close right away: the command fails, only the handshake path matters.
        let _ = socket.close(None).await;
        path
    });
    let output = invoke(cli().args(["--quiet", "--agent", &url, "caps"]), None).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(server.await.unwrap(), "/");
}

#[tokio::test]
async fn connection_refused_hint_names_qmtcode_only_for_the_default_address() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let output = invoke(
        cli().args([
            "--quiet",
            "--agent",
            &format!("ws://127.0.0.1:{port}/"),
            "caps",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let message = error_json(&output)["error"].as_str().unwrap().to_owned();
    assert!(!message.contains("qmtcode"), "{message}");
}

// ---- WebSocket options (task 4.5) ----

#[tokio::test]
async fn connect_timeout_is_honoured() {
    // Accepts the TCP connection but never answers the handshake.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let _held = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop(stream);
    });
    let started = std::time::Instant::now();
    let output = invoke(
        cli().args(["--quiet", "--connect-timeout", "1", "--agent", &url, "caps"]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
    let error = error_json(&output);
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("timed out after 1s"),
        "{error}"
    );
}

/// A server that records one handshake header, then closes (so the command fails).
async fn header_server(header: &'static str, accept: bool) -> (String, JoinHandle<Option<String>>) {
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut seen = None;
        #[allow(clippy::result_large_err)]
        let callback = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
            seen = request
                .headers()
                .get(header)
                .map(|value| value.to_str().unwrap().to_owned());
            if accept {
                Ok(response)
            } else {
                Err(tokio_tungstenite::tungstenite::http::Response::builder()
                    .status(403)
                    .body(Some("forbidden".to_owned()))
                    .unwrap())
            }
        };
        if let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(stream, callback).await {
            let _ = socket.close(None).await;
        }
        seen
    });
    (url, task)
}

#[tokio::test]
async fn custom_header_is_sent_in_the_handshake() {
    let (url, server) = header_server("x-api-key", true).await;
    let output = invoke(
        cli().args([
            "--quiet",
            "-H",
            "X-Api-Key: abc123",
            "--agent",
            &url,
            "caps",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(server.await.unwrap().as_deref(), Some("abc123"));
}

#[tokio::test]
async fn header_values_are_redacted_from_failures() {
    let (url, server) = header_server("x-api-key", false).await;
    let output = invoke(
        cli().args(["-H", "X-Api-Key: s3cret-value", "--agent", &url, "caps"]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!all.contains("s3cret-value"), "{all}");
    assert_eq!(server.await.unwrap().as_deref(), Some("s3cret-value"));
}

#[tokio::test]
async fn malformed_header_is_rejected() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let output = invoke(
        cli().args(["-H", "no-colon-here", "--agent", &url, "caps"]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(error_json(&output)["kind"], "usage");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err(),
        "nothing may connect"
    );
}

#[tokio::test]
async fn header_with_a_stdio_address_is_rejected() {
    let output = invoke(
        cli().args(["--spawn", "does-not-exist-agent", "-H", "X-A: b", "caps"]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error = error_json(&output);
    assert_eq!(error["kind"], "usage");
    assert!(
        !error["error"].as_str().unwrap().contains("start"),
        "{error}"
    );
}

// ---- raw RPC (tasks 5.1 and 5.2) ----

/// Run `qmacp --quiet --url SERVER ARGS…` against a server that answers `method` with `reply`
/// and anything else it did not expect with a panic. Returns the output and the server's log.
async fn run_raw(args: &[&str], method: &'static str, reply: Reply) -> (Output, Vec<Value>) {
    let mut reply = Some(reply);
    let server = MockServer::start(move |request| {
        if request["method"] == method {
            reply.take().unwrap_or(Reply::Result(json!({})))
        } else {
            unexpected(request)
        }
    })
    .await;
    let output = invoke(
        cli().args(["--quiet", "--url", &server.url]).args(args),
        None,
    )
    .await;
    let requests = server.finish().await;
    (output, requests)
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[tokio::test]
async fn custom_extension_method_is_sent_unchanged() {
    let (output, requests) = run_raw(
        &[
            "call",
            "_com.example/workspace/buffers",
            "{\"language\":\"rust\"}",
        ],
        "_com.example/workspace/buffers",
        Reply::Result(json!({"buffers": []})),
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(requests[0]["method"], "initialize");
    assert_eq!(requests[1]["method"], "_com.example/workspace/buffers");
    assert_eq!(requests[1]["params"], json!({"language": "rust"}));
    assert_eq!(stdout_text(&output), "{\"buffers\":[]}\n");
}

#[tokio::test]
async fn method_without_underscore_is_not_rewritten() {
    let (output, requests) = run_raw(
        &["call", "session/list"],
        "session/list",
        Reply::Result(json!({"sessions": []})),
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(requests[1]["method"], "session/list");
    assert_eq!(requests[1]["params"], json!({}));
}

#[tokio::test]
async fn result_fields_named_ok_and_data_are_untouched() {
    let (output, _) = run_raw(
        &["call", "_x/m"],
        "_x/m",
        Reply::Result(json!({"data": 1, "ok": false})),
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stdout_text(&output), "{\"data\":1,\"ok\":false}\n");
}

#[tokio::test]
async fn non_object_results_are_printed_as_is() {
    let (output, _) = run_raw(&["call", "_x/m"], "_x/m", Reply::Result(Value::Null)).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stdout_text(&output), "null\n");
}

#[tokio::test]
async fn notification_has_no_id_and_gets_a_write_receipt() {
    let (output, requests) = run_raw(
        &["notify", "_com.example/file_opened", "{\"path\":\"/a\"}"],
        "_com.example/file_opened",
        Reply::Result(Value::Null),
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let frame = &requests[1];
    assert_eq!(frame["method"], "_com.example/file_opened");
    assert_eq!(frame["params"], json!({"path": "/a"}));
    assert!(frame.get("id").is_none(), "{frame}");
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        receipt,
        json!({"ok": true, "method": "_com.example/file_opened", "notificationState": "sent"})
    );
}

#[tokio::test]
async fn key_order_of_a_result_is_preserved() {
    let result: Value = serde_json::from_str("{\"zebra\":1,\"alpha\":{\"y\":2,\"b\":3}}").unwrap();
    let (output, _) = run_raw(&["call", "_x/m"], "_x/m", Reply::Result(result)).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        stdout_text(&output),
        "{\"zebra\":1,\"alpha\":{\"y\":2,\"b\":3}}\n"
    );
}

#[tokio::test]
async fn method_not_found_carries_kind_unsupported() {
    let (output, _) = run_raw(
        &["call", "_x/m"],
        "_x/m",
        Reply::Error(-32601, "Method not found"),
    )
    .await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let error = error_json(&output);
    assert_eq!(error["kind"], "unsupported", "{error}");
    assert_eq!(error["rpcError"]["code"], -32601, "{error}");
}

#[tokio::test]
async fn exec_passes_json_containing_quotes() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_x/m") => Reply::Result(json!({"seen": true})),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--quiet",
            "--url",
            &server.url,
            "exec",
            "call _x/m \"{\\\"a\\\":\\\"b c\\\"}\"",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let requests = server.finish().await;
    assert_eq!(requests[1]["params"], json!({"a": "b c"}));
}

#[tokio::test]
async fn exec_from_stdin_rejects_a_call_reading_stdin() {
    let server = MockServer::start(unexpected).await;
    let output = invoke(
        cli().args(["--quiet", "--url", &server.url, "exec"]),
        Some("caps\ncall _x/m -\n"),
    )
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(error_json(&output)["kind"], "usage");
    assert!(server.finish().await.is_empty());
}

#[tokio::test]
async fn clean_close_during_a_call_is_still_a_failure() {
    let (output, _) = run_raw(&["call", "_x/m"], "_x/m", Reply::Close).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(error_json(&output)["kind"], "connection");
}

#[tokio::test]
async fn param_flags_build_a_typed_object() {
    let (output, requests) = run_raw(
        &[
            "call",
            "_x/m",
            "--param",
            "session_id=s1",
            "--param",
            "limit:=5",
            "--param",
            "filter[pinned]:=true",
        ],
        "_x/m",
        Reply::Result(json!({})),
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        requests[1]["params"],
        json!({"session_id": "s1", "limit": 5, "filter": {"pinned": true}})
    );
}

#[tokio::test]
async fn dotted_param_key_stays_one_key() {
    let (_, requests) = run_raw(
        &["call", "_x/m", "--param", "com.example/workspace:=true"],
        "_x/m",
        Reply::Result(json!({})),
    )
    .await;
    assert_eq!(
        requests[1]["params"],
        json!({"com.example/workspace": true})
    );
}

#[tokio::test]
async fn params_from_a_file() {
    let path = std::env::temp_dir().join(format!("qmacp-req-{}.json", std::process::id()));
    std::fs::write(&path, "[1,2]").unwrap();
    let at = format!("@{}", path.display());
    let (output, requests) =
        run_raw(&["call", "_x/m", &at], "_x/m", Reply::Result(json!({}))).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(requests[1]["params"], json!([1, 2]));
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn invalid_params_json_is_rejected_before_connecting() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let output = invoke(
        cli().args(["--quiet", "--url", &url, "call", "_x/m", "{bad"]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(error_json(&output)["kind"], "usage");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err(),
        "no connection may be made"
    );
}

#[tokio::test]
async fn usage_error_carries_kind_usage() {
    // Mixing PARAMS with --param is also checked before connecting.
    let output = invoke(
        cli().args([
            "--quiet",
            "--url",
            "ws://127.0.0.1:1/",
            "call",
            "_x/m",
            "{}",
            "--param",
            "a=1",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error = error_json(&output);
    assert_eq!(error["kind"], "usage", "{error}");
    assert!(error.get("rpcError").is_none(), "{error}");
}

// ---- meta, timeouts and the handshake (tasks 5.3 and 5.4) ----

fn temp_file(name: &str, text: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("qmacp-{}-{name}", std::process::id()));
    std::fs::write(&path, text).unwrap();
    path
}

/// `qmacp --quiet --url SERVER ARGS…` where `ARGS` ends in `caps`-like commands. The server
/// answers `_querymt/capabilities` with method-not-found and nothing else.
async fn run_with_init(init: Value, args: &[&str]) -> (Output, Vec<Value>) {
    let server = MockServer::start_with_init(init, |request| match request["method"].as_str() {
        Some("_querymt/capabilities") => Reply::Error(-32601, "Method not found"),
        Some("authenticate") => Reply::Result(json!({})),
        Some("_x/m") => Reply::Result(json!({})),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args(["--quiet", "--url", &server.url]).args(args),
        None,
    )
    .await;
    (output, server.finish().await)
}

fn plain_init() -> Value {
    json!({"protocolVersion": 1, "agentCapabilities": {}})
}

#[tokio::test]
async fn meta_is_added_to_a_raw_call() {
    let (output, requests) = run_with_init(
        plain_init(),
        &[
            "--meta",
            "{\"traceparent\":\"00-abc-01\"}",
            "call",
            "_x/m",
            "{\"a\":1}",
        ],
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        requests[1]["params"],
        json!({"a": 1, "_meta": {"traceparent": "00-abc-01"}})
    );
}

#[tokio::test]
async fn meta_reaches_initialize() {
    let (output, requests) = run_with_init(
        plain_init(),
        &["--meta", "{\"traceparent\":\"00-abc-01\"}", "caps"],
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(requests[0]["method"], "initialize");
    assert_eq!(requests[0]["params"]["_meta"]["traceparent"], "00-abc-01");
}

#[tokio::test]
async fn meta_from_a_file() {
    let file = temp_file("meta.json", "{\"k\":1}");
    let at = format!("@{}", file.display());
    let (output, requests) = run_with_init(plain_init(), &["--meta", &at, "call", "_x/m"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(requests[1]["params"], json!({"_meta": {"k": 1}}));
}

#[tokio::test]
async fn meta_merges_with_qmacp_generated_session_filters() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_querymt/capabilities") => {
            Reply::Result(json!({"features": {"session_pins": true}, "methods": []}))
        }
        Some("session/list") => Reply::Result(json!({"sessions": []})),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--quiet",
            "--url",
            &server.url,
            "--meta",
            "{\"querymt\":{\"tag\":\"x\"}}",
            "sessions",
            "--pinned",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let requests = server.finish().await;
    let list = requests
        .iter()
        .find(|request| request["method"] == "session/list")
        .expect("session/list was sent");
    let querymt = &list["params"]["_meta"]["querymt"];
    assert_eq!(querymt["tag"], "x", "{requests:?}");
    assert_eq!(querymt["sessionFilters"]["pinned"], true, "{requests:?}");
}

#[tokio::test]
async fn meta_with_array_params_is_a_usage_error() {
    let (output, requests) = run_with_init(
        plain_init(),
        &["--meta", "{\"k\":1}", "call", "_x/m", "[1]"],
    )
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(error_json(&output)["kind"], "usage");
    assert!(requests.iter().all(|request| request["method"] != "_x/m"));
}

async fn slow_call(args: &[&str]) -> (Output, Duration) {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_x/slow") => Reply::Pending,
        _ => unexpected(request),
    })
    .await;
    let started = std::time::Instant::now();
    let output = invoke(
        cli()
            .args(["--quiet", "--url", &server.url])
            .args(args)
            .args(["call", "_x/slow"]),
        None,
    )
    .await;
    let elapsed = started.elapsed();
    server.finish().await;
    (output, elapsed)
}

#[tokio::test]
async fn call_honours_a_custom_timeout() {
    let (output, elapsed) = slow_call(&["--request-timeout", "2"]).await;
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert_eq!(error_json(&output)["kind"], "timeout");
    assert!(
        elapsed >= Duration::from_secs(2) && elapsed < Duration::from_secs(8),
        "{elapsed:?}"
    );
}

#[tokio::test]
async fn request_timeout_of_zero_is_rejected() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let output = invoke(
        cli().args(["--quiet", "--url", &url, "--request-timeout", "0", "caps"]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(error_json(&output)["kind"], "usage");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err(),
        "no connection may be made"
    );
}

#[tokio::test]
async fn saved_request_timeout_is_applied() {
    let config = temp_file(
        "timeout.toml",
        "version = 1\n[defaults]\nrequest_timeout_secs = 1\n",
    );
    let config = config.display().to_string();
    let (output, elapsed) = slow_call(&["--config", &config]).await;
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert!(elapsed < Duration::from_secs(8), "{elapsed:?}");
}

#[tokio::test]
async fn flag_overrides_the_agent_entry() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_x/slow") => Reply::Pending,
        _ => unexpected(request),
    })
    .await;
    let config = temp_file(
        "entry.toml",
        &format!(
            "version = 1\n[agent.slow]\naddress = \"{}\"\nrequest_timeout_secs = 300\n",
            server.url
        ),
    );
    let started = std::time::Instant::now();
    let output = invoke(
        cli().args([
            "--quiet",
            "--config",
            &config.display().to_string(),
            "--agent",
            "@slow",
            "--request-timeout",
            "1",
            "call",
            "_x/slow",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert!(started.elapsed() < Duration::from_secs(8));
    server.finish().await;
}

#[tokio::test]
async fn advertised_extension_appears_in_initialize() {
    let (output, requests) = run_with_init(
        plain_init(),
        &["--advertise", "com.example/workspace=true", "caps"],
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let capabilities = &requests[0]["params"]["clientCapabilities"];
    assert_eq!(capabilities["_meta"]["com.example/workspace"], true);
    assert!(capabilities["subagents"].is_object(), "{capabilities}");
}

#[tokio::test]
async fn default_handshake_is_unchanged() {
    let (output, requests) = run_with_init(plain_init(), &["caps"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let params = requests[0]["params"].as_object().unwrap();
    assert_eq!(params["protocolVersion"], 1);
    assert_eq!(
        params["clientInfo"],
        json!({"name": "qmacp", "version": env!("CARGO_PKG_VERSION")})
    );
    assert!(!params.contains_key("_meta"));
    let capabilities = params["clientCapabilities"].as_object().unwrap();
    assert_eq!(capabilities["terminal"], false);
    assert!(capabilities["elicitation"]["form"].is_object());
    assert!(capabilities["subagents"].is_object());
    assert!(capabilities["session"]["cursors"].is_object());
    assert!(!capabilities.contains_key("_meta"), "{capabilities:?}");
}

#[tokio::test]
async fn client_capabilities_are_replaced_wholesale() {
    let (output, requests) = run_with_init(
        plain_init(),
        &["--client-capabilities", "{\"terminal\":true}", "caps"],
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        requests[0]["params"]["clientCapabilities"],
        json!({"terminal": true})
    );
}

#[tokio::test]
async fn requested_protocol_version_is_sent() {
    let (output, requests) =
        run_with_init(plain_init(), &["--protocol-version", "2", "caps", "--raw"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(requests[0]["params"]["protocolVersion"], 2);
    assert_eq!(error_json(&output)["protocolVersion"], 1);
}

#[tokio::test]
async fn caps_raw_prints_the_initialize_result() {
    let init = json!({
        "protocolVersion": 1,
        "agentCapabilities": {"_meta": {"com.example/workspace": true}},
        "extraField": [1, 2],
    });
    let (output, requests) = run_with_init(init.clone(), &["caps", "--raw"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(error_json(&output), init);
    assert_eq!(requests.len(), 1, "{requests:?}");
}

#[tokio::test]
async fn authenticate_precedes_the_command() {
    let init = json!({
        "protocolVersion": 1, "agentCapabilities": {},
        "authMethods": [{"id": "token", "name": "Token"}],
    });
    let (output, requests) =
        run_with_init(init, &["--authenticate", "token", "call", "_x/m"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let methods: Vec<_> = requests
        .iter()
        .map(|r| r["method"].as_str().unwrap())
        .collect();
    assert_eq!(methods, ["initialize", "authenticate", "_x/m"]);
    assert_eq!(requests[1]["params"]["methodId"], "token");
}

#[tokio::test]
async fn unknown_auth_method_is_rejected_locally() {
    let (output, requests) =
        run_with_init(plain_init(), &["--authenticate", "token", "caps"]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(error_json(&output)["kind"], "usage");
    assert_eq!(
        requests.len(),
        1,
        "only initialize may be sent: {requests:?}"
    );
}

#[tokio::test]
async fn config_advertise_entry_reaches_initialize() {
    let config = temp_file(
        "advertise.toml",
        "version = 1\n[defaults]\nadvertise = { \"com.example/x\" = true }\n",
    );
    let (output, requests) = run_with_init(
        plain_init(),
        &["--config", &config.display().to_string(), "caps"],
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        requests[0]["params"]["clientCapabilities"]["_meta"]["com.example/x"],
        true
    );
}

#[tokio::test]
async fn agent_entry_overrides_defaults() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_querymt/capabilities") => Reply::Error(-32601, "Method not found"),
        _ => unexpected(request),
    })
    .await;
    let config = temp_file(
        "override.toml",
        &format!(
            "version = 1\n[defaults]\nclient_name = \"from-defaults\"\nclient_version = \"1\"\n\
             [agent.a]\naddress = \"{}\"\nclient_name = \"from-entry\"\n",
            server.url
        ),
    );
    let output = invoke(
        cli().args([
            "--quiet",
            "--config",
            &config.display().to_string(),
            "--agent",
            "@a",
            "caps",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let requests = server.finish().await;
    assert_eq!(
        requests[0]["params"]["clientInfo"],
        json!({"name": "from-entry", "version": "1"})
    );
}

// ---- listen (task 6.1) ----

/// How a `ListenServer` ends the connection after it answered `initialize`.
#[derive(Clone, Copy)]
enum End {
    /// Keep the connection open until the client leaves.
    Stay,
    /// Send a WebSocket close frame.
    Close,
    /// Drop the TCP connection without a close frame.
    Drop,
}

/// A WebSocket agent that sends `frames` before the `initialize` result, then ends the
/// connection as `end` says. `on_request` answers every later request with notifications to send
/// first and the result. `finish` returns every message the client sent.
struct ListenServer {
    url: String,
    task: JoinHandle<Vec<Value>>,
}

impl ListenServer {
    async fn start(
        capabilities: Value,
        frames: Vec<Value>,
        end: End,
        mut on_request: impl FnMut(&Value) -> (Vec<Value>, Value) + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            let mut received = Vec::new();
            while let Some(Ok(message)) = socket.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                let message: Value = serde_json::from_str(&text).unwrap();
                received.push(message.clone());
                if message["method"] == "initialize" {
                    for frame in &frames {
                        socket
                            .send(Message::Text(frame.to_string().into()))
                            .await
                            .unwrap();
                    }
                    let result = json!({
                        "protocolVersion": 1, "agentCapabilities": capabilities,
                    });
                    let reply = json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
                    socket
                        .send(Message::Text(reply.to_string().into()))
                        .await
                        .unwrap();
                    match end {
                        End::Stay => {}
                        End::Close => {
                            let _ = socket.send(Message::Close(None)).await;
                            break;
                        }
                        End::Drop => break,
                    }
                } else if message.get("method").is_some() && message.get("id").is_some() {
                    let (notifications, result) = on_request(&message);
                    for frame in notifications {
                        socket
                            .send(Message::Text(frame.to_string().into()))
                            .await
                            .unwrap();
                    }
                    let reply = json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
                    socket
                        .send(Message::Text(reply.to_string().into()))
                        .await
                        .unwrap();
                }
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

fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

async fn run_listen(server: &ListenServer, args: &[&str]) -> Output {
    invoke(
        cli()
            .args(["--quiet", "--url", &server.url, "listen"])
            .args(args),
        None,
    )
    .await
}

fn stdout_frames(output: &Output) -> Vec<Value> {
    stdout_text(output)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn listen_filters_by_method_prefix() {
    let wanted = notification("_querymt/session/runtimeChanged", json!({"n": 2}));
    let server = ListenServer::start(
        json!({}),
        vec![
            notification("_querymt/mesh/nodesChanged", json!({"n": 1})),
            wanted.clone(),
        ],
        End::Stay,
        |_| (vec![], json!({})),
    )
    .await;
    let output = run_listen(&server, &["--method", "_querymt/session/*", "--count", "1"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stdout_frames(&output), [wanted]);
    server.finish().await;
}

#[tokio::test]
async fn listen_filters_by_json_pointer() {
    let wanted = notification("session/update", json!({"sessionId": "s2"}));
    let server = ListenServer::start(
        json!({}),
        vec![
            notification("session/update", json!({"sessionId": "s1"})),
            wanted.clone(),
        ],
        End::Stay,
        |_| (vec![], json!({})),
    )
    .await;
    let output = run_listen(
        &server,
        &["--match", "/params/sessionId=\"s2\"", "--count", "1"],
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stdout_frames(&output), [wanted]);
    server.finish().await;
}

#[tokio::test]
async fn listen_prints_an_inbound_request_and_still_answers_it() {
    let request =
        json!({"jsonrpc": "2.0", "id": 4, "method": "fs/read_text_file", "params": {"path": "/a"}});
    let server = ListenServer::start(json!({}), vec![request.clone()], End::Stay, |_| {
        (vec![], json!({}))
    })
    .await;
    let output = run_listen(&server, &["--count", "1"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stdout_frames(&output), [request]);
    let received = server.finish().await;
    let answer = received
        .iter()
        .find(|message| message["id"] == 4 && message.get("method").is_none())
        .unwrap_or_else(|| panic!("no answer to id 4: {received:?}"));
    assert_eq!(answer["error"]["code"], -32601, "{answer}");
}

#[tokio::test]
async fn burst_of_notifications_is_printed_completely() {
    let frames: Vec<Value> = (0..5000)
        .map(|n| notification("_x/tick", json!({"n": n})))
        .collect();
    let server = ListenServer::start(json!({}), frames.clone(), End::Stay, |_| {
        (vec![], json!({}))
    })
    .await;
    let output = run_listen(&server, &["--count", "5000"]).await;
    assert_eq!(output.status.code(), Some(0), "{:?}", output.status);
    assert_eq!(stdout_frames(&output), frames);
    server.finish().await;
}

#[tokio::test]
async fn count_reached_exits_successfully() {
    let frames: Vec<Value> = (0..3)
        .map(|n| notification("_x/tick", json!({"n": n})))
        .collect();
    let server = ListenServer::start(json!({}), frames.clone(), End::Stay, |_| {
        (vec![], json!({}))
    })
    .await;
    let output = run_listen(&server, &["--count", "2"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stdout_frames(&output), frames[..2]);
    server.finish().await;
}

#[tokio::test]
async fn timeout_before_count_exits_as_timeout() {
    let server = ListenServer::start(json!({}), vec![], End::Stay, |_| (vec![], json!({}))).await;
    let started = std::time::Instant::now();
    let output = run_listen(&server, &["--count", "1", "--timeout", "1"]).await;
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert!(output.stdout.is_empty(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["kind"], "timeout", "{error}");
    server.finish().await;
}

#[tokio::test]
async fn timeout_without_count_exits_successfully() {
    let frame = notification("_x/tick", json!({"n": 1}));
    let server = ListenServer::start(json!({}), vec![frame.clone()], End::Stay, |_| {
        (vec![], json!({}))
    })
    .await;
    let started = std::time::Instant::now();
    let output = run_listen(&server, &["--timeout", "1"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(stdout_frames(&output), [frame]);
    server.finish().await;
}

#[tokio::test]
async fn listen_timeout_covers_a_stalled_attach() {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("session/resume") => Reply::Pending,
        _ => unexpected(request),
    })
    .await;
    let started = std::time::Instant::now();
    let output = invoke(
        cli().args([
            "--quiet",
            "--url",
            &server.url,
            "listen",
            "--attach",
            "s1",
            "--timeout",
            "1",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert!(output.stdout.is_empty(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["kind"], "timeout", "{error}");
    let requests = server.finish().await;
    assert_eq!(requests[1]["method"], "session/resume");
}

#[tokio::test]
async fn agent_close_ends_listen_successfully() {
    let frame = notification("_x/tick", json!({"n": 1}));
    let server = ListenServer::start(json!({}), vec![frame.clone()], End::Close, |_| {
        (vec![], json!({}))
    })
    .await;
    let output = run_listen(&server, &[]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stdout_frames(&output), [frame]);
    server.finish().await;
}

#[tokio::test]
async fn agent_close_before_count_is_a_failure() {
    let frame = notification("_x/tick", json!({"n": 1}));
    let server = ListenServer::start(json!({}), vec![frame.clone()], End::Close, |_| {
        (vec![], json!({}))
    })
    .await;
    let output = run_listen(&server, &["--count", "3"]).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(stdout_frames(&output), [frame]);
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["kind"], "connection", "{error}");
    server.finish().await;
}

#[tokio::test]
async fn dropped_websocket_without_close_is_a_failure() {
    let server = ListenServer::start(json!({}), vec![], End::Drop, |_| (vec![], json!({}))).await;
    let output = run_listen(&server, &[]).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    server.finish().await;
}

#[tokio::test]
async fn listen_failure_leaves_stdout_clean() {
    let server = ListenServer::start(json!({}), vec![], End::Drop, |_| (vec![], json!({}))).await;
    let output = run_listen(&server, &["--count", "1"]).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    // Connection diagnostics may precede the error object; the last stderr line is the error.
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let error: Value = serde_json::from_str(stderr.lines().last().unwrap_or_default())
        .unwrap_or_else(|error| {
            panic!("last stderr line is not a JSON error ({error}): {output:?}")
        });
    assert_eq!(error["ok"], false);
    assert_eq!(error["kind"], "connection");
    server.finish().await;
}

#[tokio::test]
async fn attached_listen_sees_session_updates() {
    let update = notification("session/update", json!({"sessionId": "s1", "update": {}}));
    let reply = update.clone();
    let server = ListenServer::start(
        json!({"sessionCapabilities": {"resume": {}}}),
        vec![],
        End::Stay,
        move |request| match request["method"].as_str() {
            Some("session/resume") => (vec![reply.clone()], json!({})),
            _ => (vec![], json!({})),
        },
    )
    .await;
    let output = run_listen(
        &server,
        &[
            "--attach",
            "s1",
            "--method",
            "session/update",
            "--count",
            "1",
        ],
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stdout_frames(&output), [update]);
    let received = server.finish().await;
    let methods: Vec<_> = received
        .iter()
        .filter_map(|m| m["method"].as_str())
        .collect();
    assert_eq!(
        methods[..2],
        ["initialize", "session/resume"],
        "{methods:?}"
    );
    assert_eq!(received[1]["params"]["sessionId"], "s1");
}

#[tokio::test]
async fn load_only_agent_is_not_sent_a_resume() {
    let update = notification("session/update", json!({"sessionId": "s1", "update": {}}));
    let reply = update.clone();
    let server = ListenServer::start(
        json!({"loadSession": true}),
        vec![],
        End::Stay,
        move |request| match request["method"].as_str() {
            Some("session/load") => (vec![reply.clone()], json!({})),
            _ => (vec![], json!({})),
        },
    )
    .await;
    let output = run_listen(&server, &["--attach", "s1", "--count", "1"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let received = server.finish().await;
    let methods: Vec<_> = received
        .iter()
        .filter_map(|m| m["method"].as_str())
        .collect();
    assert_eq!(methods, ["initialize", "session/load"]);
}

// ---- trace (task 6.2) ----

fn trace_records(path: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn trace_records_both_directions() {
    let path = std::env::temp_dir().join(format!("qmacp-trace-{}.ndjson", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("_x/m") => Reply::Result(json!({"done": true})),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli().args([
            "--quiet",
            "--url",
            &server.url,
            "--trace",
            &path.display().to_string(),
            "call",
            "_x/m",
        ]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    server.finish().await;
    let records = trace_records(&path);
    let summary: Vec<(String, String)> = records
        .iter()
        .map(|record| {
            let frame = &record["frame"];
            let what = frame["method"]
                .as_str()
                .map_or_else(|| format!("response {}", frame["id"]), str::to_owned);
            (record["dir"].as_str().unwrap().to_owned(), what)
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("out".to_owned(), "initialize".to_owned()),
            ("in".to_owned(), "response 1".to_owned()),
            ("out".to_owned(), "_x/m".to_owned()),
            ("in".to_owned(), "response 2".to_owned()),
        ]
    );
    for record in &records {
        assert_eq!(record["conn"], "agent");
        assert!(record["ts"].as_str().unwrap().ends_with('Z'), "{record}");
        assert!(record.get("n").is_none());
    }
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn trace_does_not_change_stdout() {
    let mut stdouts = Vec::new();
    for trace in [None, Some("-")] {
        let server = MockServer::start(|request| match request["method"].as_str() {
            Some("_x/m") => Reply::Result(json!({"done": true})),
            _ => unexpected(request),
        })
        .await;
        let mut command = cli();
        command.args(["--quiet", "--url", &server.url]);
        if let Some(trace) = trace {
            command.args(["--trace", trace]);
        }
        let output = invoke(command.args(["call", "_x/m"]), None).await;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        if trace.is_some() {
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("\"dir\":\"out\""),
                "the trace goes to stderr: {output:?}"
            );
        }
        stdouts.push(output.stdout);
        server.finish().await;
    }
    assert_eq!(stdouts[0], stdouts[1]);
}

// ---- extension events (task 6.3) ----

async fn follow_with_progress(flags: &[&str]) -> Vec<Value> {
    let server = MockServer::start(|request| match request["method"].as_str() {
        Some("session/resume") => Reply::WithNotifications(
            vec![notification("_com.example/progress", json!({"pct": 50}))],
            json!({}),
        ),
        Some("session/load") => Reply::Result(json!({})),
        Some("_querymt/session/runtimeState") => runtime("idle", false),
        _ => unexpected(request),
    })
    .await;
    let output = invoke(
        cli()
            .args(["--quiet", "--url", &server.url])
            .args(flags)
            .args(["follow", "session-1"]),
        None,
    )
    .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    server.finish().await;
    events(&output)
}

#[tokio::test]
async fn unknown_extension_notification_reaches_the_follow_stream() {
    let stream = follow_with_progress(&["--extension-events"]).await;
    assert!(
        stream.contains(&json!({
            "type": "extension", "method": "_com.example/progress", "params": {"pct": 50},
        })),
        "{stream:?}"
    );
}

#[tokio::test]
async fn extension_events_are_off_by_default() {
    let stream = follow_with_progress(&[]).await;
    assert!(
        stream.iter().all(|event| event["type"] != "extension"),
        "{stream:?}"
    );
}
