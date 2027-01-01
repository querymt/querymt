use super::*;
use crate::session::sqlite_storage::SqliteStorage;
use async_trait::async_trait;
use serde_json::json;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

mod transport;

const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Probe {
    validations: AtomicUsize,
    starts: AtomicUsize,
    calls: AtomicUsize,
    stops: AtomicUsize,
    settings: Mutex<toml::Table>,
}

struct Fixture {
    probe: Arc<Probe>,
    services: ServiceRegistry,
    stop_fails: bool,
}

#[async_trait]
impl GlobalService for Fixture {
    async fn call(&self, operation: &str, input: Value) -> Result<Value, OperationError> {
        self.probe.calls.fetch_add(1, SeqCst);
        match operation {
            "echo" if input == "reject" => {
                Err(OperationError::Rejected("Send an object instead".into()))
            }
            "echo" if input == "fail" => {
                Err(OperationError::Failed("Try the operation again".into()))
            }
            "echo" => Ok(input),
            "count" => Ok(json!(self.probe.calls.load(SeqCst))),
            "private" => Ok(json!("internal")),
            "relay" => self
                .services
                .call("target", "private", input)
                .await
                .map_err(|_| OperationError::Failed("Retry after startup".into())),
            _ => Err(OperationError::UnknownOperation),
        }
    }

    fn stop(&self) -> BoxFuture<'static, anyhow::Result<()>> {
        self.probe.stops.fetch_add(1, SeqCst);
        let stop_fails = self.stop_fails;
        Box::pin(async move {
            anyhow::ensure!(!stop_fails, "test cleanup failure");
            Ok(())
        })
    }
}

fn registration(name: &str, ops: &[&str], probe: &Arc<Probe>) -> ServiceRegistration {
    let probe = probe.clone();
    ServiceRegistration::new(
        name,
        ops.iter().map(|op| (*op).into()).collect(),
        async move |cx| {
            probe.validations.fetch_add(1, SeqCst);
            anyhow::ensure!(!cx.settings.contains_key("reject"), "settings rejected");
            probe.starts.fetch_add(1, SeqCst);
            anyhow::ensure!(!cx.settings.contains_key("fail"), "start failed");
            let stop_fails = cx.settings.contains_key("stop_fails");
            *probe.settings.lock().unwrap() = cx.settings;
            Ok(Arc::new(Fixture {
                probe,
                services: cx.services,
                stop_fails,
            }) as Arc<dyn GlobalService>)
        },
    )
}

async fn infra() -> (tempfile::TempDir, AgentInfra) {
    let (registry, dir) = crate::test_utils::empty_plugin_registry().unwrap();
    let infra = AgentInfra {
        plugin_registry: Arc::new(registry),
        storage: Some(Arc::new(
            SqliteStorage::connect(":memory:".into()).await.unwrap(),
        )),
        event_fanout: None,
        session_mcp_attachment_source: None,
    };
    (dir, infra)
}

fn table(text: &str) -> toml::Table {
    text.parse().unwrap()
}

fn status(host: &Host, name: &str) -> &'static str {
    host.handle()
        .list()
        .into_iter()
        .find(|info| info.name == name)
        .unwrap()
        .status
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Logs {
    fn capture() -> (Self, tracing::subscriber::DefaultGuard) {
        let logs = Self::default();
        let writer = logs.clone();
        let guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish(),
        );
        (logs, guard)
    }

    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[test]
fn duplicate_registration() {
    let probe = Arc::new(Probe::default());
    let result = ServiceCatalog::new(vec![
        registration("sample", &[], &probe),
        registration("sample", &[], &probe),
    ]);
    assert!(
        result
            .err()
            .unwrap()
            .to_string()
            .contains("duplicate global service name: sample")
    );
    assert!(ServiceCatalog::new(vec![registration("", &[], &probe)]).is_err());
    assert!(
        ServiceCatalog::new(vec![
            registration("sample", &[], &probe),
            registration("Sample", &[], &probe)
        ])
        .is_ok()
    );
    assert_eq!(probe.validations.load(SeqCst), 0);
}

