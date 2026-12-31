//! The `[providers.config]` of a `vllm_cpp` provider: parsing, defaults and validation.

use std::num::NonZeroU32;
use std::path::PathBuf;

use querymt::error::LLMError;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// Output-token cap of a reply when neither the configuration nor the request sets one.
pub(crate) const DEFAULT_MAX_TOKENS: u32 = 4096;
/// Concurrent generations per engine when `max_num_seqs` is not set.
pub(crate) const DEFAULT_MAX_NUM_SEQS: u32 = 1;
/// Upper bound of `max_num_seqs`: a typo must not ask the scheduler for thousands.
pub(crate) const MAX_NUM_SEQS_LIMIT: u32 = 64;
/// Native fields are 32-bit signed integers.
pub(crate) const NATIVE_INT_MAX: u32 = i32::MAX as u32;
/// Template arguments the native engine refuses (`include/vllm.h`).
pub(crate) const RESERVED_TEMPLATE_KEYS: [&str; 4] =
    ["messages", "tools", "chat_template", "tokenize"];

/// The device the native engine is loaded on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Device {
    /// Let the native engine choose among the backends the plugin was built with.
    /// This is the only way to reach Vulkan, Metal and ROCm, and it can fall back
    /// to the CPU without notice.
    #[default]
    Auto,
    /// Require the CPU.
    Cpu,
    /// Require CUDA, without fallback. Needs a plugin built with the `cuda` feature.
    Cuda,
}

impl Device {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "cpu",
            Self::Cuda => "cuda",
        }
    }

    pub(crate) const fn native(self) -> vllm_cpp::Device {
        match self {
            Self::Auto => vllm_cpp::Device::Auto,
            Self::Cpu => vllm_cpp::Device::Cpu,
            Self::Cuda => vllm_cpp::Device::Cuda,
        }
    }
}

impl<'de> Deserialize<'de> for Device {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        match value.as_str() {
            "auto" => Ok(Self::Auto),
            "cpu" => Ok(Self::Cpu),
            "cuda" => Ok(Self::Cuda),
            other => Err(serde::de::Error::custom(format!(
                "unknown device `{other}`: expected `auto`, `cpu` or `cuda`"
            ))),
        }
    }
}

/// Configuration of a `vllm_cpp` provider.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct VllmCppConfig {
    /// An existing model directory or `.gguf` file, `owner/repo`, `hf:owner/repo`,
    /// or `hf:owner/repo:file.gguf`. An existing path takes precedence.
    pub model: String,
    /// Select a GGUF file instead of the safetensors snapshot. Must agree with any filename in `model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hf_file: Option<String>,
    /// Branch, tag or commit of a repository (default `main`). A branch is resolved
    /// once per engine load; set a commit for a fixed snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Legacy name for `revision`. Keep it in the schema so host pruning cannot
    /// silently turn a pinned draft configuration into a request for `main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hf_revision: Option<String>,
    /// The Hugging Face hub cache. Unset uses the default hub cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hf_cache_dir: Option<PathBuf>,
    /// Resolve a repository from the hub cache only, without any network request.
    #[serde(default)]
    pub offline: bool,
    /// `auto` (default), `cpu` or `cuda`.
    #[serde(default)]
    pub device: Device,
    /// Explicit shared native CPU thread count (1 to 512).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n_threads: Option<NonZeroU32>,
    /// Context limit in tokens. When omitted, fit it before loading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_model_len: Option<u32>,
    /// Not supported; retained in the schema to diagnose copied llama.cpp settings.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "reject_n_ctx"
    )]
    n_ctx: Option<()>,

    /// Generations that may run on the engine at the same time (1 to 64, default 1).
    /// Further requests wait for a free slot.
    #[serde(default = "default_max_num_seqs")]
    pub max_num_seqs: u32,
    /// Size of the native KV block pool in blocks (at least 2). Overrides the derived pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_blocks: Option<u32>,
    /// Memory budget in bytes from which the native engine sizes the KV block pool
    /// (at least 1). Overrides the derived pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kv_cache_memory_bytes: Option<u64>,
    /// Reuse cached prompt prefixes. Unset keeps the native default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_caching: Option<bool>,
    /// Native tool parser name. Unset lets the native engine detect it from the chat
    /// template. Checked by the native engine at the first chat request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_parser: Option<String>,
    /// Native reasoning parser name. Unset lets the native engine detect it. Checked
    /// by the native engine at the first chat request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_parser: Option<String>,
    /// System prompts, joined with a blank line into one system message.
    #[serde(
        default,
        deserialize_with = "querymt::params::deserialize_system_vec",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[schemars(schema_with = "querymt::params::schema_for_system_prompts")]
    pub system: Vec<String>,
    /// Output-token cap of a reply (at least 1, default 4096). A per-request value
    /// replaces it. Sent unchanged; native lowers it to `VT_SERVER_MAX_NEW_TOKENS`.
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    /// Sampling temperature (0 to 2). Unset keeps the native default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Nucleus sampling (greater than 0, at most 1). Unset keeps the native default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    /// Top-k sampling (0 disables, at most 2147483647).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    /// Minimum relative probability (0 to 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_p: Option<f64>,
    /// Random seed (0 to 4294967295).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u32>,
    /// Positive, finite multiplicative penalty for repeated tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_penalty: Option<f64>,
    /// Additive penalty for tokens already seen (-2 to 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f64>,
    /// Additive penalty per previous occurrence (-2 to 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f64>,
    /// Shorthand for `chat_template_kwargs.enable_thinking`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_thinking: Option<bool>,
    /// Extra chat template variables, sent unchanged with every request, for example
    /// `{ enable_thinking = false }`. `messages`, `tools`, `chat_template` and
    /// `tokenize` are refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_template_kwargs: Option<Map<String, Value>>,
}

