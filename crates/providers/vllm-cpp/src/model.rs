//! Model resolution, the load plan, the shared engine and its identity (design D5, D6, D12, D13).

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use querymt::error::LLMError;
use tokio::sync::Semaphore;
use vllm_cpp::{ModelParams, NativeSettingsError, Toggle};

use crate::config::{Device, VllmCppConfig, compiled_backends, invalid};
use crate::context::{Budget, Estimate, cannot_fit, read_json};
use crate::error::load_error;
use crate::generation::{ChatDriver, GenerationTracker, Spawn};

pub(crate) fn init_settings(threads: Option<NonZeroU32>) -> Result<(), LLMError> {
    match vllm_cpp::init_native_settings(threads) {
        Ok(()) => Ok(()),
        Err(NativeSettingsError::Conflict { active }) => {
            log::warn!(
                "vllm_cpp: requested `n_threads` {threads:?}, keeping active count {active}"
            );
            Ok(())
        }
        Err(NativeSettingsError::AlreadyRead) if threads.is_some() => {
            log::warn!(
                "vllm_cpp: requested `n_threads` {threads:?} after a native CPU pool read its setting; keeping its current count (not exposed by native)"
            );
            Ok(())
        }
        Err(err) => Err(LLMError::ProviderError(format!(
            "vllm_cpp: native settings: {err}"
        ))),
    }
}
const OUTPUT_CAP_VARIABLE: &str = "VT_SERVER_MAX_NEW_TOKENS";

/// The KV block size of the native defaults (32 tokens at this pin).
pub(crate) fn native_block_size() -> u32 {
    static BLOCK_SIZE: OnceLock<u32> = OnceLock::new();
    *BLOCK_SIZE.get_or_init(|| {
        u32::try_from(ModelParams::default().block_size())
            .ok()
            .filter(|size| *size > 0)
            .unwrap_or(32)
    })
}

/// `max_num_seqs * ceil(max_model_len / block_size) + 1` (the added block is the
/// null block), or `None` when it does not fit native's 32-bit field.
pub(crate) fn derived_num_blocks(
    max_model_len: u32,
    max_num_seqs: u32,
    block_size: u32,
) -> Option<i32> {
    let per_sequence = u64::from(max_model_len).div_ceil(u64::from(block_size.max(1)));
    let blocks = per_sequence * u64::from(max_num_seqs) + 1;
    i32::try_from(blocks).ok()
}

/// The model reference of an engine, built without the network.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ModelKey {
    /// The canonical path of a local model.
    Local(PathBuf),
    /// A repository with its options as written.
    Hub {
        repo: String,
        file: Option<String>,
        revision: Option<String>,
        cache_dir: Option<PathBuf>,
    },
}

/// Engine identity: the model reference, the device and the load options.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct EngineKey {
    model: ModelKey,
    device: Device,
    max_model_len: Option<u32>,
    max_num_seqs: u32,
    num_blocks: Option<u32>,
    kv_cache_memory_bytes: Option<u64>,
    prefix_caching: Option<bool>,
    tool_parser: Option<String>,
    reasoning_parser: Option<String>,
}

fn is_repository(model: &str) -> bool {
    let mut parts = model.split('/');
    let valid = |part: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    matches!((parts.next(), parts.next(), parts.next()), (Some(owner), Some(name), None) if valid(owner) && valid(name))
}