#[tokio::test]
async fn missing_configuration() {
    let (dir, infra) = infra().await;
    let path = dir.path().join("config.toml");
    let probe = Arc::new(Probe::default());
    for contents in [None, Some(""), Some("[unrelated]\nvalue = 1")] {
        if let Some(contents) = contents {
            std::fs::write(&path, contents).unwrap();
        }
        let host = ServiceCatalog::new(vec![registration("sample", &[], &probe)])
            .unwrap()
            .start(&infra, config::load_file(&path))
            .await;
        assert_eq!(status(&host, "sample"), "disabled");
        assert_eq!(std::fs::read_to_string(&path).ok().as_deref(), contents);
    }
    assert_eq!(probe.validations.load(SeqCst), 0);
    transport::assert_config_precedence(dir.path()).await;
}

#[derive(Clone, Copy)]
struct SpeechFixture {
    http: bool,
}

impl querymt::plugin::LLMProviderFactory for SpeechFixture {
    fn name(&self) -> &str {
        "speech-fixture"
    }
    fn config_schema(&self) -> String {
        r#"{"type":"object"}"#.into()
    }
    fn as_http(&self) -> Option<&dyn querymt::plugin::HTTPLLMProviderFactory> {
        self.http.then_some(self)
    }
    fn from_config(
        &self,
        _: &str,
    ) -> Result<Box<dyn querymt::LLMProvider>, querymt::error::LLMError> {
        assert!(
            !self.http,
            "unsupported STT must not construct an HTTP provider"
        );
        Ok(Box::new(*self))
    }
    fn list_models<'a>(
        &'a self,
        _: &str,
    ) -> querymt::plugin::Fut<'a, Result<Vec<String>, querymt::error::LLMError>> {
        panic!("speech must not probe models")
    }
}

impl querymt::plugin::HTTPLLMProviderFactory for SpeechFixture {
    fn name(&self) -> &str {
        "http-fixture"
    }
    fn config_schema(&self) -> String {
        panic!("HTTP STT must be refused before setup")
    }
    fn api_key_name(&self) -> Option<String> {
        panic!("HTTP STT must not resolve credentials")
    }
    fn list_models_request(
        &self,
        _: &str,
    ) -> Result<http::Request<Vec<u8>>, querymt::error::LLMError> {
        unreachable!()
    }
    fn parse_list_models(
        &self,
        _: http::Response<Vec<u8>>,
    ) -> Result<Vec<String>, querymt::error::LLMError> {
        unreachable!()
    }
    fn from_config(
        &self,
        _: &str,
    ) -> Result<Box<dyn querymt::HTTPLLMProvider>, querymt::error::LLMError> {
        unreachable!()
    }
}

