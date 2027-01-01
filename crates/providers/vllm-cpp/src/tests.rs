//! Factory-level tests: configuration through a direct open, engine sharing and release.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once, mpsc};
use std::time::Duration;

use futures::StreamExt;
use querymt::chat::{ChatCall, ChatMessage};
use querymt::error::LLMError;
use querymt::plugin::LLMProviderFactory;
use serde_json::{Value, json};

use crate::config::VllmCppConfig;
use crate::decode::tests::{native, render};
use crate::generation::testing::{ScriptedDriver, Step, reply};
use crate::generation::{ChatDriver, ThreadSpawner};
use crate::model::{EngineKey, EngineLoader, resolve};
use crate::{RELEASE_WAIT, VllmCppFactory, create_factory};

// --- log capture -----------------------------------------------------------

static LOGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        LOGS.lock()
            .unwrap()
            .push(format!("{} {}", record.level(), record.args()));
    }
    fn flush(&self) {}
}

pub(crate) fn capture_logs() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = log::set_logger(&Capture);
        log::set_max_level(log::LevelFilter::Debug);
    });
}

pub(crate) fn logged(level: &str, needle: &str) -> bool {
    LOGS.lock()
        .unwrap()
        .iter()
        .any(|line| line.starts_with(level) && line.contains(needle))
}

// --- a counting loader ------------------------------------------------------

#[derive(Default)]
struct CountingLoader {
    resolves: AtomicUsize,
    loads: AtomicUsize,
    drivers: Mutex<VecDeque<ScriptedDriver>>,
    paths: Mutex<Vec<PathBuf>>,
    before_replacement: Mutex<Option<(mpsc::Receiver<()>, bool)>>,
}

impl EngineLoader for CountingLoader {
    fn resolve(&self, cfg: &VllmCppConfig) -> Result<PathBuf, LLMError> {
        self.resolves.fetch_add(1, Ordering::SeqCst);
        Ok(PathBuf::from(&cfg.model))
    }

    fn load(
        &self,
        cfg: &VllmCppConfig,
        path: &Path,
    ) -> Result<(Box<dyn ChatDriver>, u32), LLMError> {
        if let Some((rx, fail)) = self.before_replacement.lock().unwrap().take() {
            rx.try_recv()
                .expect("idle engine must be freed before replacement");
            if fail {
                self.loads.fetch_add(1, Ordering::SeqCst);
                return Err(LLMError::ProviderError("replacement failed".into()));
            }
        }
        let plan = crate::model::LoadPlan::with_budget(cfg, path, |_| {
            Ok(crate::context::Budget::Host(8 << 30))
        })?;
        self.loads.fetch_add(1, Ordering::SeqCst);
        self.paths.lock().unwrap().push(path.to_owned());
        log::info!("{}", crate::model::load_summary(path, cfg, &plan));
        let driver = self
            .drivers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| ScriptedDriver::new(vec![]));
        Ok((Box::new(driver), plan.max_model_len))
    }
}

fn factory_with(loader: &Arc<CountingLoader>, release_wait: Duration) -> VllmCppFactory {
    VllmCppFactory::with_parts(
        Arc::clone(loader) as Arc<dyn EngineLoader>,
        Arc::new(ThreadSpawner),
        release_wait,
    )
}

fn base(extra: &Value) -> Value {
    let mut cfg = json!({"model": "owner/repo", "max_model_len": 2048});
    cfg.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    cfg
}

/// Open a configuration directly and return the error, asserting that nothing
/// was resolved or loaded.
fn open_error(cfg: &Value) -> String {
    let loader = Arc::new(CountingLoader::default());
    let factory = factory_with(&loader, RELEASE_WAIT);
    let err = match factory.from_config(&cfg.to_string()) {
        Ok(_) => panic!("{cfg} was accepted"),
        Err(err) => err,
    };
    assert_eq!(loader.resolves.load(Ordering::SeqCst), 0, "{cfg} resolved");
    assert_eq!(loader.loads.load(Ordering::SeqCst), 0, "{cfg} loaded");
    assert!(matches!(err, LLMError::InvalidRequest(_)), "{err:?}");
    err.to_string()
}

fn texts(output: Vec<Result<querymt::chat::StreamChunk, LLMError>>) -> Vec<Result<Value, String>> {
    output
        .into_iter()
        .map(|item| {
            item.map(|chunk| render(&chunk))
                .map_err(|err| err.to_string())
        })
        .collect()
}

fn hello() -> Vec<ChatMessage> {
    vec![ChatMessage::user().text("hello").build()]
}

const DONE_STOP: &str = r#"{"done":{"finish_reason":"Stop"}}"#;

fn done_stop() -> Value {
    serde_json::from_str(DONE_STOP).unwrap()
}

// --- configuration ----------------------------------------------------------

#[test]
fn unknown_configuration_key_is_rejected_by_a_direct_open() {
    let err = open_error(&base(&json!({"gpu_memory_utilization": 0.9})));
    assert!(err.contains("gpu_memory_utilization"), "{err}");
    let err = open_error(&base(&json!({"max_num_seqs": "two"})));
    assert!(err.contains("max_num_seqs"), "{err}");
}

