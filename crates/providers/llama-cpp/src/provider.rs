use crate::backend::{install_abort_callback, llama_backend};
use crate::config::{
    CpuExperts, DEFAULT_MAX_TOKENS, LazyMode, LlamaCppConfig, LlamaCppLogMode, LoadMode,
    MoeCacheMib, SpeculativeConfig, parse_override_tensor,
};
use crate::context::{ContextSettings, estimate_context_memory};
use crate::generation::{
    build_prompt, build_prompt_with, build_raw_prompt, generate, generate_streaming_with_thinking,
};
use crate::lora::{LoraSet, Models, locate_lora_adapters};
use crate::memory::MemoryEstimate;
use crate::multimodal::{MediaInputs, MultimodalContext};
use crate::placement::{ResolvedPlacement, available_devices};
use crate::response::LlamaCppChatResponse;
use crate::slot::bypass_reason;
use crate::text_context::{ModelEnv, ModelWorker, TargetSlot};
use crate::tools::{
    apply_template_for_thinking, apply_template_with_tools, generate_streaming_with_tools,
    generate_with_tools, parse_tool_response,
};
use crate::worker::TryRunError;
use async_trait::async_trait;
use futures::channel::mpsc;
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::{LogOptions, send_logs_to_tracing};
use querymt::LLMProvider;
use querymt::chat::{ChatCall, ChatCapabilities, ChatOutput, ChatProvider, ChatStream};
use querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
use querymt::embedding::EmbeddingProvider;
use querymt::error::LLMError;
use querymt_provider_common::{
    FileRef, HfFileRef, HfModelRef, HfSelector, ModelRef, ModelRefError, download_hf_file_sync,
    download_hf_first_part_sync, download_hf_model_sync, parse_file_ref, parse_model_ref,
    resolve_hf_model, split_parts, terminal_progress, validate_hf_tag,
};
use std::borrow::Cow;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

/// How the target's weights are read and where its tensors are placed, beyond device
/// placement. Part of a loaded model's identity: a change reloads the model.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LoadOptions {
    /// `None` keeps llama.cpp's default (`auto`).
    pub load_mode: Option<LoadMode>,
    /// `None` keeps llama.cpp's default (`auto`).
    pub lazy_mode: Option<LazyMode>,
    /// Parsed `override_tensor` entries `(pattern, buffer type)`, in configured order.
    pub override_tensor: Box<[(String, String)]>,
    /// Experts forced into host memory by `cpu_moe` / `n_cpu_moe`. Applied after
    /// `override_tensor`, so an explicit entry for the same tensors wins.
    pub cpu_experts: CpuExperts,
    /// `None` keeps llama.cpp's default (the host buffer type is used).
    pub no_host: Option<bool>,
}

impl LoadOptions {
    pub(crate) fn from_config(cfg: &LlamaCppConfig) -> Self {
        // A parse error is reported when the config is parsed and by `validate_load_options`,
        // which every constructor runs before this.
        let override_tensor = parse_override_tensor(&cfg.override_tensor);
        debug_assert!(
            override_tensor.is_ok(),
            "override_tensor is validated before a load: {override_tensor:?}"
        );
        Self {
            load_mode: cfg.load_mode,
            lazy_mode: cfg.lazy_mode,
            override_tensor: override_tensor.unwrap_or_default().into(),
            cpu_experts: CpuExperts::from_config(cfg),
            no_host: cfg.no_host,
        }
    }

    /// Whether any tensor is placed by configuration, which makes a fit keep it and fail
    /// rather than move layers.
    pub(crate) fn has_overrides(&self) -> bool {
        !self.override_tensor.is_empty() || self.cpu_experts != CpuExperts::None
    }

    /// Apply load mode, lazy mode, `no_host` and the buffer type overrides to `params`.
    ///
    /// The overrides are the `override_tensor` entries in order, then the expert patterns of
    /// `cpu_moe` / `n_cpu_moe` (CPU buffer type); llama.cpp uses the first one that matches.
    ///
    /// Buffer type names are checked against what the devices offer, so the backend must be
    /// initialized. A bad buffer type fails here, before any model is loaded. So does an invalid
    /// pattern, but only with the `common` feature: without it llama.cpp rejects the pattern
    /// when the model loads.
    fn apply(&self, mut params: LlamaModelParams) -> Result<LlamaModelParams, LLMError> {
        if let Some(mode) = self.load_mode {
            params = params.with_load_mode(mode.into());
        }
        if let Some(mode) = self.lazy_mode {
            params = params.with_lazy_mode(mode.into());
        }
        if let Some(no_host) = self.no_host {
            params = params.with_no_host(no_host);
        }
        if !self.has_overrides() {
            return Ok(params);
        }
        let buffer_types = llama_cpp_2::buffer_types();
        let expert_option = self.cpu_experts.option_name();
        let user = self
            .override_tensor
            .iter()
            .enumerate()
            .map(|(index, (pattern, buffer))| {
                (
                    format!("override_tensor[{index}]"),
                    Cow::Borrowed(pattern.as_str()),
                    buffer.as_str(),
                )
            });
        // Lazy: `add_buft_override` rejects the entry past llama.cpp's limit, so an oversized
        // `n_cpu_moe` never builds more patterns than that.
        let generated = self
            .cpu_experts
            .patterns()
            .map(|pattern| (expert_option.to_owned(), Cow::Owned(pattern), "CPU"));
        for (label, pattern, buffer) in user.chain(generated) {
            let pattern: &str = &pattern;
            let Some((_, buft)) = buffer_types
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(buffer))
            else {
                let available: Vec<&str> = buffer_types.iter().map(|(n, _)| n.as_str()).collect();
                return Err(LLMError::InvalidRequest(format!(
                    "{label}: unknown buffer type `{buffer}`; available buffer types: {}",
                    available.join(", ")
                )));
            };
            params.add_buft_override(pattern, *buft).map_err(|err| {
                use llama_cpp_2::model::params::BuftOverrideError;
                LLMError::InvalidRequest(match err {
                    BuftOverrideError::TooMany(max) => format!(
                        "{label} needs more tensor overrides than llama.cpp allows ({max} in \
                         total, with `override_tensor`): lower `n_cpu_moe` or use `cpu_moe`"
                    ),
                    err => format!("{label} `{pattern}`: not a valid regular expression: {err}"),
                })
            })?;
        }
        Ok(params)
    }
}

/// Cache key for model loading — only params that affect how the model is loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelCacheKey {
    /// Resolved absolute path to the GGUF file (the first part of a split model).
    pub model_path: PathBuf,
    /// Load mode, lazy mode and tensor overrides.
    pub load: LoadOptions,
    /// Resolved `shards` paths in configured order. They are loaded after `model_path`.
    pub shard_paths: Box<[PathBuf]>,
    /// How the target's GPU offload is chosen (affects Metal/CUDA offloading).
    pub offload: Offload,
    /// Device selection, tensor split, split mode and main GPU. The sidecar's
    /// placement is derived from this, so it needs no separate key field.
    pub placement: ResolvedPlacement,
    /// Whether bundled MTP (NextN) tensors are loaded into the target model.
    pub load_mtp: bool,
    /// Resolved MTP sidecar path, when configured.
    pub mtp_model_path: Option<PathBuf>,
    /// Sidecar GPU layers.
    pub mtp_n_gpu_layers: Option<u32>,
    /// Resolved adapter paths in config order. Scales are deliberately not
    /// part of the key: they are applied per generation.
    pub lora_paths: Box<[PathBuf]>,
}

/// Load params for the target model, and what a fit decided.
pub(crate) struct TargetParams {
    pub params: std::pin::Pin<Box<LlamaModelParams>>,
    /// The context size a fit chose when `n_ctx` is not configured.
    pub fitted_n_ctx: Option<u32>,
    /// The MoE cache size in MiB a fit chose when `moe_cache_mib = "auto"`; `0` when it found no
    /// use for a cache.
    pub fitted_moe_cache_mib: Option<u32>,
    /// Whether a fit ran and set `params`: not when none was configured, it was skipped, or it
    /// found no allocation.
    pub fit_applied: bool,
    /// Whether a fit ran and found no allocation, so `params` are the unfitted ones and the
    /// model may not fit the device: a failed load is then explained by it.
    pub fit_failed: bool,
}

impl TargetParams {
    /// Params no fit has touched.
    fn unfitted(params: std::pin::Pin<Box<LlamaModelParams>>) -> Self {
        Self {
            params,
            fitted_n_ctx: None,
            fitted_moe_cache_mib: None,
            fit_applied: false,
            fit_failed: false,
        }
    }

    /// Unfitted params after a fit that found no allocation.
    fn fit_found_nothing(params: std::pin::Pin<Box<LlamaModelParams>>) -> Self {
        Self {
            fit_failed: true,
            ..Self::unfitted(params)
        }
    }
}

impl ModelCacheKey {
    /// Whether the target is fitted to free device memory at load time.
    fn is_fitted(&self) -> bool {
        matches!(self.offload, Offload::Fit(_))
    }

    /// Load params for the target model, and the context size a fit chose
    /// when `n_ctx` is not configured.
    fn target_params(&self) -> Result<TargetParams, LLMError> {
        match &self.offload {
            Offload::Fixed(n_gpu_layers) => Ok(TargetParams::unfitted(Box::pin(
                target_model_params(&self.placement, *n_gpu_layers, self.load_mtp, &self.load)?,
            ))),
            Offload::Fit(fit) => fit_target_params(
                &self.model_path,
                &self.shard_paths,
                fit,
                &self.placement,
                self.load_mtp,
                &self.load,
            ),
        }
    }

    /// The files the target model is loaded from, in order.
    fn load_files(&self) -> LoadFiles<'_> {
        if self.shard_paths.is_empty() {
            LoadFiles::File(&self.model_path)
        } else {
            LoadFiles::Splits(
                std::iter::once(self.model_path.as_path())
                    .chain(self.shard_paths.iter().map(PathBuf::as_path))
                    .collect(),
            )
        }
    }
}

/// How the target model is read from disk.
#[derive(Debug, PartialEq, Eq)]
enum LoadFiles<'a> {
    /// One file, from which llama.cpp finds the other parts of a split model by name.
    File(&'a Path),
    /// The first part of the model followed by exactly the configured shards.
    Splits(Vec<&'a Path>),
}

/// Lets one generation at a time create contexts on a model that was fitted
/// to free device memory.
///
/// The fit measures memory for a single context of the chosen size, so
/// concurrent generations on the same loaded model would each claim that
/// budget again. Shared by every provider built on the same loaded model.
pub(crate) type GenerationGate = Arc<std::sync::Mutex<()>>;

/// Wait for the generation turn when the model has a gate; `None` when it has
/// none (the model was not fitted), which leaves generations unserialized.
fn hold_generation(gate: Option<&std::sync::Mutex<()>>) -> Option<std::sync::MutexGuard<'_, ()>> {
    gate.map(|gate| gate.lock().unwrap_or_else(|e| e.into_inner()))
}

/// A cached model + multimodal context, shared across provider instances.
pub(crate) struct CachedModel {
    pub key: ModelCacheKey,
    pub model: Arc<LlamaModel>,
    pub multimodal: Option<Arc<MultimodalContext>>,
    pub mtp_model: Option<Arc<LlamaModel>>,
    pub loras: Arc<LoraSet>,
    /// Context size chosen by the fit when `n_ctx` was not configured.
    pub fitted_n_ctx: Option<u32>,
    /// MoE cache size in MiB chosen by the fit for `moe_cache_mib = "auto"`.
    pub fitted_moe_cache_mib: Option<u32>,
    /// Present when the model was fitted; see [`GenerationGate`].
    pub generation_gate: Option<GenerationGate>,
    /// Owns the kept context of this model; see [`ModelWorker`].
    pub worker: Arc<ModelWorker>,
}

/// Whether MTP speculative decoding should use tensors bundled in the target GGUF.
///
/// llama-cpp-2 keeps `load_mtp` off by default, so the provider must opt in
/// when the target model is loaded. Only meaningful for MTP without a
/// sidecar model.
fn bundled_mtp_requested(cfg: &LlamaCppConfig) -> bool {
    cfg.speculative
        .as_ref()
        .is_some_and(SpeculativeConfig::uses_bundled_mtp)
}

/// Model-load params for the target model: GPU offload, device placement, load options and
/// opt-in loading of bundled MTP tensors.
fn target_model_params(
    placement: &ResolvedPlacement,
    n_gpu_layers: Option<u32>,
    load_mtp: bool,
    load: &LoadOptions,
) -> Result<LlamaModelParams, LLMError> {
    let mut params = load.apply(LlamaModelParams::default())?;
    if let Some(n) = n_gpu_layers {
        params = params.with_n_gpu_layers(n);
    }
    if load_mtp {
        params = params.with_load_mtp(true);
    }
    placement.apply(params)
}

/// Model-load params for an MTP sidecar: always a single device (see
/// [`ResolvedPlacement::for_sidecar`]). Of the load options only `load_mode` and `no_host`
/// apply, as both say how host weights are held: lazy mode, tensor overrides, expert
/// placement and shards describe the target's files.
fn sidecar_model_params(
    placement: &ResolvedPlacement,
    n_gpu_layers: Option<u32>,
    load: &LoadOptions,
) -> Result<LlamaModelParams, LLMError> {
    let mut params = LlamaModelParams::default();
    if let Some(mode) = load.load_mode {
        params = params.with_load_mode(mode.into());
    }
    if let Some(no_host) = load.no_host {
        params = params.with_no_host(no_host);
    }
    if let Some(n) = n_gpu_layers {
        params = params.with_n_gpu_layers(n);
    }
    placement.for_sidecar().apply(params)
}

/// Smallest context the fit may pick when `fit_min_ctx` is not configured.
const DEFAULT_FIT_MIN_CTX: u32 = 4096;
/// Memory left free on each device when `fit_margin_mib` is not configured.
const DEFAULT_FIT_MARGIN_MIB: u32 = 1024;

/// How the target model's GPU offload is chosen.
///
/// A fit and a configured `n_gpu_layers` exclude each other: llama.cpp only
/// changes parameters that are still unset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Offload {
    /// `n_gpu_layers` as configured (`None` leaves it to llama.cpp).
    Fixed(Option<u32>),
    /// Fitted to free device memory at load time (`fit` unless `false`).
    Fit(FitSettings),
}

/// Settings of a fit to free device memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FitSettings {
    n_ctx_min: u32,
    margin_bytes: usize,
    /// What the fit measures against.
    context: ContextSettings,
    /// Draft tokens per step (`speculative.n_max`) when bundled MTP is configured. They size
    /// the target context generation creates, which the fit measures and so depends on.
    mtp_n_max: Option<u32>,
}

/// The offload to use for `cfg`.
///
/// The fit has no effect when something it would choose is already
/// configured, so that falls back to [`Offload::Fixed`].
fn offload(cfg: &LlamaCppConfig, placement: &ResolvedPlacement) -> Offload {
    match fit_settings(cfg, placement) {
        Some(fit) => Offload::Fit(fit),
        None => Offload::Fixed(cfg.n_gpu_layers),
    }
}

/// Why no fit can run for `cfg`, or `None` when nothing prevents one.
///
/// llama.cpp only changes parameters that still hold their defaults, so a
/// configured `n_gpu_layers` or placement leaves nothing to fit, and an MTP
/// sidecar model is not measured (bundled MTP tensors are). A build without the
/// `common` feature has no fit; a configured `fit = true` is then reported
/// where the fit would run, so the reason is given only for a defaulted fit.
/// This does not look at `fit = false`.
fn fit_skip_reason(cfg: &LlamaCppConfig, placement: &ResolvedPlacement) -> Option<&'static str> {
    if cfg.n_gpu_layers.is_some() {
        Some("n_gpu_layers is set")
    } else if !placement.is_default() {
        Some("device placement is configured")
    } else if cfg
        .speculative
        .as_ref()
        .is_some_and(|speculative| speculative.model.is_some())
    {
        // Bundled MTP is measured with the target; a sidecar is a second model with its own
        // files and placement, which the fit does not handle.
        Some("a speculative sidecar model is configured")
    } else if !cfg!(feature = "common") && cfg.fit.is_none() {
        Some("this build has no `common` feature")
    } else {
        None
    }
}

