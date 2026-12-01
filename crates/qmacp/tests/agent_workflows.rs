//! All write-like RPCs in these tests go to disposable in-memory mock servers.

use std::process::{Output, Stdio};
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
    Pending,
}

struct MockServer {
    url: String,
    task: JoinHandle<Vec<Value>>,
}

impl MockServer {
    async fn start(mut respond: impl FnMut(&Value) -> Reply + Send + 'static) -> Self {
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
                    Reply::Result(json!({
                        "protocolVersion": 1,
                        "agentCapabilities": {"loadSession": true},
                        "agentInfo": {"name": "mock", "version": "1"},
                    }))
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
                    Reply::Pending => {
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
        .kill_on_drop(true);
    command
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
#[tokio::test]
async fn models_usage_groups_provider_and_model_budgets() {
    let host = json!({"fetched_at": 1, "plan": "plus",
        "limits": [{"id": "weekly", "used_percent": 12.0, "reached": false}]});
    let host_reply = host.clone();
    let server = MockServer::start(move |request| match request["method"].as_str() {
        Some("_querymt/models") => Reply::Result(usage_models()),
        Some("_querymt/capabilities") => Reply::Result(json!({
            "features": {"auth_account": true},
            "mesh_access_version": 1,
            "methods": ["querymt/auth/account", "querymt/mesh/getPeerAccess",
                        "querymt/mesh/providerAccountUsage"],
        })),
        Some("_querymt/auth/account") => Reply::Result(json!({"accounts": [
            {"provider": "local", "status": "ok", "account": {"limits": []}},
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
            {"provider": "local", "account": {"provider": "local", "status": "ok", "account": {"limits": []}}},
            {"provider": "codex", "nodeId": "peer", "hostAccount": host, "grantQuotas": [quota(None)]},
        ])
    );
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
        assert_eq!(result["models"], usage_models()["models"]);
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

#[tokio::test]
async fn new_and_prompt_new_preserve_creation_on_configuration_failure() {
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
        "prompt --cwd /tmp worker-b work",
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