#[async_trait]
impl querymt::chat::ChatProvider for SpeechFixture {
    async fn chat(
        &self,
        _: &querymt::chat::ChatCall<'_>,
    ) -> Result<querymt::chat::ChatOutput, querymt::error::LLMError> {
        unreachable!()
    }
}
#[async_trait]
impl querymt::completion::CompletionProvider for SpeechFixture {
    async fn complete(
        &self,
        _: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, querymt::error::LLMError> {
        unreachable!()
    }
}
#[async_trait]
impl querymt::embedding::EmbeddingProvider for SpeechFixture {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, querymt::error::LLMError> {
        unreachable!()
    }
}
#[async_trait]
impl querymt::LLMProvider for SpeechFixture {
    async fn transcribe(
        &self,
        request: &querymt::stt::SttRequest,
    ) -> Result<querymt::stt::SttResponse, querymt::error::LLMError> {
        assert_eq!(request.model.as_deref(), Some("asr-model"));
        assert_eq!(request.mime_type.as_deref(), Some("audio/wav"));
        assert_eq!(request.audio, TEST_WAV);
        assert!(request.language.is_none());
        Ok(querymt::stt::SttResponse {
            text: "recognized".into(),
        })
    }
    async fn speech(
        &self,
        request: &querymt::tts::TtsRequest,
    ) -> Result<querymt::tts::TtsResponse, querymt::error::LLMError> {
        assert_eq!(request.model.as_deref(), Some("tts-model"));
        if request.text == "Fail this" {
            return Err(querymt::error::LLMError::ProviderError(
                "model fixture failed to load".into(),
            ));
        }
        assert_eq!(request.text, "Read this");
        Ok(querymt::tts::TtsResponse {
            audio: vec![1, 2, 3],
            mime_type: Some("audio/mpeg".into()),
        })
    }
}

const TEST_WAV: &[u8] = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\x02\0\0\0\x01\0";
const SPEECH_CONFIG: &str = "[services.speech.transcription]\nprovider='native-alias'\nmodel='asr-model'\n[services.speech.synthesis]\nprovider='native-alias'\nmodel='tts-model'\n";

fn speech_catalog(infra: &AgentInfra) -> ServiceCatalog {
    for (name, http) in [("native-alias", false), ("http-alias", true)] {
        infra
            .plugin_registry
            .register_static_as(name, Arc::new(SpeechFixture { http }));
    }
    ServiceCatalog::new(vec![crate::speech::registration()]).unwrap()
}

fn recording_input() -> Value {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    json!({"data": STANDARD.encode(TEST_WAV), "mimeType": "audio/wav", "segment": 7})
}

#[tokio::test]
async fn speech_settings_and_http_refusal() {
    let (_dir, infra) = infra().await;
    let (logs, _guard) = Logs::capture();
    for (settings, want) in [
        ("", "disabled"),
        ("[speech]\nenable=false", "disabled"),
        ("[speech.transcription]\nprovider='native-alias'", "error"),
        (
            "[speech.synthesis]\nprovider='native-alias'\nmodel=''",
            "error",
        ),
        (
            "[speech.transcription]\nprovider='http-alias'\nmodel='asr-model'",
            "error",
        ),
        (
            "[speech.synthesis]\nprovider='native-alias'\nmodel='tts-model'",
            "ready",
        ),
    ] {
        let host = speech_catalog(&infra).start(&infra, table(settings)).await;
        assert_eq!(status(&host, "speech"), want);
    }
    let logs = logs.text();
    assert!(logs.contains("missing field `model`"));
    assert!(logs.contains("HTTP transcription is not supported yet"));
}

#[tokio::test]
async fn speech_rejects_invalid_input_and_relays_synthesis_mime() {
    let (_dir, infra) = infra().await;
    let settings = SPEECH_CONFIG.replace("services.", "");
    let host = speech_catalog(&infra).start(&infra, table(&settings)).await;
    let registry = host.handle();
    for (operation, input) in [
        ("transcribe", json!({"data":"AAAA","mimeType":"audio/wav"})),
        ("synthesize", json!({"text":" "})),
    ] {
        assert!(matches!(
            registry.call("speech", operation, input).await,
            Err(CallError::Operation(OperationError::Rejected(_)))
        ));
    }
    assert_eq!(
        registry
            .call("speech", "synthesize", json!({"text":"Read this"}))
            .await
            .unwrap(),
        json!({"data":"AQID","mimeType":"audio/mpeg"})
    );
    assert!(matches!(
        registry.call("speech", "synthesize", json!({"text":"Fail this"})).await,
        Err(CallError::Operation(OperationError::Failed(cause)))
            if cause == querymt::error::LLMError::ProviderError("model fixture failed to load".into()).to_string()
    ));
}

#[tokio::test]
async fn unusable_application_file() {
    let (dir, infra) = infra().await;
    let (logs, _guard) = Logs::capture();
    let probe = Arc::new(Probe::default());
    let syntax = dir.path().join("syntax.toml");
    let container = dir.path().join("container.toml");
    std::fs::write(&syntax, "services = [ 'secret test value'").unwrap();
    std::fs::write(&container, "services = false").unwrap();
    for (path, reason) in [
        (dir.path(), "could not read file"),
        (&syntax, "invalid TOML"),
        (&container, "services must be a table"),
    ] {
        let host = ServiceCatalog::new(vec![registration("sample", &[], &probe)])
            .unwrap()
            .start(&infra, config::load_file(path))
            .await;
        assert_eq!(status(&host, "sample"), "disabled");
        assert!(
            logs.text()
                .lines()
                .any(|line| line.contains(path.to_str().unwrap()) && line.contains(reason))
        );
    }
    assert!(!logs.text().contains("secret test value"));
}

#[tokio::test]
async fn unknown_section() {
    let (_dir, infra) = infra().await;
    let (logs, _guard) = Logs::capture();
    let probe = Arc::new(Probe::default());
    let host = ServiceCatalog::new(vec![registration("sample", &[], &probe)])
        .unwrap()
        .start(&infra, table("[Sample]\n[sample]"))
        .await;
    assert_eq!(status(&host, "sample"), "ready");
    assert_eq!(host.handle().list().len(), 1);
    assert!(logs.text().contains("unknown global service 'Sample'"));
    finish_stops(host.begin_shutdown()).await;
}

#[tokio::test]
async fn invalid_activation_settings() {
    let (_dir, infra) = infra().await;
    let (logs, _guard) = Logs::capture();
    let invalid = Arc::new(Probe::default());
    let ok = Arc::new(Probe::default());
    let host = ServiceCatalog::new(vec![
        registration("scalar", &[], &invalid),
        registration("flag", &[], &invalid),
        registration("ok", &[], &ok),
    ])
    .unwrap()
    .start(&infra, table("scalar = 3\n[flag]\nenable = 'false'\n[ok]"))
    .await;
    assert_eq!(status(&host, "scalar"), "error");
    assert_eq!(status(&host, "flag"), "error");
    assert_eq!(status(&host, "ok"), "ready");
    assert_eq!(invalid.validations.load(SeqCst), 0);
    for (name, reason) in [
        ("scalar", "entry must be a table"),
        ("flag", "enable must be a boolean"),
    ] {
        assert!(
            logs.text()
                .lines()
                .any(|line| line.contains(name) && line.contains(reason))
        );
    }
    finish_stops(host.begin_shutdown()).await;
}

#[tokio::test]
async fn empty_section_enables_a_service() {
    let (_dir, infra) = infra().await;
    let probe = Arc::new(Probe::default());
    let host = ServiceCatalog::new(vec![registration("sample", &[], &probe)])
        .unwrap()
        .start(&infra, table("[sample]"))
        .await;
    assert_eq!(status(&host, "sample"), "ready");
    assert!(probe.settings.lock().unwrap().is_empty());
    assert_eq!(probe.starts.load(SeqCst), 1);
    finish_stops(host.begin_shutdown()).await;
}

#[tokio::test]
async fn service_owns_nested_settings() {
    let (_dir, infra) = infra().await;
    let probe = Arc::new(Probe::default());
    let host = ServiceCatalog::new(vec![registration("sample", &[], &probe)]).unwrap().start(&infra,
        table("[sample]\nenable = true\nenabled = false\nkeep = [1, 2]\n[sample.nested]\nenable = 'owned'")).await;
    assert_eq!(status(&host, "sample"), "ready");
    assert_eq!(
        *probe.settings.lock().unwrap(),
        table("enabled = false\nkeep = [1, 2]\n[nested]\nenable = 'owned'")
    );
    finish_stops(host.begin_shutdown()).await;
}

#[tokio::test]
async fn disabled_settings_remain_intact() {
    let (dir, infra) = infra().await;
    let probe = Arc::new(Probe::default());
    let path = dir.path().join("config.toml");
    let text = "[services.sample]\nenable = false\nreject = true\n";
    std::fs::write(&path, text).unwrap();
    let host = ServiceCatalog::new(vec![registration("sample", &[], &probe)])
        .unwrap()
        .start(&infra, config::load_file(&path))
        .await;
    assert_eq!(status(&host, "sample"), "disabled");
    assert_eq!(probe.validations.load(SeqCst), 0);
    assert_eq!(probe.starts.load(SeqCst), 0);
    assert_eq!(std::fs::read_to_string(path).unwrap(), text);
}

#[tokio::test]
async fn service_rejects_its_settings_or_fails_to_start() {
    let (_dir, infra) = infra().await;
    let (logs, _guard) = Logs::capture();
    let probe = Arc::new(Probe::default());
    let host = ServiceCatalog::new(vec![
        registration("rejected", &[], &probe),
        registration("failed", &[], &probe),
        registration("ok", &[], &probe),
    ])
    .unwrap()
    .start(
        &infra,
        table("[rejected]\nreject = 1\n[failed]\nfail = 1\n[ok]"),
    )
    .await;
    for (name, reason) in [
        ("rejected", "settings rejected"),
        ("failed", "start failed"),
    ] {
        assert_eq!(status(&host, name), "error");
        assert_eq!(
            host.handle().call(name, "private", Value::Null).await,
            Err(CallError::Unavailable)
        );
        assert!(
            logs.text()
                .lines()
                .any(|line| line.contains(name) && line.contains(reason))
        );
    }
    assert_eq!(
        host.handle()
            .call("ok", "private", Value::Null)
            .await
            .unwrap(),
        "internal"
    );
    finish_stops(host.begin_shutdown()).await;
}

#[tokio::test]
async fn internal_calls_share_the_registry() {
    let (_dir, infra) = infra().await;
    let target = Arc::new(Probe::default());
    let relay = Arc::new(Probe::default());
    let host = ServiceCatalog::new(vec![
        registration("target", &[], &target),
        registration("relay", &[], &relay),
    ])
    .unwrap()
    .start(&infra, table("[target]\n[relay]"))
    .await;
    let catalog = crate::profiles::LocalProfileCatalog::builder()
        .include_embedded_default(false)
        .include_default_user_dir(false)
        .embedded_config_toml(
            "hosted",
            "Hosted",
            None,
            "[agent]\nprovider='test'\nmodel='fixture'\n",
        )
        .build();
    let profiles = crate::api::AgentProfiles::new_with_global_services(
        Arc::new(catalog),
        "hosted",
        infra.clone(),
        host.handle(),
    );
    let profile = profiles.active_runtime().await.unwrap();

    // No client connects: the call starts from the built runtime's own state.
    let runtime = profile.agent().handle();
    let services = runtime
        .runtime_state()
        .get::<ServiceRegistry>()
        .expect("a hosted runtime reaches the process registry");
    for (service, operation) in [("target", "private"), ("relay", "relay")] {
        let call = services.call(service, operation, Value::Null);
        let output = tokio::time::timeout(WAIT, call).await.unwrap().unwrap();
        assert_eq!(output, "internal");
    }
    assert_eq!(target.starts.load(SeqCst), 1);
    assert_eq!(target.calls.load(SeqCst), 2);
    assert_eq!(relay.calls.load(SeqCst), 1);
    assert!(
        services
            .list()
            .iter()
            .all(|info| info.operations.is_empty())
    );

    finish_stops(host.begin_shutdown()).await;
    assert_eq!(
        services.call("target", "private", Value::Null).await,
        Err(CallError::Unavailable)
    );
    profiles.concrete_manager().shutdown().await;
}

#[tokio::test]
async fn a_dependency_is_not_ready() {
    let (_dir, infra) = infra().await;
    let target = Arc::new(Probe::default());
    let probe = Arc::new(Probe::default());
    let caller = probe.clone();
    let observer = ServiceRegistration::new("observer", vec![], async move |cx| {
        for name in ["target", "disabled"] {
            assert_eq!(
                cx.services.call(name, "private", Value::Null).await,
                Err(CallError::Unavailable)
            );
        }
        Ok(Arc::new(Fixture {
            probe: caller,
            services: cx.services,
            stop_fails: false,
        }) as Arc<dyn GlobalService>)
    });
    let host = tokio::time::timeout(
        WAIT,
        ServiceCatalog::new(vec![
            observer,
            registration("target", &[], &target),
            registration("disabled", &[], &probe),
        ])
        .unwrap()
        .start(
            &infra,
            table("[observer]\n[target]\n[disabled]\nenable=false"),
        ),
    )
    .await
    .unwrap();
    assert_eq!(status(&host, "observer"), "ready");
    assert_eq!(status(&host, "target"), "ready");
    assert_eq!(status(&host, "disabled"), "disabled");
    assert_eq!(target.starts.load(SeqCst), 1);
    assert_eq!(target.calls.load(SeqCst), 0);
    assert_eq!(probe.starts.load(SeqCst), 0);
    finish_stops(host.begin_shutdown()).await;
}

struct StopCheck(Arc<Probe>, Arc<Probe>, ServiceRegistry);

#[async_trait]
impl GlobalService for StopCheck {
    async fn call(&self, _: &str, _: Value) -> Result<Value, OperationError> {
        Ok(Value::Null)
    }

