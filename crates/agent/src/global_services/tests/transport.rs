use super::*;
use crate::api::{Agent, AgentProfiles};
use crate::profiles::LocalProfileCatalog;
use futures_util::{SinkExt, StreamExt};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};
use tokio_util::task::AbortOnDropHandle;

const LIST: &str = "_querymt/services/list";
const CALL: &str = "_querymt/services/call";
const CAPS: &str = "_querymt/capabilities";
const CONFIG: &str = "[services.sample]\n[services.failed]\nfail = true\n[services.off]\nenable = false\n[services.background]\n";
const FIXTURE_ENV: &str = "QMT_TEST_GLOBAL_SERVICES_STDIO";

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

enum Client {
    Stdio {
        child: Box<Child>,
        input: ChildStdin,
        output: Lines<BufReader<ChildStdout>>,
    },
    WebSocket {
        socket: Box<Socket>,
        _server: AbortOnDropHandle<()>,
    },
}

impl Client {
    async fn stdio(
        dir: &Path,
        composition: &str,
        config: &str,
        qmt_home: &Path,
        home: &Path,
    ) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "global_services::tests::transport::stdio_fixture",
                "--nocapture",
            ])
            .env(FIXTURE_ENV, composition)
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("QMT_HOME", qmt_home)
            .env("QMT_CONFIG_DIR", config)
            .env("QMT_SESSIONS_DB", dir.join("fixture.db"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut client = Self::Stdio {
            child: Box::new(child),
            input,
            output,
        };
        client
            .result(
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{}}),
            )
            .await;
        client
    }

    async fn ws(agent: &Agent) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
        let app = crate::acp::websocket::router(agent.handle());
        let server = AbortOnDropHandle::new(tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        }));
        let (socket, _) = timeout(WAIT, tokio_tungstenite::connect_async(url))
            .await
            .unwrap()
            .unwrap();
        Self::WebSocket {
            socket: Box::new(socket),
            _server: server,
        }
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let request =
            json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
        timeout(WAIT, async {
            match self {
                Self::Stdio { input, output, .. } => {
                    input.write_all(request.as_bytes()).await.unwrap();
                    input.write_all(b"\n").await.unwrap();
                    while let Some(line) = output.next_line().await.unwrap() {
                        // The libtest harness can prefix the first JSON line with the test name.
                        if let Some((_, tail)) = line.split_once('{')
                            && let Ok(value) = serde_json::from_str::<Value>(&format!("{{{tail}"))
                            && value["id"] == 1
                        {
                            return value;
                        }
                    }
                }
                Self::WebSocket { socket, .. } => {
                    socket.send(Message::Text(request.into())).await.unwrap();
                    while let Some(message) = socket.next().await {
                        let Message::Text(text) = message.unwrap() else {
                            continue;
                        };
                        let value: Value = serde_json::from_str(&text).unwrap();
                        if value["id"] == 1 {
                            return value;
                        }
                    }
                }
            }
            panic!("connection closed before {method} response");
        })
        .await
        .unwrap_or_else(|_| panic!("timed out calling {method}"))
    }

    async fn result(&mut self, method: &str, params: Value) -> Value {
        let response = self.rpc(method, params).await;
        assert!(response.get("error").is_none(), "{method}: {response}");
        response["result"].clone()
    }

    async fn close(self) {
        match self {
            Self::Stdio {
                mut child, input, ..
            } => {
                drop(input);
                assert!(
                    timeout(WAIT, child.wait())
                        .await
                        .unwrap()
                        .unwrap()
                        .success()
                );
            }
            Self::WebSocket { mut socket, .. } => {
                WebSocketStream::close(&mut socket, None).await.unwrap();
            }
        }
    }
}

fn populated(probe: &Arc<Probe>) -> ServiceCatalog {
    ServiceCatalog::new(vec![
        registration("sample", &["echo", "count"], probe),
        registration("off", &["echo"], &Arc::new(Probe::default())),
        registration("failed", &["echo"], &Arc::new(Probe::default())),
        registration("unconfigured", &["echo"], &Arc::new(Probe::default())),
        registration("background", &[], &Arc::new(Probe::default())),
    ])
    .unwrap()
}

