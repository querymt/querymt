use querymt::chat::ReasoningEffort;
use querymt::chat::{GenerationOptions, StructuredOutputFormat};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default maximum tokens to generate when not specified.
pub(crate) const DEFAULT_MAX_TOKENS: u32 = 256;

/// Flash attention type constants from llama.h
pub(crate) const LLAMA_FLASH_ATTN_TYPE_AUTO: i32 = -1;
pub(crate) const LLAMA_FLASH_ATTN_TYPE_DISABLED: i32 = 0;
pub(crate) const LLAMA_FLASH_ATTN_TYPE_ENABLED: i32 = 1;

/// Declare `ple` as a property next to `shards`. serde accepts it as an alias, which schemars
/// does not list, and schema-based pruning drops every key the schema does not list, so a
/// config that sets only `ple` would lose its shards before it is parsed.
fn declare_ple_alias(schema: &mut Schema) {
    let Some(properties) = schema
        .get_mut("properties")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return;
    };
    if let Some(shards) = properties.get("shards").cloned() {
        properties.insert("ple".to_owned(), shards);
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[schemars(transform = declare_ple_alias)]
pub struct LlamaCppConfig {
    /// Model reference. Supports local GGUF paths and Hugging Face refs `<repo>:<selector>`.
    pub model: String,
    /// Hugging Face revision (branch, tag or commit) every Hugging Face file of this config is
    /// fetched at: `model`, `shards`, `mmproj_path`, `speculative.model` and the auto-discovered
    /// projector. Unset: the repository default. A recipe sets it from `[model] revision`.
    pub revision: Option<String>,
    /// Maximum tokens to generate.
    pub max_tokens: Option<u32>,
    /// Sampling temperature; set to 0 for greedy.
    pub temperature: Option<f32>,
    /// Top-p sampling.
    pub top_p: Option<f32>,
    /// Min-p sampling.
    pub min_p: Option<f32>,
    /// Top-k sampling.
    pub top_k: Option<u32>,
    /// Repeat penalty. Penalizes tokens that have already appeared in the context.
    /// 1.0 = disabled. Typical range: 1.0–1.5.
    pub repeat_penalty: Option<f32>,
    /// Presence penalty. Increases the likelihood of new tokens appearing.
    /// 0.0 = disabled. Typical range: 0.0–2.0.
    pub presence_penalty: Option<f32>,
    /// Frequency penalty. Penalizes tokens proportional to how often they have appeared.
    /// 0.0 = disabled. Typical range: 0.0–2.0.
    pub frequency_penalty: Option<f32>,
    /// Number of last tokens to consider for repeat/presence/frequency penalties.
    /// Matches native llama.cpp semantics: 0 disables penalties and negative values
    /// are clamped to 0. Defaults to 64 when any penalty is set but this is not
    /// explicitly configured.
    pub penalty_last_n: Option<i32>,
    /// System prompt to prepend to chat requests.
    #[serde(
        default,
        deserialize_with = "querymt::params::deserialize_system_vec",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[schemars(schema_with = "querymt::params::schema_for_system_prompts")]
    pub system: Vec<String>,
    /// Context length in tokens. When not set, the fit picks it (the model's
    /// trained size when that fits free memory, else the largest size that
    /// fits); when no fit runs, the load logs a warning and each request sizes
    /// its context to the prompt plus `max_tokens`, up to the model's trained
    /// size. The provider reports the
    /// configured or fitted size as the model's context window. `0` is not a
    /// valid size: it is rejected when the fit runs, and by generation.
    pub n_ctx: Option<u32>,
    /// Batch size for llama.cpp decoding.
    pub n_batch: Option<u32>,
    /// Physical batch size (micro-batch) for llama.cpp prompt processing.
    ///
    /// Vision models (Qwen-VL, LLaVA, etc.) use non-causal attention when
    /// decoding image embeddings, which requires that all image tokens fit in
    /// a single physical batch: `n_ubatch >= <image token count>`.
    ///
    /// When a multimodal projection (mmproj) is active and this value is not
    /// set, the provider automatically uses `n_batch` as `n_ubatch` so that
    /// any image that fits in the logical batch also fits in a single ubatch.
    /// Set this explicitly only when you need fine-grained control.
    pub n_ubatch: Option<u32>,
    /// Threads for evaluation.
    pub n_threads: Option<i32>,
    /// Threads for batch evaluation.
    pub n_threads_batch: Option<i32>,
    /// GPU layers to offload, if supported.
    pub n_gpu_layers: Option<u32>,
    /// RNG seed for sampling.
    pub seed: Option<u32>,
    /// Explicit chat template name (defaults to model's template).
    pub chat_template: Option<String>,
    /// Disable llama.cpp chat template usage and fall back to a simple prompt format.
    pub use_chat_template: Option<bool>,
    /// Control whether to add BOS when tokenizing prompts.
    pub add_bos: Option<bool>,
    /// Logging destination for llama.cpp output.
    pub log: Option<LlamaCppLogMode>,
    /// Enable thinking/reasoning output from the model.
    /// When true, the template is rendered with thinking support and
    /// `<think>` blocks are parsed into separate reasoning_content.
    /// Defaults to true.
    pub enable_thinking: Option<bool>,
    /// Portable reasoning effort. The selected chat template determines the
    /// provider-specific value rendered for this level.
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Preserve assistant reasoning from earlier turns in the rendered prompt.
    ///
    /// `None` leaves the behavior to the chat template, while explicit true or
    /// false maps to the compatibility variables used by llama.cpp templates.
    pub preserve_reasoning: Option<bool>,
    /// Maximum tokens the model may spend inside a reasoning block per reply.
    ///
    /// When the budget is spent and the model is still reasoning, the provider
    /// inserts the end-of-reasoning marker so the model has to answer. This
    /// stops runaway reasoning from consuming the whole `max_tokens` cap.
    /// `None` (default) leaves reasoning unbounded. Not applied with
    /// `speculative` decoding, when `json_schema` constrains the output, or to
    /// plain non-streaming `chat()` calls that use `generate()` (including
    /// fallback prompts).
    pub thinking_budget: Option<u32>,
    /// Flash attention policy. Enables flash attention for faster inference
    /// and is required for KV cache quantization. Supported on Metal (Apple
    /// Silicon) and CUDA backends.
    /// Values: "auto" (let llama.cpp decide), "enabled", "disabled".
    /// Defaults to None (llama.cpp default, typically disabled).
    pub flash_attention: Option<FlashAttentionPolicy>,
    /// Quantization type for KV cache keys. Reduces memory usage at the cost
    /// of some precision. Requires flash_attention to be "auto" or "enabled".
    /// Common values: "f16" (default), "q8_0" (half memory), "q4_0" (quarter).
    pub kv_cache_type_k: Option<String>,
    /// Quantization type for KV cache values. Reduces memory usage at the cost
    /// of some precision. Requires flash_attention to be "auto" or "enabled".
    /// Common values: "f16" (default), "q8_0" (half memory), "q4_0" (quarter).
    pub kv_cache_type_v: Option<String>,
    /// Keep a full-size KV cache for sliding-window attention (SWA) layers.
    ///
    /// Defaults to `false`, as in llama.cpp's own tools: SWA layers only cache
    /// their window, which for models such as Inkling-2 saves a very large
    /// amount of memory at long contexts. `true` lets llama.cpp reuse older
    /// cached prompt prefixes at the cost of a full-size cache on every layer,
    /// and can exhaust GPU memory (`Decode Error -3`).
    pub swa_full: Option<bool>,
    /// Fit the model to free device memory when it is loaded, as llama.cpp's
    /// tools do (llama.cpp `--fit`). Defaults to `true`, as in llama.cpp.
    /// Set `false` to turn it off. Picks `n_ctx` only when it is not set; with
    /// `n_ctx` set, places the model so that context fits.
    ///
    /// Chooses `n_gpu_layers`, the tensor split and which expert tensors stay
    /// on the CPU so that the model and its KV cache fit. When `n_ctx` is not
    /// set it also picks the context size: the model's trained size when that
    /// fits, else the largest that fits (at least `fit_min_ctx`). Like
    /// llama.cpp, fitting only changes what is still
    /// unset, so it is skipped (with a log message) when `n_gpu_layers`, a
    /// device placement (`devices`, `tensor_split`, `split_mode`,
    /// `main_gpu`) or a speculative sidecar model (`speculative.model`) is
    /// configured. Speculative decoding with bundled MTP tensors is fitted.
    ///
    /// The fit measures memory for one context, so a fitted model runs one
    /// generation at a time; concurrent requests on it wait for their turn.
    pub fit: Option<bool>,
    /// Smallest context size `fit` may choose when `n_ctx` is not set.
    /// Defaults to 4096.
    pub fit_min_ctx: Option<u32>,
    /// Free memory, in MiB, that `fit` leaves unused on each device.
    /// Defaults to 1024.
    pub fit_margin_mib: Option<u32>,
    /// Optional path to multimodal projection file (mmproj).
    ///
    /// If not set, the provider will attempt to use built-in vision
    /// capabilities if the model supports it (detected via RopeType::Vision/MRope).
    ///
    /// Set this explicitly for models that require separate projection
    /// files, such as Gemma 3 which uses mmproj-F16.gguf.
    ///
    /// Supports the same path formats as model_path (local paths and hf: prefix).
    ///
    /// To suppress mmproj loading entirely (e.g. to save VRAM when running a
    /// VL model in text-only mode), set `text_only = true` instead.
    pub mmproj_path: Option<String>,
    /// Media marker string for identifying image/audio positions in prompts.
    ///
    /// Defaults to "<__media__>" (llama.cpp default) if not set.
    /// Some models require specific markers:
    /// - Gemma 3: "<start_of_image>"
    /// - Most others: "<__media__>" (default)
    ///
    /// The marker will be automatically inserted into messages containing images.
    pub media_marker: Option<String>,
    /// Number of threads for multimodal projection processing.
    /// Defaults to `n_threads`, else to the number of CPUs useful for math (the physical
    /// cores on Linux), as llama.cpp's tools do.
    pub mmproj_threads: Option<i32>,
    /// Whether to offload multimodal projection to GPU.
    /// Defaults to `true` when `n_gpu_layers` is not set (llama.cpp defaults
    /// to full GPU offload on Metal/CUDA) or is `> 0`, `false` when
    /// `n_gpu_layers = 0` (CPU-only mode).
    pub mmproj_use_gpu: Option<bool>,
    /// Force text-only mode. When `true`, the multimodal projection (mmproj)
    /// will not be loaded even if the model supports vision/audio and an mmproj
    /// file is available (via explicit `mmproj_path` or auto-discovery from the
    /// Hugging Face repo). This avoids the extra VRAM cost of the projector
    /// when you only need text generation from a VL model.
    /// Defaults to `false`.
    pub text_only: Option<bool>,
    /// Model-based speculative decoding.
    ///
    /// Mainline supports `type: "mtp"`. When no sidecar model is configured,
    /// the target GGUF must contain bundled NextN/MTP tensors. Bundled tensors
    /// are only loaded into the target model in that case (upstream keeps
    /// `load_mtp` off by default).
    pub speculative: Option<SpeculativeConfig>,
    /// Offload the standard sampler chain to the backend context.
    ///
    /// Grammar-constrained, MTP, and mutable fallback sampling remain on the CPU path.
    pub backend_sampling: Option<bool>,
    /// Optional structured output schema.
    ///
    /// When set, llama.cpp converts the JSON Schema into a GBNF grammar that
    /// constrains sampling to produce only valid JSON conforming to the schema.
    /// The schema is forwarded to the chat template engine via
    /// `OpenAIChatTemplateParams::json_schema`.
    pub json_schema: Option<StructuredOutputFormat>,
    /// Engine that enforces tool-call grammars.
    ///
    /// `llguidance` (default) compiles the tool grammar to an llguidance
    /// (Lark) grammar, whose token masks are computed from a token trie and
    /// which follows the tools' parameter schemas. It falls back to the
    /// `gbnf` grammar when it cannot be built or fails mid-request, and in
    /// builds without llguidance. `gbnf` uses llama.cpp's GBNF grammar.
    /// Both are applied by rejection sampling: the grammar checks the
    /// sampled token and is applied to the whole vocabulary only when that
    /// token is rejected.
    pub grammar_backend: Option<GrammarBackend>,
    /// Backend devices the model is loaded onto, by name (case-insensitive),
    /// e.g. `["CUDA0", "CUDA1"]` or `["Vulkan1"]`.
    ///
    /// Names are the ggml device names (see llama.cpp's `--list-devices`).
    /// When omitted, llama.cpp uses every detected GPU. CPU/ACCEL devices do
    /// not need to be listed. The order here defines the order of
    /// `tensor_split` and the meaning of `main_gpu`.
    pub devices: Option<Vec<String>>,
    /// Each device's relative share of the model, parallel to `devices`
    /// (or to llama.cpp's device enumeration order when `devices` is unset).
    ///
    /// Shares are relative and need not sum to one: `[3, 1]` puts 75% of the
    /// model on the first device and 25% on the second. When omitted,
    /// llama.cpp splits in proportion to each device's free memory.
    pub tensor_split: Option<Vec<f32>>,
    /// How the model is split across devices. llama.cpp defaults to `layer`.
    pub split_mode: Option<SplitMode>,
    /// Index into the selected device list of the GPU used for the whole
    /// model (`split_mode = none`) or for intermediate results (`row`).
    /// Defaults to 0.
    pub main_gpu: Option<u32>,
    /// LoRA adapters applied on top of `model`. At most one adapter is
    /// supported. Omit or leave empty to run the base model.
    ///
    /// Changing the adapter paths reloads the model; changing a `scale` does not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lora: Vec<LoraAdapterConfig>,
    /// How llama.cpp reads the model file (llama.cpp `--load-mode`):
    /// `auto`, `none`, `mmap`, `mlock`, `mmap+mlock` or `dio`. Unset keeps
    /// llama.cpp's default, `auto`. Changing it reloads the model.
    pub load_mode: Option<LoadMode>,
    /// On-demand reading of tensors the model architecture marks, such as
    /// per-layer token embeddings (llama.cpp `--lazy-mode`): `on`, `auto` or
    /// `off`. Unset keeps llama.cpp's default, `auto`. `on` needs a
    /// memory-mapped `load_mode` (`mmap`, `mmap+mlock`, or unset). Changing it
    /// reloads the model.
    pub lazy_mode: Option<LazyMode>,
    /// Place tensors in a chosen buffer type (llama.cpp `-ot`). Each entry is
    /// `"<tensor name regex>=<buffer type>"`, for example
    /// `"per_layer_token_embd=CPU"`. The regex is searched in tensor names
    /// (ECMAScript syntax) and the buffer type names a buffer type the devices
    /// offer. Entries apply in order and the first match wins. Changing the
    /// list reloads the model.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_override_tensor"
    )]
    #[schemars(with = "Vec<String>")]
    pub override_tensor: Vec<String>,
    /// Extra GGUF files loaded together with `model`, in order (llama.cpp
    /// `--shard` / `--ple`; `ple` is accepted as an alias). Each entry is a
    /// local path or a Hugging Face file ref `hf:<owner>/<repo>:<path>` /
    /// `<owner>/<repo>:<path>` of any extension; it is never read as a
    /// quantization tag. With shards, only the first part of a split `model`
    /// is fetched and loaded, followed by exactly these files. Changing the
    /// list reloads the model.
    #[serde(default, skip_serializing_if = "Vec::is_empty", alias = "ple")]
    pub shards: Vec<String>,
    /// Keep all Mixture-of-Experts weights in host memory (llama.cpp `-cmoe` /
    /// `--cpu-moe`). The experts of every layer go to the CPU buffer type while
    /// attention and shared layers stay on the GPU, which is the layout the MoE
    /// cache (`moe_cache_mib`) serves. Same as an `override_tensor` entry for
    /// the expert tensors, placed after the configured `override_tensor`
    /// entries (the first match wins). Like any tensor override it stops the
    /// fit from moving layers. Cannot be combined with `n_cpu_moe`. Changing it
    /// reloads the model.
    pub cpu_moe: Option<bool>,
    /// Keep the Mixture-of-Experts weights of the first N layers in host memory
    /// (llama.cpp `-ncmoe` / `--n-cpu-moe`). The rest of the experts stay where
    /// llama.cpp places them. Unset or `0` keeps none. Placed after the
    /// configured `override_tensor` entries, and cannot be combined with
    /// `cpu_moe = true`. Changing it reloads the model.
    pub n_cpu_moe: Option<u32>,
    /// Bypass the host buffer type (llama.cpp `--no-host`) and the MoE cache's
    /// automatic registration of memory-mapped experts. Host weights are then not
    /// pinned for GPU transfer, so uploads to the GPU are slower. It does not
    /// cancel explicit locking: an mlock `load_mode` still locks host memory in
    /// RAM. Unset keeps llama.cpp's default (off). Applies
    /// to the target and to an MTP sidecar model. Changing it reloads the model.
    pub no_host: Option<bool>,
    /// Validate the model's tensor data while it loads (llama.cpp `--check-tensors`). A model
    /// with invalid tensor data then fails to load; the load is slower. Unset keeps llama.cpp's
    /// default (off). Applies to the target and to an MTP sidecar model. Changing it reloads
    /// the model.
    #[serde(default, deserialize_with = "deserialize_check_tensors")]
    #[schemars(with = "Option<bool>")]
    pub check_tensors: Option<bool>,
    /// Let weights kept on the CPU be repacked into the CPU backend's extra buffer types
    /// (llama.cpp `--repack` / `--no-repack`). Unset keeps llama.cpp's default (on). Repacked
    /// weights cannot be read back, so the MoE cache (`moe_cache_mib`) does not cache the
    /// layers whose experts were repacked; `false` keeps them cacheable. Applies to the target
    /// and to an MTP sidecar model. Changing it reloads the model.
    #[serde(default, deserialize_with = "deserialize_repack")]
    #[schemars(with = "Option<bool>")]
    pub repack: Option<bool>,
    /// GPU cache, in MiB, for MoE expert weights kept in host memory (llama.cpp
    /// `--moe-cache-mib`). Split among devices like the layers. Unset
    /// disables it. Applies to the target model's contexts only. Experimental
    /// upstream.
    ///
    /// Also turns on llama.cpp's disk tier: when the memory-mapped host
    /// experts exceed 1.2x the available memory, missing experts are read from
    /// the GGUF file with direct I/O (Linux and Windows; there is no option
    /// for it, `LLAMA_MOE_CACHE_DIRECT_IO=0|1` in the environment forces it).
    /// A cache too small for one token's experts in a layer fails when a
    /// context is created (during the load when `fit` runs, since the fit
    /// creates one; otherwise when the first context is). A batch whose distinct
    /// experts in a layer exceed the cache bypasses the cache for that layer.
    pub moe_cache_mib: Option<u32>,
    /// Share, 0.0 to 1.0, of MoE cache misses computed on the CPU instead of
    /// uploaded (llama.cpp `--moe-cache-cpu-share`). Unset keeps llama.cpp's
    /// default. Experimental upstream.
    pub moe_cache_cpu_share: Option<f32>,
    /// Pick the MoE cache arguments from free device memory when the model is loaded
    /// (llama.cpp `--moe-cache-fit`). Unset means `false`. Experimental upstream.
    ///
    /// For a Mixture-of-Experts model that does not fit the devices with `fit_margin_mib` free,
    /// the fit moves every expert tensor to host memory and chooses `moe_cache_mib`, a larger
    /// `n_ubatch`, the `load_mode` and the thread counts. It never changes `n_batch` or
    /// `moe_cache_cpu_share`. An option that is configured is kept, also when its value equals
    /// llama.cpp's default; `lazy_mode = "on"` keeps the load mode, and a tensor placement in
    /// effect (an `override_tensor` entry, `cpu_moe = true`, `n_cpu_moe` above 0) keeps the
    /// placement, so the fit only sizes a cache for what is already in host memory
    /// (`cpu_moe = false` and `n_cpu_moe = 0` place nothing and do not keep it). A model without experts is loaded unchanged;
    /// so is a model that fits, unless a positive `moe_cache_mib` or a tensor placement is
    /// configured. A positive `moe_cache_mib` without a placement makes the fit move every
    /// expert to host memory, also for a model that fits, so that the cache has experts to
    /// serve.
    ///
    /// Runs before the layer fit (`fit`), and also with `fit = false`, `n_gpu_layers` or a
    /// device placement. With `n_ctx` unset it measures the model's trained context size.
    /// Skipped with a log message for a speculative sidecar model, `split_mode = "tensor"`, or
    /// a build without the `common` feature. Cannot be combined with `moe_cache_mib = 0`. A
    /// model whose fit changed something runs one generation at a time; a fit that was
    /// skipped, failed or changed nothing does not serialize generations by itself. Changing
    /// it, or an option it measures, reloads the model.
    #[serde(default, deserialize_with = "deserialize_moe_cache_fit")]
    #[schemars(with = "Option<bool>")]
    pub moe_cache_fit: Option<bool>,
    /// Keep a context between requests and reuse the part of the prompt it
    /// already holds (llama.cpp `--cache-prompt`). Defaults to `true`. With
    /// `false` every request processes its whole prompt in a context of its
    /// own that is freed when the request ends.
    ///
    /// With `true` one context per loaded model stays allocated, together with
    /// its checkpoints, for as long as the model stays loaded. Requests with
    /// images or audio, and requests with `backend_sampling = true`, are
    /// processed whole.
    #[serde(default, deserialize_with = "deserialize_cache_prompt")]
    #[schemars(with = "Option<bool>")]
    pub cache_prompt: Option<bool>,
    /// Largest number of checkpoints kept with the kept context (llama.cpp
    /// `--ctx-checkpoints`). Defaults to `32`; `0` keeps none. Models whose
    /// state cannot be rewound (recurrent, hybrid and sliding-window models)
    /// resume from a checkpoint; without one they process the whole prompt.
    /// Each checkpoint takes memory. No effect when `cache_prompt` is `false`.
    #[serde(default, deserialize_with = "deserialize_ctx_checkpoints")]
    #[schemars(with = "Option<u32>")]
    pub ctx_checkpoints: Option<u32>,
    /// What a load-time fit chose for the loaded model. Set by the provider, never configured.
    #[doc(hidden)]
    #[serde(skip)]
    #[schemars(skip)]
    pub fitted: FittedContext,
}