fn reject_n_ctx<'de, D: Deserializer<'de>>(_: D) -> Result<Option<()>, D::Error> {
    Err(serde::de::Error::custom(
        "`n_ctx` is not supported; use `max_model_len`",
    ))
}

const fn default_max_num_seqs() -> u32 {
    DEFAULT_MAX_NUM_SEQS
}

const fn default_max_tokens() -> u32 {
    DEFAULT_MAX_TOKENS
}

pub(crate) fn invalid(message: impl std::fmt::Display) -> LLMError {
    LLMError::InvalidRequest(format!("vllm_cpp: {message}"))
}

impl VllmCppConfig {
    /// Parse a configuration and validate it. Errors name the offending key.
    pub fn from_json(json: &str) -> Result<Self, LLMError> {
        let deserializer = &mut serde_json::Deserializer::from_str(json);
        let cfg: Self = serde_path_to_error::deserialize(deserializer).map_err(|err| {
            let path = err.path().to_string();
            if path.is_empty() || path == "." {
                invalid(format_args!("invalid configuration: {}", err.inner()))
            } else {
                invalid(format_args!(
                    "invalid configuration key `{path}`: {}",
                    err.inner()
                ))
            }
        })?;
        cfg.validate()?;
        let mut cfg = cfg;
        if let Some(thinking) = cfg.enable_thinking {
            cfg.chat_template_kwargs
                .get_or_insert_with(Map::new)
                .insert("enable_thinking".into(), Value::Bool(thinking));
        }
        Ok(cfg)
    }