#[test]
fn first_explicit_thread_count_before_pool_use_wins() {
    const CASE: &str = "QMT_TEST_VLLM_CPP_THREAD_SETTINGS";
    if std::env::var_os(CASE).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::first_explicit_thread_count_before_pool_use_wins",
                "--nocapture",
            ])
            .env(CASE, "1")
            .env("VLLM_CPP_CPU_THREADS", "8")
            .env_remove("VT_SERVER_MAX_NEW_TOKENS")
            .env_remove("VT_SERVER_SSE_PING_S")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    capture_logs();
    let loader = Arc::new(CountingLoader::default());
    let factory = factory_with(&loader, RELEASE_WAIT);
    let second = factory_with(&loader, RELEASE_WAIT);
    let schema = serde_json::from_str(&factory.config_schema()).unwrap();
    for (factory, cfg) in [
        (&factory, json!({})),
        (&factory, json!({"n_threads":4})),
        (&factory, json!({"n_threads":8})),
        (&second, json!({"n_threads":16})),
        (&second, json!({})),
    ] {
        let cfg = querymt::provider_config::prune_config_by_schema(&base(&cfg), &schema);
        assert!(factory.from_config(&cfg.to_string()).is_ok());
    }
    assert!(logged(
        "WARN",
        "requested `n_threads` Some(8), keeping active count 4"
    ));
    assert!(logged(
        "WARN",
        "requested `n_threads` Some(16), keeping active count 4"
    ));
    assert_eq!(loader.loads.load(Ordering::SeqCst), 2);
    assert_eq!(std::env::var("VLLM_CPP_CPU_THREADS").as_deref(), Ok("8"));
    for key in ["VT_SERVER_MAX_NEW_TOKENS", "VT_SERVER_SSE_PING_S"] {
        assert!(std::env::var_os(key).is_none());
    }
    for value in [json!(0), json!(513), json!("4"), json!(4.5)] {
        let err = open_error(&base(&json!({"n_threads":value})));
        assert!(err.contains("n_threads"), "{err}");
    }
}

#[test]
fn missing_model_is_rejected() {
    let err = open_error(&json!({"max_model_len": 2048}));
    assert!(err.contains("model"), "{err}");
    let err = open_error(&json!({"model": "", "max_model_len": 2048}));
    assert!(err.contains("`model`"), "{err}");
}

#[test]
fn wrong_context_spelling_is_refused_through_the_host() {
    let schema = serde_json::from_str(&create_factory().config_schema()).unwrap();
    for cfg in [
        json!({"model":"owner/repo","n_ctx":8192}),
        base(&json!({"n_ctx":8192})),
    ] {
        let pruned = querymt::provider_config::prune_config_by_schema(&cfg, &schema);
        for input in [&cfg, &pruned] {
            let err = open_error(input);
            assert!(
                err.contains("n_ctx") && err.contains("use `max_model_len`"),
                "{err}"
            );
        }
    }
}

#[test]
fn unknown_training_length_needs_an_explicit_size() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = json!({"model":dir.path()});
    let schema: Value = serde_json::from_str(&create_factory().config_schema()).unwrap();
    assert_eq!(schema["required"], json!(["model"]));
    VllmCppConfig::from_json(&cfg.to_string()).unwrap();
    let loader = Arc::new(CountingLoader::default());
    let factory = factory_with(&loader, RELEASE_WAIT);
    let err = factory
        .from_config(&cfg.to_string())
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("max_model_len = 4096"), "{err}");
    assert_eq!(loader.loads.load(Ordering::SeqCst), 0);
    let explicit = base(&json!({"model": dir.path(), "max_model_len":65536}));
    let provider = factory.from_config(&explicit.to_string()).unwrap();
    assert_eq!(
        provider
            .capabilities()
            .context_window
            .map(std::num::NonZeroU64::get),
        Some(65536)
    );
}

#[test]
fn device_defaults_to_auto() {
    let cfg = VllmCppConfig::from_json(&base(&json!({})).to_string()).unwrap();
    assert_eq!(cfg.device, crate::Device::Auto);
    let plan = crate::model::LoadPlan::new(&cfg, Path::new("/m")).unwrap();
    assert_eq!(plan.params.device(), vllm_cpp::Device::Auto);
}

#[test]
fn unknown_device_is_rejected() {
    let err = open_error(&base(&json!({"device": "vulkan"})));
    assert!(err.contains("device"), "{err}");
}

#[test]
fn out_of_range_load_option_is_rejected() {
    for (extra, key) in [
        (json!({"max_num_seqs": 0}), "max_num_seqs"),
        (json!({"max_num_seqs": 65}), "max_num_seqs"),
        (json!({"max_model_len": 0}), "max_model_len"),
        (json!({"num_blocks": 1}), "num_blocks"),
        (json!({"kv_cache_memory_bytes": 0}), "kv_cache_memory_bytes"),
        (json!({"tool_parser": ""}), "tool_parser"),
        (
            json!({"max_model_len": 2_147_483_647u32, "max_num_seqs": 64}),
            "max_model_len",
        ),
    ] {
        let err = open_error(&base(&extra));
        assert!(err.contains(&format!("`{key}`")), "{extra}: {err}");
    }
}

#[test]
fn both_pool_keys_are_rejected() {
    let err = open_error(&base(
        &json!({"num_blocks": 1024, "kv_cache_memory_bytes": 1_073_741_824u64}),
    ));
    assert!(
        err.contains("num_blocks") && err.contains("kv_cache_memory_bytes"),
        "{err}"
    );
}