/// Values a load-time fit chose that are not configuration (see [`LlamaCppConfig::fitted`]).
///
/// The fields are private so that code outside the crate cannot set them; the type is public so
/// that struct-update syntax on [`LlamaCppConfig`] keeps compiling there.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FittedContext {
    /// The ubatch size the MoE cache fit chose. Used where `n_ubatch` is not configured and the
    /// request has no images or audio.
    pub(crate) n_ubatch: Option<u32>,
    /// The thread counts the MoE cache fit chose. Used by target contexts where `n_threads` /
    /// `n_threads_batch` is not configured; speculative draft contexts keep the configured ones.
    pub(crate) n_threads: Option<i32>,
    pub(crate) n_threads_batch: Option<i32>,
}

/// The default of `cache_prompt`, as in llama.cpp's server.
pub(crate) const DEFAULT_CACHE_PROMPT: bool = true;
/// The default of `ctx_checkpoints`, as in llama.cpp's server.
pub(crate) const DEFAULT_CTX_CHECKPOINTS: u32 = 32;

impl LlamaCppConfig {
    /// Whether a context is kept between requests.
    pub(crate) fn cache_prompt_enabled(&self) -> bool {
        self.cache_prompt.unwrap_or(DEFAULT_CACHE_PROMPT)
    }