// Libtest worker invoked by a parent test; the actual stdio server owns the pipes.
#[tokio::test]
#[ignore = "stdio subprocess fixture; invoked by the global-services wire tests"]
async fn stdio_fixture() {
    let mode = std::env::var(FIXTURE_ENV).expect("spawn through Client::stdio");
    let (_dir, infra) = infra().await;
    if mode == "voice" {
        let db = std::path::PathBuf::from(std::env::var_os("QMT_SESSIONS_DB").unwrap());
        let infra = AgentInfra {
            storage: Some(Arc::new(SqliteStorage::connect(db).await.unwrap())),
            ..infra
        };
        voice_agent(&infra).await.acp("stdio").await.unwrap();
        return;
    }
    if mode == "absent" {
        let agent = agent(&infra, None).await;
        agent.acp("stdio").await.unwrap();
        return;
    }
    let catalog = if mode == "empty" {
        ServiceCatalog::default()
    } else if mode == "speech" {
        speech_catalog(&infra)
    } else {
        populated(&Arc::new(Probe::default()))
    };
    catalog
        .run(
            &infra,
            WAIT,
            (),
            async |registry, _| {
                let agent = agent(&infra, Some(registry)).await;
                agent.acp("stdio").await.unwrap();
            },
            async |()| {},
        )
        .await;
}

async fn agent(infra: &AgentInfra, registry: Option<ServiceRegistry>) -> Agent {
    Agent::builder()
        .provider("test", "fixture")
        .infra(infra.clone())
        .with_global_services(registry)
        .build()
        .await
        .unwrap()
}

async fn both(mode: &str, check: impl AsyncFn(&mut Client)) {
    let (dir, infra) = infra().await;
    let settings = if mode == "speech" {
        SPEECH_CONFIG
    } else {
        CONFIG
    };
    std::fs::write(dir.path().join("config.toml"), settings).unwrap();
    let mut stdio = Client::stdio(
        dir.path(),
        mode,
        dir.path().to_str().unwrap(),
        dir.path(),
        dir.path(),
    )
    .await;
    let host = match mode {
        "absent" => None,
        "empty" => Some(
            ServiceCatalog::default()
                .start(&infra, toml::Table::new())
                .await,
        ),
        _ => {
            let catalog = if mode == "speech" {
                speech_catalog(&infra)
            } else {
                populated(&Arc::new(Probe::default()))
            };
            Some(
                catalog
                    .start(&infra, config::load_file(&dir.path().join("config.toml")))
                    .await,
            )
        }
    };
    let agent = agent(&infra, host.as_ref().map(Host::handle)).await;
    let mut ws = Client::ws(&agent).await;
    check(&mut stdio).await;
    check(&mut ws).await;
    stdio.close().await;
    ws.close().await;
    if let Some(host) = host {
        finish_stops(host.begin_shutdown()).await;
    }
    agent.shutdown().await;
}

#[derive(Clone, Copy)]
struct VoiceFixture(bool);

impl querymt::plugin::LLMProviderFactory for VoiceFixture {
    fn name(&self) -> &str {
        "voice-fixture"
    }
    fn config_schema(&self) -> String {
        "{}".into()
    }
    fn from_config(
        &self,
        _: &str,
    ) -> Result<Box<dyn querymt::LLMProvider>, querymt::error::LLMError> {
        Ok(Box::new(*self))
    }
    fn list_models<'a>(
        &'a self,
        _: &str,
    ) -> querymt::plugin::Fut<'a, Result<Vec<String>, querymt::error::LLMError>> {
        Box::pin(async { Ok(vec!["fixture".into(), "another".into()]) })
    }
}

#[async_trait]
impl querymt::chat::ChatProvider for VoiceFixture {
    fn capabilities(&self) -> querymt::chat::ChatCapabilities {
        querymt::chat::ChatCapabilities::NONE.with_audio_input(self.0)
    }

    async fn chat(
        &self,
        call: &querymt::chat::ChatCall<'_>,
    ) -> Result<querymt::chat::ChatOutput, querymt::error::LLMError> {
        use querymt::chat::{ChatInputPart, MediaKind, MediaSource};
        let mut order = Vec::new();
        let mut omitted = 0;
        for part in call
            .messages
            .iter()
            .flat_map(|message| message.portable_input_parts())
        {
            match part {
                ChatInputPart::Attachment(media) if media.kind == MediaKind::Audio => {
                    let MediaSource::Inline { data } = media.source() else {
                        panic!("expected inline audio")
                    };
                    assert_eq!(media.media_type().unwrap().as_ref(), "audio/wav");
                    let [first, second] = voice_wavs();
                    order.push(if *data == first {
                        0
                    } else {
                        assert_eq!(data, &second);
                        1
                    });
                }
                ChatInputPart::Text { text, .. } if text == "between" => order.push(2),
                ChatInputPart::Text { text, .. } if text.starts_with("[Recording omitted:") => {
                    omitted += 1
                }
                _ => {}
            }
        }
        if self.0 {
            assert_eq!(order, [0, 2, 1]);
            assert_eq!(omitted, 0);
        } else {
            assert_eq!(order, [2]);
            assert_eq!(omitted, 2);
        }
        Ok(crate::test_utils::MockChatResponse::text_only("received").into())
    }
}