/// The fit to run for `cfg`, or `None` when it is off or cannot apply.
///
/// The fit runs unless `fit = false`, as in llama.cpp.
fn fit_settings(cfg: &LlamaCppConfig, placement: &ResolvedPlacement) -> Option<FitSettings> {
    if !cfg.fit.unwrap_or(true) {
        return None;
    }
    if let Some(why) = fit_skip_reason(cfg, placement) {
        if cfg.fit == Some(true) {
            log::info!("fit = true has no effect: {why}; fitting only changes unset parameters");
        } else {
            log::debug!("fit skipped: {why}; fitting only changes unset parameters");
        }
        return None;
    }
    Some(FitSettings {
        n_ctx_min: cfg.fit_min_ctx.unwrap_or(DEFAULT_FIT_MIN_CTX),
        margin_bytes: (cfg.fit_margin_mib.unwrap_or(DEFAULT_FIT_MARGIN_MIB) as usize) << 20,
        context: ContextSettings::from_config(cfg),
        mtp_n_max: cfg
            .speculative
            .as_ref()
            .filter(|speculative| speculative.uses_bundled_mtp())
            // An invalid value is rejected where the provider is built.
            .and_then(|speculative| speculative.params().ok())
            .and_then(|params| u32::try_from(params.n_max).ok()),
    })
}

/// What a fit measures besides the target model's first file.
#[cfg(feature = "common")]
struct FitInputs {
    /// Every file of the model, in load order: the first part, then the shards.
    paths: Vec<std::ffi::CString>,
    /// The MTP draft context measured with the target when bundled MTP is configured: its
    /// model params and context params. It runs on the target's weights.
    mtp: Option<(
        LlamaModelParams,
        llama_cpp_2::context::params::LlamaContextParams,
    )>,
}

/// The files and the MTP extra model a fit measures. `None` when a path cannot be handed to
/// llama.cpp (not UTF-8, or a NUL byte).
#[cfg(feature = "common")]
fn fit_inputs(
    model_path: &Path,
    shard_paths: &[PathBuf],
    settings: &FitSettings,
    bundled_mtp: bool,
    cparams: &llama_cpp_2::context::params::LlamaContextParams,
) -> Option<FitInputs> {
    let paths = std::iter::once(model_path)
        .chain(shard_paths.iter().map(PathBuf::as_path))
        .map(|p| p.to_str().and_then(|p| std::ffi::CString::new(p).ok()))
        .collect::<Option<Vec<_>>>()?;
    // The draft context follows the target's and is built like generation builds it.
    let mtp = bundled_mtp.then(|| {
        (
            LlamaModelParams::default().with_load_mtp(true),
            settings
                .context
                .mtp_draft_params(cparams.n_ctx(), cparams.n_batch()),
        )
    });
    Some(FitInputs { paths, mtp })
}

/// The warning for a fit that found no allocation. With tensor overrides configured they are
/// the likely reason: the fit keeps them and would have to move layers.
#[cfg(feature = "common")]
fn fit_failure_warning(n_ctx_min: u32, has_overrides: bool) -> String {
    if has_overrides {
        format!(
            "No allocation fits the free device memory (fit_min_ctx={n_ctx_min}) with the \
             configured tensor overrides (override_tensor, cpu_moe or n_cpu_moe): the fit keeps \
             them and would have to move layers. Loading with the configured overrides and the \
             default offload"
        )
    } else {
        format!(
            "No allocation fits the free device memory (fit_min_ctx={n_ctx_min}); \
             loading with the default parameters"
        )
    }
}

/// The error of a target load that followed a fit which found no allocation. The load used
/// the default offload (every layer on the device), which for a model larger than the device
/// fails with a bare "null result"; this names what happened and what to set instead.
fn fit_failed_load_error(error: LLMError, has_overrides: bool) -> LLMError {
    let LLMError::ProviderError(message) = error else {
        return error;
    };
    let overrides = if has_overrides {
        " The configured tensor overrides (override_tensor, cpu_moe or n_cpu_moe) stop the fit from \
         moving layers."
    } else {
        ""
    };
    LLMError::ProviderError(format!(
        "{message}. The memory fit found no allocation for the free device memory, so the model \
         was loaded with every layer on the device, which it does not fit.{overrides} For a \
         Mixture-of-Experts model keep the expert weights in RAM with `cpu_moe = true` (or \
         `n_cpu_moe`); otherwise set `n_gpu_layers`, or lower `fit_min_ctx` or `fit_margin_mib`."
    ))
}

/// Turn the outcome of a fit into the params to load with. A failed fit loads the unfitted
/// params, which carry the configured overrides.
#[cfg(feature = "common")]
fn settle_fit(
    fitted: Result<llama_cpp_2::model::params::FitResult, llama_cpp_2::model::params::FitError>,
    params: std::pin::Pin<Box<LlamaModelParams>>,
    unfitted: &dyn Fn() -> Result<std::pin::Pin<Box<LlamaModelParams>>, LLMError>,
    settings: &FitSettings,
    load: &LoadOptions,
    model_path: &Path,
    shard_paths: &[PathBuf],
) -> Result<TargetParams, LLMError> {
    use llama_cpp_2::model::params::FitError;

    match fitted {
        Ok(result) => {
            let fitted_moe_cache_mib = settings
                .context
                .moe_cache_auto()
                .then(|| mib_of_bytes(result.moe_cache_size));
            log::info!(
                "Fitted model to device memory: n_gpu_layers={}, n_ctx={}, tensor overrides={}{}",
                params.n_gpu_layers(),
                result.n_ctx,
                params.tensor_buft_override_patterns().len(),
                fitted_moe_cache_mib
                    .map(|mib| format!(", moe_cache_mib={mib}"))
                    .unwrap_or_default(),
            );
            Ok(TargetParams {
                params,
                fitted_n_ctx: settings.context.n_ctx.is_none().then_some(result.n_ctx),
                fitted_moe_cache_mib,
                fit_applied: true,
                fit_failed: false,
            })
        }
        Err(FitError::Failure) => {
            log::warn!(
                "{}",
                fit_failure_warning(settings.n_ctx_min, load.has_overrides())
            );
            Ok(TargetParams::fit_found_nothing(unfitted()?))
        }
        // A hard error is typically a file llama.cpp cannot read as part of the model. With
        // shards the likely cause is a set of files that do not belong together.
        Err(err @ FitError::Error) if !shard_paths.is_empty() => {
            Err(shard_files_error("fit", &err, model_path, shard_paths))
        }
        Err(FitError::Error) => Err(LLMError::ProviderError(format!(
            "Failed to fit {} to device memory",
            model_path.display()
        ))),
    }
}

/// The target context a fit measures: that of a text request, and with bundled MTP the one
/// MTP generation creates (see [`ContextSettings::mtp_target_params`]).
#[cfg(feature = "common")]
fn fit_context_params(
    settings: &FitSettings,
) -> Result<llama_cpp_2::context::params::LlamaContextParams, LLMError> {
    let params = settings.context.fit_params()?;
    Ok(match settings.mtp_n_max {
        Some(n_max) => crate::context::mtp_target_params(params, n_max),
        None => params,
    })
}

/// Model-load params for the target, fitted to free device memory.
///
/// Measures the model as configured: every file (first part and shards), the load options and
/// the configured tensor overrides, which the fit keeps, and the MTP draft context when
/// bundled MTP is configured. Also returns the context size the fit chose, when `n_ctx` is not
/// configured. When no allocation fits, the unfitted params (with the overrides) are used and
/// the load is left to succeed or fail on its own, as `llama-cli` does.
#[cfg(feature = "common")]
fn fit_target_params(
    model_path: &Path,
    shard_paths: &[PathBuf],
    settings: &FitSettings,
    placement: &ResolvedPlacement,
    load_mtp: bool,
    load: &LoadOptions,
) -> Result<TargetParams, LLMError> {
    let unfitted = || target_model_params(placement, None, load_mtp, load).map(Box::pin);
    let mut cparams = fit_context_params(settings)?;
    let Some(inputs) = fit_inputs(model_path, shard_paths, settings, load_mtp, &cparams) else {
        log::warn!("fit skipped: a model path is not valid UTF-8 without NUL bytes");
        return Ok(TargetParams::unfitted(unfitted()?));
    };
    let mut params = unfitted()?;
    let mut margins = vec![settings.margin_bytes; llama_cpp_2::max_devices()];
    let paths: Vec<&std::ffi::CStr> = inputs.paths.iter().map(|p| p.as_c_str()).collect();
    let extra = inputs.mtp.as_ref().map(|(model_params, context_params)| {
        llama_cpp_2::model::params::FitExtraModel {
            paths: &paths,
            shares_model: true,
            model_params,
            context_params,
        }
    });
    // 4 is GGML_LOG_LEVEL_ERROR: fit output below it goes to llama.cpp's debug log.
    let fitted = params.as_mut().fit_params_with_options(
        &paths,
        extra,
        &mut cparams,
        &mut margins,
        settings.n_ctx_min,
        settings.context.moe_cache_auto(),
        4,
    );
    settle_fit(
        fitted,
        params,
        &unfitted,
        settings,
        load,
        model_path,
        shard_paths,
    )
}

#[cfg(not(feature = "common"))]
fn fit_target_params(
    _model_path: &Path,
    _shard_paths: &[PathBuf],
    _settings: &FitSettings,
    placement: &ResolvedPlacement,
    load_mtp: bool,
    load: &LoadOptions,
) -> Result<TargetParams, LLMError> {
    log::warn!("fit = true needs the `common` feature and is ignored");
    Ok(TargetParams::unfitted(Box::pin(target_model_params(
        placement, None, load_mtp, load,
    )?)))
}

/// Why a load that ends without a fit result had none, when the configuration says: the fit was
/// off, skipped, or not built in. `None` means it ran and found no allocation. `cfg` is the
/// configuration of the load.
fn fit_not_run_reason(cfg: &LlamaCppConfig, placement: &ResolvedPlacement) -> Option<String> {
    if cfg.fit == Some(false) {
        Some("fit = false".to_owned())
    } else if let Some(why) = fit_skip_reason(cfg, placement) {
        Some(format!("the fit was skipped because {why}"))
    } else if !cfg!(feature = "common") {
        // A configured `fit = true` has no skip reason (it is reported where
        // the fit would run), but this build still cannot fit.
        Some("the fit was skipped because this build has no `common` feature".to_owned())
    } else {
        None
    }
}

/// The warning for `moe_cache_mib = "auto"` when no fit ran to size the cache, so no cache is
/// made, or `None` when it is not configured or the fit ran.
fn moe_cache_auto_warning(
    cfg: &LlamaCppConfig,
    placement: &ResolvedPlacement,
    fit_applied: bool,
) -> Option<String> {
    if cfg.moe_cache_mib != Some(MoeCacheMib::Auto) || fit_applied {
        return None;
    }
    let reason = fit_not_run_reason(cfg, placement)
        .unwrap_or_else(|| "the fit found no allocation that fits free device memory".to_owned());
    Some(format!(
        "moe_cache_mib = \"auto\" has no effect for {}: the cache is sized by the fit, and {reason}. \
         No MoE cache is used; set a size in MiB to use one without the fit.",
        cfg.model
    ))
}

/// The warning for a load that ends with no context size, or `None` when
/// `cfg.n_ctx` is set. `cfg` is the configuration after the fit, so an unset
/// `n_ctx` means the fit was off, skipped or picked nothing.
fn missing_context_size_warning(
    cfg: &LlamaCppConfig,
    placement: &ResolvedPlacement,
) -> Option<String> {
    if cfg.n_ctx.is_some() {
        return None;
    }
    let reason = fit_not_run_reason(cfg, placement).unwrap_or_else(|| {
        "the fit picked no context size (no allocation fits free device memory)".to_owned()
    });
    Some(format!(
        "No context size is set for {}: {reason}. The provider reports no context window. \
         Each request sizes its context to the prompt plus `max_tokens`, up to the \
         model's trained size. Set `n_ctx` to choose a size.",
        cfg.model
    ))
}

/// The chat capabilities of a model loaded with context size `n_ctx`: the
/// window is reported only for a non-zero size.
fn chat_capabilities(n_ctx: Option<u32>) -> ChatCapabilities {
    let caps = ChatCapabilities::NONE
        .with_streaming(true)
        .with_options(querymt::chat::GenerationOptionSupport::ALL);
    match n_ctx.and_then(|n| NonZeroU64::new(u64::from(n))) {
        Some(window) => caps.with_context_window(window),
        None => caps,
    }
}

/// The whole MiB of a size in bytes, rounded down so the cache never exceeds what the fit
/// measured. Saturates at `u32::MAX`.
#[cfg(feature = "common")]
fn mib_of_bytes(bytes: usize) -> u32 {
    u32::try_from(bytes >> 20).unwrap_or(u32::MAX)
}

/// `cfg` with the MoE cache size a fit chose for `moe_cache_mib = "auto"`. `"auto"` becomes no
/// cache when no fit chose one (`None`), and a size that is configured is left alone.
fn with_fitted_moe_cache(mut cfg: LlamaCppConfig, fitted_mib: Option<u32>) -> LlamaCppConfig {
    if cfg.moe_cache_mib == Some(MoeCacheMib::Auto) {
        cfg.moe_cache_mib = Some(MoeCacheMib::Mib(fitted_mib.unwrap_or(0)));
    }
    cfg
}

/// `cfg` with the context size a fit chose, unless one is configured.
fn with_fitted_n_ctx(mut cfg: LlamaCppConfig, fitted_n_ctx: Option<u32>) -> LlamaCppConfig {
    if cfg.n_ctx.is_none() {
        cfg.n_ctx = fitted_n_ctx;
    }
    cfg
}

/// The cache key for a model load. Adapter scales are not part of it.
fn cache_key(
    cfg: &LlamaCppConfig,
    model_path: &Path,
    mtp_model_path: Option<&Path>,
    lora_paths: &[PathBuf],
    shard_paths: &[PathBuf],
    placement: ResolvedPlacement,
) -> ModelCacheKey {
    ModelCacheKey {
        model_path: model_path.to_path_buf(),
        load: LoadOptions::from_config(cfg),
        shard_paths: shard_paths.into(),
        offload: offload(cfg, &placement),
        placement,
        load_mtp: bundled_mtp_requested(cfg),
        mtp_model_path: mtp_model_path.map(Path::to_path_buf),
        mtp_n_gpu_layers: cfg
            .speculative
            .as_ref()
            .and_then(|m| m.n_gpu_layers)
            .or(cfg.n_gpu_layers),
        lora_paths: lora_paths.into(),
    }
}

/// Resolve and validate the placement settings of `cfg` against the devices
/// llama.cpp currently sees. Requires the backend to be initialized.
fn resolve_placement(cfg: &LlamaCppConfig) -> Result<ResolvedPlacement, LLMError> {
    let placement = ResolvedPlacement::resolve(cfg, &available_devices())?;
    if !placement.is_default() {
        log::info!("Model placement: {}", placement.describe());
    }
    Ok(placement)
}

/// Models produced by [`load_models`].
struct LoadedModels {
    model: Arc<LlamaModel>,
    mtp_model: Option<Arc<LlamaModel>>,
    loras: Arc<LoraSet>,
    /// Context size the fit chose when `n_ctx` was not configured.
    fitted_n_ctx: Option<u32>,
    /// MoE cache size in MiB the fit chose for `moe_cache_mib = "auto"`.
    fitted_moe_cache_mib: Option<u32>,
    /// Whether a fit ran and set the target's params; see [`TargetParams::fit_applied`].
    fit_applied: bool,
    /// What the target was loaded with, for the MoE cache check.
    target_offload: TargetOffload,
}

/// The offload the target model was loaded with, after any fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TargetOffload {
    /// `llama_model_params::n_gpu_layers`; negative means all layers.
    n_gpu_layers: i32,
    /// Tensor buffer-type overrides: configured ones plus those a fit chose.
    n_overrides: usize,
}

/// What decides whether the MoE cache has anything to serve.
#[derive(Debug, Clone, Copy)]
struct MoeCacheFacts {
    /// Whether the model has experts; `None` when its metadata does not say.
    is_moe: Option<bool>,
    /// Whether any GPU device is present for the cache to live on.
    has_gpu: bool,
    n_layer: u32,
    offload: TargetOffload,
}

impl MoeCacheFacts {
    fn of(model: &LlamaModel, offload: TargetOffload) -> Self {
        use llama_cpp_2::LlamaBackendDeviceType::{Gpu, IntegratedGpu};
        let is_moe = model.meta_val_str("general.architecture").ok().map(|arch| {
            model
                .meta_val_str(&format!("{arch}.expert_count"))
                .ok()
                .and_then(|count| count.trim().parse::<u32>().ok())
                .is_some_and(|count| count > 0)
        });
        Self {
            is_moe,
            has_gpu: llama_cpp_2::list_llama_ggml_backend_devices()
                .iter()
                .any(|d| matches!(d.device_type, Gpu | IntegratedGpu)),
            n_layer: model.n_layer(),
            offload,
        }
    }
}