    /// The largest number of checkpoints kept.
    pub(crate) fn ctx_checkpoint_limit(&self) -> u32 {
        self.ctx_checkpoints.unwrap_or(DEFAULT_CTX_CHECKPOINTS)
    }

    /// The thread count of a target context: the configured one, else the one a MoE cache fit
    /// chose. `None` keeps llama.cpp's default.
    pub(crate) fn target_n_threads(&self) -> Option<i32> {
        self.n_threads.or(self.fitted.n_threads)
    }

    /// The batch thread count of a target context; see [`Self::target_n_threads`].
    pub(crate) fn target_n_threads_batch(&self) -> Option<i32> {
        self.n_threads_batch.or(self.fitted.n_threads_batch)
    }
}

/// Reads an optional boolean option, naming it in the error when the value is not a boolean.
/// serde_json's own error names only the position.
fn deserialize_named_bool<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
    name: &str,
) -> Result<Option<bool>, D::Error> {
    match Option::<Value>::deserialize(deserializer)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(value)),
        Some(other) => Err(serde::de::Error::custom(format!(
            "invalid {name} `{other}`: expected a boolean"
        ))),
    }
}

/// Reads `cache_prompt`, naming the option in the error when it is not a boolean.
fn deserialize_cache_prompt<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    deserialize_named_bool(deserializer, "cache_prompt")
}

/// Reads `check_tensors`, naming the option in the error when it is not a boolean.
fn deserialize_check_tensors<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    deserialize_named_bool(deserializer, "check_tensors")
}

/// Reads `repack`, naming the option in the error when it is not a boolean.
fn deserialize_repack<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    deserialize_named_bool(deserializer, "repack")
}

/// Reads `moe_cache_fit`, naming the option in the error when it is not a boolean.
fn deserialize_moe_cache_fit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    deserialize_named_bool(deserializer, "moe_cache_fit")
}

/// Reads `speculative.probabilistic`, naming the option in the error when it is not a boolean.
fn deserialize_probabilistic<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    deserialize_named_bool(deserializer, "speculative.probabilistic")
}

/// Reads `speculative.type`, naming the option in the error when the value is not one of the
/// speculative types. The enum's own error names only the variant.
fn deserialize_speculative_type<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<SpeculativeType, D::Error> {
    let value = Value::deserialize(deserializer)?;
    serde_json::from_value(value)
        .map_err(|e| serde::de::Error::custom(format!("invalid speculative.type: {e}")))
}

/// Reads `ctx_checkpoints`, naming the option in the error when it is not a
/// non-negative integer.
fn deserialize_ctx_checkpoints<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u32>, D::Error> {
    match Option::<Value>::deserialize(deserializer)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .map(Some)
            .ok_or_else(|| {
                serde::de::Error::custom(format!(
                    "invalid ctx_checkpoints `{number}`: expected a non-negative integer"
                ))
            }),
        Some(other) => Err(serde::de::Error::custom(format!(
            "invalid ctx_checkpoints `{other}`: expected a non-negative integer"
        ))),
    }
}

/// How llama.cpp reads the model file. See [`LlamaCppConfig::load_mode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
pub enum LoadMode {
    /// Let llama.cpp choose from the device capabilities.
    #[serde(rename = "auto")]
    Auto,
    /// Read the file into memory.
    #[serde(rename = "none")]
    None,
    /// Memory-map the file.
    #[serde(rename = "mmap")]
    Mmap,
    /// Keep the model in RAM.
    #[serde(rename = "mlock")]
    Mlock,
    /// Memory-map the file and keep it in RAM.
    #[serde(rename = "mmap+mlock")]
    MmapMlock,
    /// Use direct I/O if available.
    #[serde(rename = "dio")]
    Dio,
}

impl LoadMode {
    const NAMES: &'static str = "auto, none, mmap, mlock, mmap+mlock, dio";

    /// Whether the model file is memory-mapped in this mode (`auto` maps where it can).
    pub(crate) fn maps_the_file(self) -> bool {
        matches!(self, Self::Auto | Self::Mmap | Self::MmapMlock)
    }
}

impl<'de> Deserialize<'de> for LoadMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(match raw.as_str() {
            "auto" => Self::Auto,
            "none" => Self::None,
            "mmap" => Self::Mmap,
            "mlock" => Self::Mlock,
            "mmap+mlock" => Self::MmapMlock,
            "dio" => Self::Dio,
            other => {
                return Err(serde::de::Error::custom(format!(
                    "invalid load_mode `{other}`: expected one of {}",
                    Self::NAMES
                )));
            }
        })
    }
}

impl From<LoadMode> for llama_cpp_2::model::params::LlamaLoadMode {
    fn from(mode: LoadMode) -> Self {
        match mode {
            LoadMode::Auto => Self::Auto,
            LoadMode::None => Self::None,
            LoadMode::Mmap => Self::Mmap,
            LoadMode::Mlock => Self::Mlock,
            LoadMode::MmapMlock => Self::MmapMlock,
            LoadMode::Dio => Self::DirectIo,
        }
    }
}

/// On-demand reading of marked tensors. See [`LlamaCppConfig::lazy_mode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
pub enum LazyMode {
    /// Always read whole tensors up front.
    #[serde(rename = "off")]
    Off,
    /// Lazy only for marked tensors larger than 4 GiB (llama.cpp default).
    #[serde(rename = "auto")]
    Auto,
    /// Read the rows of marked tensors on demand.
    #[serde(rename = "on")]
    On,
}

impl<'de> Deserialize<'de> for LazyMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(match raw.as_str() {
            "off" => Self::Off,
            "auto" => Self::Auto,
            "on" => Self::On,
            other => {
                return Err(serde::de::Error::custom(format!(
                    "invalid lazy_mode `{other}`: expected one of on, auto, off"
                )));
            }
        })
    }
}

impl From<LazyMode> for llama_cpp_2::model::params::LlamaLazyMode {
    fn from(mode: LazyMode) -> Self {
        match mode {
            LazyMode::Off => Self::Off,
            LazyMode::Auto => Self::Auto,
            LazyMode::On => Self::On,
        }
    }
}

/// llama.cpp's `LLM_FFN_EXPS_REGEX`: the routed-expert FFN tensors, including fused `gate_up`.
pub(crate) const FFN_EXPS_REGEX: &str = r"\.ffn_(up|down|gate|gate_up)_(ch|)exps";

/// Which Mixture-of-Experts weights are kept in host memory, from `cpu_moe` and `n_cpu_moe`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum CpuExperts {
    /// No expert is forced onto the CPU.
    #[default]
    None,
    /// The experts of every layer (`cpu_moe = true`).
    All,
    /// The experts of the first N layers (`n_cpu_moe = N`, `N > 0`).
    FirstLayers(u32),
}

impl CpuExperts {
    /// `cpu_moe = true` covers every layer, so it wins over any `n_cpu_moe`; the pair is
    /// rejected by `validate_load_options` before a load.
    pub(crate) fn from_config(cfg: &LlamaCppConfig) -> Self {
        match (cfg.cpu_moe, cfg.n_cpu_moe) {
            (Some(true), _) => Self::All,
            (_, Some(n)) if n > 0 => Self::FirstLayers(n),
            _ => Self::None,
        }
    }

    /// The option that asked for these overrides, for error messages.
    pub(crate) fn option_name(self) -> &'static str {
        match self {
            Self::All => "cpu_moe",
            Self::None | Self::FirstLayers(_) => "n_cpu_moe",
        }
    }

    /// Tensor-name patterns to place in the CPU buffer type, as llama.cpp's `-cmoe` and
    /// `-ncmoe` build them. Lazy, so the caller's override limit stops an oversized
    /// `n_cpu_moe` before its patterns are built.
    pub(crate) fn patterns(self) -> impl Iterator<Item = String> {
        let (all, first_layers) = match self {
            Self::None => (false, 0),
            Self::All => (true, 0),
            Self::FirstLayers(n) => (false, n),
        };
        all.then(|| FFN_EXPS_REGEX.to_owned())
            .into_iter()
            .chain((0..first_layers).map(|layer| format!(r"blk\.{layer}{FFN_EXPS_REGEX}")))
    }
}

/// Split `"<pattern>=<buffer type>"` entries at the last `=` (a regex may contain `=`, a buffer
/// type name never does). The error names the entry as `override_tensor[<i>]`.
pub(crate) fn parse_override_tensor(entries: &[String]) -> Result<Vec<(String, String)>, String> {
    entries
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let (pattern, buffer) = entry.rsplit_once('=').ok_or_else(|| {
                format!("override_tensor[{i}] `{entry}` must be `<pattern>=<buffer type>`")
            })?;
            if pattern.is_empty() || buffer.is_empty() {
                return Err(format!(
                    "override_tensor[{i}] `{entry}` must be `<pattern>=<buffer type>` with a \
                     non-empty pattern and buffer type"
                ));
            }
            Ok((pattern.to_owned(), buffer.to_owned()))
        })
        .collect()
}

fn deserialize_override_tensor<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let entries = Vec::<String>::deserialize(deserializer)?;
    parse_override_tensor(&entries).map_err(serde::de::Error::custom)?;
    Ok(entries)
}

/// Strength of a LoRA adapter: any finite `f32`. `0` disables the adapter and
/// negative values are allowed.
///
/// A `LoraScale` is always finite; the check runs on construction and while
/// deserializing.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Option<f32>", into = "f32")]
pub struct LoraScale(f32);

impl LoraScale {
    /// Creates a scale from a finite value.
    ///
    /// # Errors
    ///
    /// Returns [`LoraScaleError`] when `value` is NaN or infinite.
    ///
    /// # Examples
    ///
    /// ```
    /// use qmt_llama_cpp::LoraScale;
    ///
    /// # fn main() -> Result<(), qmt_llama_cpp::LoraScaleError> {
    /// let scale = LoraScale::new(0.5)?;
    /// assert_eq!(scale.get(), 0.5);
    /// assert!(LoraScale::new(f32::NAN).is_err());
    /// # Ok(())
    /// # }
    /// ```
    pub const fn new(value: f32) -> Result<Self, LoraScaleError> {
        if value.is_finite() {
            Ok(Self(value))
        } else {
            Err(LoraScaleError { value: Some(value) })
        }
    }

    /// Returns the scale as an `f32`.
    #[must_use]
    pub const fn get(self) -> f32 {
        self.0
    }

    /// Returns `true` when the scale is zero, so the adapter is not applied.
    #[must_use]
    pub const fn is_disabled(self) -> bool {
        // `0` is a user-written sentinel, not a computed value; `-0.0 == 0.0`.
        self.0 == 0.0
    }
}

impl Default for LoraScale {
    fn default() -> Self {
        Self(1.0)
    }
}