#[async_trait]
impl querymt::completion::CompletionProvider for VoiceFixture {
    async fn complete(
        &self,
        _: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, querymt::error::LLMError> {
        unreachable!()
    }
}
#[async_trait]
impl querymt::embedding::EmbeddingProvider for VoiceFixture {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, querymt::error::LLMError> {
        unreachable!()
    }
}
impl querymt::LLMProvider for VoiceFixture {}

async fn voice_agent(infra: &AgentInfra) -> Agent {
    for (name, audio) in [("voice-a", true), ("voice-b", true), ("text-only", false)] {
        infra
            .plugin_registry
            .register_static_as(name, Arc::new(VoiceFixture(audio)));
    }
    Agent::builder()
        .provider("voice-a", "fixture")
        .infra(infra.clone())
        .with_global_services(None)
        .build()
        .await
        .unwrap()
}

fn voice_wavs() -> [Vec<u8>; 2] {
    let first = TEST_WAV.to_vec();
    let mut second = first.clone();
    *second.last_mut().unwrap() ^= 1;
    [first, second]
}

fn mixed_voice_prompt() -> Vec<Value> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let [first, second] = voice_wavs()
        .map(|wav| json!({"type":"audio","mimeType":"audio/wav","data":STANDARD.encode(wav)}));
    vec![first, json!({"type":"text","text":"between"}), second]
}

#[tokio::test]
async fn send_sound_with_or_without_text_after_target_switch() {
    let (dir, infra) = infra().await;
    let path = dir.path();
    let mut stdio = Client::stdio(path, "voice", path.to_str().unwrap(), path, path).await;
    let agent = voice_agent(&infra).await;
    let mut ws = Client::ws(&agent).await;
    for client in [&mut stdio, &mut ws] {
        let init = client
            .result(
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{}}),
            )
            .await;
        assert_eq!(
            init["agentCapabilities"]["promptCapabilities"]["audio"],
            true
        );
        let session = client
            .result("session/new", json!({"cwd":path,"mcpServers":[]}))
            .await;
        let id = session["sessionId"].as_str().unwrap();
        client
            .result(
                "session/prompt",
                json!({"sessionId":id,"prompt":mixed_voice_prompt()}),
            )
            .await;
        for target in ["voice-b/another", "text-only/fixture"] {
            client
                .result(
                    "session/set_model",
                    json!({"sessionId":id,"modelId":target}),
                )
                .await;
            client
                .result(
                    "session/prompt",
                    json!({"sessionId":id,"prompt":[{"type":"text","text":"Follow up"}]}),
                )
                .await;
        }
        let rejected = client
            .rpc(
                "session/prompt",
                json!({"sessionId":id,"prompt":[mixed_voice_prompt().remove(0)]}),
            )
            .await;
        assert_eq!(rejected["error"]["code"], -32602);
        assert_eq!(
            rejected["error"]["message"],
            "The selected model can't hear recordings. Choose one that can, or send text."
        );
    }
    stdio.close().await;
    ws.close().await;
    agent.shutdown().await;
}

#[tokio::test]
async fn speech_call_on_both_transports() {
    both("speech", async |client| {
        let reply = client
            .result(
                CALL,
                json!({"service":"speech","operation":"transcribe","input":recording_input()}),
            )
            .await;
        assert_eq!(
            reply["output"],
            json!({"segment":7,"text":"recognized","final":true})
        );
    })
    .await;
}

fn call(operation: &str, input: Value) -> Value {
    json!({"service":"sample", "operation":operation, "input":input})
}

#[tokio::test]
async fn empty_and_absent_registries_differ() {
    for (mode, hosted) in [("empty", true), ("absent", false)] {
        both(mode, async |client| {
            let caps = client.result(CAPS, json!({})).await;
            let methods = caps["methods"].as_array().unwrap();
            for method in [LIST, CALL] {
                assert_eq!(methods.contains(&json!(&method[1..])), hosted);
            }
            let list = client.rpc(LIST, json!({})).await;
            let call = client.rpc(CALL, call("echo", Value::Null)).await;
            if hosted {
                assert_eq!(list["result"], json!({"services":[]}));
                assert_eq!(call["error"]["code"], -32602);
            } else {
                assert_eq!(list["error"]["code"], -32601);
                assert_eq!(call["error"]["code"], -32601);
            }
        })
        .await;
    }
}