impl EngineKey {
    /// Build the identity of a validated configuration. Rejects Hugging Face keys
    /// with a local path and a model that is neither a path nor a repository.
    pub(crate) fn new(cfg: &VllmCppConfig) -> Result<Self, LLMError> {
        let path = Path::new(&cfg.model);
        let model = if path.exists() {
            for (key, set) in [
                ("hf_file", cfg.hf_file.is_some()),
                ("revision", cfg.revision.is_some()),
                ("hf_cache_dir", cfg.hf_cache_dir.is_some()),
            ] {
                if set {
                    return Err(invalid(format_args!(
                        "`{key}` applies to a Hugging Face repository, but `model` is the local path {}",
                        path.display()
                    )));
                }
            }
            let canonical = path.canonicalize().map_err(|err| {
                invalid(format_args!(
                    "`model` path {} cannot be read: {err}",
                    path.display()
                ))
            })?;
            ModelKey::Local(canonical)
        } else {
            let bad_model = || {
                invalid(format_args!(
                    "`model` = {:?} must be an existing path or a Hugging Face reference `owner/repo`, `hf:owner/repo`, or `hf:owner/repo:file.gguf`",
                    cfg.model
                ))
            };
            let (repo, inline_file) = match cfg.model.strip_prefix("hf:") {
                Some(reference) => match reference.trim_end().split_once(':') {
                    Some((repo, file))
                        if !file.contains(':')
                            && Path::new(file)
                                .extension()
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf")) =>
                    {
                        (repo, Some(file))
                    }
                    Some(_) => return Err(bad_model()),
                    None => (reference, None),
                },
                None => (cfg.model.as_str(), None),
            };
            if !is_repository(repo) {
                return Err(bad_model());
            }
            if let (Some(inline), Some(explicit)) = (inline_file, cfg.hf_file.as_deref())
                && inline != explicit
            {
                return Err(invalid(format_args!(
                    "the GGUF filename in `model` ({inline:?}) conflicts with `hf_file` ({explicit:?})"
                )));
            }
            ModelKey::Hub {
                repo: repo.to_owned(),
                file: inline_file.or(cfg.hf_file.as_deref()).map(str::to_owned),
                revision: cfg.revision.clone(),
                cache_dir: cfg.hf_cache_dir.clone(),
            }
        };
        Ok(Self {
            model,
            device: cfg.device,
            max_model_len: cfg.max_model_len,
            max_num_seqs: cfg.max_num_seqs,
            num_blocks: cfg.num_blocks,
            kv_cache_memory_bytes: cfg.kv_cache_memory_bytes,
            prefix_caching: cfg.prefix_caching,
            tool_parser: cfg.tool_parser.clone(),
            reasoning_parser: cfg.reasoning_parser.clone(),
        })
    }

    pub(crate) const fn model(&self) -> &ModelKey {
        &self.model
    }
}

/// Resolve the model of a configuration to the path handed to the engine.
/// A local path is returned as written (native tells GGUF from a directory by
/// the extension); a repository goes through the Hugging Face cache.
pub(crate) fn resolve(cfg: &VllmCppConfig) -> Result<PathBuf, LLMError> {
    match EngineKey::new(cfg)?.model {
        ModelKey::Local(_) => Ok(PathBuf::from(&cfg.model)),
        ModelKey::Hub {
            repo,
            file,
            revision,
            cache_dir,
        } => {
            use vllm_cpp::HuggingFaceModel;

            let revision = revision.as_deref().unwrap_or("main");
            let mut model = match file {
                Some(file) => HuggingFaceModel::gguf(&repo, file),
                None => HuggingFaceModel::safetensors(&repo),
            }
            .revision(revision)
            .offline(cfg.offline);
            if let Some(cache_dir) = cache_dir {
                model = model.cache_dir(cache_dir);
            }
            let (path, fallback) = model
                .resolve_with_cache_fallback()
                .map_err(|error| load_error(&vllm_cpp::Error::HuggingFace(error), cfg.offline))?;
            if let Some(error) = fallback {
                log::warn!(
                    "vllm_cpp: Hugging Face Hub is unreachable; using the complete cached revision {repo}@{revision}: {error}"
                );
            }
            Ok(path)
        }
    }
}

/// How the KV block pool was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pool {
    Derived(i32),
    Blocks(i32),
    MemoryBytes(i64),
}

/// The native load parameters of a configuration.
pub(crate) struct LoadPlan {
    pub(crate) params: ModelParams,
    pub(crate) pool: Pool,
    pub(crate) max_model_len: u32,
    origin: &'static str,
    predicted: Option<String>,
}