impl TryFrom<f32> for LoraScale {
    type Error = LoraScaleError;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

/// `None` stands for a JSON `null`, which is what a TOML `nan`/`inf` becomes
/// once it reaches the provider as JSON.
impl TryFrom<Option<f32>> for LoraScale {
    type Error = LoraScaleError;

    fn try_from(value: Option<f32>) -> Result<Self, Self::Error> {
        value.map_or(Err(LoraScaleError { value: None }), Self::new)
    }
}

impl From<LoraScale> for f32 {
    fn from(scale: LoraScale) -> Self {
        scale.get()
    }
}

impl JsonSchema for LoraScale {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "LoraScale".into()
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "number",
            "default": 1.0,
            "description": "LoRA adapter strength: a finite number. 0 disables the adapter."
        })
    }
}

/// A LoRA scale that is not a finite number.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error(
    "invalid LoRA scale {}: must be a finite number",
    .value.map_or_else(|| "null".to_owned(), |v| v.to_string())
)]
pub struct LoraScaleError {
    /// `None` when the input was `null`.
    value: Option<f32>,
}

/// One LoRA adapter to load with the base model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct LoraAdapterConfig {
    /// Local GGUF path or Hugging Face `<repo>:<selector>`, resolved like `model`.
    pub path: String,
    /// Adapter strength. Defaults to `1.0`; `0` keeps the adapter loaded but
    /// does not apply it.
    #[serde(default)]
    pub scale: LoraScale,
}

impl LoraAdapterConfig {
    /// Creates an adapter entry with the default scale of `1.0`.
    #[must_use]
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            scale: LoraScale::default(),
        }
    }

    /// Sets the adapter strength.
    #[must_use]
    pub const fn with_scale(mut self, scale: LoraScale) -> Self {
        self.scale = scale;
        self
    }
}

impl LlamaCppConfig {
    /// Creates a config for `model` with every other option unset.
    ///
    /// Set options with struct-update syntax, which keeps working when new
    /// options are added:
    ///
    /// ```
    /// use qmt_llama_cpp::LlamaCppConfig;
    ///
    /// let cfg = LlamaCppConfig {
    ///     n_ctx: Some(4096),
    ///     max_tokens: Some(256),
    ///     ..LlamaCppConfig::new("/models/base.gguf")
    /// };
    /// assert_eq!(cfg.model, "/models/base.gguf");
    /// assert!(cfg.lora.is_empty());
    /// ```
    #[must_use]
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            ..Self::default()
        }
    }
}

impl LlamaCppConfig {
    /// Parse a JSON config. Beyond serde's checks, `shards` and its alias `ple` together are
    /// rejected here: serde folds an alias into its field and cannot name both.
    pub(crate) fn from_json(raw: &str) -> Result<Self, querymt::error::LLMError> {
        let value: serde_json::Value = serde_json::from_str(raw)?;
        if let Some(map) = value.as_object()
            && map.contains_key("shards")
            && map.contains_key("ple")
        {
            return Err(querymt::error::LLMError::InvalidRequest(
                "`shards` and `ple` are the same option: set only one of them".to_owned(),
            ));
        }
        Ok(serde_json::from_value(value)?)
    }

    /// Checks that need no network, disk or backend. They run before anything is downloaded.
    pub(crate) fn validate_load_options(&self) -> Result<(), querymt::error::LLMError> {
        let invalid = |msg: String| querymt::error::LLMError::InvalidRequest(msg);
        // A config parsed from JSON is checked while deserializing; one built in code is not.
        parse_override_tensor(&self.override_tensor).map_err(invalid)?;
        if let Some(revision) = &self.revision {
            querymt_provider_common::validate_hf_revision(revision)
                .map_err(|e| invalid(e.to_string()))?;
        }
        if let Some(speculative) = &self.speculative {
            speculative.check_model().map_err(invalid)?;
            speculative.params(None).map_err(invalid)?;
        }
        if self.lazy_mode == Some(LazyMode::On)
            && let Some(mode) = self.load_mode
            && !mode.maps_the_file()
        {
            return Err(invalid(format!(
                "lazy_mode = \"on\" needs a memory-mapped load_mode: on-demand reading \
                 requires `mmap`, `mmap+mlock` or `auto`, but load_mode is {}",
                serde_json::to_value(mode)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
            )));
        }
        if self.cpu_moe == Some(true) && self.n_cpu_moe.is_some() {
            return Err(invalid(
                "`cpu_moe = true` already keeps the experts of every layer on the CPU: set \
                 either `cpu_moe` or `n_cpu_moe`, not both"
                    .to_owned(),
            ));
        }
        if let Some(share) = self.moe_cache_cpu_share
            && !(share.is_finite() && (0.0..=1.0).contains(&share))
        {
            return Err(invalid(format!(
                "moe_cache_cpu_share must be between 0.0 and 1.0, got {share}"
            )));
        }
        if self.moe_cache_fit == Some(true) && self.moe_cache_mib == Some(0) {
            return Err(invalid(
                "`moe_cache_fit = true` cannot be combined with `moe_cache_mib = 0`: 0 turns the \
                 MoE cache off, while llama.cpp reads a size of 0 as \"not given\" and would \
                 choose one. Remove `moe_cache_mib` to let the fit choose the size, or set a size \
                 above 0 to keep it"
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

/// How a model is distributed across devices. See [`LlamaCppConfig::split_mode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SplitMode {
    /// Use a single device (`main_gpu`).
    None,
    /// Split layers and KV cache across devices (llama.cpp default).
    Layer,
    /// Split layers and KV cache across devices, using tensor parallelism
    /// where supported.
    Row,
    /// Experimental tensor parallelism across devices.
    Tensor,
}

impl From<SplitMode> for llama_cpp_2::model::params::LlamaSplitMode {
    fn from(mode: SplitMode) -> Self {
        match mode {
            SplitMode::None => Self::None,
            SplitMode::Layer => Self::Layer,
            SplitMode::Row => Self::Row,
            SplitMode::Tensor => Self::Tensor,
        }
    }
}

/// Grammar engine for tool calls. See [`LlamaCppConfig::grammar_backend`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GrammarBackend {
    /// llama.cpp GBNF grammar sampler.
    Gbnf,
    /// llguidance token-trie matcher.
    #[default]
    Llguidance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SpeculativeType {
    /// Multi-token prediction using bundled tensors or a sidecar model.
    /// `draft-mtp` is llama.cpp's `--spec-type` spelling.
    #[serde(alias = "draft-mtp")]
    Mtp,
    /// DFlash block-diffusion drafting with any DFlash-family draft model, run with the driver
    /// its head selects. Needs `speculative.model`. `draft-dflash` is llama.cpp's spelling.
    #[serde(alias = "draft-dflash")]
    Dflash,
    /// DFlash with a selector head. Needs a DFlash2 draft in `speculative.model`.
    /// `draft-dflash2` is llama.cpp's spelling.
    #[serde(alias = "draft-dflash2")]
    Dflash2,
}

impl SpeculativeType {
    /// The spelling used in configuration and messages.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Mtp => "mtp",
            Self::Dflash => "dflash",
            Self::Dflash2 => "dflash2",
        }
    }

    /// Whether the drafter is a separate DFlash-family GGUF.
    pub(crate) fn is_dflash(self) -> bool {
        matches!(self, Self::Dflash | Self::Dflash2)
    }

    pub(crate) fn kind(self) -> llama_cpp_2::speculative::SpeculativeKind {
        use llama_cpp_2::speculative::SpeculativeKind;
        match self {
            Self::Mtp => SpeculativeKind::Mtp,
            Self::Dflash => SpeculativeKind::Dflash,
            Self::Dflash2 => SpeculativeKind::Dflash2,
        }
    }
}

impl std::fmt::Display for SpeculativeType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct SpeculativeConfig {
    /// Speculative decoding implementation: `mtp`, `dflash` or `dflash2`.
    #[serde(rename = "type", deserialize_with = "deserialize_speculative_type")]
    pub kind: SpeculativeType,
    /// Draft model. Optional MTP sidecar (if omitted, bundled MTP tensors are used); required
    /// for `dflash` and `dflash2`, whose drafts are separate GGUF files.
    pub model: Option<String>,
    /// Maximum number of draft tokens proposed per step. Defaults to 3 for `mtp`, and to the
    /// draft's trained block size minus one for `dflash` and `dflash2`, which is also the
    /// largest value they accept (a larger one is clamped).
    pub n_max: Option<u32>,
    /// Minimum useful draft length. Defaults to 0.
    pub n_min: Option<u32>,
    /// Minimum draft-token probability. Defaults to 0.0.
    pub p_min: Option<f32>,
    /// GPU layers for a sidecar model. Defaults to the target model setting.
    pub n_gpu_layers: Option<u32>,
    /// Device used for a sidecar model, as an index into the target's
    /// selected `devices` list. A sidecar is small, so it is always loaded on
    /// a single device rather than split. Defaults to the target's `main_gpu`.
    pub main_gpu: Option<u32>,
    /// Sample drafts at the request's temperature and verify them by rejection sampling
    /// instead of sample-and-match. Defaults to `false`. Only requests with a temperature
    /// above 0 and no grammar use it.
    #[serde(default, deserialize_with = "deserialize_probabilistic")]
    pub probabilistic: Option<bool>,
}

/// A configured `n_max` that was lowered to what the DFlash draft supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NMaxClamp {
    pub(crate) requested: u32,
    pub(crate) limit: u32,
}

impl SpeculativeConfig {
    /// Whether MTP should use the tensors bundled in the target GGUF.
    ///
    /// True only when no sidecar model is configured; llama-cpp-2 keeps
    /// `load_mtp` disabled by default, so the provider must opt in when the
    /// target model is loaded. Always false for the DFlash types, which need a sidecar.
    pub(crate) fn uses_bundled_mtp(&self) -> bool {
        self.kind == SpeculativeType::Mtp && self.model.is_none()
    }

    /// Whether drafts are verified by rejection when the request allows it.
    pub(crate) fn probabilistic(&self) -> bool {
        self.probabilistic.unwrap_or(false)
    }

    /// A DFlash type needs its draft model: there is no bundled fallback.
    pub(crate) fn check_model(&self) -> Result<(), String> {
        if self.kind.is_dflash() && self.model.is_none() {
            return Err(format!(
                "speculative.model is required for speculative.type = \"{}\": \
                 DFlash drafts are separate GGUF files",
                self.kind
            ));
        }
        Ok(())
    }