#[tokio::test]
async fn list_before_opening_a_session() {
    both("full", async |client| {
        let expected = json!({"services":[
            {"name":"background","status":"ready","operations":[]},
            {"name":"failed","status":"error","operations":["echo"]},
            {"name":"off","status":"disabled","operations":["echo"]},
            {"name":"sample","status":"ready","operations":["echo","count"]},
            {"name":"unconfigured","status":"disabled","operations":["echo"]}
        ]});
        assert_eq!(client.result(LIST, json!({})).await, expected);
        assert_eq!(client.result(LIST, json!({})).await, expected);
        assert_eq!(
            client.result(CALL, call("count", Value::Null)).await["output"],
            1
        );
    })
    .await;
}

#[tokio::test]
async fn call_without_session_context() {
    both("full", async |client| {
        let input = json!({"sessionId":"only-input-data", "nested":[false, null, 2]});
        assert_eq!(
            client.result(CALL, call("echo", input.clone())).await,
            json!({"output":input})
        );
        assert_eq!(
            client.result(CALL, call("count", Value::Null)).await["output"],
            2
        );
    })
    .await;
}

#[tokio::test]
async fn private_operation_stays_private() {
    both("full", async |client| {
        let mut guess = call("private", json!({"internal":true}));
        guess["internal"] = json!(true);
        let private = client.rpc(CALL, guess).await;
        let unknown = client
            .rpc(CALL, call("not-an-operation", Value::Null))
            .await;
        assert_eq!(private["error"], unknown["error"]);
        assert_eq!(private["error"]["code"], -32602);
        assert_eq!(
            client.result(CALL, call("count", Value::Null)).await["output"],
            1
        );
    })
    .await;
}

#[tokio::test]
async fn invalid_and_unavailable_calls() {
    both("full", async |client| {
        for invalid in [
            json!({"service":"sample","operation":"echo"}),
            json!({"service":"", "operation":"echo", "input":null}),
            call("", json!(3)),
            call("bogus", json!(3)),
            json!({"service":"unknown","operation":"echo","input":null}),
        ] {
            assert_eq!(client.rpc(CALL, invalid).await["error"]["code"], -32602);
        }
        for service in ["off", "failed"] {
            let response = client
                .rpc(
                    CALL,
                    json!({"service":service,"operation":"not-an-operation","input":null}),
                )
                .await;
            assert_eq!(response["error"]["code"], -32603);
            assert_eq!(response["error"]["data"], json!({"reason":"unavailable"}));
        }
        let rejected = client.rpc(CALL, call("echo", json!("reject"))).await;
        assert_eq!(rejected["error"]["code"], -32602);
        assert_eq!(rejected["error"]["message"], "Send an object instead");
        assert!(rejected["error"].get("data").is_none());
        assert_eq!(
            client.result(CALL, call("count", Value::Null)).await["output"],
            2
        );
    })
    .await;
}

#[tokio::test]
async fn operation_failure_is_local_to_the_call() {
    both("full", async |client| {
        let error = client.rpc(CALL, call("echo", json!("fail"))).await;
        assert_eq!(error["error"]["code"], -32603);
        assert_eq!(error["error"]["data"], json!({"reason":"failed"}));
        assert_eq!(error["error"]["message"], "Try the operation again");
        assert_eq!(
            client.result(CALL, call("echo", Value::Null)).await,
            json!({"output":null})
        );
        assert_eq!(
            client.result(CALL, call("count", Value::Null)).await["output"],
            3
        );
    })
    .await;
}

async fn sample_status(client: &mut Client) -> Value {
    client.result(LIST, json!({})).await["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "sample")
        .unwrap()["status"]
        .clone()
}

pub(super) async fn assert_config_precedence(root: &Path) {
    let home = root.join("home");
    let home_config = home.join(".qmt");
    let qmt_home = root.join("qmt-home");
    let config_dir = root.join("config-dir");
    for (dir, config) in [
        (&home_config, "[services.sample]"),
        (&qmt_home, "[services.sample]\nenable=false"),
        (&config_dir, CONFIG),
    ] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("config.toml"), config).unwrap();
    }
    for (config, second, expected) in [
        (config_dir.to_str().unwrap(), qmt_home.as_path(), "ready"),
        ("  ", qmt_home.as_path(), "disabled"),
        ("", Path::new(""), "ready"),
    ] {
        let mut client = Client::stdio(root, "full", config, second, &home).await;
        assert_eq!(sample_status(&mut client).await, expected);
        client.close().await;
    }
}