fn native_int(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

impl LoadPlan {
    pub(crate) fn new(cfg: &VllmCppConfig, path: &Path) -> Result<Self, LLMError> {
        Self::with_budget(cfg, path, device_budget)
    }

    pub(crate) fn with_budget(
        cfg: &VllmCppConfig,
        path: &Path,
        budget: impl FnOnce(&str) -> Result<Budget, LLMError>,
    ) -> Result<Self, LLMError> {
        let params_error =
            |err: vllm_cpp::Error| LLMError::ProviderError(format!("vllm_cpp: {err}"));
        let gguf = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"));
        let metadata = if gguf {
            match vllm_cpp::read_gguf_text_metadata(path) {
                Ok(metadata) => Some(metadata),
                Err(err) if cfg.max_model_len.is_none() => return Err(cannot_fit(err)),
                Err(_) => None, // Keep native's own load diagnostic for an explicitly sized model.
            }
        } else {
            None
        };
        let snapshot = (!gguf).then(|| read_json(&path.join("config.json")));
        let snapshot_arch = snapshot
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(snapshot_architecture);
        let architecture = if gguf {
            metadata
                .as_ref()
                .and_then(|m| m.registered_architecture.as_deref())
        } else {
            snapshot_arch
        };
        let predicted = predict_device(cfg.device, architecture)?;
        let device = predicted
            .as_deref()
            .or((cfg.device == Device::Cuda).then_some("cuda"));
        if let Some(kind) =
            device.and_then(|device| metadata.as_ref()?.unsupported_quantization(device))
        {
            return Err(invalid(format_args!(
                "GGUF {} contains {kind} weights without a kernel on device cuda; use another quantization or a safetensors checkpoint",
                path.display()
            )));
        }
        if let (Some(metadata), Some(device)) = (metadata.as_ref(), predicted.as_deref())
            && metadata.qwen3_has_nk_output_head(device)
        {
            return Err(invalid(format_args!(
                "GGUF {} has a separate Qwen3 `output.weight` in [N, K] layout on {device}; native expects [K, N]. Use the safetensors checkpoint instead",
                path.display()
            )));
        }
        let (max_model_len, origin) = if let Some(len) = cfg.max_model_len {
            (len, "explicit")
        } else {
            let device = predicted.as_deref().ok_or_else(|| {
                cannot_fit("native device could not be identified for this architecture")
            })?;
            let estimate = if let Some(metadata) = metadata.as_ref() {
                Estimate::gguf(metadata, device)?
            } else {
                Estimate::snapshot(path, &snapshot.expect("snapshot format")?)?
            };
            estimate.fit(cfg, budget(device)?)?
        };
        let mut params = ModelParams::default()
            .with_model_path(path)
            .map_err(params_error)?
            .with_device(cfg.device.native())
            .with_max_model_len(native_int(max_model_len))
            .with_max_num_seqs(native_int(cfg.max_num_seqs));
        let pool = match (cfg.num_blocks, cfg.kv_cache_memory_bytes) {
            (Some(blocks), _) => Pool::Blocks(native_int(blocks)),
            (None, Some(bytes)) => Pool::MemoryBytes(i64::try_from(bytes).unwrap_or(i64::MAX)),
            (None, None) => Pool::Derived(
                derived_num_blocks(max_model_len, cfg.max_num_seqs, native_block_size())
                    .ok_or_else(|| {
                        invalid("`max_model_len` needs more KV blocks than native can address")
                    })?,
            ),
        };
        params = match pool {
            Pool::Derived(blocks) | Pool::Blocks(blocks) => params.with_num_blocks(blocks),
            Pool::MemoryBytes(bytes) => params.with_kv_cache_memory_bytes(bytes),
        };
        if let Some(on) = cfg.prefix_caching {
            params = params.with_prefix_caching(if on { Toggle::On } else { Toggle::Off });
        }
        if let Some(parser) = &cfg.tool_parser {
            if matches!(parser.as_str(), "hermes" | "qwen3") {
                log::info!("vllm_cpp: explicit tool parser {parser} may repeat automatic calls");
            }
            params = params.with_tool_parser(parser).map_err(params_error)?;
        } else {
            let template = if path.is_file() && path.extension().is_some_and(|ext| ext == "gguf") {
                metadata.and_then(|m| m.chat_template)
            } else {
                snapshot_template(path)
            };
            if let Some(template) = &template
                && template.contains("<tool_call>")
                && vllm_cpp::detect_tool_parser(template).map_err(params_error)? == "hermes"
            {
                params = params.with_tool_parser("kolibri1").map_err(params_error)?;
            }
        }
        if let Some(parser) = &cfg.reasoning_parser {
            params = params.with_reasoning_parser(parser).map_err(params_error)?;
        }
        Ok(Self {
            params,
            pool,
            max_model_len,
            origin,
            predicted,
        })
    }
}

fn snapshot_architecture(config: &serde_json::Value) -> Option<&str> {
    config["architectures"].as_array()?.first()?.as_str()
}

fn snapshot_template(path: &Path) -> Option<String> {
    // Like native, prefer the root config even if its contents are invalid.
    let path = if path.join("tokenizer_config.json").exists() {
        path.to_owned()
    } else {
        path.join("tokenizer")
    };
    let doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path.join("tokenizer_config.json")).ok()?).ok()?;
    match &doc["chat_template"] {
        serde_json::Value::String(template) => Some(template.clone()),
        serde_json::Value::Array(entries) => entries
            .iter()
            .find(|entry| entry["name"] == "default")
            .or_else(|| entries.first())?["template"]
            .as_str()
            .map(str::to_owned),
        serde_json::Value::Null => std::fs::read_to_string(path.join("chat_template.jinja"))
            .ok()
            .filter(|template| !template.is_empty()),
        _ => None,
    }
}