    /// The parameters of the drafter, and the clamp when a DFlash `n_max` was lowered.
    ///
    /// `block_size` is the trained block size of the DFlash draft
    /// (`LlamaModel::dflash_block_size`). At most `block_size - 1` tokens are drafted, so that
    /// is the default `n_max` and its limit. Without a block size (a check of the
    /// configuration, before any model is loaded) the DFlash default and limit are unknown and
    /// skipped.
    pub(crate) fn params(
        &self,
        block_size: Option<u32>,
    ) -> Result<
        (
            llama_cpp_2::speculative::SpeculativeParams,
            Option<NMaxClamp>,
        ),
        String,
    > {
        let limit = if self.kind.is_dflash() {
            match block_size {
                Some(block) if block < 2 => {
                    return Err(format!(
                        "the {} draft model has a block size of {block}, which leaves no room to draft",
                        self.kind
                    ));
                }
                Some(block) => Some(block - 1),
                None => None,
            }
        } else {
            None
        };
        let default = match (self.kind.is_dflash(), limit) {
            (false, _) => Some(3),
            (true, limit) => limit,
        };
        let mut clamp = None;
        let n_max = match (self.n_max, default) {
            (Some(n_max), _) => match limit {
                Some(limit) if n_max > limit => {
                    clamp = Some(NMaxClamp {
                        requested: n_max,
                        limit,
                    });
                    limit
                }
                _ => n_max,
            },
            (None, Some(default)) => default,
            // A DFlash type without `n_max`, before the draft is known.
            (None, None) => 1,
        };
        let n_min = self.n_min.unwrap_or(0);
        let p_min = self.p_min.unwrap_or(0.0);
        let n_min_exceeds = n_min > n_max && !(self.n_max.is_none() && default.is_none());
        if n_max == 0
            || n_max > i32::MAX as u32
            || n_min > i32::MAX as u32
            || n_min_exceeds
            || !p_min.is_finite()
            || !(0.0..=1.0).contains(&p_min)
        {
            return Err(
                "speculative decoding requires n_max > 0, n_min <= n_max, and p_min in 0..=1"
                    .into(),
            );
        }
        let params = llama_cpp_2::speculative::SpeculativeParams::new(self.kind.kind())
            .with_n_max(n_max as i32)
            .with_n_min(n_min as i32)
            .with_p_min(p_min)
            .with_probabilistic(self.probabilistic());
        Ok((params, clamp))
    }
}

impl LlamaCppConfig {
    /// The JSON schema constraining the output, when structured output is on.
    pub(crate) fn structured_schema(&self) -> Option<&serde_json::Value> {
        self.json_schema.as_ref().and_then(|s| s.schema.as_ref())
    }

    /// The reasoning budget to enforce. A schema-constrained grammar is always
    /// active and would reject the forced end-of-reasoning marker, so no budget
    /// is applied when structured output is on.
    pub(crate) fn effective_thinking_budget(&self) -> Option<u32> {
        if self.structured_schema().is_some() {
            None
        } else {
            self.thinking_budget
        }
    }

    /// This config with a request's per-call overrides applied.
    pub(crate) fn with_overrides(&self, options: GenerationOptions) -> Self {
        let mut cfg = self.clone();
        if let Some(max_tokens) = options.max_tokens {
            cfg.max_tokens = Some(max_tokens);
        }
        if let Some(effort) = options.reasoning_effort {
            cfg.reasoning_effort = Some(effort);
        }
        cfg
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LlamaCppLogMode {
    Stderr,
    Tracing,
    Off,
}

/// Flash attention policy for llama.cpp context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FlashAttentionPolicy {
    /// Let llama.cpp decide based on backend capabilities.
    Auto,
    /// Explicitly enable flash attention.
    Enabled,
    /// Explicitly disable flash attention.
    Disabled,
}

#[cfg(test)]
mod tests {
    use llama_cpp_2::speculative::SpeculativeKind;

    use super::{
        CpuExperts, FFN_EXPS_REGEX, FittedContext, GrammarBackend, LazyMode, LlamaCppConfig,
        LoadMode, LoraScale, NMaxClamp, SpeculativeConfig, SpeculativeType,
    };