#[tokio::test]
async fn configuration_takes_effect_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[services.sample]").unwrap();
    let start_process = || {
        Client::stdio(
            dir.path(),
            "full",
            dir.path().to_str().unwrap(),
            dir.path(),
            dir.path(),
        )
    };
    let mut client = start_process().await;
    assert_eq!(sample_status(&mut client).await, "ready");
    std::fs::write(path, "[services.sample]\nenable=false").unwrap();
    assert_eq!(sample_status(&mut client).await, "ready");
    client.close().await;
    let mut restarted = start_process().await;
    assert_eq!(sample_status(&mut restarted).await, "disabled");
    restarted.close().await;
}

#[tokio::test]
async fn profiles_share_one_instance() {
    let (dir, infra) = infra().await;
    let plugin_registry = infra.plugin_registry.clone();
    let storage = infra.storage.clone().unwrap();
    let probe = Arc::new(Probe::default());
    let one = probe.clone();
    let registration = ServiceRegistration::new("sample", vec!["count".into()], async move |cx| {
        assert!(Arc::ptr_eq(&cx.infra.plugin_registry, &plugin_registry));
        assert!(Arc::ptr_eq(cx.infra.storage.as_ref().unwrap(), &storage));
        one.starts.fetch_add(1, SeqCst);
        Ok(Arc::new(Fixture {
            probe: one,
            services: cx.services,
            stop_fails: false,
        }) as Arc<dyn GlobalService>)
    });
    let path = dir.path().join("explicit.toml");
    let app_config = dir.path().join("config.toml");
    let profile = |model: &str| format!("[agent]\nprovider='test'\nmodel='{model}'\n");
    std::fs::write(&path, profile("before")).unwrap();
    std::fs::write(&app_config, "[services.sample]").unwrap();
    let catalog = LocalProfileCatalog::builder()
        .include_embedded_default(false)
        .include_default_user_dir(false)
        .embedded_config_toml("second", "Second", None, profile("another"))
        .build()
        .with_explicit_profile_file("first", &path);
    ServiceCatalog::new(vec![registration])
        .unwrap()
        .run_configured(
            &infra,
            config::load_file(&app_config),
            WAIT,
            (),
            async |registry, _| {
                let profiles = AgentProfiles::new_with_global_services(
                    Arc::new(catalog),
                    "first",
                    infra.clone(),
                    registry,
                );
                let manager = profiles.concrete_manager();
                let first = manager.active_runtime().await.unwrap();
                let mut a = Client::ws(first.agent()).await;
                manager.set_active_profile("second").await.unwrap();
                let second = manager.active_runtime().await.unwrap();
                let mut b = Client::ws(second.agent()).await;
                assert_eq!(
                    a.result(CALL, call("count", Value::Null)).await["output"],
                    1
                );
                assert_eq!(
                    b.result(CALL, call("count", Value::Null)).await["output"],
                    2
                );
                std::fs::write(&app_config, "[services.sample]\nenable=false").unwrap();
                std::fs::write(&path, profile("after")).unwrap();
                manager.reload_profiles().await.unwrap();
                let replacement = manager.runtime_for_profile("first").await.unwrap();
                assert!(!Arc::ptr_eq(&first, &replacement));
                assert!(Arc::ptr_eq(
                    &manager.active_runtime().await.unwrap(),
                    &second
                ));
                let mut reconnected = Client::ws(replacement.agent()).await;
                assert_eq!(
                    reconnected.result(CALL, call("count", Value::Null)).await["output"],
                    3
                );
                assert_eq!(
                    b.result(CALL, call("count", Value::Null)).await["output"],
                    4
                );
                assert_eq!(probe.starts.load(SeqCst), 1);
                assert_eq!(probe.stops.load(SeqCst), 0);
                for client in [a, b, reconnected] {
                    client.close().await;
                }
                manager.shutdown().await;
                assert_eq!(probe.stops.load(SeqCst), 0);
            },
            async |()| {},
        )
        .await;
    assert_eq!(probe.stops.load(SeqCst), 1);
}