fn cuda_context_warning(device: Option<&str>, cutlass: bool) -> Option<&'static str> {
    (device == Some("cuda") && !cutlass).then_some(
        "vllm_cpp: CUDA without CUTLASS: long contexts will be slow; rebuild with `cuda-cutlass`",
    )
}

fn predict_device(
    requested: Device,
    architecture: Option<&str>,
) -> Result<Option<String>, LLMError> {
    if requested == Device::Cpu || (requested == Device::Auto && compiled_backends().len() == 1) {
        return Ok(Some("cpu".into()));
    }
    let Some(architecture) = architecture else {
        return Ok(None);
    };
    let device =
        vllm_cpp::resolve_model_device(architecture, requested.native()).map_err(|err| {
            invalid(format_args!(
                "native device prediction for {architecture}: {err}"
            ))
        })?;
    if requested == Device::Auto && device == "cpu" {
        log::warn!(
            "vllm_cpp: auto predicts CPU for {architecture} with compiled backends {}; prediction is not observed execution",
            compiled_backends().join(", ")
        );
    }
    Ok(Some(device))
}

fn device_budget(device: &str) -> Result<Budget, LLMError> {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    let ram = system.available_memory();
    if ram == 0 {
        return Err(cannot_fit("available RAM is unknown"));
    }
    match device {
        "cpu" => Ok(Budget::Host(ram)),
        "metal" if cfg!(all(target_os = "macos", target_arch = "aarch64")) => {
            Ok(Budget::Shared { ram, free: None })
        }
        _ => {
            let info = match vllm_cpp::device_memory_info(device) {
                Ok(Some(info)) => info,
                Ok(None) => return Ok(Budget::UnknownDevice { ram }),
                Err(err) => {
                    log::debug!("vllm_cpp: could not read {device} free memory: {err}");
                    return Ok(Budget::UnknownDevice { ram });
                }
            };
            if info.integrated {
                Ok(Budget::Shared {
                    ram,
                    free: Some(info.free_bytes),
                })
            } else {
                Ok(Budget::Discrete {
                    ram,
                    free: info.free_bytes,
                })
            }
        }
    }
}

/// The info line of an engine load.
pub(crate) fn load_summary(path: &Path, cfg: &VllmCppConfig, plan: &LoadPlan) -> String {
    let pool = match plan.pool {
        Pool::Derived(blocks) => format!("{blocks} blocks (derived)"),
        Pool::Blocks(blocks) => format!("{blocks} blocks (num_blocks)"),
        Pool::MemoryBytes(bytes) => {
            format!("sized by native from {bytes} bytes (kv_cache_memory_bytes)")
        }
    };
    let parser = plan.params.tool_parser().map_or_else(
        || "native auto".into(),
        |name| {
            let source = if cfg.tool_parser.is_some() {
                "set"
            } else {
                "chosen"
            };
            format!("{name} ({source})")
        },
    );
    format!(
        "vllm_cpp engine: model {}, device {} (requested; built with {}; predicted {}), native {} ABI {}, max_model_len {} ({}), max_num_seqs {}, KV pool {}, tool parser {parser}",
        path.display(),
        cfg.device.as_str(),
        compiled_backends().join(", "),
        plan.predicted.as_deref().unwrap_or("unknown"),
        vllm_cpp::version().unwrap_or_else(|_| "unknown".to_owned()),
        vllm_cpp::abi_version(),
        plan.max_model_len,
        plan.origin,
        cfg.max_num_seqs,
        pool,
    )
}