/// The warning for a configured MoE cache that cannot do anything, or `None` when it can (or
/// is not configured). llama.cpp also logs this, but its log is off by default.
///
/// The cache serves experts that stay in host memory, so it is idle when the model has none,
/// there is no GPU to hold the cache, or every layer is offloaded with no tensor override: then
/// the experts are already in device memory. Any override or partial offload may leave experts
/// on the host, so those cases stay quiet.
fn moe_cache_unused_warning(cfg: &LlamaCppConfig, facts: &MoeCacheFacts) -> Option<String> {
    // `"auto"` is resolved to the fit's size before this runs, and a fit only picks a cache
    // that has work to do.
    let mib = cfg
        .moe_cache_mib
        .and_then(MoeCacheMib::fixed_mib)
        .filter(|mib| *mib > 0)?;
    let reason = if facts.is_moe == Some(false) {
        "the model has no experts"
    } else if !facts.has_gpu {
        "no GPU device is available to hold the cache"
    } else if facts.offload.n_overrides == 0
        && u32::try_from(facts.offload.n_gpu_layers).map_or(true, |n| n >= facts.n_layer)
    {
        "every layer is offloaded and no tensor is placed on the CPU, so the experts are already \
         in device memory"
    } else {
        return None;
    };
    Some(format!(
        "moe_cache_mib = {mib} has no effect for {}: {reason}. The cache only serves experts kept \
         in host memory; set `cpu_moe = true` (or `n_cpu_moe`, `override_tensor`) to keep them \
         there, or let `fit` move them when the model does not fit the GPU.",
        cfg.model
    ))
}

/// The error for a target model that llama.cpp rejected (`action` is "load" or "fit") while
/// `shards` are configured: the files may not belong together, so the error names `model` and
/// `shards`.
fn shard_files_error(
    action: &str,
    err: &dyn std::fmt::Display,
    model_path: &Path,
    shard_paths: &[PathBuf],
) -> LLMError {
    let shards: Vec<String> = shard_paths
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    LLMError::InvalidRequest(format!(
        "llama.cpp could not {action} `model` {} together with `shards` [{}]: {err}. The first \
         part of `model` and the shards must make up one consistent model; list every file that \
         belongs to it, in order",
        model_path.display(),
        shards.join(", ")
    ))
}

/// The error for a target model that llama.cpp could not load. With shards the files may not
/// belong together, so the error names `model` and `shards`.
fn target_load_error(
    err: &llama_cpp_2::LlamaModelLoadError,
    model_path: &Path,
    shard_paths: &[PathBuf],
) -> LLMError {
    if shard_paths.is_empty() {
        return LLMError::ProviderError(err.to_string());
    }
    shard_files_error("load", err, model_path, shard_paths)
}

/// Load the target model, its LoRA adapters and, when configured, the MTP sidecar,
/// as described by `key`.
///
/// The single place where placement is applied to model loading. Adapters go
/// onto the target model only, never onto the sidecar.
fn load_models(
    backend: &llama_cpp_2::llama_backend::LlamaBackend,
    key: &ModelCacheKey,
) -> Result<LoadedModels, LLMError> {
    let TargetParams {
        params,
        fitted_n_ctx,
        fitted_moe_cache_mib,
        fit_applied,
        fit_failed,
    } = key.target_params()?;
    let target_offload = TargetOffload {
        n_gpu_layers: params.n_gpu_layers(),
        n_overrides: params.tensor_buft_override_patterns().len(),
    };
    let target = match key.load_files() {
        LoadFiles::File(path) => LlamaModel::load_from_file(backend, path, &params),
        LoadFiles::Splits(paths) => LlamaModel::load_from_splits(backend, &paths, &params),
    }
    .map_err(|e| {
        let error = target_load_error(&e, &key.model_path, &key.shard_paths);
        if fit_failed {
            fit_failed_load_error(error, target_offload.n_overrides > 0)
        } else {
            error
        }
    })?;
    let (model, loras) = LoraSet::load(target, &key.lora_paths)?;
    let loras = Arc::new(loras);
    let mtp_model = match key.mtp_model_path.as_deref() {
        Some(path) => Some(Arc::new(
            LlamaModel::load_from_file(
                backend,
                path,
                &sidecar_model_params(&key.placement, key.mtp_n_gpu_layers, &key.load)?,
            )
            .map_err(|e| LLMError::ProviderError(format!("Failed to load MTP sidecar: {e}")))?,
        )),
        None => None,
    };
    Ok(LoadedModels {
        model,
        mtp_model,
        loras,
        fitted_n_ctx,
        fitted_moe_cache_mib,
        fit_applied,
        target_offload,
    })
}

/// The main llama.cpp provider.
pub(crate) struct LlamaCppProvider {
    pub(crate) model: Arc<LlamaModel>,
    pub(crate) cfg: LlamaCppConfig,
    pub(crate) multimodal: Option<Arc<MultimodalContext>>,
    pub(crate) mtp_model: Option<Arc<LlamaModel>>,
    pub(crate) loras: Arc<LoraSet>,
    /// Present when the model was fitted; see [`GenerationGate`].
    pub(crate) generation_gate: Option<GenerationGate>,
    /// Owns the kept context of the model, shared with every provider built on it.
    pub(crate) worker: Arc<ModelWorker>,
}

/// Release the kept context of a model another model replaces. An idle worker releases
/// it at once; a busy one releases it as soon as its current job ends, without waiting
/// for another request on the old model.
fn release_replaced_context(worker: Arc<crate::worker::Worker<ModelEnv>>) {
    match worker.try_run(|slot, _| slot.release()) {
        Ok(_) | Err(TryRunError::Gone) => {}
        Err(TryRunError::Busy(release)) => {
            // Queued behind the running job; the thread holds the worker until then.
            let spawned = thread::Builder::new()
                .name("llama-cpp-release-replaced".into())
                .spawn(move || {
                    let _ = worker.run(release);
                });
            if let Err(err) = spawned {
                log::warn!("could not defer the release of the replaced kept context: {err}");
            }
        }
    }
}

/// The job as the worker runs it: with the kept slot and without media (a request with
/// media does not use the worker).
fn on_worker<T, F>(
    job: F,
) -> impl for<'e> FnOnce(&mut TargetSlot<'e>, &'e ModelEnv) -> Result<T, LLMError> + Send + 'static
where
    T: Send + 'static,
    F: for<'e, 'x> Fn(
            Models<'e>,
            Option<&mut TargetSlot<'e>>,
            MediaInputs<'x>,
        ) -> Result<T, LLMError>
        + Send
        + 'static,
{
    move |slot, env| job(env.models(), Some(slot), MediaInputs::default())
}

/// Everything a generation needs to run, either on the model's worker with the kept
/// context or in a context of its own. Cheap to clone; moves into request threads.
#[derive(Clone)]
pub(crate) struct Dispatcher {
    model: Arc<LlamaModel>,
    mtp_model: Option<Arc<LlamaModel>>,
    loras: Arc<LoraSet>,
    gate: Option<GenerationGate>,
    worker: Arc<ModelWorker>,
}

impl Dispatcher {
    fn models(&self) -> Models<'_> {
        Models {
            target: &self.model,
            draft: self.mtp_model.as_ref(),
            loras: &self.loras,
            release_kept: None,
        }
    }

    /// Release the kept context before a request that cannot use it creates its own,
    /// so the provider never holds two contexts for one request (design D8). On an
    /// unfitted model whose worker is busy the kept context is left alone.
    fn release_kept(&self) {
        let Some(worker) = self.worker.peek() else {
            return;
        };
        if self.gate.is_some() {
            let _ = worker.run(|slot, _| {
                slot.release();
            });
        } else if let Err(TryRunError::Busy(_) | TryRunError::Gone) = worker.try_run(|slot, _| {
            slot.release();
        }) {
            log::debug!("the kept context is busy, it is left as it is");
        }
    }

    /// Run `job`: on the model's worker with the kept context when the request can use
    /// it, otherwise in a context of its own (after the kept one is released). A request
    /// that finds the worker busy on an unfitted model runs at once in its own context
    /// and does not touch the kept one. The caller holds the generation gate.
    pub(crate) fn dispatch<T: Send + 'static>(
        &self,
        cfg: &LlamaCppConfig,
        media: MediaInputs<'_>,
        job: impl for<'e, 'x> Fn(
            Models<'e>,
            Option<&mut TargetSlot<'e>>,
            MediaInputs<'x>,
        ) -> Result<T, LLMError>
        + Clone
        + Send
        + 'static,
    ) -> Result<T, LLMError> {
        if let Some(why) = bypass_reason(cfg, !media.bitmaps.is_empty()) {
            log::debug!("request does not use the kept context: {why:?}");
            // Released when the request creates its context, after its prompt and
            // media were checked: a refused request leaves the kept context intact.
            let release = || self.release_kept();
            let models = Models {
                release_kept: Some(&release),
                ..self.models()
            };
            return job(models, None, media);
        }
        let Ok(worker) = self.worker.get() else {
            return job(self.models(), None, media);
        };
        let on_worker_job = job.clone();
        let wrapped = on_worker(on_worker_job);
        if self.gate.is_some() {
            // Fitted: the gate already makes requests wait their turn.
            worker.run(wrapped).unwrap_or_else(|_| {
                Err(LLMError::ProviderError(
                    "the llama.cpp worker stopped".into(),
                ))
            })
        } else {
            match worker.try_run(wrapped) {
                Ok(result) => result,
                Err(TryRunError::Busy(_)) => job(self.models(), None, media),
                Err(TryRunError::Gone) => Err(LLMError::ProviderError(
                    "the llama.cpp worker stopped".into(),
                )),
            }
        }
    }
}

impl LlamaCppProvider {
    pub(crate) fn dispatcher(&self) -> Dispatcher {
        Dispatcher {
            model: Arc::clone(&self.model),
            mtp_model: self.mtp_model.clone(),
            loras: Arc::clone(&self.loras),
            gate: self.generation_gate.clone(),
            worker: Arc::clone(&self.worker),
        }
    }