    /// Check every range and combination rule. Runs before the model is resolved.
    pub fn validate(&self) -> Result<(), LLMError> {
        if self.model.trim().is_empty() {
            return Err(invalid("`model` must name a model path or an `owner/repo`"));
        }
        if self.n_threads.is_some_and(|count| count.get() > 512) {
            return Err(invalid("`n_threads` must be between 1 and 512"));
        }
        if let Some(len) = self.max_model_len
            && !(1..=NATIVE_INT_MAX).contains(&len)
        {
            return Err(invalid(format_args!(
                "`max_model_len` must be between 1 and {NATIVE_INT_MAX}, got {len}"
            )));
        }
        if !(1..=MAX_NUM_SEQS_LIMIT).contains(&self.max_num_seqs) {
            return Err(invalid(format_args!(
                "`max_num_seqs` must be between 1 and {MAX_NUM_SEQS_LIMIT}, got {}",
                self.max_num_seqs
            )));
        }
        if let Some(blocks) = self.num_blocks
            && !(2..=NATIVE_INT_MAX).contains(&blocks)
        {
            return Err(invalid(format_args!(
                "`num_blocks` must be between 2 and {NATIVE_INT_MAX}, got {blocks}"
            )));
        }
        if let Some(bytes) = self.kv_cache_memory_bytes
            && (bytes == 0 || bytes > i64::MAX as u64)
        {
            return Err(invalid(format_args!(
                "`kv_cache_memory_bytes` must be between 1 and {}, got {bytes}",
                i64::MAX
            )));
        }
        if self.num_blocks.is_some() && self.kv_cache_memory_bytes.is_some() {
            return Err(invalid(
                "set either `num_blocks` or `kv_cache_memory_bytes`, not both: native would ignore `kv_cache_memory_bytes`",
            ));
        }
        if let Some(len) = self.max_model_len
            && self.num_blocks.is_none()
            && self.kv_cache_memory_bytes.is_none()
        {
            crate::model::derived_num_blocks(
                len,
                self.max_num_seqs,
                crate::model::native_block_size(),
            )
            .ok_or_else(|| {
                invalid(format_args!(
                    "`max_model_len` = {} with `max_num_seqs` = {} needs more KV blocks than native can address; lower `max_model_len` or set `num_blocks`",
                    len, self.max_num_seqs
                ))
            })?;
        }
        if self.revision.is_some() && self.hf_revision.is_some() {
            return Err(invalid("set only one of `revision` and `hf_revision`"));
        }
        for (key, value) in [
            ("tool_parser", &self.tool_parser),
            ("reasoning_parser", &self.reasoning_parser),
            ("hf_file", &self.hf_file),
            ("revision", &self.revision),
            ("hf_revision", &self.hf_revision),
        ] {
            if value.as_deref().is_some_and(|v| v.trim().is_empty()) {
                return Err(invalid(format_args!("`{key}` must not be empty")));
            }
        }
        if self.max_tokens == 0 {
            return Err(invalid("`max_tokens` must be at least 1"));
        }
        if let Some(t) = self.temperature
            && !(0.0..=2.0).contains(&t)
        {
            return Err(invalid(format_args!(
                "`temperature` must be between 0 and 2, got {t}"
            )));
        }
        if let Some(p) = self.top_p
            && !(p > 0.0 && p <= 1.0)
        {
            return Err(invalid(format_args!(
                "`top_p` must be greater than 0 and at most 1, got {p}"
            )));
        }
        if self.top_k.is_some_and(|k| k > NATIVE_INT_MAX) {
            return Err(invalid("`top_k` must be between 0 and 2147483647"));
        }
        if self.min_p.is_some_and(|p| !(0.0..=1.0).contains(&p)) {
            return Err(invalid("`min_p` must be between 0 and 1"));
        }
        if self
            .repeat_penalty
            .is_some_and(|p| !p.is_finite() || p <= 0.0)
        {
            return Err(invalid("`repeat_penalty` must be finite and positive"));
        }
        for (key, value) in [
            ("presence_penalty", self.presence_penalty),
            ("frequency_penalty", self.frequency_penalty),
        ] {
            if value.is_some_and(|p| !(-2.0..=2.0).contains(&p)) {
                return Err(invalid(format_args!("`{key}` must be between -2 and 2")));
            }
        }
        if let Some(thinking) = self.enable_thinking
            && let Some(nested) = self
                .chat_template_kwargs
                .as_ref()
                .and_then(|args| args.get("enable_thinking"))
            && nested.as_bool() != Some(thinking)
        {
            return Err(invalid(
                "`enable_thinking` conflicts with `chat_template_kwargs.enable_thinking`",
            ));
        }
        if let Some(kwargs) = &self.chat_template_kwargs
            && let Some(key) = RESERVED_TEMPLATE_KEYS
                .iter()
                .find(|key| kwargs.contains_key(**key))
        {
            return Err(invalid(format_args!(
                "`chat_template_kwargs` must not set `{key}`: the native engine refuses it"
            )));
        }
        check_device_is_built(self.device)?;
        Ok(())
    }
}

#[cfg(feature = "cuda")]
#[allow(
    clippy::unnecessary_wraps,
    reason = "the non-CUDA build returns an error"
)]
const fn check_device_is_built(_device: Device) -> Result<(), LLMError> {
    Ok(())
}

#[cfg(not(feature = "cuda"))]
fn check_device_is_built(device: Device) -> Result<(), LLMError> {
    if device == Device::Cuda {
        return Err(invalid(
            "`device` = \"cuda\" needs a plugin built with the `cuda` feature",
        ));
    }
    Ok(())
}

/// The backends this plugin was built with, for the load log line.
pub(crate) fn compiled_backends() -> Vec<&'static str> {
    let mut backends = vec!["cpu"];
    if cfg!(feature = "cuda") {
        backends.push("cuda");
    }
    if cfg!(feature = "vulkan") {
        backends.push("vulkan");
    }
    if cfg!(feature = "metal") {
        backends.push("metal");
    }
    if cfg!(feature = "rocm") {
        backends.push("rocm");
    }
    backends
}