    fn parse_json(lora: &str) -> Result<LlamaCppConfig, serde_json::Error> {
        serde_json::from_str(&format!(r#"{{"model": "m.gguf", "lora": {lora}}}"#))
    }

    /// Keep in sync with the "LoRA adapters" section of
    /// `docs/docs/core/available-providers.md`.
    const DOCUMENTED_LORA_EXAMPLE: &str = r#"
model = "/models/base.gguf"
lora = [{ path = "/models/style-lora.gguf", scale = 0.8 }]
"#;

    #[test]
    fn documented_lora_example_parses() {
        let cfg: LlamaCppConfig = toml::from_str(DOCUMENTED_LORA_EXAMPLE).unwrap();
        assert_eq!(cfg.lora.len(), 1);
        assert_eq!(cfg.lora[0].path, "/models/style-lora.gguf");
        assert_eq!(cfg.lora[0].scale.get(), 0.8);
        let docs = include_str!("../../../../docs/docs/core/available-providers.md");
        assert!(
            docs.contains(r#"lora = [{ path = "/models/style-lora.gguf", scale = 0.8 }]"#),
            "the docs example drifted from DOCUMENTED_LORA_EXAMPLE"
        );
    }

    #[test]
    fn lora_omitted_keeps_the_base_model() {
        let cfg: LlamaCppConfig = serde_json::from_str(r#"{"model": "m.gguf"}"#).unwrap();
        assert!(cfg.lora.is_empty());
        let json = serde_json::to_value(&cfg).unwrap();
        assert!(json.get("lora").is_none(), "empty lora must be omitted");
    }

    #[test]
    fn adapter_scale_defaults_to_one() {
        let cfg = parse_json(r#"[{"path": "/models/style.gguf"}]"#).unwrap();
        assert_eq!(cfg.lora[0].scale.get(), 1.0);
        let cfg = parse_json(r#"[{"path": "/models/style.gguf", "scale": -0.5}]"#).unwrap();
        assert_eq!(cfg.lora[0].scale.get(), -0.5);
    }

    #[test]
    fn unknown_adapter_key_rejected() {
        let err = parse_json(r#"[{"path": "/models/style.gguf", "weight": 0.5}]"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("weight"), "{err}");
    }

    #[test]
    fn non_finite_adapter_scale_rejected() {
        for literal in ["nan", "inf", "-inf"] {
            let src = format!(
                "model = \"m.gguf\"\nlora = [{{ path = \"/models/style.gguf\", scale = {literal} }}]"
            );
            let err = toml::from_str::<LlamaCppConfig>(&src)
                .unwrap_err()
                .to_string();
            assert!(err.contains("must be a finite number"), "{literal}: {err}");
        }
        let err = parse_json(r#"[{"path": "/models/style.gguf", "scale": null}]"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("must be a finite number"), "{err}");
        assert!(LoraScale::new(f32::NAN).is_err());
    }

    #[test]
    fn grammar_backend_rejects_unknown_value() {
        let err = serde_json::from_value::<super::LlamaCppConfig>(serde_json::json!({
            "model": "test.gguf", "grammar_backend": "fast"
        }))
        .unwrap_err()
        .to_string();
        assert!(err.contains("fast") && err.contains("llguidance"), "{err}");
        let ok: super::LlamaCppConfig = serde_json::from_value(serde_json::json!({
            "model": "test.gguf", "grammar_backend": "gbnf"
        }))
        .unwrap();
        assert_eq!(ok.grammar_backend, Some(GrammarBackend::Gbnf));
        assert_eq!(GrammarBackend::default(), GrammarBackend::Llguidance);
    }

    #[test]
    fn portable_instruction_hints_preserve_text_for_local_models() {
        let config: super::LlamaCppConfig = serde_json::from_value(serde_json::json!({
            "model": "test.gguf",
            "system": ["legacy", {"text": "stable", "cache": {"ephemeral": {"ttl_seconds": 1800}}}]
        }))
        .unwrap();
        assert_eq!(config.system, ["legacy", "stable"]);
    }

    #[test]
    fn request_overrides_replace_configured_cap_and_effort() {
        use querymt::chat::{GenerationOptions, ReasoningEffort};
        let config: super::LlamaCppConfig = serde_json::from_value(serde_json::json!({
            "model": "test.gguf", "max_tokens": 100, "reasoning_effort": "high"
        }))
        .unwrap();

        let unchanged = config.with_overrides(GenerationOptions::NONE);
        assert_eq!(unchanged.max_tokens, Some(100));
        assert_eq!(unchanged.reasoning_effort, Some(ReasoningEffort::High));

        let overridden = config.with_overrides(
            GenerationOptions::NONE
                .with_max_tokens(4096)
                .with_reasoning_effort(ReasoningEffort::Low),
        );
        assert_eq!(overridden.max_tokens, Some(4096));
        assert_eq!(overridden.reasoning_effort, Some(ReasoningEffort::Low));
    }

    #[test]
    fn structured_schema_disables_thinking_budget() {
        let plain: super::LlamaCppConfig = serde_json::from_value(serde_json::json!({
            "model": "test.gguf", "thinking_budget": 128
        }))
        .unwrap();
        assert!(plain.structured_schema().is_none());
        assert_eq!(plain.effective_thinking_budget(), Some(128));

        let structured: super::LlamaCppConfig = serde_json::from_value(serde_json::json!({
            "model": "test.gguf",
            "thinking_budget": 128,
            "json_schema": {
                "name": "out",
                "schema": {"type": "object"},
                "strict": true
            }
        }))
        .unwrap();
        assert!(structured.structured_schema().is_some());
        assert_eq!(structured.effective_thinking_budget(), None);

        let schemaless: super::LlamaCppConfig = serde_json::from_value(serde_json::json!({
            "model": "test.gguf",
            "thinking_budget": 128,
            "json_schema": {"name": "out", "schema": null, "strict": null}
        }))
        .unwrap();
        assert_eq!(schemaless.effective_thinking_budget(), Some(128));
    }

    /// Keep in sync with the "Load options" section of
    /// `docs/docs/core/available-providers.md`.
    const DOCUMENTED_LOAD_OPTIONS_EXAMPLE: &str = r#"
model = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL"
speculative = { type = "draft-mtp", n_max = 2 }
override_tensor = ["per_layer_token_embd=CPU"]
load_mode = "mmap"
lazy_mode = "on"
shards = ["hf:unsloth/Qwen4-35B-A3B-GGUF:engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file"]
moe_cache_mib = 4096
"#;

    #[test]
    fn documented_load_options_example_parses() {
        let cfg: LlamaCppConfig = toml::from_str(DOCUMENTED_LOAD_OPTIONS_EXAMPLE).unwrap();
        assert_eq!(cfg.load_mode, Some(LoadMode::Mmap));
        assert_eq!(cfg.lazy_mode, Some(LazyMode::On));
        assert_eq!(cfg.override_tensor, ["per_layer_token_embd=CPU"]);
        assert_eq!(
            cfg.shards,
            ["hf:unsloth/Qwen4-35B-A3B-GGUF:engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file"]
        );
        assert_eq!(cfg.moe_cache_mib, Some(4096));
        let speculative = cfg.speculative.as_ref().unwrap();
        assert_eq!(speculative.kind, SpeculativeType::Mtp);
        assert_eq!(speculative.n_max, Some(2));
        // The documented values pass the checks that run before any download.
        cfg.validate_load_options().unwrap();

        let docs = include_str!("../../../../docs/docs/core/available-providers.md");
        for line in DOCUMENTED_LOAD_OPTIONS_EXAMPLE.trim().lines() {
            assert!(
                docs.contains(line),
                "the docs example drifted from DOCUMENTED_LOAD_OPTIONS_EXAMPLE: {line}"
            );
        }
    }

    /// Keep in sync with the "Load options" section of
    /// `docs/docs/core/available-providers.md`.
    const DOCUMENTED_MOE_CACHE_EXAMPLE: &str = r#"
model = "ggml-org/Qwen4-35B-A3B-GGUF:Q4_K_M"
cpu_moe = true
moe_cache_mib = 3000
"#;

    #[test]
    fn documented_moe_cache_example_parses() {
        let cfg: LlamaCppConfig = toml::from_str(DOCUMENTED_MOE_CACHE_EXAMPLE).unwrap();
        assert_eq!(CpuExperts::from_config(&cfg), CpuExperts::All);
        assert_eq!(cfg.moe_cache_mib, Some(3000));
        cfg.validate_load_options().unwrap();

        let docs = include_str!("../../../../docs/docs/core/available-providers.md");
        for line in DOCUMENTED_MOE_CACHE_EXAMPLE.trim().lines() {
            assert!(
                docs.contains(line),
                "the docs example drifted from DOCUMENTED_MOE_CACHE_EXAMPLE: {line}"
            );
        }
    }

    /// Keep in sync with the "MoE cache fit" section of
    /// `docs/docs/core/available-providers.md`.
    const DOCUMENTED_MOE_CACHE_FIT_EXAMPLE: &str = r#"
model = "unsloth/GLM-5.3-Flash-GGUF:UD-IQ1_S"
n_ctx = 65536
moe_cache_fit = true
fit_margin_mib = 2816
"#;

    #[test]
    fn documented_moe_cache_fit_example_parses() {
        let cfg: LlamaCppConfig = toml::from_str(DOCUMENTED_MOE_CACHE_FIT_EXAMPLE).unwrap();
        assert_eq!(cfg.moe_cache_fit, Some(true));
        assert_eq!(cfg.n_ctx, Some(65_536));
        assert_eq!(cfg.fit_margin_mib, Some(2816));
        cfg.validate_load_options().unwrap();

        let docs = include_str!("../../../../docs/docs/core/available-providers.md");
        assert!(docs.contains("#### MoE cache fit"));
        for line in DOCUMENTED_MOE_CACHE_FIT_EXAMPLE.trim().lines() {
            assert!(
                docs.contains(line),
                "the docs example drifted from DOCUMENTED_MOE_CACHE_FIT_EXAMPLE: {line}"
            );
        }
    }

    #[test]
    fn documented_load_options_are_in_the_option_table() {
        let docs = include_str!("../../../../docs/docs/core/available-providers.md");
        for key in [
            "load_mode",
            "lazy_mode",
            "override_tensor",
            "shards",
            "moe_cache_mib",
            "moe_cache_cpu_share",
            "cpu_moe",
            "n_cpu_moe",
            "no_host",
            "check_tensors",
            "repack",
            "moe_cache_fit",
            "speculative",
        ] {
            assert!(
                docs.contains(&format!("| `{key}` |")),
                "`{key}` is missing from the option table"
            );
        }
        assert!(docs.contains("`fit = false`") && docs.contains("speculative.model"));
        // The keys of the `speculative` row, including the probabilistic verification.
        for key in [
            "`dflash2`",
            "`probabilistic` (bool",
            "`n_max`",
            "`draft-dflash2`",
        ] {
            assert!(
                docs.contains(key),
                "{key} is missing from the speculative row"
            );
        }
    }

    fn parse(extra: &str) -> Result<LlamaCppConfig, serde_json::Error> {
        serde_json::from_str(&format!(r#"{{"model": "m.gguf", {extra}}}"#))
    }

    #[test]
    fn load_mode_unset_keeps_the_llama_cpp_default() {
        let cfg: LlamaCppConfig = serde_json::from_str(r#"{"model": "m.gguf"}"#).unwrap();
        assert_eq!(cfg.load_mode, None);
        let json = serde_json::to_value(&cfg).unwrap();
        assert!(json.get("load_mode").is_none_or(serde_json::Value::is_null));
    }

    #[test]
    fn load_mode_with_mlock_spelling_is_accepted() {
        let cfg = parse(r#""load_mode": "mmap+mlock""#).unwrap();
        assert_eq!(cfg.load_mode, Some(LoadMode::MmapMlock));
        for (name, mode) in [
            ("auto", LoadMode::Auto),
            ("none", LoadMode::None),
            ("mmap", LoadMode::Mmap),
            ("mlock", LoadMode::Mlock),
            ("dio", LoadMode::Dio),
        ] {
            let cfg = parse(&format!(r#""load_mode": "{name}""#)).unwrap();
            assert_eq!(cfg.load_mode, Some(mode), "{name}");
        }
        // The spelling survives a round trip.
        let json = serde_json::to_value(&cfg).unwrap();
        assert_eq!(json["load_mode"], "mmap+mlock");
    }

    #[test]
    fn unknown_load_mode_rejected() {
        let err = parse(r#""load_mode": "fast""#).unwrap_err().to_string();
        for expected in [
            "load_mode",
            "fast",
            "auto",
            "none",
            "mmap",
            "mlock",
            "mmap+mlock",
            "dio",
        ] {
            assert!(err.contains(expected), "missing {expected:?} in {err}");
        }
    }

    #[test]
    fn lazy_mode_unset_keeps_the_llama_cpp_default() {
        let cfg: LlamaCppConfig = serde_json::from_str(r#"{"model": "m.gguf"}"#).unwrap();
        assert_eq!(cfg.lazy_mode, None);
        for (name, mode) in [
            ("on", LazyMode::On),
            ("auto", LazyMode::Auto),
            ("off", LazyMode::Off),
        ] {
            let cfg = parse(&format!(r#""lazy_mode": "{name}""#)).unwrap();
            assert_eq!(cfg.lazy_mode, Some(mode), "{name}");
        }
    }

    #[test]
    fn unknown_lazy_mode_rejected() {
        let err = parse(r#""lazy_mode": "yes""#).unwrap_err().to_string();
        for expected in ["lazy_mode", "yes", "on", "auto", "off"] {
            assert!(err.contains(expected), "missing {expected:?} in {err}");
        }
    }

    #[test]
    fn override_entry_without_separator_rejected() {
        let err = parse(r#""override_tensor": ["per_layer_token_embd"]"#)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("override_tensor[0]") && err.contains("<pattern>=<buffer type>"),
            "{err}"
        );
        // The index names the offending entry.
        let err = parse(r#""override_tensor": ["a=CPU", "b"]"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("override_tensor[1]"), "{err}");
        for bad in ["=CPU", "x="] {
            let err = parse(&format!(r#""override_tensor": ["{bad}"]"#))
                .unwrap_err()
                .to_string();
            assert!(err.contains("override_tensor[0]"), "{bad}: {err}");
        }
    }

    #[test]
    fn override_entries_split_at_the_last_separator() {
        let cfg =
            parse(r#""override_tensor": ["per_layer_token_embd=CPU", "blk\\.(?=0)\\..*=CUDA0"]"#)
                .unwrap();
        assert_eq!(
            super::parse_override_tensor(&cfg.override_tensor).unwrap(),
            vec![
                ("per_layer_token_embd".to_owned(), "CPU".to_owned()),
                ("blk\\.(?=0)\\..*".to_owned(), "CUDA0".to_owned()),
            ]
        );
    }

    #[test]
    fn override_omitted_changes_no_placement() {
        let cfg: LlamaCppConfig = serde_json::from_str(r#"{"model": "m.gguf"}"#).unwrap();
        assert!(cfg.override_tensor.is_empty());
        let json = serde_json::to_value(&cfg).unwrap();
        assert!(json.get("override_tensor").is_none());
    }

    #[test]
    fn ple_alias_is_accepted() {
        let cfg = parse(r#""ple": ["/models/engram-Q8_0.gguf_file"]"#).unwrap();
        assert_eq!(cfg.shards, ["/models/engram-Q8_0.gguf_file"]);
        let cfg = parse(r#""shards": ["/models/engram-Q8_0.gguf_file"]"#).unwrap();
        assert_eq!(cfg.shards, ["/models/engram-Q8_0.gguf_file"]);
    }

    #[test]
    fn ple_survives_schema_pruning() {
        // Schema-based pruning (`querymt::provider_config::prune_config_by_schema`) keeps only
        // the keys listed under the schema's `properties`.
        let schema = serde_json::to_value(schemars::schema_for!(LlamaCppConfig)).unwrap();
        let properties = schema["properties"].as_object().expect("properties");
        assert!(properties.contains_key("shards"));
        assert_eq!(
            properties.get("ple"),
            properties.get("shards"),
            "`ple` is declared like `shards`, so pruning keeps it"
        );
    }

    /// `revision` becomes a path in the Hugging Face cache: it is checked before anything is
    /// resolved or downloaded.
    #[test]
    fn revision_is_validated_before_loading() {
        let with = |revision: &str| LlamaCppConfig {
            model: "m.gguf".into(),
            revision: Some(revision.into()),
            ..LlamaCppConfig::default()
        };
        let err = with("../../etc")
            .validate_load_options()
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid Hugging Face revision"), "{err}");
        assert!(with("refs/pr/5").validate_load_options().is_ok());
    }

    #[test]
    fn override_tensor_built_in_code_is_validated() {
        let cfg = LlamaCppConfig {
            model: "m.gguf".into(),
            override_tensor: vec!["a=CPU".into(), "missing_buffer_type".into()],
            ..LlamaCppConfig::default()
        };
        let err = cfg.validate_load_options().unwrap_err().to_string();
        assert!(err.contains("override_tensor[1]"), "{err}");
        let cfg = LlamaCppConfig {
            override_tensor: vec!["a=CPU".into()],
            ..cfg
        };
        assert!(cfg.validate_load_options().is_ok());
    }

    #[test]
    fn moe_cache_unset_is_disabled() {
        let cfg: LlamaCppConfig = serde_json::from_str(r#"{"model": "m.gguf"}"#).unwrap();
        assert_eq!(cfg.moe_cache_mib, None);
        assert_eq!(cfg.moe_cache_cpu_share, None);
        let cfg = parse(r#""moe_cache_mib": 4096, "moe_cache_cpu_share": 0.5"#).unwrap();
        assert_eq!(cfg.moe_cache_mib, Some(4096));
        assert_eq!(cfg.moe_cache_cpu_share, Some(0.5));
        // Negative and non-integer sizes are not accepted.
        assert!(parse(r#""moe_cache_mib": -1"#).is_err());
        assert!(parse(r#""moe_cache_mib": 1.5"#).is_err());
    }

    #[test]
    fn cpu_moe_options_default_to_off() {
        let cfg: LlamaCppConfig = serde_json::from_str(r#"{"model": "m.gguf"}"#).unwrap();
        assert_eq!(
            (cfg.cpu_moe, cfg.n_cpu_moe, cfg.no_host),
            (None, None, None)
        );
        assert_eq!(CpuExperts::from_config(&cfg), CpuExperts::None);
        let cfg = parse(r#""cpu_moe": true, "no_host": true"#).unwrap();
        assert_eq!(CpuExperts::from_config(&cfg), CpuExperts::All);
        assert_eq!(cfg.no_host, Some(true));
        // Negative and non-integer layer counts are not accepted.
        assert!(parse(r#""n_cpu_moe": -1"#).is_err());
        assert!(parse(r#""n_cpu_moe": 1.5"#).is_err());
    }

    #[test]
    fn cpu_experts_expand_like_llama_cpp() {
        assert_eq!(CpuExperts::None.patterns().count(), 0);
        assert_eq!(
            CpuExperts::All.patterns().collect::<Vec<_>>(),
            [FFN_EXPS_REGEX]
        );
        assert_eq!(
            CpuExperts::FirstLayers(2).patterns().collect::<Vec<_>>(),
            [
                r"blk\.0\.ffn_(up|down|gate|gate_up)_(ch|)exps",
                r"blk\.1\.ffn_(up|down|gate|gate_up)_(ch|)exps",
            ]
        );
        let n = |n| CpuExperts::from_config(&parse(&format!(r#""n_cpu_moe": {n}"#)).unwrap());
        assert_eq!(n(0), CpuExperts::None);
        assert_eq!(n(3), CpuExperts::FirstLayers(3));
        // `cpu_moe = false` leaves `n_cpu_moe` in charge.
        let cfg = parse(r#""cpu_moe": false, "n_cpu_moe": 4"#).unwrap();
        assert_eq!(CpuExperts::from_config(&cfg), CpuExperts::FirstLayers(4));
        assert!(cfg.validate_load_options().is_ok());
    }

    #[test]
    fn cpu_moe_with_n_cpu_moe_is_rejected() {
        let cfg = parse(r#""cpu_moe": true, "n_cpu_moe": 8"#).unwrap();
        let err = cfg.validate_load_options().unwrap_err().to_string();
        assert!(
            err.contains("cpu_moe") && err.contains("n_cpu_moe"),
            "{err}"
        );
    }

    #[test]
    fn draft_mtp_spelling_selects_mtp() {
        let cfg = parse(r#""speculative": {"type": "draft-mtp", "n_max": 2}"#).unwrap();
        let spec = cfg.speculative.unwrap();
        assert_eq!(spec.kind, SpeculativeType::Mtp);
        assert_eq!(spec.n_max, Some(2));
        let cfg = parse(r#""speculative": {"type": "mtp"}"#).unwrap();
        assert_eq!(cfg.speculative.unwrap().kind, SpeculativeType::Mtp);
    }

    #[test]
    fn load_option_checks_run_without_a_backend() {
        let lazy_on = |load: &str| {
            let load = if load.is_empty() {
                String::new()
            } else {
                format!(r#", "load_mode": "{load}""#)
            };
            let cfg = parse(&format!(r#""lazy_mode": "on"{load}"#)).unwrap();
            cfg.validate_load_options()
        };
        for ok in ["", "auto", "mmap", "mmap+mlock"] {
            assert!(lazy_on(ok).is_ok(), "{ok}");
        }
        for bad in ["none", "mlock", "dio"] {
            let err = lazy_on(bad).unwrap_err().to_string();
            assert!(
                err.contains("lazy_mode") && err.contains("load_mode") && err.contains(bad),
                "{bad}: {err}"
            );
        }
        for share in ["1.5", "-0.1"] {
            let cfg = parse(&format!(r#""moe_cache_cpu_share": {share}"#)).unwrap();
            let err = cfg.validate_load_options().unwrap_err().to_string();
            assert!(
                err.contains("moe_cache_cpu_share") && err.contains("0.0") && err.contains("1.0"),
                "{err}"
            );
        }
        let cfg = parse(r#""moe_cache_cpu_share": 1.0"#).unwrap();
        assert!(cfg.validate_load_options().is_ok());
    }

    #[test]
    fn shards_and_ple_together_are_rejected_at_parse() {
        let err =
            LlamaCppConfig::from_json(r#"{"model": "m.gguf", "shards": ["a"], "ple": ["b"]}"#)
                .unwrap_err()
                .to_string();
        assert!(err.contains("shards") && err.contains("ple"), "{err}");
        assert!(LlamaCppConfig::from_json(r#"{"model": "m.gguf", "ple": ["b"]}"#).is_ok());
    }

    impl SpeculativeConfig {
        /// `type = "mtp"` with every other key unset.
        fn mtp_default() -> Self {
            Self {
                kind: SpeculativeType::Mtp,
                model: None,
                n_max: None,
                n_min: None,
                p_min: None,
                n_gpu_layers: None,
                main_gpu: None,
                probabilistic: None,
            }
        }
    }

    fn config(n_max: u32, n_min: u32, p_min: f32) -> SpeculativeConfig {
        SpeculativeConfig {
            n_max: Some(n_max),
            n_min: Some(n_min),
            p_min: Some(p_min),
            ..SpeculativeConfig::mtp_default()
        }
    }

    #[test]
    fn speculative_params_validate_bounds() {
        assert!(config(3, 0, 0.0).params(None).is_ok());
        assert!(config(0, 0, 0.0).params(None).is_err());
        assert!(config(3, 4, 0.0).params(None).is_err());
        assert!(config(3, 0, -0.1).params(None).is_err());
        assert!(config(3, 0, 1.1).params(None).is_err());
        assert!(config(i32::MAX as u32 + 1, 0, 0.0).params(None).is_err());
    }

    fn dflash(kind: SpeculativeType, n_max: Option<u32>) -> SpeculativeConfig {
        SpeculativeConfig {
            kind,
            model: Some("/models/draft.gguf".into()),
            n_max,
            ..SpeculativeConfig::mtp_default()
        }
    }

    /// llama-cpp-speculative-decoding / DFlash draft length defaults to the block
    #[test]
    fn dflash_draft_length_defaults_to_the_block() {
        let (params, clamp) = dflash(SpeculativeType::Dflash, None)
            .params(Some(16))
            .unwrap();
        assert_eq!(params.n_max(), 15);
        assert_eq!(clamp, None);
        assert_eq!(params.kind(), SpeculativeKind::Dflash);
    }

    /// llama-cpp-speculative-decoding / Large DFlash draft length clamped
    #[test]
    fn large_dflash_draft_length_clamped() {
        let (params, clamp) = dflash(SpeculativeType::Dflash2, Some(64))
            .params(Some(16))
            .unwrap();
        assert_eq!(params.n_max(), 15);
        assert_eq!(
            clamp,
            Some(NMaxClamp {
                requested: 64,
                limit: 15
            })
        );
        // A value within the limit is kept, and reports no clamp.
        let (params, clamp) = dflash(SpeculativeType::Dflash2, Some(7))
            .params(Some(16))
            .unwrap();
        assert_eq!((params.n_max(), clamp), (7, None));
        // A block that leaves no room to draft is an error, not an `n_max` of 0.
        assert!(
            dflash(SpeculativeType::Dflash, None)
                .params(Some(1))
                .is_err()
        );
    }

    /// llama-cpp-speculative-decoding / MTP draft length default kept
    #[test]
    fn mtp_draft_length_default_kept() {
        let cfg = SpeculativeConfig::mtp_default();
        let (params, clamp) = cfg.params(None).unwrap();
        assert_eq!((params.n_max(), clamp), (3, None));
        assert_eq!(params.kind(), SpeculativeKind::Mtp);
        // The draft's block size means nothing to MTP.
        let (params, _) = cfg.params(Some(16)).unwrap();
        assert_eq!(params.n_max(), 3);
    }

    /// The configuration check has no draft yet: the DFlash default and limit are skipped.
    #[test]
    fn dflash_config_check_skips_the_block_default() {
        assert!(dflash(SpeculativeType::Dflash, None).params(None).is_ok());
        let with_min = SpeculativeConfig {
            n_min: Some(4),
            ..dflash(SpeculativeType::Dflash, None)
        };
        assert!(with_min.params(None).is_ok());
        // The same `n_min` against a small block is an error once the block is known.
        assert!(with_min.params(Some(4)).is_err());
        assert!(
            dflash(SpeculativeType::Dflash, Some(0))
                .params(None)
                .is_err()
        );
    }

    fn toml_speculative(table: &str) -> Result<LlamaCppConfig, toml::de::Error> {
        parse_toml(&format!("speculative = {table}"))
    }

    /// llama-cpp-speculative-decoding / dflash type accepted
    #[test]
    fn dflash_type_accepted() {
        let cfg = toml_speculative(r#"{ type = "draft-dflash", model = "/models/dflash.gguf" }"#)
            .unwrap();
        let spec = cfg.speculative.unwrap();
        assert_eq!(spec.kind, SpeculativeType::Dflash);
        assert_eq!(spec.model.as_deref(), Some("/models/dflash.gguf"));
        let cfg =
            toml_speculative(r#"{ type = "dflash", model = "/models/dflash.gguf" }"#).unwrap();
        assert_eq!(cfg.speculative.unwrap().kind, SpeculativeType::Dflash);
        let cfg =
            parse(r#""speculative": {"type": "draft-dflash", "model": "/models/dflash.gguf"}"#)
                .unwrap();
        assert_eq!(cfg.speculative.unwrap().kind, SpeculativeType::Dflash);
    }

    /// llama-cpp-speculative-decoding / dflash2 type accepted
    #[test]
    fn dflash2_type_accepted() {
        let cfg = toml_speculative(r#"{ type = "draft-dflash2", model = "/models/dflash2.gguf" }"#)
            .unwrap();
        assert_eq!(cfg.speculative.unwrap().kind, SpeculativeType::Dflash2);
        let cfg =
            toml_speculative(r#"{ type = "dflash2", model = "/models/dflash2.gguf" }"#).unwrap();
        assert_eq!(cfg.speculative.unwrap().kind, SpeculativeType::Dflash2);
    }

    /// llama-cpp-model-loading / draft-dflash2 spelling selects DFlash2
    #[test]
    fn draft_dflash2_spelling_selects_dflash2() {
        let cfg = parse(r#""speculative": {"type": "draft-dflash2", "model": "m.gguf"}"#).unwrap();
        let spec = cfg.speculative.unwrap();
        assert_eq!(spec.kind, SpeculativeType::Dflash2);
        // It is not read as plain DFlash.
        assert_ne!(spec.kind, SpeculativeType::Dflash);
        assert_eq!(spec.kind.kind(), SpeculativeKind::Dflash2);
    }

    /// llama-cpp-speculative-decoding / Unknown speculative type rejected
    #[test]
    fn unknown_speculative_type_rejected() {
        let err = toml_speculative(r#"{ type = "eagle3", model = "/models/d.gguf" }"#)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("speculative.type") && err.contains("eagle3"),
            "{err}"
        );
        let err = LlamaCppConfig::from_json(
            r#"{"model": "m", "speculative": {"type": "eagle3", "model": "/models/d.gguf"}}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("speculative.type") && err.contains("eagle3"),
            "{err}"
        );
    }

    /// llama-cpp-speculative-decoding / DFlash without a draft model rejected
    #[test]
    fn dflash_without_a_draft_model_rejected() {
        for kind in ["dflash", "dflash2"] {
            let cfg = toml_speculative(&format!(r#"{{ type = "{kind}" }}"#)).unwrap();
            let err = cfg.validate_load_options().unwrap_err();
            assert!(
                matches!(err, querymt::error::LLMError::InvalidRequest(_)),
                "{err:?}"
            );
            let err = err.to_string();
            assert!(err.contains("speculative.model"), "{err}");
            assert!(err.contains(kind), "{err}");
            assert!(err.contains("separate GGUF"), "{err}");
        }
        // With a draft, and for MTP without one, the configuration is fine.
        let ok = toml_speculative(r#"{ type = "dflash2", model = "/models/d.gguf" }"#).unwrap();
        assert!(ok.validate_load_options().is_ok());
        let mtp = toml_speculative(r#"{ type = "mtp" }"#).unwrap();
        assert!(mtp.validate_load_options().is_ok());
    }

    /// llama-cpp-speculative-decoding / Probabilistic drafting off by default
    #[test]
    fn probabilistic_drafting_off_by_default() {
        let spec = toml_speculative(r#"{ type = "mtp" }"#)
            .unwrap()
            .speculative
            .unwrap();
        assert_eq!(spec.probabilistic, None);
        assert!(!spec.probabilistic());
        assert!(!spec.params(None).unwrap().0.probabilistic());
        // The run's verification is sample-and-match, even for a sampled, unconstrained request.
        assert_eq!(
            crate::speculative::verify_mode(spec.probabilistic(), 0.8, false),
            crate::speculative::Verify::Match
        );
    }

    /// llama-cpp-speculative-decoding / Non-boolean probabilistic rejected
    #[test]
    fn non_boolean_probabilistic_rejected() {
        for value in ["\"yes\"", "1"] {
            let err = toml_speculative(&format!(r#"{{ type = "mtp", probabilistic = {value} }}"#))
                .unwrap_err()
                .to_string();
            assert!(err.contains("speculative.probabilistic"), "{err}");
            let err = LlamaCppConfig::from_json(&format!(
                r#"{{"model": "m", "speculative": {{"type": "mtp", "probabilistic": {value}}}}}"#
            ))
            .unwrap_err()
            .to_string();
            assert!(err.contains("speculative.probabilistic"), "{err}");
        }
    }

    #[test]
    fn probabilistic_true_is_read() {
        let spec = toml_speculative(r#"{ type = "mtp", probabilistic = true }"#)
            .unwrap()
            .speculative
            .unwrap();
        assert_eq!(spec.probabilistic, Some(true));
        assert!(spec.probabilistic());
        assert!(spec.params(None).unwrap().0.probabilistic());
        let spec = toml_speculative(r#"{ type = "mtp", probabilistic = false }"#)
            .unwrap()
            .speculative
            .unwrap();
        assert!(!spec.probabilistic());
    }

    #[test]
    fn memory_options_default_to_unset_and_deserialize() {
        let cfg: LlamaCppConfig = serde_json::from_str(r#"{"model": "m.gguf"}"#).unwrap();
        assert_eq!(cfg.swa_full, None);
        assert_eq!(cfg.fit, None);
        assert_eq!(cfg.fit_min_ctx, None);
        assert_eq!(cfg.fit_margin_mib, None);

        let cfg: LlamaCppConfig = serde_json::from_str(
            r#"{"model": "m.gguf", "swa_full": true, "fit": true,
                "fit_min_ctx": 8192, "fit_margin_mib": 2048}"#,
        )
        .unwrap();
        assert_eq!(cfg.swa_full, Some(true));
        assert_eq!(cfg.fit, Some(true));
        assert_eq!(cfg.fit_min_ctx, Some(8192));
        assert_eq!(cfg.fit_margin_mib, Some(2048));
    }

    fn parse_toml(config: &str) -> Result<LlamaCppConfig, toml::de::Error> {
        toml::from_str(&format!("model = \"m.gguf\"\n{config}"))
    }

    /// reuse / Prompt cache value is not a boolean
    #[test]
    fn prompt_cache_value_is_not_a_boolean() {
        let err = parse_toml("cache_prompt = \"yes\"")
            .unwrap_err()
            .to_string();
        assert!(err.contains("cache_prompt"), "{err}");
        let err = serde_json::from_str::<LlamaCppConfig>(r#"{"model": "m", "cache_prompt": 1}"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("cache_prompt"), "{err}");
        // The default is on.
        let cfg = parse_toml("").unwrap();
        assert_eq!(cfg.cache_prompt, None);
        assert!(cfg.cache_prompt_enabled());
    }

    /// The error of a config whose `key` is set to each non-boolean `values`, from JSON (the
    /// provider's own format) and from TOML.
    fn non_boolean_errors(key: &str, values: &[&str]) -> Vec<String> {
        let mut errors = Vec::new();
        for value in values {
            errors.push(
                LlamaCppConfig::from_json(&format!(r#"{{"model": "m", "{key}": {value}}}"#))
                    .unwrap_err()
                    .to_string(),
            );
            errors.push(
                parse_toml(&format!("{key} = {value}"))
                    .unwrap_err()
                    .to_string(),
            );
        }
        errors
    }

    /// llama-cpp-model-loading / Tensor validation value is not a boolean
    #[test]
    fn tensor_validation_value_is_not_a_boolean() {
        for err in non_boolean_errors("check_tensors", &["\"yes\"", "1"]) {
            assert!(err.contains("check_tensors"), "{err}");
        }
        assert_eq!(
            parse_toml("check_tensors = true").unwrap().check_tensors,
            Some(true)
        );
    }

    /// llama-cpp-model-loading / Repacking value is not a boolean
    #[test]
    fn repacking_value_is_not_a_boolean() {
        for err in non_boolean_errors("repack", &["\"off\"", "0"]) {
            assert!(err.contains("repack"), "{err}");
        }
        assert_eq!(parse_toml("repack = false").unwrap().repack, Some(false));
    }

    /// llama-cpp-moe-cache-fit / MoE cache fit value is not a boolean
    #[test]
    fn moe_cache_fit_value_is_not_a_boolean() {
        for err in non_boolean_errors("moe_cache_fit", &["\"auto\"", "1"]) {
            assert!(err.contains("moe_cache_fit"), "{err}");
        }
        assert_eq!(parse_toml("").unwrap().moe_cache_fit, None);
        assert_eq!(
            parse_toml("moe_cache_fit = true").unwrap().moe_cache_fit,
            Some(true)
        );
    }

    /// What a fit chose is not configuration: it is in neither the schema nor the JSON, and
    /// cannot be set from a config file.
    #[test]
    fn fitted_values_are_not_part_of_the_schema_or_json() {
        let schema = serde_json::to_value(schemars::schema_for!(LlamaCppConfig)).unwrap();
        let properties = schema["properties"].as_object().unwrap();
        assert!(properties.contains_key("moe_cache_fit"));
        assert!(!properties.contains_key("fitted"), "{properties:?}");
        let cfg = LlamaCppConfig {
            fitted: FittedContext {
                n_ubatch: Some(2048),
                n_threads: Some(3),
                n_threads_batch: Some(3),
            },
            ..LlamaCppConfig::new("m.gguf")
        };
        let json = serde_json::to_value(&cfg).unwrap();
        assert!(json.get("fitted").is_none(), "{json}");
        assert!(!json.to_string().contains("2048"), "{json}");
        assert!(
            parse(r#""fitted": {"n_ubatch": 2048}"#).is_err(),
            "not a config key"
        );
    }

    /// reuse / Checkpoint limit default
    #[test]
    fn checkpoint_limit_default() {
        let cfg = parse_toml("").unwrap();
        assert_eq!(cfg.ctx_checkpoints, None);
        assert_eq!(cfg.ctx_checkpoint_limit(), 32);
    }

    /// reuse / Checkpoint limit is not a non-negative integer
    #[test]
    fn checkpoint_limit_is_not_a_non_negative_integer() {
        for value in ["-1", "\"many\"", "1.5", "true", "4294967296"] {
            let err = parse_toml(&format!("ctx_checkpoints = {value}"))
                .unwrap_err()
                .to_string();
            assert!(err.contains("ctx_checkpoints"), "{value}: {err}");
        }
        let err =
            serde_json::from_str::<LlamaCppConfig>(r#"{"model": "m", "ctx_checkpoints": -1}"#)
                .unwrap_err()
                .to_string();
        assert!(err.contains("ctx_checkpoints"), "{err}");
    }

    #[test]
    fn prompt_cache_off_and_zero_checkpoints_parse() {
        let cfg = parse_toml("cache_prompt = false\nctx_checkpoints = 0").unwrap();
        assert!(!cfg.cache_prompt_enabled());
        assert_eq!(cfg.ctx_checkpoint_limit(), 0);
        let schema = schemars::schema_for!(LlamaCppConfig).to_value();
        let props = &schema["properties"];
        assert_eq!(
            props["cache_prompt"]["type"],
            serde_json::json!(["boolean", "null"])
        );
        assert!(props["ctx_checkpoints"].is_object());
    }

    /// Keep in sync with the "Prompt cache" section of
    /// `docs/docs/core/available-providers.md`.
    const DOCUMENTED_PROMPT_CACHE_EXAMPLE: &str = r#"
model = "/models/base.gguf"
cache_prompt = true
ctx_checkpoints = 16
"#;

    #[test]
    fn documented_prompt_cache_example_parses() {
        let cfg: LlamaCppConfig = toml::from_str(DOCUMENTED_PROMPT_CACHE_EXAMPLE).unwrap();
        assert!(cfg.cache_prompt_enabled());
        assert_eq!(cfg.ctx_checkpoint_limit(), 16);
        let docs = include_str!("../../../../docs/docs/core/available-providers.md");
        assert!(
            docs.contains("cache_prompt = true\nctx_checkpoints = 16"),
            "the docs example drifted from DOCUMENTED_PROMPT_CACHE_EXAMPLE"
        );
    }

    #[test]
    fn speculative_settings_are_checked_without_a_backend() {
        // `validate_load_options` runs before anything is downloaded.
        let invalid = |n_max, n_min, p_min| {
            let cfg = LlamaCppConfig {
                model: "m.gguf".into(),
                speculative: Some(config(n_max, n_min, p_min)),
                ..LlamaCppConfig::default()
            };
            cfg.validate_load_options()
        };
        assert!(invalid(3, 0, 0.0).is_ok());
        for (n_max, n_min, p_min) in [(0, 0, 0.0), (3, 4, 0.0), (3, 0, 1.5)] {
            let err = invalid(n_max, n_min, p_min).unwrap_err();
            assert!(
                matches!(err, querymt::error::LLMError::InvalidRequest(_)),
                "{err:?}"
            );
            assert!(err.to_string().contains("n_max > 0"), "{err}");
        }
    }
}

/// Keeps the options recipes may set (`querymt_recipes::allowed`) in step with this config.
#[cfg(test)]
mod recipe_tests {
    use super::LlamaCppConfig;
    use querymt_recipes::allowed::{self, Kind};
    use querymt_recipes::document::Recipe;
    use serde_json::{Value, json};

    fn sample(kind: Kind) -> Value {
        match kind {
            Kind::Float => json!(0.5),
            Kind::UInt => json!(1),
            Kind::Int => json!(1),
            Kind::Bool => json!(true),
            Kind::Str => json!("q8_0"),
            Kind::Enum(values) => json!(values[0]),
            Kind::StrList => json!(["per_layer_token_embd=CPU"]),
            Kind::Speculative => json!({
                "type": "mtp",
                "n_max": 2,
                "n_min": 0,
                "p_min": 0.5,
                "probabilistic": true
            }),
        }
    }

    #[test]
    fn recipe_allowed_options_parse_as_provider_config() {
        let mut config = serde_json::Map::new();
        for (key, kind) in allowed::all_keys() {
            config.insert((*key).to_string(), sample(*kind));
        }
        let config = toml::Value::try_from(json!({ "config": config })).unwrap();
        let document = format!(
            "format = 1\nid = \"all-options\"\ntitle = \"All options\"\n\
             [provider]\nfactory = \"llama_cpp\"\n[model]\nref = \"hf:o/r:m.gguf\"\n\
             mmproj = \"hf:o/r:mmproj.gguf\"\nshards = [\"hf:o/r:extra.gguf_file\"]\n\
             draft = \"hf:o/r:draft.gguf\"\n             revision = \"29b3d2c3\"\n{}",
            toml::to_string(&config).unwrap()
        );
        let recipe = Recipe::parse(&document).unwrap();
        // The recipe that sets every allowed key is supported against the provider's own schema.
        let schema = schemars::schema_for!(LlamaCppConfig).to_value();
        let all = querymt_recipes::provider::support_all(&recipe, Some(&schema), "llama_cpp");
        assert!(all.recipe.is_supported(), "{:?}", all.recipe);
        let options = recipe.effective_options(None).unwrap();
        for (key, _) in allowed::all_keys() {
            assert!(options.contains_key(*key), "{key} is missing");
        }
        let parsed: LlamaCppConfig = serde_json::from_value(Value::Object(options)).unwrap();
        assert_eq!(parsed.model, "hf:o/r:m.gguf");
        assert_eq!(parsed.revision.as_deref(), Some("29b3d2c3"));
        assert_eq!(parsed.mmproj_path.as_deref(), Some("hf:o/r:mmproj.gguf"));
        assert_eq!(parsed.shards, ["hf:o/r:extra.gguf_file"]);
        let speculative = parsed.speculative.unwrap();
        assert_eq!(speculative.model.as_deref(), Some("hf:o/r:draft.gguf"));
    }
}