    /// Borrowed view of the target model, optional draft model and adapters.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn models(&self) -> Models<'_> {
        Models {
            target: &self.model,
            draft: self.mtp_model.as_ref(),
            loras: &self.loras,
            release_kept: None,
        }
    }

    /// Resolve and download a Hugging Face model: Hugging Face names the file of a quantization
    /// tag, a split model is fetched whole, unless `first_part_only` (the model's other files are
    /// the configured `shards`). Returns the path of the first part.
    fn fetch_hf_model(model: &HfModelRef, first_part_only: bool) -> Result<PathBuf, ModelRefError> {
        let files = resolve_hf_model(model, first_part_only)?;
        if first_part_only {
            download_hf_first_part_sync(&files, |label| terminal_progress(label))
        } else {
            download_hf_model_sync(&files, |label| terminal_progress(label))
        }
    }

    /// Fetch one shard from Hugging Face. A shard is a single file, not split-expanded.
    fn fetch_hf_file(file: &HfFileRef) -> Result<PathBuf, ModelRefError> {
        download_hf_file_sync(file, terminal_progress(&file.file))
    }

    /// The first part of the model at `path` when it is a later part of a split model. With
    /// `shards` the model is loaded from its first part followed by the shards only.
    fn first_part_path(path: PathBuf) -> PathBuf {
        let Some(name) = path.to_str() else {
            return path;
        };
        match split_parts(name).into_iter().next() {
            Some(first) if first != name => PathBuf::from(first),
            _ => path,
        }
    }

    /// Resolve `model`, as [`Self::resolve_model_path`], for a load with or without `shards`.
    fn resolve_target_path(
        cfg: &LlamaCppConfig,
        fetch_hf: &impl Fn(&HfModelRef, bool) -> Result<PathBuf, ModelRefError>,
    ) -> Result<PathBuf, LLMError> {
        let with_shards = !cfg.shards.is_empty();
        let path = Self::resolve_model_path(&cfg.model, &|model| fetch_hf(model, with_shards))?;
        Ok(if with_shards {
            Self::first_part_path(path)
        } else {
            path
        })
    }

    /// Validate every `shards` entry without the network (reference syntax, local files exist),
    /// then fetch the Hugging Face ones with `fetch`. Returns one local path per entry, in order.
    /// Runs before `model` is resolved, so a bad shard fails before the model is downloaded.
    fn resolve_shard_paths(
        cfg: &LlamaCppConfig,
        fetch: &impl Fn(&HfFileRef) -> Result<PathBuf, ModelRefError>,
    ) -> Result<Box<[PathBuf]>, LLMError> {
        let located = cfg
            .shards
            .iter()
            .enumerate()
            .map(|(index, raw)| {
                let invalid = |reason: String| {
                    LLMError::InvalidRequest(format!("shards[{index}] `{raw}`: {reason}"))
                };
                match parse_file_ref(raw).map_err(|err| invalid(err.to_string()))? {
                    FileRef::Local(path) if !path.exists() => {
                        Err(invalid(format!("file does not exist: {}", path.display())))
                    }
                    file => Ok(file),
                }
            })
            .collect::<Result<Vec<_>, LLMError>>()?;
        located
            .into_iter()
            .enumerate()
            .map(|(index, shard)| match shard {
                FileRef::Local(path) => Ok(path),
                FileRef::Hf(file) => fetch(&file).map_err(|err| match err {
                    ModelRefError::Invalid(msg) => LLMError::InvalidRequest(format!(
                        "shards[{index}] `{}`: {msg}",
                        cfg.shards[index]
                    )),
                    ModelRefError::Download(msg) => LLMError::ProviderError(format!(
                        "shards[{index}] `{}`: {msg}",
                        cfg.shards[index]
                    )),
                }),
            })
            .collect()
    }

    /// Resolve a model path, potentially downloading from Hugging Face Hub with `fetch_hf`.
    fn resolve_model_path(
        raw: &str,
        fetch_hf: &impl Fn(&HfModelRef) -> Result<PathBuf, ModelRefError>,
    ) -> Result<PathBuf, LLMError> {
        let model_ref = parse_model_ref(raw).map_err(Self::map_model_ref_error)?;
        match model_ref {
            ModelRef::LocalPath(path) => Ok(path),
            ModelRef::Hf(model) => fetch_hf(&model).map_err(Self::map_model_ref_error),
            ModelRef::HfRepo(repo) => Err(LLMError::InvalidRequest(format!(
                "llama_cpp model must include a selector for Hugging Face repos: {repo}:<selector>"
            ))),
        }
    }

    /// Resolve `speculative.model`, if set, like `model`.
    fn resolve_sidecar_path(
        cfg: &LlamaCppConfig,
        fetch_hf: &impl Fn(&HfModelRef) -> Result<PathBuf, ModelRefError>,
    ) -> Result<Option<PathBuf>, LLMError> {
        cfg.speculative
            .as_ref()
            .and_then(|m| m.model.as_deref())
            .map(|raw| Self::resolve_model_path(raw, fetch_hf))
            .transpose()
    }

    /// Parse a model reference without touching the network or the disk.
    fn check_model_ref(raw: &str) -> Result<(), LLMError> {
        match parse_model_ref(raw).map_err(Self::map_model_ref_error)? {
            ModelRef::HfRepo(repo) => Err(LLMError::InvalidRequest(format!(
                "llama_cpp model must include a selector for Hugging Face repos: {repo}:<selector>"
            ))),
            ModelRef::Hf(HfModelRef {
                selector: HfSelector::Tag(tag),
                ..
            }) => validate_hf_tag(&tag).map_err(Self::map_model_ref_error),
            ModelRef::LocalPath(_) | ModelRef::Hf(_) => Ok(()),
        }
    }

    /// Validate every adapter and model reference first (no network), then
    /// download the adapters. A bad `lora` or `model` value fails before any
    /// download starts, and adapters (small) are fetched before the base model.
    fn resolve_lora_paths(cfg: &LlamaCppConfig) -> Result<Box<[PathBuf]>, LLMError> {
        cfg.validate_load_options()?;
        let located = locate_lora_adapters(&cfg.lora)?;
        Self::check_model_ref(&cfg.model)?;
        if let Some(sidecar) = cfg.speculative.as_ref().and_then(|m| m.model.as_deref()) {
            Self::check_model_ref(sidecar)?;
        }
        Ok(located.download()?)
    }

    fn map_model_ref_error(err: ModelRefError) -> LLMError {
        match err {
            ModelRefError::Invalid(msg) => LLMError::InvalidRequest(msg),
            ModelRefError::Download(msg) => LLMError::ProviderError(msg),
        }
    }

    /// Build a provider that shares its model with no other provider.
    pub(crate) fn new(cfg: LlamaCppConfig) -> Result<Self, LLMError> {
        Self::new_with_cache(cfg, &std::sync::Mutex::new(None))
    }

    /// Build a provider, reusing a cached model if the cache key matches.
    ///
    /// Model loading (`LlamaModel::load_from_file`) is the expensive operation.
    /// The cache stores the loaded `Arc<LlamaModel>` and `Arc<MultimodalContext>`.
    /// Each call returns a cheap provider wrapper that shares the cached model
    /// but carries its own per-request config (system, temperature, etc.).
    pub(crate) fn new_with_cache(
        cfg: LlamaCppConfig,
        cache: &std::sync::Mutex<Option<CachedModel>>,
    ) -> Result<Self, LLMError> {
        // Validate adapters before anything is resolved, downloaded or loaded.
        let lora_paths = Self::resolve_lora_paths(&cfg)?;
        let shard_paths = Self::resolve_shard_paths(&cfg, &Self::fetch_hf_file)?;
        install_abort_callback();

        let mut backend = llama_backend()?;
        match cfg.log.unwrap_or(LlamaCppLogMode::Off) {
            LlamaCppLogMode::Stderr => {}
            LlamaCppLogMode::Tracing => send_logs_to_tracing(LogOptions::default()),
            LlamaCppLogMode::Off => backend.void_logs(),
        }
        let model_path = Self::resolve_target_path(&cfg, &Self::fetch_hf_model)?;
        let mtp_model_path =
            Self::resolve_sidecar_path(&cfg, &|model| Self::fetch_hf_model(model, false))?;
        let key = cache_key(
            &cfg,
            &model_path,
            mtp_model_path.as_deref(),
            &lora_paths,
            &shard_paths,
            resolve_placement(&cfg)?,
        );

        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = guard.as_ref()
            && cached.key == key
        {
            return Ok(Self {
                model: Arc::clone(&cached.model),
                cfg: with_fitted_moe_cache(
                    with_fitted_n_ctx(cfg, cached.fitted_n_ctx),
                    cached.fitted_moe_cache_mib,
                ),
                multimodal: cached.multimodal.as_ref().map(Arc::clone),
                mtp_model: cached.mtp_model.as_ref().map(Arc::clone),
                loras: Arc::clone(&cached.loras),
                generation_gate: cached.generation_gate.clone(),
                worker: Arc::clone(&cached.worker),
            });
        }
        let replaced_worker = guard.as_ref().map(|cached| Arc::clone(&cached.worker));
        drop(guard);

        // Checked before the cached model's context is released: a request for a model
        // path that does not exist leaves the cached one as it is.
        let model_path = key.model_path.as_path();
        if !model_path.exists() {
            return Err(LLMError::InvalidRequest(format!(
                "Model path does not exist: {}",
                model_path.display()
            )));
        }
        // Another model replaces the cached one: free its kept context now, so it does not
        // hold device memory while the new model is fitted and loaded. If loading then
        // fails, the cached model stays but its context is gone and is rebuilt on its next
        // request. A request still running on it keeps its context until it ends.
        if let Some(worker) = replaced_worker.and_then(|w| w.peek()) {
            release_replaced_context(worker);
        }
        let LoadedModels {
            model,
            mtp_model,
            loras,
            fitted_n_ctx,
            fitted_moe_cache_mib,
            fit_applied,
            target_offload,
        } = load_models(&backend, &key)?;
        if let Some(warning) = moe_cache_auto_warning(&cfg, &key.placement, fit_applied) {
            log::warn!("{warning}");
        } else if cfg.moe_cache_mib == Some(MoeCacheMib::Auto) {
            log::info!(
                "moe_cache_mib = auto: the fit chose a MoE cache of {} MiB for {}",
                fitted_moe_cache_mib.unwrap_or(0),
                cfg.model
            );
        }
        let cfg = with_fitted_moe_cache(with_fitted_n_ctx(cfg, fitted_n_ctx), fitted_moe_cache_mib);
        if let Some(warning) =
            moe_cache_unused_warning(&cfg, &MoeCacheFacts::of(&model, target_offload))
        {
            log::warn!("{warning}");
        }

        let model_hf_repo = match parse_model_ref(&cfg.model) {
            Ok(ModelRef::Hf(hf_ref)) => Some(hf_ref.repo),
            _ => None,
        };
        let multimodal =
            MultimodalContext::new(&model, &cfg, model_hf_repo.as_deref())?.map(Arc::new);

        let placement = key.placement.clone();
        // A model configured for a fit is gated even when the fit found nothing: it is loaded
        // with default offload, and concurrent contexts would each claim the free memory.
        let generation_gate = key.is_fitted().then(GenerationGate::default);
        let worker = {
            let (model, mtp_model, loras) =
                (Arc::clone(&model), mtp_model.clone(), Arc::clone(&loras));
            Arc::new(ModelWorker::new("llama-cpp-kept-context", move || {
                ModelEnv {
                    model: Arc::clone(&model),
                    mtp_model: mtp_model.clone(),
                    loras: Arc::clone(&loras),
                }
            }))
        };
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(CachedModel {
            key,
            model: Arc::clone(&model),
            multimodal: multimodal.as_ref().map(Arc::clone),
            mtp_model: mtp_model.as_ref().map(Arc::clone),
            loras: Arc::clone(&loras),
            fitted_n_ctx,
            fitted_moe_cache_mib,
            generation_gate: generation_gate.clone(),
            worker: Arc::clone(&worker),
        });

        let provider = Self {
            model,
            cfg,
            multimodal,
            mtp_model,
            loras,
            generation_gate,
            worker,
        };
        Self::log_memory_advisory(&provider, fit_applied, &placement);
        Ok(provider)
    }

    /// Log advisory memory warnings at startup.
    ///
    /// `fit_applied` means a fit ran and set the load params (not merely that one was
    /// configured): llama.cpp then fitted the model to free memory. The estimate here assumes a
    /// full-size KV cache on every layer, which is pessimistic for sliding-window models, so it
    /// only informs then.
    fn log_memory_advisory(provider: &Self, fit_applied: bool, placement: &ResolvedPlacement) {
        if let Some(warning) = missing_context_size_warning(&provider.cfg, placement) {
            log::warn!("{warning}");
        }
        if let Some(n_ctx) = provider.cfg.n_ctx {
            let est = estimate_context_memory(&provider.model, &provider.cfg, n_ctx);
            log::info!(
                "Model loaded: {} layers, {} KV heads, {}. {}",
                provider.model.n_layer(),
                provider.model.n_head_kv(),
                if est.gpu_memory_bytes > 0 {
                    format!("GPU: {} ({:.1}GB)", est.gpu_name, est.gpu_gb())
                } else {
                    "GPU: unknown".to_string()
                },
                est.summary(),
            );
            if !fit_applied && est.gpu_memory_bytes > 0 && est.total_bytes > est.gpu_memory_bytes {
                let suggestions = MemoryEstimate::suggestions(
                    n_ctx,
                    provider.cfg.kv_cache_type_k.is_some()
                        || provider.cfg.kv_cache_type_v.is_some(),
                    provider.cfg.flash_attention.is_some(),
                );
                log::warn!(
                    "Configured n_ctx={} may exceed available GPU memory. \
                     Estimated {:.1}GB needed but only {:.1}GB available on {}. \
                     This could cause a GPU error during inference.\n{}",
                    n_ctx,
                    est.total_gb(),
                    est.gpu_gb(),
                    est.gpu_name,
                    suggestions,
                );
            }
        }
    }
}

#[async_trait]
impl ChatProvider for LlamaCppProvider {
    fn capabilities(&self) -> ChatCapabilities {
        chat_capabilities(self.cfg.n_ctx)
    }

    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        querymt::chat::reject_tool_changes("llama-cpp", call.messages)?;
        let (messages, tools) = (call.messages, call.tools);
        let cfg = self.cfg.with_overrides(call.options);
        let max_tokens = cfg.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);

        // Extract media from messages (empty vec if none)
        let media = crate::multimodal::extract_media(messages);

        // Validate: if images present but no multimodal support, error
        if !media.is_empty() && self.multimodal.is_none() {
            return Err(LLMError::InvalidRequest(
                "Images provided but model does not support vision. \
                 Please configure mmproj_path or use a vision-capable model."
                    .into(),
            ));
        }

        // Convert media to bitmaps (if multimodal context available)
        let bitmaps = if let Some(mm_ctx) = self.multimodal.as_ref().filter(|_| !media.is_empty()) {
            let ctx = mm_ctx.lock()?;
            media
                .iter()
                .map(|m| m.to_bitmap(&ctx))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            vec![]
        };

        // Only route through MTMD when the prompt actually contains media.
        let active_multimodal = if bitmaps.is_empty() {
            None
        } else {
            self.multimodal.as_deref()
        };
        let media_marker = active_multimodal.map(|m| m.marker());
        let media_inputs = MediaInputs {
            ctx: active_multimodal,
            bitmaps: &bitmaps,
        };
        // Held until the reply is complete, across the retries below.
        let _turn = hold_generation(self.generation_gate.as_deref());

        // If tools are provided and not empty, use tool-aware generation
        if let Some(tools) = tools
            && !tools.is_empty()
        {
            let template_result =
                apply_template_with_tools(&self.model, &cfg, messages, tools, media_marker)?;
            let (job_cfg, job_template) = (cfg.clone(), template_result.clone());
            let generated =
                self.dispatcher()
                    .dispatch(&cfg, media_inputs, move |models, slot, media| {
                        generate_with_tools(
                            models,
                            &job_cfg,
                            &job_template,
                            max_tokens,
                            None,
                            media,
                            slot,
                        )
                    })?;
            let (content, thinking, tool_calls, _) =
                parse_tool_response(&template_result, &generated.text)?;
            let finish_reason = generated
                .termination
                .finish_reason(tool_calls.as_ref().is_some_and(|calls| !calls.is_empty()));

            return Ok(LlamaCppChatResponse {
                text: content,
                thinking,
                tool_calls,
                finish_reason,
                usage: generated.usage,
            }
            .into());
        }

        // Structured output: use OAI-compat template so the schema is converted
        // to a GBNF grammar that constrains sampling to valid JSON.
        if cfg.json_schema.is_some() {
            let template_result =
                apply_template_for_thinking(&self.model, &cfg, messages, media_marker)?;
            let (job_cfg, job_template) = (cfg.clone(), template_result.clone());
            let generated =
                self.dispatcher()
                    .dispatch(&cfg, media_inputs, move |models, slot, media| {
                        generate_with_tools(
                            models,
                            &job_cfg,
                            &job_template,
                            max_tokens,
                            None,
                            media,
                            slot,
                        )
                    })?;
            let (content, thinking, _tool_calls, _) =
                parse_tool_response(&template_result, &generated.text)?;
            let finish_reason = generated.termination.finish_reason(false);
            return Ok(LlamaCppChatResponse {
                text: content,
                thinking,
                tool_calls: None,
                finish_reason,
                usage: generated.usage,
            }
            .into());
        }

        // Standard generation (with or without images)
        let (prompt, used_chat_template) = build_prompt(&self.model, &cfg, messages, media_marker)?;

        // Call unified generate() with optional multimodal params
        let dispatcher = self.dispatcher();
        let run = |prompt: String| {
            let job_cfg = cfg.clone();
            dispatcher.dispatch(&cfg, media_inputs, move |models, slot, media| {
                generate(models, &job_cfg, &prompt, max_tokens, None, media, slot)
            })
        };
        let mut generated = run(prompt.clone())?;
        // Retry alternate prompt formats only when the model ended immediately.
        if generated.text.trim().is_empty()
            && generated.termination == crate::response::GenerationTermination::Eog
            && used_chat_template
            && cfg.use_chat_template.is_none()
        {
            let (fallback_prompt, _) =
                build_prompt_with(&self.model, &cfg, messages, false, media_marker)?;
            generated = run(fallback_prompt)?;
        }
        if generated.text.trim().is_empty()
            && generated.termination == crate::response::GenerationTermination::Eog
        {
            let raw_prompt = build_raw_prompt(&cfg, messages)?;
            generated = run(raw_prompt)?;
        }
        let reasoning_format = crate::common_chat::ReasoningFormat::detect(&prompt);
        let parsed = crate::chat_format::parse_assistant_format_with_state(
            &generated.text,
            reasoning_format,
            false,
        );
        let clean_text = parsed.content;
        let thinking = parsed.thinking;
        Ok(LlamaCppChatResponse {
            text: clean_text,
            thinking,
            tool_calls: None,
            finish_reason: generated.termination.finish_reason(false),
            usage: generated.usage,
        }
        .into())
    }

    async fn chat_stream(&self, call: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
        querymt::chat::reject_tool_changes("llama-cpp", call.messages)?;
        let (messages, tools) = (call.messages, call.tools);
        let cfg = self.cfg.with_overrides(call.options);
        let max_tokens = cfg.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
        let (tx, rx) = mpsc::unbounded();

        // Extract media from messages
        let media = crate::multimodal::extract_media(messages);

        // Validate multimodal support
        if !media.is_empty() && self.multimodal.is_none() {
            return Err(LLMError::InvalidRequest(
                "Images provided but model does not support vision.".into(),
            ));
        }

        // Convert media to bitmaps
        let bitmaps = if let Some(mm_ctx) = self.multimodal.as_ref().filter(|_| !media.is_empty()) {
            let ctx = mm_ctx.lock()?;
            media
                .iter()
                .map(|m| m.to_bitmap(&ctx))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            vec![]
        };

        let active_multimodal = if bitmaps.is_empty() {
            None
        } else {
            self.multimodal.as_deref()
        };
        let media_marker = active_multimodal.map(|m| m.marker());

        // If tools are provided and not empty, use tool-aware streaming
        if let Some(tools) = tools
            && !tools.is_empty()
        {
            let template_result =
                apply_template_with_tools(&self.model, &cfg, messages, tools, media_marker)?;
            let dispatcher = self.dispatcher();
            let gate = self.generation_gate.clone();
            let multimodal = if bitmaps.is_empty() {
                None
            } else {
                self.multimodal.clone()
            };

            thread::spawn(move || {
                let _turn = hold_generation(gate.as_deref());
                // The consumer may have gone while the request waited for its turn: it
                // then does not run, and the kept context is not touched.
                if tx.is_closed() {
                    return;
                }
                let job_cfg = cfg.clone();
                let job_tx = tx.clone();
                match dispatcher.dispatch(
                    &cfg,
                    MediaInputs {
                        ctx: multimodal.as_deref(),
                        bitmaps: &bitmaps,
                    },
                    move |models, slot, media| {
                        generate_streaming_with_tools(
                            models,
                            &job_cfg,
                            &template_result,
                            max_tokens,
                            None,
                            &job_tx,
                            media,
                            slot,
                        )
                    },
                ) {
                    Ok((usage, termination, has_tool_calls)) => {
                        let _ = tx.unbounded_send(Ok(querymt::chat::StreamChunk::Usage(usage)));
                        let _ = tx.unbounded_send(Ok(querymt::chat::StreamChunk::Done {
                            finish_reason: termination.finish_reason(has_tool_calls),
                        }));
                    }
                    Err(err) => {
                        let _ = tx.unbounded_send(Err(err));
                    }
                }
            });

            return Ok(Box::pin(rx));
        }

        // No-tool streaming uses the same Rust-side template path as tool
        // streaming so thinking markers are routed to StreamChunk::Thinking.
        // Template failures are surfaced instead of silently degrading to raw
        // streaming, which would leak <think> tags to the UI.
        let thinking_template =
            apply_template_for_thinking(&self.model, &cfg, messages, media_marker)?;
        let dispatcher = self.dispatcher();
        let gate = self.generation_gate.clone();
        let multimodal = if bitmaps.is_empty() {
            None
        } else {
            self.multimodal.clone()
        };

        thread::spawn(move || {
            let _turn = hold_generation(gate.as_deref());
            // The consumer may have gone while the request waited for its turn.
            if tx.is_closed() {
                return;
            }
            let job_cfg = cfg.clone();
            let job_tx = tx.clone();
            match dispatcher.dispatch(
                &cfg,
                MediaInputs {
                    ctx: multimodal.as_deref(),
                    bitmaps: &bitmaps,
                },
                move |models, slot, media| {
                    generate_streaming_with_thinking(
                        models,
                        &job_cfg,
                        &thinking_template,
                        max_tokens,
                        None,
                        &job_tx,
                        media,
                        slot,
                    )
                },
            ) {
                Ok((usage, termination)) => {
                    let _ = tx.unbounded_send(Ok(querymt::chat::StreamChunk::Usage(usage)));
                    let _ = tx.unbounded_send(Ok(querymt::chat::StreamChunk::Done {
                        finish_reason: termination.finish_reason(false),
                    }));
                }
                Err(err) => {
                    let _ = tx.unbounded_send(Err(err));
                }
            }
        });

        Ok(Box::pin(rx))
    }
}