#[test]
fn out_of_range_sampling_option_is_rejected() {
    for (extra, key) in [
        (json!({"temperature": 3.0}), "temperature"),
        (json!({"top_p": 0}), "top_p"),
        (json!({"max_tokens": 0}), "max_tokens"),
    ] {
        let err = open_error(&base(&extra));
        assert!(err.contains(&format!("`{key}`")), "{extra}: {err}");
    }
}

async fn both_requests(configs: &[Value]) -> Vec<Value> {
    let loader = Arc::new(CountingLoader::default());
    let driver = ScriptedDriver::new(vec![]);
    let requests = Arc::clone(&driver.requests);
    loader.drivers.lock().unwrap().push_back(driver);
    let factory = factory_with(&loader, RELEASE_WAIT);
    let schema = serde_json::from_str(&factory.config_schema()).unwrap();
    let messages = hello();
    let call = ChatCall::new(&messages);
    for options in configs {
        let cfg = base(options);
        assert_eq!(
            querymt::provider_config::prune_config_by_schema(&cfg, &schema),
            cfg
        );
        let provider = factory.from_config(&cfg.to_string()).unwrap();
        provider.chat(&call).await.unwrap();
        let mut stream = provider.chat_stream(&call).await.unwrap();
        while let Some(chunk) = stream.next().await {
            chunk.unwrap();
        }
    }
    assert_eq!(loader.loads.load(Ordering::SeqCst), 1);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2 * configs.len());
    requests
        .iter()
        .map(|r| serde_json::from_str(r.strip_prefix("driver:").unwrap()).unwrap())
        .collect()
}

#[tokio::test]
async fn sampling_values_reach_both_chat_forms() {
    let configs = [
        json!({}),
        json!({"top_k":20,"min_p":0.05,"seed":42,"repeat_penalty":1.1,"presence_penalty":-1.0,"frequency_penalty":0.5}),
        json!({"top_k":0,"min_p":0.0,"seed":0,"repeat_penalty":0.01,"presence_penalty":-2.0,"frequency_penalty":2.0}),
        json!({"top_k":i32::MAX,"min_p":1.0,"seed":u32::MAX,"repeat_penalty":2.0,"presence_penalty":2.0,"frequency_penalty":-2.0}),
    ];
    for (i, request) in both_requests(&configs).await.iter().enumerate() {
        assert!(request.get("repeat_penalty").is_none());
        for key in configs[1].as_object().unwrap().keys() {
            let wire = if key == "repeat_penalty" {
                "repetition_penalty"
            } else {
                key
            };
            assert_eq!(request.get(wire), configs[i / 2].get(key), "{wire}");
        }
    }
}

#[test]
fn invalid_sampling_values_name_the_key() {
    for (key, values) in [
        ("top_k", json!([-1, 2147483648u64, 1.5, "1"])),
        ("seed", json!([-1, 4294967296u64, 1.5, false])),
        ("min_p", json!([-0.1, 1.1, "0"])),
        ("repeat_penalty", json!([0, -1, "1"])),
        ("presence_penalty", json!([-2.1, 2.1, true])),
        ("frequency_penalty", json!([-2.1, 2.1, []])),
    ] {
        for value in values.as_array().unwrap() {
            let err = open_error(&base(&json!({key: value})));
            assert!(err.contains(&format!("`{key}`")), "{err}");
        }
    }
}

#[tokio::test]
async fn thinking_shorthand_preserves_other_arguments() {
    let args = json!({"nested":{"a":[1]},"enable_thinking":false});
    let requests = both_requests(&[
        json!({}),
        json!({"enable_thinking":false}),
        json!({"enable_thinking":false,"chat_template_kwargs":{"nested":{"a":[1]}}}),
        json!({"enable_thinking":false,"chat_template_kwargs":args}),
    ])
    .await;
    for (i, request) in requests.iter().enumerate() {
        assert!(request.get("enable_thinking").is_none());
        match i / 2 {
            0 => assert!(request.get("chat_template_kwargs").is_none()),
            1 => assert_eq!(
                request["chat_template_kwargs"],
                json!({"enable_thinking":false})
            ),
            _ => assert_eq!(request["chat_template_kwargs"], args),
        }
    }
}

#[test]
fn conflicting_thinking_settings_are_rejected() {
    let err = open_error(&base(&json!({"enable_thinking":"true"})));
    assert!(err.contains("enable_thinking"));
    let err = open_error(&base(
        &json!({"enable_thinking":true,"chat_template_kwargs":{"enable_thinking":false}}),
    ));
    assert!(
        err.contains("enable_thinking") && err.contains("chat_template_kwargs"),
        "{err}"
    );
}

#[test]
fn reserved_template_argument_is_rejected() {
    for key in ["messages", "tools", "chat_template", "tokenize"] {
        let err = open_error(&base(&json!({"chat_template_kwargs": {key: []}})));
        assert!(
            err.contains("chat_template_kwargs") && err.contains(&format!("`{key}`")),
            "{err}"
        );
    }
}