/// The native output cap for a value of `VT_SERVER_MAX_NEW_TOKENS`, parsed like
/// native (`atoi`); embedded defaults disable the cap.
pub(crate) fn native_output_cap(value: Option<&str>) -> Option<u32> {
    let trimmed = value?.trim_start();
    let (negative, digits) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let digits: String = digits.chars().take_while(char::is_ascii_digit).collect();
    if negative || digits.is_empty() {
        return None;
    }
    let cap = digits.parse::<u64>().unwrap_or(u64::MAX);
    (cap > 0).then(|| u32::try_from(cap).unwrap_or(u32::MAX))
}

/// The load warning about an active native output cap.
pub(crate) fn output_cap_warning(value: Option<&str>) -> Option<String> {
    native_output_cap(value).map(|cap| {
        format!(
            "the native engine caps every reply at {cap} new tokens ({OUTPUT_CAP_VARIABLE}); a larger max_tokens is lowered without notice. Set {OUTPUT_CAP_VARIABLE}=0 in the host's environment to remove the cap"
        )
    })
}

/// An engine shared by the factory's cache, its providers and its running generations.
pub(crate) struct SharedEngine {
    pub(crate) driver: Box<dyn ChatDriver>,
    pub(crate) slots: Arc<Semaphore>,
    pub(crate) max_model_len: u32,
    pub(crate) tracker: Arc<GenerationTracker>,
    pub(crate) spawner: Arc<dyn Spawn>,
}

impl SharedEngine {
    pub(crate) fn new(
        driver: Box<dyn ChatDriver>,
        max_num_seqs: u32,
        max_model_len: u32,
        tracker: Arc<GenerationTracker>,
        spawner: Arc<dyn Spawn>,
    ) -> Self {
        Self {
            driver,
            slots: Arc::new(Semaphore::new(max_num_seqs as usize)),
            max_model_len,
            tracker,
            spawner,
        }
    }
}

impl Drop for SharedEngine {
    fn drop(&mut self) {
        log::info!("vllm_cpp engine freed");
    }
}

/// The resolve and load steps of the factory. Injected so tests can count them.
pub(crate) trait EngineLoader: Send + Sync + 'static {
    fn resolve(&self, cfg: &VllmCppConfig) -> Result<PathBuf, LLMError>;
    fn load(
        &self,
        cfg: &VllmCppConfig,
        path: &Path,
    ) -> Result<(Box<dyn ChatDriver>, u32), LLMError>;
}

/// Resolution through the Hugging Face cache and a native engine load.
pub(crate) struct NativeLoader;

impl EngineLoader for NativeLoader {
    fn resolve(&self, cfg: &VllmCppConfig) -> Result<PathBuf, LLMError> {
        resolve(cfg)
    }

    fn load(
        &self,
        cfg: &VllmCppConfig,
        path: &Path,
    ) -> Result<(Box<dyn ChatDriver>, u32), LLMError> {
        let plan = LoadPlan::new(cfg, path)?;
        let started = Instant::now();
        let engine = vllm_cpp::Engine::load_with_params(&plan.params)
            .map_err(|err| load_error(&err, cfg.offline))?;
        log::info!(
            "{} loaded in {:.1}s",
            load_summary(path, cfg, &plan),
            started.elapsed().as_secs_f64()
        );
        let device = if cfg.device == Device::Cuda {
            Some("cuda")
        } else {
            plan.predicted.as_deref()
        };
        if let Some(warning) = cuda_context_warning(device, cfg!(feature = "cuda-cutlass")) {
            log::warn!("{warning}");
        }
        if let Some(warning) =
            output_cap_warning(std::env::var(OUTPUT_CAP_VARIABLE).ok().as_deref())
        {
            log::warn!("{warning}");
        }
        Ok((Box::new(engine), plan.max_model_len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn config(value: &Value) -> VllmCppConfig {
        VllmCppConfig::from_json(&value.to_string()).expect("valid config")
    }

    fn params(value: &Value) -> LoadPlan {
        LoadPlan::new(&config(value), Path::new("/models/m")).expect("plan")
    }

    #[test]
    fn local_model_path_is_used_as_given() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("model");
        std::fs::create_dir(&model).unwrap();
        let cfg = config(&json!({"model": model, "max_model_len": 2048}));
        assert_eq!(resolve(&cfg).unwrap(), model);
    }

    #[test]
    fn hub_options_with_a_local_path_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&json!({"model": dir.path(), "max_model_len": 2048, "revision": "main"}));
        let err = resolve(&cfg).unwrap_err();
        assert!(err.to_string().contains("`revision`"), "{err}");
    }