#[async_trait]
impl CompletionProvider for LlamaCppProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
        if req.suffix.is_some() {
            return Err(LLMError::NotImplemented(
                "Suffix completion is not supported by llama.cpp provider".into(),
            ));
        }

        let max_tokens = req
            .max_tokens
            .or(self.cfg.max_tokens)
            .unwrap_or(DEFAULT_MAX_TOKENS);
        // Completions are text-only, no multimodal support
        let _turn = hold_generation(self.generation_gate.as_deref());
        let (job_cfg, prompt, temperature) =
            (self.cfg.clone(), req.prompt.clone(), req.temperature);
        let generated = self.dispatcher().dispatch(
            &self.cfg,
            MediaInputs::default(),
            move |models, slot, media| {
                generate(
                    models,
                    &job_cfg,
                    &prompt,
                    max_tokens,
                    temperature,
                    media,
                    slot,
                )
            },
        )?;
        Ok(CompletionResponse {
            text: generated.text,
        })
    }
}

#[async_trait]
impl EmbeddingProvider for LlamaCppProvider {
    async fn embed(&self, _input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented(
            "Embeddings are not supported by llama.cpp provider".into(),
        ))
    }
}

impl LLMProvider for LlamaCppProvider {}

#[cfg(test)]
mod tests {
    use super::{
        GenerationGate, LoadOptions, ModelCacheKey, MoeCacheFacts, Offload, TargetOffload,
        bundled_mtp_requested, cache_key, chat_capabilities, fit_settings, hold_generation,
        missing_context_size_warning, moe_cache_auto_warning, moe_cache_unused_warning, offload,
        sidecar_model_params, target_model_params, with_fitted_moe_cache, with_fitted_n_ctx,
    };
    use crate::config::{
        LlamaCppConfig, LoraAdapterConfig, LoraScale, MoeCacheMib, SpeculativeConfig,
        SpeculativeType,
    };
    use crate::placement::ResolvedPlacement;
    use std::num::NonZeroU64;
    use std::path::{Path, PathBuf};

    #[test]
    fn a_fitted_model_runs_one_generation_at_a_time() {
        let gate = GenerationGate::default();
        let first = hold_generation(Some(&gate));
        assert!(first.is_some());
        assert!(
            gate.try_lock().is_err(),
            "a second generation waits for the first"
        );
        drop(first);
        assert!(
            gate.try_lock().is_ok(),
            "the turn is released with the guard"
        );
    }

    #[test]
    fn an_unfitted_model_has_no_generation_gate() {
        assert!(hold_generation(None).is_none());
    }

    fn base_config() -> LlamaCppConfig {
        LlamaCppConfig {
            model: "/path/to/model.gguf".to_string(),
            ..Default::default()
        }
    }

    fn speculative(model: Option<&str>) -> Option<SpeculativeConfig> {
        Some(SpeculativeConfig {
            kind: SpeculativeType::Mtp,
            model: model.map(str::to_string),
            n_max: None,
            n_min: None,
            p_min: None,
            n_gpu_layers: None,
            main_gpu: None,
        })
    }

    #[test]
    fn bundled_mtp_only_without_sidecar() {
        let mut cfg = base_config();
        assert!(!bundled_mtp_requested(&cfg), "no speculative config");

        cfg.speculative = speculative(None);
        assert!(bundled_mtp_requested(&cfg), "bundled MTP without sidecar");

        cfg.speculative = speculative(Some("draft.gguf"));
        assert!(!bundled_mtp_requested(&cfg), "sidecar overrides bundled");
    }

    #[test]
    fn target_params_enable_mtp_only_when_requested() {
        let p = ResolvedPlacement::default();
        assert!(
            !target_model_params(&p, None, false, &LoadOptions::default())
                .unwrap()
                .load_mtp(),
            "load_mtp stays off by default"
        );
        assert!(
            target_model_params(&p, Some(33), true, &LoadOptions::default())
                .unwrap()
                .load_mtp(),
            "load_mtp enabled when requested"
        );
        assert_eq!(
            target_model_params(&p, Some(33), false, &LoadOptions::default())
                .unwrap()
                .n_gpu_layers(),
            33,
            "gpu layers preserved"
        );
    }