#[test]
fn accepted_values_parse() {
    let cfg = VllmCppConfig::from_json(
        &json!({
            "model": "owner/repo", "hf_file": "m.gguf", "revision": "v1",
            "hf_cache_dir": "/tmp/hub", "offline": true, "device": "cpu",
            "max_model_len": 4096, "max_num_seqs": 64, "num_blocks": 2,
            "prefix_caching": false, "tool_parser": "hermes", "reasoning_parser": "qwen3",
            "system": "Be brief.", "max_tokens": 1, "temperature": 0, "top_p": 1,
            "chat_template_kwargs": {"enable_thinking": false},
        })
        .to_string(),
    )
    .expect("every key accepted");
    assert_eq!(cfg.system, vec!["Be brief.".to_owned()]);
    assert_eq!(cfg.num_blocks, Some(2));
    let cfg = VllmCppConfig::from_json(
        &base(&json!({"kv_cache_memory_bytes": 1, "temperature": 2.0, "top_p": 0.1})).to_string(),
    )
    .expect("bounds accepted");
    assert_eq!(cfg.max_num_seqs, 1);
    assert_eq!(cfg.max_tokens, 4096);
    assert!(!cfg.offline);
}

#[test]
fn recipe_revision_survives_host_pruning_and_draft_spelling_is_refused() {
    let schema = serde_json::from_str(&create_factory().config_schema()).unwrap();
    let key = |extra: Value| {
        let pruned = querymt::provider_config::prune_config_by_schema(&base(&extra), &schema);
        let cfg = VllmCppConfig::from_json(&pruned.to_string())?;
        EngineKey::new(&cfg)
    };
    let pinned = key(json!({"revision": "v1"})).unwrap();
    assert_ne!(pinned, key(json!({"revision": "v2"})).unwrap());
    for input in [
        json!({"hf_revision": "v1"}),
        json!({"revision": "v1", "hf_revision": "v2"}),
        json!({"hf_revision": null}),
    ] {
        let err = key(input).unwrap_err().to_string();
        assert!(
            err.contains("`hf_revision` is not supported; use `revision`"),
            "{err}"
        );
    }
}

#[test]
fn host_built_configuration_is_accepted() {
    let built = json!({
        "model": "owner/repo",
        "max_model_len": 2048,
        "system": ["Be brief.", {"text": "Use tools.", "cache": {"ephemeral": {"ttl_seconds": 300}}}],
        "timeout_seconds": 30,
        "stream": true,
        "chat_template_kwargs": {"enable_thinking": false, "nested": {"a": [1]}},
    });
    let schema: Value = serde_json::from_str(&create_factory().config_schema()).unwrap();
    let pruned = querymt::provider_config::prune_config_by_schema(&built, &schema);
    assert!(pruned.get("timeout_seconds").is_none());
    assert!(pruned.get("stream").is_none());
    assert_eq!(
        pruned["chat_template_kwargs"],
        json!({"enable_thinking": false, "nested": {"a": [1]}})
    );
    let cfg = VllmCppConfig::from_json(&pruned.to_string()).expect("host JSON parses");
    assert_eq!(
        cfg.system,
        vec!["Be brief.".to_owned(), "Use tools.".to_owned()]
    );
}

#[test]
fn cuda_device_without_the_cuda_build_is_rejected() {
    let cache = tempfile::tempdir().unwrap();
    let factory = VllmCppFactory::new();
    let cfg = json!({
        "model": "owner/never-downloaded", "max_model_len": 2048, "device": "cuda",
        "offline": false, "hf_cache_dir": cache.path(),
    });
    let Err(err) = factory.from_config(&cfg.to_string()) else {
        panic!("cuda accepted in a build without the cuda feature");
    };
    let message = err.to_string();
    assert!(
        message.contains("`device`") && message.contains("`cuda` feature"),
        "{message}"
    );
    assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 0);
}

#[test]
fn plugin_describes_itself() {
    let factory = create_factory();
    assert_eq!(factory.name(), "vllm_cpp");
    assert!(factory.supports_custom_models());
    let schema: Value = serde_json::from_str(&factory.config_schema()).unwrap();
    assert!(schema["properties"].get("model").is_some());
    assert!(schema["properties"].get("max_model_len").is_some());
    assert_eq!(schema["additionalProperties"], json!(false));
}

#[tokio::test]
async fn configured_model_is_listed() {
    let factory = create_factory();
    let models = factory
        .list_models(&json!({"model": "Qwen/Qwen3-0.6B", "max_model_len": 2048}).to_string())
        .await
        .unwrap();
    assert_eq!(models, vec!["Qwen/Qwen3-0.6B".to_owned()]);
}

// --- engine sharing ---------------------------------------------------------

#[test]
fn local_path_spellings_share_one_engine() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("model.gguf");
    std::fs::write(&file, b"no weights").unwrap();
    let link = dir.path().join("link.gguf");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let as_file =
        VllmCppConfig::from_json(&json!({"model": file, "max_model_len": 2048}).to_string())
            .unwrap();
    let as_link =
        VllmCppConfig::from_json(&json!({"model": link, "max_model_len": 2048}).to_string())
            .unwrap();
    assert_eq!(
        EngineKey::new(&as_file).unwrap(),
        EngineKey::new(&as_link).unwrap()
    );
    // The load is asked for the path as written, not its canonical form.
    assert_eq!(resolve(&as_file).unwrap(), file);
    assert_eq!(resolve(&as_link).unwrap(), link);
}