    #[test]
    fn model_that_is_neither_a_path_nor_a_repository_is_rejected() {
        let cfg = config(
            &json!({"model": "missing-model.gguf", "max_model_len": 2048, "offline": false}),
        );
        let err = resolve(&cfg).unwrap_err();
        assert!(
            matches!(&err, LLMError::InvalidRequest(m) if m.contains("`model`")),
            "{err}"
        );
    }

    #[test]
    fn prefixed_hub_references_share_the_same_engine_key() {
        let key = |value| EngineKey::new(&config(&value)).unwrap();
        assert_eq!(
            key(json!({"model": "hf:owner/repo"})),
            key(json!({"model": "owner/repo"}))
        );
        let explicit = key(json!({"model":"owner/repo", "hf_file":"sub/model.gguf"}));
        for cfg in [
            json!({"model":"hf:owner/repo:sub/model.gguf"}),
            json!({"model":"hf:owner/repo:sub/model.gguf", "hf_file":"sub/model.gguf"}),
            json!({"model":"hf:owner/repo", "hf_file":"sub/model.gguf"}),
        ] {
            assert_eq!(key(cfg), explicit);
        }
        let err = resolve(&config(
            &json!({"model":"hf:owner/repo:model.gguf", "hf_file":"other.gguf"}),
        ))
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Invalid Request: vllm_cpp: the GGUF filename in `model` (\"model.gguf\") conflicts with `hf_file` (\"other.gguf\")"
        );
    }

    #[test]
    fn malformed_prefixed_hub_references_name_model() {
        for model in [
            "hf:owner",
            "hf:owner/repo:",
            "hf:owner/repo:model.safetensors",
            "hf:owner/repo:malformed:path.gguf",
        ] {
            let err = resolve(&config(&json!({"model":model}))).unwrap_err();
            assert!(
                matches!(err, LLMError::InvalidRequest(ref message) if message.contains("`model`")),
                "{err}"
            );
        }
    }

    #[test]
    fn offline_cache_miss_names_the_offline_key() {
        let cache = tempfile::tempdir().unwrap();
        let cfg = config(&json!({
            "model": "owner/not-cached", "max_model_len": 2048,
            "offline": true, "hf_cache_dir": cache.path(),
        }));
        let err = resolve(&cfg).unwrap_err();
        assert!(
            matches!(&err, LLMError::InvalidRequest(m) if m.contains("`offline`")),
            "{err}"
        );
    }

    #[test]
    fn concurrency_defaults_to_one() {
        assert_eq!(
            params(&json!({"model": "o/r", "max_model_len": 2048}))
                .params
                .max_num_seqs(),
            1
        );
    }

    #[test]
    fn pool_is_derived_from_context_size_and_concurrency() {
        let first = params(&json!({"model": "o/r", "max_model_len": 8192}));
        assert_eq!(first.params.num_blocks(), 257);
        assert_eq!(first.pool, Pool::Derived(257));
        let second = params(&json!({"model": "o/r", "max_model_len": 2048, "max_num_seqs": 2}));
        assert_eq!(second.params.num_blocks(), 129);
    }

    #[test]
    fn explicit_pool_size_is_passed_unchanged() {
        let blocks = params(&json!({"model": "o/r", "max_model_len": 8192, "num_blocks": 1024}));
        assert_eq!(blocks.params.num_blocks(), 1024);
        let memory = params(
            &json!({"model": "o/r", "max_model_len": 8192, "kv_cache_memory_bytes": 1_073_741_824u64}),
        );
        assert_eq!(memory.params.kv_cache_memory_bytes(), 1_073_741_824);
        assert_eq!(
            memory.params.num_blocks(),
            ModelParams::default().num_blocks()
        );
    }