    fn placement_for(extra: &str) -> ResolvedPlacement {
        use crate::placement::DeviceInfo;
        let cfg: LlamaCppConfig =
            serde_json::from_str(&format!(r#"{{"model":"m.gguf",{extra}}}"#)).unwrap();
        let devs: Vec<DeviceInfo> = (0..2)
            .map(|index| DeviceInfo {
                index,
                name: format!("CUDA{index}"),
            })
            .collect();
        ResolvedPlacement::resolve(&cfg, &devs).unwrap()
    }

    #[test]
    fn target_params_carry_tensor_split() {
        let p = placement_for(r#""tensor_split":[3,1]"#);
        let params = target_model_params(&p, None, false, &LoadOptions::default()).unwrap();
        assert_eq!(&params.tensor_split()[..2], &[3.0, 1.0]);
    }

    #[test]
    fn sidecar_params_never_split() {
        let p = placement_for(r#""tensor_split":[3,1],"split_mode":"layer""#);
        let params = sidecar_model_params(&p, Some(7), &LoadOptions::default()).unwrap();
        assert!(params.tensor_split().is_empty(), "sidecar is not split");
        assert_eq!(params.n_gpu_layers(), 7);
    }

    #[test]
    fn cache_key_distinguishes_placement() {
        let base = ModelCacheKey {
            model_path: PathBuf::from("/path/to/model.gguf"),
            offload: Offload::Fixed(None),
            placement: placement_for(r#""tensor_split":[3,1]"#),
            load_mtp: false,
            mtp_model_path: None,
            mtp_n_gpu_layers: None,
            lora_paths: Box::default(),
            load: LoadOptions::default(),
            shard_paths: Box::default(),
        };
        let mut other = base.clone();
        other.placement = placement_for(r#""tensor_split":[1,1]"#);
        assert_ne!(base, other, "tensor_split must invalidate the cache key");
    }

    fn key_for(cfg: &LlamaCppConfig, lora_paths: &[&str]) -> ModelCacheKey {
        let paths: Vec<PathBuf> = lora_paths.iter().map(PathBuf::from).collect();
        cache_key(
            cfg,
            Path::new("/path/to/model.gguf"),
            None,
            &paths,
            &[],
            ResolvedPlacement::default(),
        )
    }

    #[test]
    fn changed_adapter_list_reloads_the_model() {
        let cfg = base_config();
        let a = key_for(&cfg, &["/models/a.gguf"]);
        let b = key_for(&cfg, &["/models/b.gguf"]);
        let none = key_for(&cfg, &[]);
        assert_ne!(a, b);
        assert_ne!(a, none);
        assert_ne!(b, none);
    }

    #[test]
    fn changed_scale_reuses_the_loaded_model() {
        let scaled = |scale: f32| {
            let mut cfg = base_config();
            cfg.lora = vec![
                LoraAdapterConfig::new("/models/a.gguf").with_scale(LoraScale::new(scale).unwrap()),
            ];
            key_for(&cfg, &["/models/a.gguf"])
        };
        assert_eq!(scaled(1.0), scaled(0.5));
    }

    #[test]
    fn more_than_one_adapter_rejected_before_model_load() {
        use crate::provider::LlamaCppProvider;
        use querymt::error::LLMError;

        let mut cfg = base_config();
        cfg.model = "/nonexistent/base-model.gguf".to_owned();
        cfg.lora = vec![
            LoraAdapterConfig::new("/nonexistent/a.gguf"),
            LoraAdapterConfig::new("/nonexistent/b.gguf"),
        ];

        let Some(LLMError::InvalidRequest(message)) = LlamaCppProvider::new(cfg).err() else {
            panic!("expected an InvalidRequest error");
        };
        assert!(message.contains("only one"), "{message}");
        assert!(!message.contains("Model path does not exist"), "{message}");
    }

    #[test]
    fn invalid_model_ref_rejected_before_adapter_download() {
        use crate::provider::LlamaCppProvider;
        use querymt::error::LLMError;

        // The adapter is a Hugging Face ref (it would need the network), the
        // model is a repo without selector. The model error must win without
        // any download being attempted.
        let mut cfg = base_config();
        cfg.model = "owner/repo".to_owned();
        cfg.lora = vec![LoraAdapterConfig::new("owner/repo:adapter.gguf")];

        let Some(LLMError::InvalidRequest(message)) = LlamaCppProvider::new(cfg).err() else {
            panic!("expected an InvalidRequest error");
        };
        assert!(message.contains("selector"), "{message}");
    }

    #[test]
    fn cache_key_distinguishes_bundled_mtp() {
        let base = ModelCacheKey {
            model_path: PathBuf::from("/path/to/model.gguf"),
            offload: Offload::Fixed(None),
            placement: ResolvedPlacement::default(),
            load_mtp: false,
            mtp_model_path: None,
            mtp_n_gpu_layers: None,
            lora_paths: Box::default(),
            load: LoadOptions::default(),
            shard_paths: Box::default(),
        };
        let mut with_mtp = base.clone();
        with_mtp.load_mtp = true;
        assert_ne!(base, with_mtp, "load_mtp must invalidate the cache key");
    }

    fn fit_config() -> LlamaCppConfig {
        let mut cfg = base_config();
        cfg.fit = Some(true);
        cfg
    }

    fn unfitted_config() -> LlamaCppConfig {
        let mut cfg = base_config();
        cfg.fit = Some(false);
        cfg
    }

    // Without the `common` feature there is no fit, so a defaulted fit is
    // skipped (`no_default_fit_without_common`).
    #[cfg(feature = "common")]
    #[test]
    fn unconfigured_model_is_fitted() {
        let placement = ResolvedPlacement::default();
        let cfg = base_config();
        assert_eq!((cfg.fit, cfg.n_ctx), (None, None));
        let Offload::Fit(settings) = offload(&cfg, &placement) else {
            panic!("an unconfigured model is fitted");
        };
        // No context size is passed in, so the fit picks it.
        assert_eq!(settings.context.n_ctx, None);
    }

    #[cfg(feature = "common")]
    #[test]
    fn configured_n_ctx_is_kept_by_the_fit() {
        let placement = ResolvedPlacement::default();
        let mut cfg = base_config();
        cfg.n_ctx = Some(65_536);
        let Offload::Fit(settings) = offload(&cfg, &placement) else {
            panic!("a model with n_ctx and no fit is fitted");
        };
        // The fit places the model for this size and does not change it.
        assert_eq!(settings.context.n_ctx, Some(65_536));
        assert_eq!(with_fitted_n_ctx(cfg, Some(4096)).n_ctx, Some(65_536));
    }

    #[cfg(not(feature = "common"))]
    #[test]
    fn no_default_fit_without_common() {
        let placement = ResolvedPlacement::default();
        assert_eq!(offload(&base_config(), &placement), Offload::Fixed(None));
        for cfg in [base_config(), fit_config()] {
            let warning = missing_context_size_warning(&cfg, &placement).expect("a warning");
            assert!(warning.contains("`common` feature"), "{warning}");
            assert!(warning.contains("n_ctx"), "{warning}");
        }
    }

    #[test]
    fn fit_can_be_turned_off() {
        let placement = ResolvedPlacement::default();
        assert_eq!(fit_settings(&unfitted_config(), &placement), None);
        assert_eq!(
            offload(&unfitted_config(), &placement),
            Offload::Fixed(None)
        );
    }

    #[test]
    fn configured_n_ctx_is_reported() {
        let mut cfg = base_config();
        cfg.n_ctx = Some(32_768);
        assert_eq!(
            chat_capabilities(cfg.n_ctx).context_window,
            NonZeroU64::new(32_768)
        );
    }

    #[test]
    fn fitted_size_is_reported() {
        let cfg = with_fitted_n_ctx(base_config(), Some(24_576));
        assert_eq!(
            chat_capabilities(cfg.n_ctx).context_window,
            NonZeroU64::new(24_576)
        );
    }

    #[test]
    fn configured_n_ctx_wins_over_a_fit() {
        let mut cfg = fit_config();
        cfg.n_ctx = Some(8192);
        let cfg = with_fitted_n_ctx(cfg, Some(24_576));
        assert_eq!(
            chat_capabilities(cfg.n_ctx).context_window,
            NonZeroU64::new(8192)
        );
    }

    #[test]
    fn no_window_is_reported_without_a_size() {
        assert_eq!(chat_capabilities(None).context_window, None);
        assert_eq!(chat_capabilities(Some(0)).context_window, None);
        // The other capabilities are unchanged.
        assert!(chat_capabilities(None).streaming);
    }

    #[test]
    fn warns_when_the_fit_is_off() {
        let warning =
            missing_context_size_warning(&unfitted_config(), &ResolvedPlacement::default())
                .expect("a warning");
        assert!(warning.contains("fit = false"), "{warning}");
        assert!(warning.contains("n_ctx"), "{warning}");
    }

    #[test]
    fn warns_when_the_fit_is_skipped() {
        let mut cfg = base_config();
        cfg.n_gpu_layers = Some(99);
        let warning =
            missing_context_size_warning(&cfg, &ResolvedPlacement::default()).expect("a warning");
        assert!(warning.contains("n_gpu_layers"), "{warning}");
        assert!(warning.contains("n_ctx"), "{warning}");
    }

    #[cfg(feature = "common")]
    #[test]
    fn warns_when_the_fit_picked_no_size() {
        // A default-fit config whose `n_ctx` is still unset after the load.
        let warning = missing_context_size_warning(&base_config(), &ResolvedPlacement::default())
            .expect("a warning");
        assert!(warning.contains("no context size"), "{warning}");
        assert!(warning.contains("n_ctx"), "{warning}");
    }

    #[test]
    fn no_warning_when_a_size_is_set() {
        let mut cfg = unfitted_config();
        cfg.n_ctx = Some(8192);
        assert_eq!(
            missing_context_size_warning(&cfg, &ResolvedPlacement::default()),
            None
        );
    }

    #[test]
    fn fit_uses_llama_cli_defaults() {
        let settings = fit_settings(&fit_config(), &ResolvedPlacement::default()).unwrap();
        assert_eq!(settings.n_ctx_min, 4096);
        assert_eq!(settings.margin_bytes, 1024 << 20);

        let mut cfg = fit_config();
        cfg.fit_min_ctx = Some(8192);
        cfg.fit_margin_mib = Some(512);
        let settings = fit_settings(&cfg, &ResolvedPlacement::default()).unwrap();
        assert_eq!(settings.n_ctx_min, 8192);
        assert_eq!(settings.margin_bytes, 512 << 20);
    }

    #[test]
    fn fit_is_skipped_when_nothing_is_left_to_fit() {
        let default = ResolvedPlacement::default();

        let mut cfg = fit_config();
        cfg.n_gpu_layers = Some(99);
        assert_eq!(fit_settings(&cfg, &default), None, "n_gpu_layers is set");

        let mut cfg = fit_config();
        cfg.speculative = speculative(Some("/models/draft.gguf"));
        assert_eq!(fit_settings(&cfg, &default), None, "speculative sidecar");

        let split = placement_for(r#""tensor_split":[3,1]"#);
        assert_eq!(fit_settings(&fit_config(), &split), None, "placement set");
    }

    #[test]
    fn cache_key_follows_what_the_fit_measured() {
        let fitted = |edit: fn(&mut LlamaCppConfig)| {
            let mut cfg = fit_config();
            edit(&mut cfg);
            key_for(&cfg, &[])
        };
        let base = fitted(|_| {});
        assert_eq!(base, fitted(|_| {}));
        assert_ne!(base, key_for(&unfitted_config(), &[]), "fit on vs off");
        assert_ne!(base, fitted(|c| c.n_ctx = Some(120_000)));
        assert_ne!(base, fitted(|c| c.kv_cache_type_k = Some("q8_0".into())));
        assert_ne!(base, fitted(|c| c.swa_full = Some(true)));
        assert_ne!(base, fitted(|c| c.fit_min_ctx = Some(8192)));
        assert_ne!(base, fitted(|c| c.fit_margin_mib = Some(2048)));
    }

    #[test]
    fn fit_and_n_gpu_layers_are_exclusive_in_the_offload() {
        let default = ResolvedPlacement::default();
        assert_eq!(offload(&unfitted_config(), &default), Offload::Fixed(None));

        let mut cfg = base_config();
        cfg.n_gpu_layers = Some(99);
        assert_eq!(offload(&cfg, &default), Offload::Fixed(Some(99)));

        assert!(matches!(offload(&fit_config(), &default), Offload::Fit(_)));

        // `fit = true` with `n_gpu_layers` set has nothing to fit: the
        // configured layer count wins.
        let mut cfg = fit_config();
        cfg.n_gpu_layers = Some(99);
        assert_eq!(offload(&cfg, &default), Offload::Fixed(Some(99)));
    }

    #[test]
    fn fixed_offload_loads_with_the_configured_layers_and_no_fitted_context() {
        let mut cfg = base_config();
        cfg.n_gpu_layers = Some(99);
        let key = key_for(&cfg, &[]);
        assert!(!key.is_fitted());
        let target = key.target_params().unwrap();
        assert_eq!(target.params.n_gpu_layers(), 99);
        assert_eq!(target.fitted_n_ctx, None);
        assert!(!target.fit_applied);
    }

    #[test]
    fn sidecar_key_carries_its_path_and_gpu_layers() {
        let mut cfg = base_config();
        cfg.n_gpu_layers = Some(20);
        cfg.speculative = speculative(Some("/models/draft.gguf"));

        let key = cache_key(
            &cfg,
            Path::new("/path/to/model.gguf"),
            Some(Path::new("/models/draft.gguf")),
            &[],
            &[],
            ResolvedPlacement::default(),
        );
        assert_eq!(key.model_path, Path::new("/path/to/model.gguf"));
        assert_eq!(
            key.mtp_model_path.as_deref(),
            Some(Path::new("/models/draft.gguf"))
        );
        assert!(!key.load_mtp, "a sidecar replaces the bundled tensors");
        // The sidecar follows the target's layer count unless it sets its own.
        assert_eq!(key.mtp_n_gpu_layers, Some(20));

        cfg.speculative.as_mut().unwrap().n_gpu_layers = Some(5);
        let key = cache_key(
            &cfg,
            Path::new("/path/to/model.gguf"),
            Some(Path::new("/models/draft.gguf")),
            &[],
            &[],
            ResolvedPlacement::default(),
        );
        assert_eq!(key.mtp_n_gpu_layers, Some(5));
        assert_eq!(
            key.offload,
            Offload::Fixed(Some(20)),
            "target is unaffected"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cache_key_keeps_non_utf8_paths_intact() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let path = Path::new(OsStr::from_bytes(b"/models/caf\xe9.gguf"));
        let key = cache_key(
            &base_config(),
            path,
            None,
            &[],
            &[],
            ResolvedPlacement::default(),
        );
        assert_eq!(key.model_path, path, "a lossy conversion would change it");
        let other = Path::new(OsStr::from_bytes(b"/models/caf\xe8.gguf"));
        let other = cache_key(
            &base_config(),
            other,
            None,
            &[],
            &[],
            ResolvedPlacement::default(),
        );
        assert_ne!(key, other, "distinct paths are distinct keys");
    }

    #[test]
    fn fitted_context_never_overrides_a_configured_one() {
        let mut cfg = base_config();
        assert_eq!(
            with_fitted_n_ctx(cfg.clone(), Some(32_768)).n_ctx,
            Some(32_768)
        );
        assert_eq!(with_fitted_n_ctx(cfg.clone(), None).n_ctx, None);
        cfg.n_ctx = Some(8192);
        assert_eq!(with_fitted_n_ctx(cfg, Some(32_768)).n_ctx, Some(8192));
    }

    #[test]
    fn selector_that_is_neither_a_file_nor_a_tag_is_rejected() {
        let err = super::LlamaCppProvider::check_model_ref("owner/repo-GGUF:some folder/Q4")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(".gguf file path or a quantization tag"),
            "{err}"
        );
        for ok in [
            "owner/repo-GGUF:UD-Q5_K_M",
            "owner/repo-GGUF:Q8_0/model-Q8_0.gguf",
            "hf:owner/repo-GGUF:Q8_0/model-Q8_0.gguf",
            "/models/m.gguf",
        ] {
            super::LlamaCppProvider::check_model_ref(ok).expect(ok);
        }
    }

    #[test]
    fn repository_without_a_selector_is_rejected() {
        let err = super::LlamaCppProvider::check_model_ref("unsloth/Qwen4-35B-A3B-GGUF")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("unsloth/Qwen4-35B-A3B-GGUF:<selector>"),
            "{err}"
        );
    }

    #[test]
    fn sidecar_tag_resolves_like_the_model_tag() {
        use querymt_provider_common::{HfModelRef, HfSelector};
        use std::cell::RefCell;

        let requested = RefCell::new(Vec::new());
        let fetch = |model: &HfModelRef| {
            requested.borrow_mut().push(model.clone());
            Ok(PathBuf::from("/cache/draft-Q8_0.gguf"))
        };
        let mut cfg = base_config();
        cfg.speculative = speculative(Some("owner/draft-GGUF:Q8_0"));

        let sidecar = super::LlamaCppProvider::resolve_sidecar_path(&cfg, &fetch).unwrap();
        assert_eq!(
            sidecar.as_deref(),
            Some(Path::new("/cache/draft-Q8_0.gguf"))
        );
        assert_eq!(
            requested.borrow().clone(),
            vec![HfModelRef {
                repo: "owner/draft-GGUF".to_string(),
                selector: HfSelector::Tag("Q8_0".to_string()),
            }]
        );

        cfg.speculative = speculative(None);
        assert_eq!(
            super::LlamaCppProvider::resolve_sidecar_path(&cfg, &fetch).unwrap(),
            None
        );
    }

    // ---- load options, shards, MoE cache and the MTP fit ----

    fn mmap_lazy() -> LoadOptions {
        LoadOptions {
            load_mode: Some(crate::config::LoadMode::Mmap),
            lazy_mode: Some(crate::config::LazyMode::On),
            ..LoadOptions::default()
        }
    }

    fn overrides(entries: &[(&str, &str)]) -> LoadOptions {
        LoadOptions {
            override_tensor: entries
                .iter()
                .map(|(p, b)| ((*p).to_owned(), (*b).to_owned()))
                .collect(),
            ..LoadOptions::default()
        }
    }

    fn params_with(
        load: &LoadOptions,
    ) -> Result<llama_cpp_2::model::params::LlamaModelParams, querymt::error::LLMError> {
        target_model_params(&ResolvedPlacement::default(), None, false, load)
    }

    #[test]
    fn load_mode_mmap_is_applied() {
        use llama_cpp_2::model::params::LlamaLoadMode;
        let params = params_with(&mmap_lazy()).unwrap();
        assert_eq!(params.load_mode(), LlamaLoadMode::Mmap);
    }

    #[test]
    fn lazy_mode_on_is_applied() {
        use llama_cpp_2::model::params::LlamaLazyMode;
        let params = params_with(&mmap_lazy()).unwrap();
        assert_eq!(params.lazy_mode(), LlamaLazyMode::On);
    }

    #[test]
    fn unset_load_and_lazy_mode_keep_the_llama_cpp_default() {
        use llama_cpp_2::model::params::{LlamaLazyMode, LlamaLoadMode};
        let defaults = llama_cpp_2::model::params::LlamaModelParams::default();
        let params = params_with(&LoadOptions::default()).unwrap();
        assert_eq!(params.load_mode(), defaults.load_mode());
        assert_eq!(params.load_mode(), LlamaLoadMode::Auto);
        assert_eq!(params.lazy_mode(), defaults.lazy_mode());
        assert_eq!(params.lazy_mode(), LlamaLazyMode::Auto);
        assert!(params.tensor_buft_override_patterns().is_empty());
    }

    #[test]
    fn override_places_matching_tensors_in_the_cpu_buffer() {
        let params = params_with(&overrides(&[("per_layer_token_embd", "CPU")])).unwrap();
        assert_eq!(
            params.tensor_buft_override_patterns(),
            vec!["per_layer_token_embd".to_owned()]
        );
    }

    #[test]
    fn first_matching_override_wins_keeps_the_configured_order() {
        // llama.cpp applies the first override whose pattern matches; the params keep the
        // configured order so that is the user's first entry.
        let params = params_with(&overrides(&[
            ("ffn_.*_exps", "CPU"),
            ("blk\\.0\\..*", "CPU"),
        ]))
        .unwrap();
        assert_eq!(
            params.tensor_buft_override_patterns(),
            vec!["ffn_.*_exps".to_owned(), "blk\\.0\\..*".to_owned()]
        );
    }

    #[test]
    fn unknown_buffer_type_rejected_with_available_names() {
        use querymt::error::LLMError;
        let Err(LLMError::InvalidRequest(message)) =
            params_with(&overrides(&[("token_embd", "GPU7")]))
        else {
            panic!("expected an InvalidRequest error");
        };
        for expected in ["override_tensor[0]", "GPU7", "CPU"] {
            assert!(
                message.contains(expected),
                "missing {expected:?} in {message}"
            );
        }
    }

    // llama-cpp-2 checks the pattern only with `common`; without it a bad one fails at load.
    #[cfg(feature = "common")]
    #[test]
    fn invalid_override_pattern_rejected_before_loading() {
        use querymt::error::LLMError;
        let Err(LLMError::InvalidRequest(message)) =
            params_with(&overrides(&[("a=CPU-ok", "CPU"), ("blk.(0", "CPU")]))
        else {
            panic!("expected an InvalidRequest error");
        };
        assert!(message.contains("override_tensor[1]"), "{message}");
        assert!(
            message.contains("not a valid regular expression"),
            "{message}"
        );
    }

    #[test]
    fn sidecar_takes_only_the_load_mode_and_no_host() {
        use crate::config::CpuExperts;
        use llama_cpp_2::model::params::{LlamaLazyMode, LlamaLoadMode};
        let load = LoadOptions {
            load_mode: Some(crate::config::LoadMode::Mlock),
            no_host: Some(true),
            // The target's files and expert placement do not apply to a sidecar.
            lazy_mode: Some(crate::config::LazyMode::On),
            cpu_experts: CpuExperts::All,
            ..overrides(&[("token_embd", "CPU")])
        };
        let params = sidecar_model_params(&ResolvedPlacement::default(), None, &load).unwrap();
        assert_eq!(params.load_mode(), LlamaLoadMode::Mlock);
        assert!(params.no_host());
        assert_eq!(params.lazy_mode(), LlamaLazyMode::Auto);
        assert!(params.tensor_buft_override_patterns().is_empty());
    }

    #[test]
    fn no_host_is_applied_and_unset_keeps_the_llama_cpp_default() {
        let defaults = llama_cpp_2::model::params::LlamaModelParams::default();
        let unset = params_with(&LoadOptions::default()).unwrap();
        assert_eq!(unset.no_host(), defaults.no_host());
        assert!(!unset.no_host());
        let load = |no_host| LoadOptions {
            no_host: Some(no_host),
            ..LoadOptions::default()
        };
        assert!(params_with(&load(true)).unwrap().no_host());
        assert!(!params_with(&load(false)).unwrap().no_host());
    }

    fn cpu_experts(experts: crate::config::CpuExperts) -> LoadOptions {
        LoadOptions {
            cpu_experts: experts,
            ..LoadOptions::default()
        }
    }

    #[test]
    fn cpu_moe_places_every_expert_tensor_in_the_cpu_buffer() {
        use crate::config::{CpuExperts, FFN_EXPS_REGEX};
        let params = params_with(&cpu_experts(CpuExperts::All)).unwrap();
        assert_eq!(
            params.tensor_buft_override_patterns(),
            vec![FFN_EXPS_REGEX.to_owned()]
        );
        assert!(cpu_experts(CpuExperts::All).has_overrides());
        assert!(!LoadOptions::default().has_overrides());
    }

    #[test]
    fn n_cpu_moe_places_the_first_layers_experts_in_the_cpu_buffer() {
        use crate::config::CpuExperts;
        let params = params_with(&cpu_experts(CpuExperts::FirstLayers(2))).unwrap();
        assert_eq!(
            params.tensor_buft_override_patterns(),
            vec![
                r"blk\.0\.ffn_(up|down|gate|gate_up)_(ch|)exps".to_owned(),
                r"blk\.1\.ffn_(up|down|gate|gate_up)_(ch|)exps".to_owned(),
            ]
        );
    }

    #[test]
    fn configured_overrides_come_before_the_expert_overrides() {
        // llama.cpp uses the first matching override, so an explicit entry for the experts
        // wins over `cpu_moe`.
        use crate::config::{CpuExperts, FFN_EXPS_REGEX};
        let load = LoadOptions {
            cpu_experts: CpuExperts::All,
            ..overrides(&[("token_embd", "CPU")])
        };
        assert_eq!(
            params_with(&load).unwrap().tensor_buft_override_patterns(),
            vec!["token_embd".to_owned(), FFN_EXPS_REGEX.to_owned()]
        );
    }

    #[test]
    fn too_many_expert_overrides_name_n_cpu_moe() {
        use crate::config::CpuExperts;
        use querymt::error::LLMError;
        let Err(LLMError::InvalidRequest(message)) =
            params_with(&cpu_experts(CpuExperts::FirstLayers(u32::MAX)))
        else {
            panic!("expected an InvalidRequest error");
        };
        assert!(
            message.contains("n_cpu_moe") && message.contains("cpu_moe"),
            "{message}"
        );
    }

    // -- MoE cache that has nothing to serve

    fn facts(
        is_moe: Option<bool>,
        has_gpu: bool,
        n_gpu_layers: i32,
        n_overrides: usize,
    ) -> MoeCacheFacts {
        MoeCacheFacts {
            is_moe,
            has_gpu,
            n_layer: 40,
            offload: TargetOffload {
                n_gpu_layers,
                n_overrides,
            },
        }
    }

    fn auto_cache_config() -> LlamaCppConfig {
        let mut cfg = base_config();
        cfg.moe_cache_mib = Some(MoeCacheMib::Auto);
        cfg
    }

    #[test]
    fn fitted_moe_cache_resolves_auto_only() {
        let size = |cfg: LlamaCppConfig, fitted| with_fitted_moe_cache(cfg, fitted).moe_cache_mib;
        assert_eq!(
            size(auto_cache_config(), Some(6144)),
            Some(MoeCacheMib::Mib(6144))
        );
        // No fit result: `"auto"` means no cache, never a left-over `Auto` that contexts ignore.
        assert_eq!(size(auto_cache_config(), None), Some(MoeCacheMib::Mib(0)));
        // A configured size or none at all is left as it is.
        assert_eq!(
            size(cached(Some(4096)), Some(1)),
            Some(MoeCacheMib::Mib(4096))
        );
        assert_eq!(size(cached(None), Some(1)), None);
    }

    #[test]
    fn auto_moe_cache_without_a_fit_is_reported() {
        let placement = ResolvedPlacement::default();
        let say = |cfg: &LlamaCppConfig, fit_applied| {
            moe_cache_auto_warning(cfg, &placement, fit_applied)
        };
        assert!(say(&auto_cache_config(), true).is_none(), "the fit ran");
        assert!(say(&cached(Some(4096)), false).is_none(), "not auto");
        assert!(say(&base_config(), false).is_none(), "not configured");

        let mut cfg = auto_cache_config();
        cfg.fit = Some(false);
        let warning = say(&cfg, false).unwrap();
        assert!(
            warning.contains("moe_cache_mib") && warning.contains("auto"),
            "{warning}"
        );
        assert!(warning.contains("fit = false"), "{warning}");

        let mut cfg = auto_cache_config();
        cfg.n_gpu_layers = Some(10);
        let warning = say(&cfg, false).unwrap();
        assert!(warning.contains("n_gpu_layers is set"), "{warning}");
    }

    #[test]
    fn auto_moe_cache_is_part_of_the_cache_key_of_a_fit() {
        let key = |mib: Option<MoeCacheMib>| {
            key_with(
                |c| {
                    c.fit = Some(true);
                    c.moe_cache_mib = mib;
                },
                &[],
            )
        };
        assert_ne!(key(None), key(Some(MoeCacheMib::Auto)));
        assert_ne!(
            key(Some(MoeCacheMib::Mib(4096))),
            key(Some(MoeCacheMib::Auto))
        );
        assert_eq!(key(Some(MoeCacheMib::Auto)), key(Some(MoeCacheMib::Auto)));
    }

    #[cfg(feature = "common")]
    #[test]
    fn fit_reports_the_moe_cache_it_chose_for_auto() {
        use llama_cpp_2::model::params::FitResult;
        let load = LoadOptions::default();
        let settle = |cfg: &LlamaCppConfig, moe_cache_size: usize| {
            let settings = fit_settings(cfg, &ResolvedPlacement::default()).unwrap();
            let unfitted = || Ok(Box::pin(params_with(&load).unwrap()));
            super::settle_fit(
                Ok(FitResult {
                    n_ctx: 8192,
                    moe_cache_size,
                }),
                Box::pin(params_with(&load).unwrap()),
                &unfitted,
                &settings,
                &load,
                Path::new("/cache/m.gguf"),
                &[],
            )
            .unwrap()
        };
        let mut auto = auto_cache_config();
        auto.fit = Some(true);
        // Rounded down to whole MiB.
        let size = (6144usize << 20) + 12_345;
        assert_eq!(settle(&auto, size).fitted_moe_cache_mib, Some(6144));
        // The fit found no use for a cache: `Some(0)`, not "no fit".
        assert_eq!(settle(&auto, 0).fitted_moe_cache_mib, Some(0));
        // A configured size is not the fit's to report.
        let mut fixed = cached(Some(2048));
        fixed.fit = Some(true);
        assert_eq!(settle(&fixed, 2048 << 20).fitted_moe_cache_mib, None);
        assert_eq!(settle(&fit_config(), 0).fitted_moe_cache_mib, None);
    }

    fn cached(mib: Option<u32>) -> LlamaCppConfig {
        let mut cfg = base_config();
        cfg.moe_cache_mib = mib.map(MoeCacheMib::Mib);
        cfg
    }

    #[test]
    fn idle_moe_cache_is_reported() {
        let say = |mib, facts| moe_cache_unused_warning(&cached(mib), &facts);
        // Every layer offloaded (a negative count means all) with nothing on the CPU.
        for n_gpu_layers in [-1, 40, 99] {
            let warning = say(Some(4096), facts(Some(true), true, n_gpu_layers, 0)).unwrap();
            assert!(
                warning.contains("moe_cache_mib = 4096") && warning.contains("cpu_moe"),
                "{warning}"
            );
        }
        assert!(
            say(Some(1024), facts(Some(false), true, 99, 0))
                .unwrap()
                .contains("no experts")
        );
        assert!(
            say(Some(1024), facts(Some(true), false, 99, 8))
                .unwrap()
                .contains("no GPU")
        );
    }

    #[test]
    fn moe_cache_with_host_experts_or_no_cache_is_quiet() {
        let say = |mib, facts| moe_cache_unused_warning(&cached(mib), &facts);
        // Not configured, or explicitly disabled.
        assert!(say(None, facts(Some(false), false, -1, 0)).is_none());
        assert!(say(Some(0), facts(Some(false), false, -1, 0)).is_none());
        // Any override may leave experts on the host: the fit's, `cpu_moe`, `override_tensor`.
        assert!(say(Some(4096), facts(Some(true), true, -1, 1)).is_none());
        // So may a partial offload.
        assert!(say(Some(4096), facts(Some(true), true, 12, 0)).is_none());
        // A model whose metadata does not say stays quiet on that point.
        assert!(say(Some(4096), facts(None, true, 12, 0)).is_none());
    }

    // -- cache identity

    fn key_with(edit: impl FnOnce(&mut LlamaCppConfig), shards: &[&str]) -> ModelCacheKey {
        let mut cfg = base_config();
        edit(&mut cfg);
        let shards: Vec<PathBuf> = shards.iter().map(PathBuf::from).collect();
        cache_key(
            &cfg,
            Path::new("/path/to/model.gguf"),
            None,
            &[],
            &shards,
            ResolvedPlacement::default(),
        )
    }

    #[test]
    fn different_override_list_reloads_the_model() {
        let none = key_with(|_| {}, &[]);
        let cpu = key_with(
            |c| c.override_tensor = vec!["per_layer_token_embd=CPU".into()],
            &[],
        );
        let other_order = key_with(
            |c| c.override_tensor = vec!["a=CPU".into(), "b=CPU".into()],
            &[],
        );
        let reordered = key_with(
            |c| c.override_tensor = vec!["b=CPU".into(), "a=CPU".into()],
            &[],
        );
        assert_ne!(none, cpu);
        assert_ne!(other_order, reordered, "order is part of the identity");
        let mmap = key_with(|c| c.load_mode = Some(crate::config::LoadMode::Mmap), &[]);
        let lazy = key_with(|c| c.lazy_mode = Some(crate::config::LazyMode::On), &[]);
        assert_ne!(none, mmap, "load_mode");
        assert_ne!(none, lazy, "lazy_mode");
    }

    #[test]
    fn expert_placement_and_no_host_reload_the_model() {
        let none = key_with(|_| {}, &[]);
        let cpu_moe = key_with(|c| c.cpu_moe = Some(true), &[]);
        let first_four = key_with(|c| c.n_cpu_moe = Some(4), &[]);
        let first_eight = key_with(|c| c.n_cpu_moe = Some(8), &[]);
        let no_host = key_with(|c| c.no_host = Some(true), &[]);
        assert_ne!(none, cpu_moe, "cpu_moe");
        assert_ne!(none, first_four, "n_cpu_moe");
        assert_ne!(first_four, first_eight, "n_cpu_moe count");
        assert_ne!(none, no_host, "no_host");
        // Off and unset load the same model.
        assert_eq!(none, key_with(|c| c.cpu_moe = Some(false), &[]));
        assert_eq!(none, key_with(|c| c.n_cpu_moe = Some(0), &[]));
    }

    #[test]
    fn same_load_options_reuse_the_loaded_model() {
        let edit = |c: &mut LlamaCppConfig| {
            c.load_mode = Some(crate::config::LoadMode::Mmap);
            c.lazy_mode = Some(crate::config::LazyMode::On);
            c.override_tensor = vec!["per_layer_token_embd=CPU".into()];
        };
        assert_eq!(
            key_with(edit, &["/models/engram.gguf_file"]),
            key_with(edit, &["/models/engram.gguf_file"])
        );
    }

    #[test]
    fn different_shard_reloads_the_model() {
        let q8 = key_with(|_| {}, &["/models/engram-Q8_0.gguf_file"]);
        let q4 = key_with(|_| {}, &["/models/engram-Q4_0.gguf_file"]);
        assert_ne!(q8, q4);
        assert_ne!(q8, key_with(|_| {}, &[]));
    }

    // -- shards

    fn shard_cfg(shards: &[&str]) -> LlamaCppConfig {
        let mut cfg = base_config();
        cfg.model = "owner/never-fetched-GGUF:UD-Q4_K_XL".to_owned();
        cfg.shards = shards.iter().map(|s| (*s).to_owned()).collect();
        cfg
    }

    #[test]
    fn engram_shard_from_hugging_face_is_accepted() {
        use querymt_provider_common::HfFileRef;
        use std::cell::RefCell;

        let requested = RefCell::new(Vec::new());
        let fetch = |file: &HfFileRef| {
            requested.borrow_mut().push(file.clone());
            Ok(PathBuf::from("/cache").join(&file.file))
        };
        let cfg = shard_cfg(&[
            "hf:unsloth/Qwen4-35B-A3B-GGUF:engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file",
        ]);
        let paths = super::LlamaCppProvider::resolve_shard_paths(&cfg, &fetch).unwrap();
        assert_eq!(
            &*paths,
            [PathBuf::from(
                "/cache/engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file"
            )]
        );
        // Exactly one single-file request, with the path as given: no tag request.
        assert_eq!(
            requested.borrow().clone(),
            vec![HfFileRef::new(
                "unsloth/Qwen4-35B-A3B-GGUF",
                "engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file"
            )]
        );
    }

    #[test]
    fn missing_local_shard_rejected_before_download() {
        use querymt::error::LLMError;
        use querymt_provider_common::HfFileRef;

        let fetch = |_: &HfFileRef| -> Result<PathBuf, _> { panic!("nothing is downloaded") };
        let cfg = shard_cfg(&["/missing/engram.gguf_file"]);
        let Err(LLMError::InvalidRequest(message)) =
            super::LlamaCppProvider::resolve_shard_paths(&cfg, &fetch)
        else {
            panic!("expected an InvalidRequest error");
        };
        assert!(message.contains("shards[0]"), "{message}");
        assert!(message.contains("/missing/engram.gguf_file"), "{message}");

        // The provider entry points stop there too, before `model` is resolved: its
        // Hugging Face tag would otherwise be requested over the network.
        let cache = std::sync::Mutex::new(None);
        let Some(LLMError::InvalidRequest(message)) =
            super::LlamaCppProvider::new_with_cache(cfg, &cache).err()
        else {
            panic!("expected an InvalidRequest error");
        };
        assert!(message.contains("shards[0]"), "{message}");
    }

    #[test]
    fn shard_repo_without_path_rejected() {
        use querymt::error::LLMError;
        use querymt_provider_common::HfFileRef;

        let fetch = |_: &HfFileRef| -> Result<PathBuf, _> { panic!("nothing is downloaded") };
        let cfg = shard_cfg(&["ok-local-skipped", "unsloth/Qwen4-35B-A3B-GGUF"]);
        // The first entry is not an existing path either; check the repo case alone.
        let cfg = LlamaCppConfig {
            shards: vec![cfg.shards[1].clone()],
            ..cfg
        };
        let Err(LLMError::InvalidRequest(message)) =
            super::LlamaCppProvider::resolve_shard_paths(&cfg, &fetch)
        else {
            panic!("expected an InvalidRequest error");
        };
        assert!(
            message.contains("shards[0]") && message.contains(":<path>"),
            "{message}"
        );
    }

    #[test]
    fn a_later_part_maps_to_the_first_part_with_shards() {
        use querymt_provider_common::HfModelRef;

        let fetch = |_: &HfModelRef, first_only: bool| {
            assert!(first_only, "shards limit the fetch to the first part");
            Ok(PathBuf::from("/cache/m-00002-of-00003.gguf"))
        };
        let cfg = shard_cfg(&["/x"]);
        let path = super::LlamaCppProvider::resolve_target_path(&cfg, &fetch).unwrap();
        assert_eq!(path, PathBuf::from("/cache/m-00001-of-00003.gguf"));

        // Without shards the whole split model is fetched and the path is untouched.
        let fetch = |_: &HfModelRef, first_only: bool| {
            assert!(!first_only);
            Ok(PathBuf::from("/cache/m-00001-of-00003.gguf"))
        };
        let mut cfg = shard_cfg(&[]);
        cfg.shards.clear();
        let path = super::LlamaCppProvider::resolve_target_path(&cfg, &fetch).unwrap();
        assert_eq!(path, PathBuf::from("/cache/m-00001-of-00003.gguf"));
    }

    // -- how the target is loaded

    #[test]
    fn engram_shard_replaces_the_last_split_part() {
        use super::LoadFiles;
        let key = key_for_files(
            "/cache/UD-Q4_K_XL/Qwen4-UD-Q4_K_XL-00001-of-00002.gguf",
            &["/cache/engram/Qwen4-engram-Q8_0.gguf_file"],
        );
        assert_eq!(
            key.load_files(),
            LoadFiles::Splits(vec![
                Path::new("/cache/UD-Q4_K_XL/Qwen4-UD-Q4_K_XL-00001-of-00002.gguf"),
                Path::new("/cache/engram/Qwen4-engram-Q8_0.gguf_file"),
            ]),
            "the second split part is not in the list"
        );
    }

    #[test]
    fn empty_shards_load_as_before() {
        use super::LoadFiles;
        let key = key_for_files("/cache/m-00001-of-00002.gguf", &[]);
        assert_eq!(
            key.load_files(),
            LoadFiles::File(Path::new("/cache/m-00001-of-00002.gguf"))
        );
    }

    fn key_for_files(model: &str, shards: &[&str]) -> ModelCacheKey {
        let shards: Vec<PathBuf> = shards.iter().map(PathBuf::from).collect();
        cache_key(
            &base_config(),
            Path::new(model),
            None,
            &[],
            &shards,
            ResolvedPlacement::default(),
        )
    }

    #[test]
    fn mismatched_shards_fail_the_load() {
        use querymt::error::LLMError;
        let err = super::target_load_error(
            &llama_cpp_2::LlamaModelLoadError::NullResult,
            Path::new("/cache/m-00001-of-00002.gguf"),
            &[PathBuf::from("/cache/unrelated.gguf")],
        );
        let LLMError::InvalidRequest(message) = err else {
            panic!("expected an InvalidRequest error");
        };
        for expected in [
            "`model`",
            "`shards`",
            "m-00001-of-00002.gguf",
            "unrelated.gguf",
        ] {
            assert!(
                message.contains(expected),
                "missing {expected:?} in {message}"
            );
        }
        // Without shards the error is the plain load error.
        let plain = super::target_load_error(
            &llama_cpp_2::LlamaModelLoadError::NullResult,
            Path::new("/cache/m.gguf"),
            &[],
        );
        assert!(!plain.to_string().contains("shards"), "{plain}");
    }

    // -- semantic checks run before any download

    fn cache_err(cfg: LlamaCppConfig) -> querymt::error::LLMError {
        let cache = std::sync::Mutex::new(None);
        super::LlamaCppProvider::new_with_cache(cfg, &cache)
            .err()
            .expect("the configuration is rejected")
    }

    /// A Hugging Face model that does not exist: a request for it would fail differently
    /// (or hang), so a passing test also shows nothing was downloaded.
    fn missing_hf_model() -> LlamaCppConfig {
        LlamaCppConfig {
            model: "nonexistent-owner/nonexistent-repo-GGUF:Q4_K_M".to_owned(),
            ..LlamaCppConfig::default()
        }
    }

    #[test]
    fn lazy_mode_on_without_mmap_rejected() {
        let cfg = LlamaCppConfig {
            load_mode: Some(crate::config::LoadMode::None),
            lazy_mode: Some(crate::config::LazyMode::On),
            ..missing_hf_model()
        };
        let message = cache_err(cfg).to_string();
        assert!(
            message.contains("lazy_mode") && message.contains("load_mode"),
            "{message}"
        );
    }

    #[test]
    fn lazy_mode_on_with_default_load_mode_accepted() {
        let cfg = LlamaCppConfig {
            lazy_mode: Some(crate::config::LazyMode::On),
            ..missing_hf_model()
        };
        assert!(cfg.validate_load_options().is_ok());
    }

    #[test]
    fn moe_cache_cpu_share_out_of_range_rejected() {
        let cfg = LlamaCppConfig {
            moe_cache_cpu_share: Some(1.5),
            ..missing_hf_model()
        };
        let message = cache_err(cfg).to_string();
        assert!(message.contains("moe_cache_cpu_share"), "{message}");
    }

    #[test]
    fn shards_and_ple_together_rejected() {
        let factory = crate::create_factory();
        let json = r#"{"model": "nonexistent-owner/nonexistent-repo-GGUF:Q4_K_M",
                       "shards": ["/a"], "ple": ["/b"]}"#;
        let message = factory
            .from_config(json)
            .err()
            .expect("rejected")
            .to_string();
        assert!(
            message.contains("shards") && message.contains("ple"),
            "{message}"
        );
    }

    // -- the fit

    // Without the `common` feature there is no fit (`no_default_fit_without_common`).
    #[cfg(feature = "common")]
    #[test]
    fn bundled_mtp_model_is_fitted() {
        let mut cfg = base_config();
        cfg.speculative = speculative(None);
        assert_eq!((cfg.fit, cfg.n_ctx), (None, None));
        let Offload::Fit(settings) = offload(&cfg, &ResolvedPlacement::default()) else {
            panic!("bundled MTP is fitted");
        };
        assert_eq!(
            settings.context.n_ctx, None,
            "the fit picks the context size"
        );
        assert!(
            super::fit_skip_reason(&cfg, &ResolvedPlacement::default()).is_none(),
            "bundled MTP gives no reason to skip"
        );
    }

    #[test]
    fn sidecar_mtp_model_skips_the_fit() {
        let mut cfg = base_config();
        cfg.speculative = speculative(Some("/models/draft.gguf"));
        assert_eq!(
            super::fit_skip_reason(&cfg, &ResolvedPlacement::default()),
            Some("a speculative sidecar model is configured")
        );
        assert!(matches!(
            offload(&cfg, &ResolvedPlacement::default()),
            Offload::Fixed(None)
        ));
        let warning =
            missing_context_size_warning(&cfg, &ResolvedPlacement::default()).expect("a warning");
        assert!(
            warning.contains("a speculative sidecar model is configured"),
            "{warning}"
        );
    }

    #[cfg(feature = "common")]
    #[test]
    fn fit_measures_configured_shards() {
        let cfg = fit_config();
        let settings = fit_settings(&cfg, &ResolvedPlacement::default()).unwrap();
        let cparams = settings.context.fit_params().unwrap();
        let inputs = super::fit_inputs(
            Path::new("/cache/m-00001-of-00002.gguf"),
            &[PathBuf::from("/cache/engram.gguf_file")],
            &settings,
            false,
            &cparams,
        )
        .unwrap();
        let paths: Vec<_> = inputs
            .paths
            .iter()
            .map(|p| p.to_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            paths,
            ["/cache/m-00001-of-00002.gguf", "/cache/engram.gguf_file"],
            "the first part and the shards, not the replaced part"
        );
        assert!(inputs.mtp.is_none(), "no MTP extra without speculative");
    }

    #[cfg(feature = "common")]
    #[test]
    fn fitted_context_leaves_room_for_the_mtp_context() {
        use llama_cpp_2::context::params::LlamaContextType;
        let mut cfg = fit_config();
        cfg.speculative = speculative(None);
        cfg.moe_cache_mib = Some(MoeCacheMib::Mib(2048));
        let settings = fit_settings(&cfg, &ResolvedPlacement::default()).unwrap();
        let cparams = settings.context.fit_params().unwrap();
        assert_eq!(cparams.moe_cache_size(), 2048 << 20);
        let inputs =
            super::fit_inputs(Path::new("/cache/m.gguf"), &[], &settings, true, &cparams).unwrap();
        let (model, draft) = inputs
            .mtp
            .expect("the MTP context is measured with the target");
        assert!(model.load_mtp());
        assert_eq!(draft.context_type(), LlamaContextType::Mtp);
        assert_eq!(
            draft.moe_cache_size(),
            0,
            "the draft context has no MoE cache"
        );
        assert_eq!(draft.n_batch(), cparams.n_batch());
        assert_eq!(draft.n_ctx(), cparams.n_ctx());
    }

    #[cfg(feature = "common")]
    #[test]
    fn fit_measures_the_target_context_mtp_generation_creates() {
        let mut cfg = fit_config();
        cfg.n_ctx = Some(16_384);
        cfg.speculative = speculative(None);
        for n_max in [None, Some(3), Some(8192)] {
            cfg.speculative.as_mut().unwrap().n_max = n_max;
            let settings = fit_settings(&cfg, &ResolvedPlacement::default()).unwrap();
            let n_max = n_max.unwrap_or(3);
            assert_eq!(settings.mtp_n_max, Some(n_max));
            let fit = super::fit_context_params(&settings).unwrap();
            let run = crate::context::ContextSettings::from_config(&cfg)
                .mtp_target_params(std::num::NonZeroU32::new(16_384).unwrap(), n_max)
                .unwrap();
            assert_eq!(fit.n_ctx(), run.n_ctx(), "n_max {n_max}");
            assert_eq!(fit.n_batch(), run.n_batch(), "n_max {n_max}");
            assert_eq!(fit.n_ubatch(), run.n_ubatch(), "n_max {n_max}");
            assert_eq!(fit.n_rs_seq(), run.n_rs_seq(), "n_max {n_max}");
            assert_eq!(fit.n_rs_seq(), n_max);
            assert!(fit.n_batch() > n_max, "the batch holds n_max + 1 tokens");
        }
        // Without bundled MTP the fit measures the plain text context.
        let plain = fit_settings(&fit_config(), &ResolvedPlacement::default()).unwrap();
        assert_eq!(plain.mtp_n_max, None);
        assert_eq!(super::fit_context_params(&plain).unwrap().n_rs_seq(), 0);
    }

    #[test]
    fn speculative_n_max_is_part_of_the_cache_key() {
        let key = |n_max: Option<u32>| {
            let mut cfg = fit_config();
            cfg.speculative = speculative(None);
            cfg.speculative.as_mut().unwrap().n_max = n_max;
            cache_key(
                &cfg,
                Path::new("/cache/m.gguf"),
                None,
                &[],
                &[],
                ResolvedPlacement::default(),
            )
        };
        assert_eq!(key(Some(2)), key(Some(2)));
        assert_ne!(
            key(Some(2)),
            key(Some(8192)),
            "fits of different n_max differ"
        );
        assert_eq!(key(None), key(Some(3)), "3 is the default n_max");
    }

    #[cfg(feature = "common")]
    #[test]
    fn fit_with_an_override_picks_a_context_size() {
        use llama_cpp_2::model::params::FitResult;
        let cfg = fit_config();
        let settings = fit_settings(&cfg, &ResolvedPlacement::default()).unwrap();
        let load = overrides(&[("per_layer_token_embd", "CPU")]);
        // The fit starts from params that carry the override, and keeps them.
        let params = Box::pin(params_with(&load).unwrap());
        let unfitted = || Ok(Box::pin(params_with(&load).unwrap()));
        let target = super::settle_fit(
            Ok(FitResult {
                n_ctx: 24_576,
                moe_cache_size: 0,
            }),
            params,
            &unfitted,
            &settings,
            &load,
            Path::new("/cache/m.gguf"),
            &[],
        )
        .unwrap();
        assert_eq!(target.fitted_n_ctx, Some(24_576));
        assert!(target.fit_applied);
        assert_eq!(
            target.params.tensor_buft_override_patterns(),
            vec!["per_layer_token_embd".to_owned()]
        );
    }

    #[cfg(feature = "common")]
    #[test]
    fn rejected_file_set_names_model_and_shards() {
        use llama_cpp_2::model::params::FitError;
        let cfg = fit_config();
        let settings = fit_settings(&cfg, &ResolvedPlacement::default()).unwrap();
        let load = LoadOptions::default();
        let settle = |shards: &[PathBuf]| {
            let unfitted = || Ok(Box::pin(params_with(&load).unwrap()));
            super::settle_fit(
                Err(FitError::Error),
                Box::pin(params_with(&load).unwrap()),
                &unfitted,
                &settings,
                &load,
                Path::new("/cache/m-00001-of-00002.gguf"),
                shards,
            )
            .map(|_| ())
            .unwrap_err()
        };
        let err = settle(&[PathBuf::from("/cache/engram.gguf_file")]);
        assert!(
            matches!(err, querymt::error::LLMError::InvalidRequest(_)),
            "{err:?}"
        );
        let message = err.to_string();
        for expected in [
            "`model`",
            "`shards`",
            "/cache/m-00001-of-00002.gguf",
            "/cache/engram.gguf_file",
        ] {
            assert!(message.contains(expected), "{expected}: {message}");
        }
        // Without shards the error stays the plain fit failure.
        let err = settle(&[]);
        assert!(
            matches!(err, querymt::error::LLMError::ProviderError(_)),
            "{err:?}"
        );
        assert!(!err.to_string().contains("shards"), "{err}");
    }

    #[cfg(feature = "common")]
    #[test]
    fn fit_that_would_move_layers_keeps_the_overrides() {
        use llama_cpp_2::model::params::FitError;
        let cfg = fit_config();
        let settings = fit_settings(&cfg, &ResolvedPlacement::default()).unwrap();
        let load = overrides(&[("per_layer_token_embd", "CPU")]);
        let params = Box::pin(params_with(&load).unwrap());
        let unfitted = || Ok(Box::pin(params_with(&load).unwrap()));
        let target = super::settle_fit(
            Err(FitError::Failure),
            params,
            &unfitted,
            &settings,
            &load,
            Path::new("/cache/m.gguf"),
            &[],
        )
        .unwrap();
        assert_eq!(
            target.fitted_n_ctx, None,
            "no context size from a failed fit"
        );
        assert!(!target.fit_applied, "a failed fit is not an applied fit");
        assert!(target.fit_failed, "a failed fit is recorded");
        let error = super::fit_failed_load_error(
            querymt::error::LLMError::ProviderError("null result from llama cpp".into()),
            true,
        )
        .to_string();
        assert!(error.contains("null result from llama cpp"), "{error}");
        assert!(error.contains("cpu_moe = true"), "{error}");
        assert!(error.contains("stop the fit from moving layers"), "{error}");
        let plain = super::fit_failed_load_error(
            querymt::error::LLMError::ProviderError("null result from llama cpp".into()),
            false,
        )
        .to_string();
        assert!(!plain.contains("tensor overrides"), "{plain}");
        // An error that is not a provider message is passed through.
        assert!(matches!(
            super::fit_failed_load_error(
                querymt::error::LLMError::InvalidRequest("x".into()),
                true
            ),
            querymt::error::LLMError::InvalidRequest(_)
        ));
        assert_eq!(
            target.params.tensor_buft_override_patterns(),
            vec!["per_layer_token_embd".to_owned()],
            "the model loads with the configured overrides"
        );
        let warning = super::fit_failure_warning(settings.n_ctx_min, true);
        assert!(warning.contains("override_tensor"), "{warning}");
        assert!(warning.contains("tensor overrides"), "{warning}");
        let plain = super::fit_failure_warning(settings.n_ctx_min, false);
        assert!(!plain.contains("override"), "{plain}");
    }
}

/// Live checks that load real GGUF files. They are `#[ignore]` and skip unless
/// `QMT_RUN_LIVE_LLAMA_LOAD=1` and the variable they need names a local file:
/// `QMT_LLAMA_TEST_MODEL` (a small model), `QMT_LLAMA_TEST_SPLIT_MODEL` and
/// `QMT_LLAMA_TEST_SPLIT_MODEL_PART2` (parts 1 and 2 of a split model) and
/// `QMT_LLAMA_TEST_MTP_MODEL` (a model with bundled MTP tensors).
#[cfg(test)]
mod live_tests {
    use super::*;

    /// The file named by `var`, or `None` (with a `SKIPPED` note) unless the live check is
    /// enabled and the variable points at an existing file.
    fn live_file(var: &str) -> Option<String> {
        if std::env::var("QMT_RUN_LIVE_LLAMA_LOAD").as_deref() != Ok("1") {
            eprintln!("SKIPPED: set QMT_RUN_LIVE_LLAMA_LOAD=1 to run the live load checks");
            return None;
        }
        match std::env::var(var) {
            Ok(path) if Path::new(&path).is_file() => Some(path),
            _ => {
                eprintln!("SKIPPED: {var} does not name a local file");
                None
            }
        }
    }

    fn cfg_for(model: &str) -> LlamaCppConfig {
        LlamaCppConfig {
            model: model.to_owned(),
            n_ctx: Some(512),
            n_gpu_layers: Some(0),
            fit: Some(false),
            max_tokens: Some(8),
            ..LlamaCppConfig::default()
        }
    }

    #[test]
    #[ignore = "live: set QMT_RUN_LIVE_LLAMA_LOAD=1 and QMT_LLAMA_TEST_MODEL"]
    fn override_tensor_token_embd_to_cpu_loads_live() {
        let Some(model) = live_file("QMT_LLAMA_TEST_MODEL") else {
            return;
        };
        let cfg = LlamaCppConfig {
            override_tensor: vec!["token_embd=CPU".into()],
            ..cfg_for(&model)
        };
        LlamaCppProvider::new(cfg).expect("a model loads with a CPU tensor override");
    }

    #[test]
    #[ignore = "live: set QMT_RUN_LIVE_LLAMA_LOAD=1, QMT_LLAMA_TEST_SPLIT_MODEL and _PART2"]
    fn split_parts_given_as_shards_load_live() {
        let (Some(part1), Some(part2)) = (
            live_file("QMT_LLAMA_TEST_SPLIT_MODEL"),
            live_file("QMT_LLAMA_TEST_SPLIT_MODEL_PART2"),
        ) else {
            return;
        };
        let cfg = LlamaCppConfig {
            load_mode: Some(LoadMode::Mmap),
            shards: vec![part2],
            ..cfg_for(&part1)
        };
        LlamaCppProvider::new(cfg).expect("part 1 and part 2 as shards load as one model");
    }

    #[test]
    #[ignore = "live: set QMT_RUN_LIVE_LLAMA_LOAD=1, QMT_LLAMA_TEST_SPLIT_MODEL and QMT_LLAMA_TEST_MODEL"]
    fn unrelated_shard_fails_the_load_and_the_process_keeps_running_live() {
        let (Some(part1), Some(unrelated)) = (
            live_file("QMT_LLAMA_TEST_SPLIT_MODEL"),
            live_file("QMT_LLAMA_TEST_MODEL"),
        ) else {
            return;
        };
        let cfg = LlamaCppConfig {
            load_mode: Some(LoadMode::Mmap),
            shards: vec![unrelated],
            ..cfg_for(&part1)
        };
        let message = LlamaCppProvider::new(cfg)
            .err()
            .expect("the files are not one model")
            .to_string();
        assert!(
            message.contains("`model`") && message.contains("`shards`"),
            "{message}"
        );
        // The process is still alive and can load a model afterwards.
        let small = live_file("QMT_LLAMA_TEST_MODEL").unwrap();
        LlamaCppProvider::new(cfg_for(&small)).expect("a later load works");
    }

    /// The context size a fit picks for `cfg` on `model`, and the params it loads with.
    #[cfg(feature = "common")]
    fn fit(cfg: &LlamaCppConfig) -> (std::pin::Pin<Box<LlamaModelParams>>, Option<u32>) {
        let _backend = llama_backend().expect("backend");
        let key = cache_key(
            cfg,
            Path::new(&cfg.model),
            None,
            &[],
            &[],
            ResolvedPlacement::default(),
        );
        assert!(key.is_fitted(), "the config is fitted");
        let target = key.target_params().expect("the fit runs");
        (target.params, target.fitted_n_ctx)
    }

    #[cfg(feature = "common")]
    #[test]
    #[ignore = "live: set QMT_RUN_LIVE_LLAMA_LOAD=1 and QMT_LLAMA_TEST_MTP_MODEL"]
    fn fitted_context_leaves_room_for_the_mtp_context_live() {
        let Some(model) = live_file("QMT_LLAMA_TEST_MTP_MODEL") else {
            return;
        };
        let base = LlamaCppConfig {
            model,
            fit: None,
            n_gpu_layers: None,
            n_ctx: None,
            ..LlamaCppConfig::default()
        };
        let (_, without) = fit(&base);
        let (_, with) = fit(&LlamaCppConfig {
            speculative: Some(SpeculativeConfig {
                kind: crate::config::SpeculativeType::Mtp,
                model: None,
                n_max: None,
                n_min: None,
                p_min: None,
                n_gpu_layers: None,
                main_gpu: None,
            }),
            ..base
        });
        let (without, with) = (
            without.expect("a fitted size"),
            with.expect("a fitted size"),
        );
        assert!(with <= without, "n_ctx with MTP {with} > without {without}");
    }

    #[cfg(feature = "common")]
    #[test]
    #[ignore = "live: set QMT_RUN_LIVE_LLAMA_LOAD=1 and QMT_LLAMA_TEST_MODEL"]
    fn fit_keeps_the_token_embd_override_live() {
        let Some(model) = live_file("QMT_LLAMA_TEST_MODEL") else {
            return;
        };
        let cfg = LlamaCppConfig {
            model,
            fit: None,
            override_tensor: vec!["token_embd=CPU".into()],
            ..LlamaCppConfig::default()
        };
        let (params, n_ctx) = fit(&cfg);
        assert!(n_ctx.is_some(), "the fit picks a context size");
        assert!(
            params
                .tensor_buft_override_patterns()
                .iter()
                .any(|p| p == "token_embd"),
            "{:?}",
            params.tensor_buft_override_patterns()
        );
    }

    /// `moe_cache_mib = "auto"` through a real fit: the fit reports a size (0 when it finds no
    /// use for a cache, as for a dense model or a machine without a discrete GPU) and the
    /// configuration ends up with that size, never with a left-over `Auto`.
    #[cfg(feature = "common")]
    #[test]
    #[ignore = "live: set QMT_RUN_LIVE_LLAMA_LOAD=1 and QMT_LLAMA_TEST_MODEL"]
    fn fit_with_auto_moe_cache_reports_a_size_live() {
        let Some(model) = live_file("QMT_LLAMA_TEST_MODEL") else {
            return;
        };
        let cfg = LlamaCppConfig {
            model,
            fit: None,
            moe_cache_mib: Some(MoeCacheMib::Auto),
            ..LlamaCppConfig::default()
        };
        let _backend = llama_backend().expect("backend");
        let key = cache_key(
            &cfg,
            Path::new(&cfg.model),
            None,
            &[],
            &[],
            ResolvedPlacement::default(),
        );
        assert!(key.is_fitted(), "the config is fitted");
        let target = key.target_params().expect("the fit runs");
        assert!(target.fit_applied, "the fit ran");
        let size = target
            .fitted_moe_cache_mib
            .expect("the fit reports a size for \"auto\"");
        eprintln!("auto MoE cache chosen by the fit: {size} MiB");
        let cfg = with_fitted_moe_cache(cfg, Some(size));
        assert_eq!(cfg.moe_cache_mib, Some(MoeCacheMib::Mib(size)));
    }
}