#[test]
fn loaded_engine_is_reused_without_resolving_the_model() {
    let loader = Arc::new(CountingLoader::default());
    let factory = factory_with(&loader, RELEASE_WAIT);
    let cfg = base(&json!({"offline": false})).to_string();
    let _first = factory.from_config(&cfg).unwrap();
    let _second = factory.from_config(&cfg).unwrap();
    assert_eq!(loader.resolves.load(Ordering::SeqCst), 1);
    assert_eq!(loader.loads.load(Ordering::SeqCst), 1);
    assert_eq!(factory.loads.load(Ordering::SeqCst), 1);
}

fn snapshot(trained: u32) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let config = json!({
        "architectures":["Qwen3ForCausalLM"], "torch_dtype":"bfloat16",
        "text_config":{"max_position_embeddings":trained,"num_hidden_layers":2,
            "num_key_value_heads":4,"num_attention_heads":8,"hidden_size":512}
    });
    std::fs::write(dir.path().join("config.json"), config.to_string()).unwrap();
    std::fs::write(dir.path().join("model.safetensors"), [0; 128]).unwrap();
    dir
}

#[test]
fn context_follows_both_checkpoint_formats() {
    let dir = snapshot(40960);
    let loader = Arc::new(CountingLoader::default());
    let factory = factory_with(&loader, RELEASE_WAIT);
    let cfg = json!({"model":dir.path()}).to_string();
    let p = factory.from_config(&cfg).unwrap();
    assert_eq!(
        p.capabilities().context_window,
        std::num::NonZeroU64::new(32768)
    );
    std::fs::remove_file(dir.path().join("config.json")).unwrap();
    let second = factory.from_config(&cfg).unwrap();
    assert_eq!(
        second.capabilities().context_window,
        p.capabilities().context_window
    );
    assert_eq!(loader.loads.load(Ordering::SeqCst), 1);

    let file = dir.path().join("tiny.gguf");
    write_gguf_fixture(&file, "qwen3", "dense", 0, &[2], 8);
    let cfg = json!({"model":file}).to_string();
    let parsed = VllmCppConfig::from_json(&cfg).unwrap();
    let plan = crate::model::LoadPlan::with_budget(&parsed, &file, |_| {
        Ok(crate::context::Budget::Host(8 << 30))
    })
    .unwrap();
    assert_eq!(plan.params.tool_parser(), Some("kolibri1"));
    assert_eq!(plan.params.num_blocks(), 257);
    let p = factory.from_config(&cfg).unwrap();
    assert_eq!(
        p.capabilities().context_window,
        std::num::NonZeroU64::new(8192)
    );
    std::fs::write(file, b"unreadable metadata").unwrap();
    assert!(factory.from_config(&cfg).is_ok());
    assert_eq!(loader.loads.load(Ordering::SeqCst), 2);
}

fn write_gguf_fixture(
    path: &Path,
    architecture: &str,
    tensor: &str,
    kind: u32,
    dims: &[u64],
    payload: usize,
) {
    let mut bytes = b"GGUF".to_vec();
    bytes.extend(3_u32.to_le_bytes());
    bytes.extend(1_u64.to_le_bytes());
    bytes.extend(6_u64.to_le_bytes());
    let string = |bytes: &mut Vec<u8>, value: &str| {
        bytes.extend((value.len() as u64).to_le_bytes());
        bytes.extend(value.as_bytes());
    };
    for (key, value) in [
        ("general.architecture", architecture),
        ("tokenizer.chat_template", "<tool_call>"),
    ] {
        string(&mut bytes, key);
        bytes.extend(8_u32.to_le_bytes());
        string(&mut bytes, value);
    }
    for (key, value) in [
        ("qwen3.context_length", 8192_u32),
        ("qwen3.block_count", 2),
        ("qwen3.attention.head_count_kv", 4),
        ("qwen3.attention.key_length", 64),
    ] {
        string(&mut bytes, key);
        bytes.extend(4_u32.to_le_bytes());
        bytes.extend(value.to_le_bytes());
    }
    string(&mut bytes, tensor);
    bytes.extend(u32::try_from(dims.len()).unwrap().to_le_bytes());
    for dim in dims {
        bytes.extend(dim.to_le_bytes());
    }
    bytes.extend(kind.to_le_bytes());
    bytes.extend(0_u64.to_le_bytes()); // offset
    bytes.resize(bytes.len().next_multiple_of(32) + payload, 0);
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn gguf_cuda_quantization_preflight_refuses_before_sizing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.gguf");
    write_gguf_fixture(
        &path,
        "unknown",
        "blk.0.ffn_gate.weight",
        21,
        &[256, 1],
        110,
    );
    let mut cfg = VllmCppConfig::from_json(
        &json!({"model":path, "device":"cpu", "max_model_len":8192}).to_string(),
    )
    .unwrap();
    crate::model::LoadPlan::new(&cfg, &path).expect("the CUDA preflight must not reject CPU");
    // Force the request on this CPU-only build; an unknown architecture needs no device probe.
    cfg.device = crate::config::Device::Cuda;
    for len in [None, Some(8192)] {
        cfg.max_model_len = len;
        let error = crate::model::LoadPlan::with_budget(&cfg, &path, |_| {
            panic!("must refuse before memory sizing")
        })
        .err()
        .unwrap()
        .to_string();
        for part in [
            path.to_str().unwrap(),
            "IQ3_S",
            "device cuda",
            "another quantization",
            "safetensors",
        ] {
            assert!(error.contains(part), "{error}");
        }
    }
}