    #[test]
    fn load_options_reach_the_native_engine() {
        let plan = params(&json!({
            "model": "o/r", "max_model_len": 2048, "max_num_seqs": 2,
            "prefix_caching": true, "tool_parser": "hermes",
        }));
        assert_eq!(plan.params.max_model_len(), 2048);
        assert_eq!(plan.params.max_num_seqs(), 2);
        assert_eq!(plan.params.prefix_caching(), Toggle::On);
        assert_eq!(plan.params.tool_parser(), Some("hermes"));
    }

    #[test]
    fn hermes_marker_selects_the_working_parser() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&json!({"model":"o/r", "max_model_len":8192}));
        let file = dir.path().join("tokenizer_config.json");
        for template in [
            json!("<tool_call>"),
            json!([{"name":"other","template":"unmatched"},{"name":"default","template":"<tool_call>"}]),
            json!([{"name":"first","template":"<tool_call>"}]),
            Value::Null,
        ] {
            std::fs::write(&file, json!({"chat_template":template}).to_string()).unwrap();
            std::fs::write(dir.path().join("chat_template.jinja"), "<tool_call>").unwrap();
            let plan = LoadPlan::new(&cfg, dir.path()).unwrap();
            assert_eq!(plan.params.tool_parser(), Some("kolibri1"));
        }
    }

    #[test]
    fn no_match_or_higher_priority_marker_preserves_detection() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&json!({"model":"o/r", "max_model_len":8192}));
        let file = dir.path().join("tokenizer_config.json");
        let default = ModelParams::default();
        for template in [
            json!("unmatched"),
            json!("<tool_call><function="),
            json!([]),
        ] {
            std::fs::write(&file, json!({"chat_template":template}).to_string()).unwrap();
            std::fs::write(dir.path().join("chat_template.jinja"), "<tool_call>").unwrap();
            let plan = LoadPlan::new(&cfg, dir.path()).unwrap();
            assert_eq!(plan.params.tool_parser(), default.tool_parser());
        }
    }

    #[test]
    fn explicit_tool_parser_wins() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("tokenizer_config.json"),
            br#"{"chat_template":"<tool_call>"}"#,
        )
        .unwrap();
        for parser in ["hermes", "qwen3", "another"] {
            let cfg = config(&json!({"model":"o/r", "max_model_len":8192, "tool_parser":parser}));
            let plan = LoadPlan::new(&cfg, dir.path()).unwrap();
            assert_eq!(plan.params.tool_parser(), Some(parser));
        }
    }

    #[test]
    fn unset_load_options_keep_the_native_defaults() {
        let plan = params(&json!({"model": "o/r", "max_model_len": 2048}));
        let defaults = ModelParams::default();
        assert_eq!(plan.params.max_model_len(), 2048);
        assert_eq!(plan.params.max_num_seqs(), 1);
        assert_eq!(plan.params.num_blocks(), 65);
        assert_eq!(plan.params.device(), vllm_cpp::Device::Auto);
        assert_eq!(plan.params.device(), defaults.device());
        assert_eq!(plan.params.block_size(), defaults.block_size());
        assert_eq!(
            plan.params.kv_cache_memory_bytes(),
            defaults.kv_cache_memory_bytes()
        );
        assert_eq!(plan.params.prefix_caching(), defaults.prefix_caching());
        assert_eq!(plan.params.tool_parser(), defaults.tool_parser());
        assert_eq!(plan.params.reasoning_parser(), defaults.reasoning_parser());
        assert_eq!(
            plan.params.max_num_batched_tokens(),
            defaults.max_num_batched_tokens()
        );
        assert_eq!(plan.params.scheduler(), defaults.scheduler());
        assert_eq!(plan.params.sliding_window(), defaults.sliding_window());
        assert!(
            (plan.params.gpu_memory_utilization() - defaults.gpu_memory_utilization()).abs()
                < f64::EPSILON
        );
    }

    #[test]
    fn sampling_defaults_do_not_reload_the_model() {
        let a = config(&json!({"model": "o/r", "max_model_len": 2048}));
        let b = config(&json!({
            "model": "o/r", "max_model_len": 2048, "offline": true, "system": ["x"],
            "max_tokens": 7, "temperature": 0.5, "top_p": 0.5,
            "chat_template_kwargs": {"enable_thinking": false},
        }));
        assert_eq!(EngineKey::new(&a).unwrap(), EngineKey::new(&b).unwrap());
    }

    #[test]
    fn different_load_option_reloads_the_model() {
        let a = config(&json!({"model": "o/r", "max_model_len": 2048}));
        let b = config(&json!({"model": "o/r", "max_model_len": 4096}));
        assert_ne!(EngineKey::new(&a).unwrap(), EngineKey::new(&b).unwrap());
    }

    #[test]
    fn load_summary_names_the_chosen_or_set_tool_parser() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        std::fs::write(
            path.join("tokenizer_config.json"),
            br#"{"chat_template":"<tool_call>"}"#,
        )
        .unwrap();
        for (explicit, expected) in [
            (None, "kolibri1 (chosen)"),
            (Some("hermes"), "hermes (set)"),
        ] {
            let cfg =
                config(&json!({"model": "o/r", "max_model_len": 2048, "tool_parser": explicit}));
            let plan = LoadPlan::new(&cfg, path).unwrap();
            let line = load_summary(path, &cfg, &plan);
            assert!(line.contains(&format!("tool parser {expected}")), "{line}");
        }
        std::fs::write(
            path.join("tokenizer_config.json"),
            br#"{"chat_template":"<tool_call><function="}"#,
        )
        .unwrap();
        let cfg = config(&json!({"model": "o/r", "max_model_len": 2048}));
        let plan = LoadPlan::new(&cfg, path).unwrap();
        assert_eq!(plan.params.tool_parser(), None);
        assert!(load_summary(path, &cfg, &plan).contains("tool parser native auto"));
    }

    #[test]
    fn chat_template_in_tokenizer_subdirectory_gets_the_workaround() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let tokenizer = path.join("tokenizer");
        std::fs::create_dir(&tokenizer).unwrap();
        std::fs::write(tokenizer.join("tokenizer_config.json"), "{}").unwrap();
        std::fs::write(tokenizer.join("chat_template.jinja"), "<tool_call>").unwrap();
        let cfg = config(&json!({"model": "o/r", "max_model_len": 2048}));
        let plan = LoadPlan::new(&cfg, path).unwrap();
        assert_eq!(plan.params.tool_parser(), Some("kolibri1"));
        std::fs::write(
            path.join("tokenizer_config.json"),
            br#"{"chat_template":"unmatched"}"#,
        )
        .unwrap();
        let plan = LoadPlan::new(&cfg, path).unwrap();
        assert_eq!(plan.params.tool_parser(), None);
        assert!(load_summary(path, &cfg, &plan).contains("tool parser native auto"));
    }

    #[test]
    fn load_summary_names_model_device_and_limits() {
        let cfg = config(
            &json!({"model": "o/r", "device": "cpu", "max_model_len": 2048, "max_num_seqs": 2}),
        );
        let plan = LoadPlan::new(&cfg, Path::new("/models/qwen")).unwrap();
        let line = load_summary(Path::new("/models/qwen"), &cfg, &plan);
        for needle in [
            "/models/qwen",
            "device cpu",
            "max_model_len 2048",
            "max_num_seqs 2",
            "129 blocks",
            "derived",
        ] {
            assert!(line.contains(needle), "{needle} missing in {line}");
        }
        assert!(
            line.contains(&format!("ABI {}", vllm_cpp::abi_version())),
            "{line}"
        );
    }

    #[test]
    fn cuda_load_without_cutlass_warns_about_long_contexts() {
        assert_eq!(
            cuda_context_warning(Some("cuda"), false),
            Some(
                "vllm_cpp: CUDA without CUTLASS: long contexts will be slow; rebuild with `cuda-cutlass`"
            )
        );
        assert_eq!(cuda_context_warning(Some("cuda"), true), None);
        assert_eq!(cuda_context_warning(Some("cpu"), false), None);
        assert_eq!(cuda_context_warning(None, false), None);
    }

    #[test]
    fn active_native_output_cap_is_warned_about_at_load() {
        assert_eq!(output_cap_warning(None), None);
        assert!(
            output_cap_warning(Some("128"))
                .expect("warning")
                .contains("128")
        );
        for off in ["0", "-1", "abc"] {
            assert_eq!(output_cap_warning(Some(off)), None, "{off}");
        }
        assert_eq!(native_output_cap(Some("128k")), Some(128));
    }
}