    fn stop(&self) -> BoxFuture<'static, anyhow::Result<()>> {
        // Admission closes before stop; the sibling is signaled before cleanup polls.
        assert!(matches!(
            self.2.resolve("good", "echo", false),
            Err(CallError::Unavailable)
        ));
        self.0.stops.fetch_add(1, SeqCst);
        let other = self.1.clone();
        Box::pin(async move {
            assert_eq!(other.stops.load(SeqCst), 1);
            anyhow::bail!("stop callback failed")
        })
    }
}

#[tokio::test]
async fn process_teardown() {
    let (_dir, infra) = infra().await;
    let (logs, _guard) = Logs::capture();
    for abort in [false, true] {
        let fail = Arc::new(Probe::default());
        let good = Arc::new(Probe::default());
        let disabled = Arc::new(Probe::default());
        let stops_good = good.clone();
        let first = fail.clone();
        let failing = ServiceRegistration::new("a_failing", vec![], async move |cx| {
            Ok(Arc::new(StopCheck(first, stops_good, cx.services)) as Arc<dyn GlobalService>)
        });
        let registry = ServiceCatalog::new(vec![
            failing,
            registration("good", &[], &good),
            registration("disabled", &[], &disabled),
        ])
        .unwrap()
        .run_configured(
            &infra,
            table("[a_failing]\n[good]\n[disabled]\nenable=false"),
            WAIT,
            None,
            async |registry, state| {
                *state = Some(registry.clone());
                if abort {
                    // Fail a real profile startup after the services have started.
                    let profiles = crate::api::AgentProfiles::new_with_global_services(
                        Arc::new(crate::profiles::LocalProfileCatalog::default()),
                        "no-such-profile",
                        infra.clone(),
                        registry,
                    );
                    profiles.active_runtime().await?;
                }
                Ok::<_, anyhow::Error>(())
            },
            async |state: Option<ServiceRegistry>| {
                assert_eq!(
                    state.unwrap().call("good", "private", Value::Null).await,
                    Err(CallError::Unavailable)
                );
            },
        )
        .await;
        assert_eq!(registry.is_err(), abort);
        for probe in [&good, &fail] {
            assert_eq!(probe.stops.load(SeqCst), 1);
        }
        assert_eq!(disabled.stops.load(SeqCst), 0);
    }
    let host = ServiceCatalog::new(vec![registration("good", &[], &Arc::new(Probe::default()))])
        .unwrap()
        .start(&infra, table("[good]"))
        .await;
    finish_stops(host.begin_shutdown()).await;
    assert!(host.begin_shutdown().is_empty());
    assert!(logs.text().contains("stop callback failed"));
}