#[test]
fn unknown_gguf_cache_layout_names_both_sizing_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.gguf");
    write_gguf_fixture(&path, "qwen35", "blk.0.ffn_down.weight", 8, &[32, 1], 34);
    let cfg = VllmCppConfig::from_json(&json!({"model":path, "device":"cpu"}).to_string()).unwrap();
    let error = crate::model::LoadPlan::with_budget(&cfg, &path, |_| {
        panic!("must refuse an unknown cache layout before sizing")
    })
    .err()
    .unwrap()
    .to_string();
    assert!(error.contains("GGUF architecture"), "{error}");
    assert!(error.contains("`max_model_len = 4096`"), "{error}");
    assert!(error.contains("`kv_cache_memory_bytes`"), "{error}");
}

#[test]
fn qwen3_gguf_bad_separate_output_head_is_refused_before_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.gguf");
    for (kind, payload) in [
        (0, 2048),
        (1, 1024),
        (8, 544),
        (12, 288),
        (14, 420),
        (30, 1024),
    ] {
        write_gguf_fixture(&path, "qwen3", "output.weight", kind, &[256, 2], payload);
        for len in [None, Some(8192)] {
            let cfg = VllmCppConfig::from_json(
                &json!({"model":path, "device":"cpu", "max_model_len":len}).to_string(),
            )
            .unwrap();
            let err = crate::model::LoadPlan::with_budget(&cfg, &path, |_| {
                panic!("must refuse before memory sizing")
            })
            .err()
            .expect("bad Qwen3 head must be refused");
            let expected = format!(
                "Invalid Request: vllm_cpp: GGUF {} has a separate Qwen3 `output.weight` in [N, K] layout on cpu; native expects [K, N]. Use the safetensors checkpoint instead",
                path.display()
            );
            assert_eq!(err.to_string(), expected);
        }
    }
    let cfg = VllmCppConfig::from_json(
        &json!({"model":path, "device":"cpu", "max_model_len":8192}).to_string(),
    )
    .unwrap();
    for (arch, tensor) in [("qwen3", "token_embd.weight"), ("qwen35", "output.weight")] {
        write_gguf_fixture(&path, arch, tensor, 12, &[256, 2], 288);
        crate::model::LoadPlan::new(&cfg, &path).expect("must not reject other heads");
    }
}

#[test]
fn unknown_device_memory_uses_a_small_window_if_weights_fit_host_ram() {
    use crate::{context::Budget, model::LoadPlan};

    capture_logs();
    let host = 128 + (1 << 30);
    for (trained, chosen) in [(40960, 8192), (4096, 4096)] {
        let dir = snapshot(trained);
        let cfg =
            VllmCppConfig::from_json(&json!({"model":dir.path(), "device":"cpu"}).to_string())
                .unwrap();
        let plan = LoadPlan::with_budget(&cfg, dir.path(), |_| {
            Ok(Budget::UnknownDevice { ram: host })
        })
        .unwrap();
        let line = crate::model::load_summary(dir.path(), &cfg, &plan);
        assert!(line.contains(&format!("max_model_len {chosen} (free device memory is unknown; set `max_model_len` to raise it)")), "{line}");
        assert!(logged(
            "WARN",
            &format!(
                "free device memory is unknown; using {chosen} context tokens; set `max_model_len` to raise it"
            )
        ));
        let error = LoadPlan::with_budget(&cfg, dir.path(), |_| {
            Ok(Budget::UnknownDevice { ram: host - 1 })
        })
        .err()
        .unwrap()
        .to_string();
        assert!(
            error.contains("below weight staging and reserve"),
            "{error}"
        );
        let mut cfg = cfg;
        cfg.num_blocks = Some(2);
        let error = LoadPlan::with_budget(&cfg, dir.path(), |_| {
            Ok(Budget::UnknownDevice { ram: host })
        })
        .err()
        .unwrap()
        .to_string();
        assert!(error.contains(&format!("the configured KV pool cannot hold {chosen} context tokens with free device memory unknown")), "{error}");
    }
    let dir = tempfile::tempdir().unwrap();
    let cfg =
        VllmCppConfig::from_json(&json!({"model":dir.path(), "device":"cpu"}).to_string()).unwrap();
    let error = LoadPlan::with_budget(&cfg, dir.path(), |_| {
        panic!("unknown model shape must still refuse")
    })
    .err()
    .unwrap()
    .to_string();
    assert!(error.contains("`max_model_len = 4096`"), "{error}");
}

#[test]
fn load_reports_context_origin_and_device_evidence() {
    let dir = snapshot(40960);
    let cfg =
        VllmCppConfig::from_json(&json!({"model":dir.path(), "device":"cpu"}).to_string()).unwrap();
    let plan = crate::model::LoadPlan::with_budget(&cfg, dir.path(), |device| {
        assert_eq!(device, "cpu");
        Ok(crate::context::Budget::Host(8 << 30))
    })
    .unwrap();
    let line = crate::model::load_summary(dir.path(), &cfg, &plan);
    for key in [
        "device cpu (requested; built with cpu",
        "predicted cpu",
        "max_model_len 32768 (capped)",
        "1025 blocks (derived)",
    ] {
        assert!(line.contains(key), "{line}");
    }
}

#[test]
fn default_context_exceeds_memory() {
    let dir = snapshot(40960);
    let loader = Arc::new(CountingLoader::default());
    let factory = factory_with(&loader, RELEASE_WAIT);
    for pool in [
        json!({"num_blocks":256}),
        json!({"kv_cache_memory_bytes":1}),
        json!({"num_blocks":i32::MAX}),
    ] {
        let mut cfg = pool;
        cfg["model"] = json!(dir.path());
        let err = factory
            .from_config(&cfg.to_string())
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("max_model_len = 4096"), "{err}");
    }
    assert_eq!(loader.loads.load(Ordering::SeqCst), 0);
}

#[test]
fn memory_reduces_the_reported_window() {
    capture_logs();
    for (trained, blocks, expected) in [
        (40960, 513, 16384),
        (40960, 512, 8192),
        (9500, 400, 9500),
        (1024, 33, 1024),
    ] {
        let dir = snapshot(trained);
        let loader = Arc::new(CountingLoader::default());
        let factory = factory_with(&loader, RELEASE_WAIT);
        let cfg = json!({"model":dir.path(),"num_blocks":blocks});
        let p = factory.from_config(&cfg.to_string()).unwrap();
        assert_eq!(
            p.capabilities().context_window,
            std::num::NonZeroU64::new(expected)
        );
        assert_eq!(loader.loads.load(Ordering::SeqCst), 1);
    }
    assert!(logged("INFO", "memory-limited"));
}

#[test]
fn idle_engine_drops_before_preflight() {
    for fail in [false, true] {
        let loader = Arc::new(CountingLoader::default());
        let factory = factory_with(&loader, RELEASE_WAIT);
        let (tx, rx) = mpsc::channel();
        let mut driver = ScriptedDriver::new(vec![]);
        driver.dropped = Some(tx);
        loader.drivers.lock().unwrap().push_back(driver);
        let cfg = base(&json!({})).to_string();
        drop(factory.from_config(&cfg).unwrap());
        drop(factory.from_config(&cfg).unwrap());
        assert_eq!(loader.loads.load(Ordering::SeqCst), 1);
        *loader.before_replacement.lock().unwrap() = Some((rx, fail));
        let dir = tempfile::tempdir().unwrap();
        let next = base(&json!({"model":dir.path()})).to_string();
        assert_eq!(factory.from_config(&next).is_err(), fail);
        assert_eq!(loader.loads.load(Ordering::SeqCst), 2);
        assert_eq!(factory.cache.lock().unwrap().is_none(), fail);
    }
}

#[tokio::test]
async fn replaced_engine_serves_its_generation() {
    let loader = Arc::new(CountingLoader::default());
    let factory = factory_with(&loader, RELEASE_WAIT);
    let (release, wait) = mpsc::channel();
    let (dropped, freed) = mpsc::channel();
    let mut driver = ScriptedDriver::new(vec![vec![
        Step::Event(native::content("first"), false),
        Step::Wait(wait),
        Step::Event(native::finish("stop"), false),
        Step::Event(String::new(), true),
    ]]);
    driver.dropped = Some(dropped);
    loader.drivers.lock().unwrap().push_back(driver);
    let p = factory.from_config(&base(&json!({})).to_string()).unwrap();
    let messages = hello();
    let mut stream = p.chat_stream(&ChatCall::new(&messages)).await.unwrap();
    stream.next().await.unwrap().unwrap();
    drop(p);
    let _next = factory
        .from_config(&base(&json!({"model":"owner/next"})).to_string())
        .unwrap();
    assert!(matches!(freed.try_recv(), Err(mpsc::TryRecvError::Empty)));
    release.send(()).unwrap();
    assert_eq!(texts(stream.collect().await).last(), Some(&Ok(done_stop())));
    freed.recv_timeout(Duration::from_secs(2)).unwrap();
}

#[tokio::test]
async fn replaced_engine_serves_its_providers() {
    capture_logs();
    let loader = Arc::new(CountingLoader::default());
    let mut a = ScriptedDriver::new(vec![reply("from A")]);
    a.name = "A";
    let mut b = ScriptedDriver::new(vec![]);
    b.name = "B";
    let requests = Arc::clone(&a.requests);
    loader.drivers.lock().unwrap().extend([a, b]);
    let factory = factory_with(&loader, RELEASE_WAIT);
    let first = factory
        .from_config(&json!({"model": "owner/a", "max_model_len": 2048}).to_string())
        .unwrap();
    let _second = factory
        .from_config(&json!({"model": "owner/b", "max_model_len": 2048}).to_string())
        .unwrap();
    assert!(
        logged("WARN", "owner/a"),
        "no warning about the replaced engine"
    );
    let messages = hello();
    let stream = first.chat_stream(&ChatCall::new(&messages)).await.unwrap();
    let out = texts(stream.collect().await);
    assert_eq!(out[0], Ok(json!({"text": "from A"})));
    assert!(requests.lock().unwrap()[0].starts_with("A:"));
}

// --- release ----------------------------------------------------------------

#[tokio::test]
async fn factory_release_stops_running_generations() {
    let loader = Arc::new(CountingLoader::default());
    loader
        .drivers
        .lock()
        .unwrap()
        .push_back(ScriptedDriver::new(vec![vec![
            Step::Event(native::content("partial"), false),
            Step::KeepAliveUntilStop,
        ]]));
    let factory = factory_with(&loader, RELEASE_WAIT);
    let provider = factory.from_config(&base(&json!({})).to_string()).unwrap();
    let messages = hello();
    let mut stream = provider
        .chat_stream(&ChatCall::new(&messages))
        .await
        .unwrap();
    assert!(stream.next().await.is_some_and(|c| c.is_ok()));
    drop(factory); // returns after the generation ended
    let rest = texts(stream.collect().await);
    assert_eq!(rest.len(), 1, "{rest:?}");
    assert!(
        rest[0]
            .as_ref()
            .is_err_and(|e| e.contains("factory was released")),
        "{rest:?}"
    );
}

#[tokio::test]
async fn factory_release_does_not_wait_forever() {
    capture_logs();
    let (reached_tx, reached_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let loader = Arc::new(CountingLoader::default());
    loader
        .drivers
        .lock()
        .unwrap()
        .push_back(ScriptedDriver::new(vec![vec![
            Step::Signal(reached_tx),
            Step::Wait(go_rx),
            Step::KeepAliveUntilStop,
        ]]));
    let factory = factory_with(&loader, Duration::from_millis(50));
    let provider = factory.from_config(&base(&json!({})).to_string()).unwrap();
    let messages = hello();
    let stream = provider
        .chat_stream(&ChatCall::new(&messages))
        .await
        .unwrap();
    reached_rx.recv().unwrap();
    drop(factory); // returns although the driver produces no event
    assert!(logged("WARN", "still running"));
    go_tx.send(()).unwrap();
    let rest = texts(stream.collect().await);
    assert!(
        rest[0]
            .as_ref()
            .is_err_and(|e| e.contains("factory was released")),
        "{rest:?}"
    );
}

#[tokio::test]
async fn release_waits_for_the_engine_to_be_freed() {
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let loader = Arc::new(CountingLoader::default());
    let mut a = ScriptedDriver::new(vec![vec![
        Step::Event(native::content("partial"), false),
        Step::KeepAliveUntilStop,
    ]]);
    a.dropped = Some(dropped_tx);
    loader.drivers.lock().unwrap().push_back(a);
    let factory = factory_with(&loader, RELEASE_WAIT);
    let provider = factory
        .from_config(&json!({"model": "owner/a", "max_model_len": 2048}).to_string())
        .unwrap();
    let other = factory
        .from_config(&json!({"model": "owner/b", "max_model_len": 2048}).to_string())
        .unwrap();
    let messages = hello();
    let mut stream = provider
        .chat_stream(&ChatCall::new(&messages))
        .await
        .unwrap();
    assert!(stream.next().await.is_some());
    drop(provider); // the generation thread now holds the only reference to engine A
    drop(other);
    assert!(dropped_rx.try_recv().is_err());
    drop(factory);
    assert!(
        dropped_rx.try_recv().is_ok(),
        "engine A was not freed before the release returned"
    );
}

#[tokio::test]
async fn provider_chats_after_its_factory_was_released() {
    let loader = Arc::new(CountingLoader::default());
    loader
        .drivers
        .lock()
        .unwrap()
        .push_back(ScriptedDriver::new(vec![reply("after")]));
    let factory = factory_with(&loader, RELEASE_WAIT);
    let provider = factory.from_config(&base(&json!({})).to_string()).unwrap();
    drop(factory);
    let messages = hello();
    let stream = provider
        .chat_stream(&ChatCall::new(&messages))
        .await
        .unwrap();
    let out = texts(stream.collect().await);
    assert_eq!(out.last(), Some(&Ok(done_stop())));
}

// --- documentation ----------------------------------------------------------

const DOCS: &str = include_str!("../../../../docs/docs/core/available-providers.md");

/// The `vllm_cpp` section of the providers page.
fn docs_section() -> &'static str {
    let start = DOCS.find("\n### vllm_cpp\n").expect("a vllm_cpp section");
    let rest = &DOCS[start..];
    let end = rest.find("\n---\n").unwrap_or(rest.len());
    &rest[..end]
}

#[test]
fn documented_vllm_cpp_options_are_in_the_option_table() {
    let schema: Value = serde_json::from_str(&create_factory().config_schema()).unwrap();
    let section = docs_section();
    for key in schema["properties"].as_object().unwrap().keys() {
        assert!(
            section.contains(&format!("| `{key}` |")),
            "`{key}` is missing from the option table"
        );
    }
}

#[test]
fn documented_vllm_cpp_example_parses() {
    let section = docs_section();
    let example = &section[section.find("**Example:**").expect("an example")..];
    let start = example.find("```toml\n").expect("a TOML block") + "```toml\n".len();
    let body = &example[start..start + example[start..].find("```").unwrap()];
    let parsed: toml::Value = toml::from_str(body).expect("the example is TOML");
    let provider = &parsed["providers"][0];
    assert_eq!(provider["name"].as_str(), Some("vllm_cpp"));
    assert_eq!(provider["config"].as_table().unwrap().len(), 1);
    let config = serde_json::to_string(&provider["config"]).unwrap();
    let config = VllmCppConfig::from_json(&config).expect("the example configuration is valid");
    assert!(config.max_model_len.is_none() && config.tool_parser.is_none());
}

#[test]
fn documented_vllm_cpp_environment_variables_are_named() {
    let section = docs_section();
    for variable in [
        "VT_SERVER_MAX_NEW_TOKENS",
        "VT_SERVER_SSE_PING_S",
        "VLLM_CPP_CPU_THREADS",
    ] {
        assert!(section.contains(variable), "{variable} is not documented");
    }
}
