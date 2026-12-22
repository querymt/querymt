use crate::backend::{apply_log_mode, install_abort_callback, llama_backend};
use crate::chat_format::ParsedFormat;
use crate::common_chat::ChatTemplateResult;
use crate::config::{
    CpuExperts, DEFAULT_MAX_TOKENS, FittedContext, LazyMode, LlamaCppConfig, LlamaCppLogMode,
    LoadMode, SpeculativeConfig, SpeculativeType, SplitMode, parse_override_tensor,
};
use crate::context::{ContextSettings, estimate_context_memory};
use crate::generation::{
    OutputParams, build_raw_prompt, generate, generate_streaming_with_thinking,
};
use crate::lora::{LoraSet, Models, locate_lora_adapters};
use crate::memory::MemoryEstimate;
use crate::model_cache::{Loaded, ModelCache};
use crate::multimodal::{MediaInputs, MultimodalContext};
use crate::placement::{ResolvedPlacement, available_devices};
use crate::response::LlamaCppChatResponse;
use crate::slot::bypass_reason;
use crate::template::plain_text_reply;
use crate::text_context::{ModelEnv, ModelWorker, TargetSlot};
use crate::tools::prefill::MaxTokensSource;
use crate::tools::{
    apply_template_for_thinking, apply_template_with_tools, generate_streaming_with_tools,
    generate_with_tools, parse_tool_response, structured_output_text,
};
use crate::worker::TryRunError;
use async_trait::async_trait;
use futures::channel::mpsc;
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::model::params::LlamaModelParams;
use querymt::LLMProvider;
use querymt::chat::{
    ChatCall, ChatCapabilities, ChatOutput, ChatProvider, ChatStream, GenerationOptions,
};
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
use std::sync::{Arc, Weak};
use std::thread;
use std::time::Duration;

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
    /// `None` keeps llama.cpp's default (no tensor validation).
    pub check_tensors: Option<bool>,
    /// `None` keeps llama.cpp's default (CPU weights may be repacked).
    pub repack: Option<bool>,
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
            check_tensors: cfg.check_tensors,
            repack: cfg.repack,
        }
    }

    /// Whether any tensor is placed by configuration, which makes a fit keep it and fail
    /// rather than move layers.
    pub(crate) fn has_overrides(&self) -> bool {
        !self.override_tensor.is_empty() || self.cpu_experts != CpuExperts::None
    }

    /// How the files are read and held, shared by the target and an MTP sidecar: load mode,
    /// `no_host`, `check_tensors` and `repack`.
    fn apply_file_options(&self, mut params: LlamaModelParams) -> LlamaModelParams {
        if let Some(mode) = self.load_mode {
            params = params.with_load_mode(mode.into());
        }
        if let Some(no_host) = self.no_host {
            params = params.with_no_host(no_host);
        }
        if let Some(check_tensors) = self.check_tensors {
            params = params.with_check_tensors(check_tensors);
        }
        if let Some(repack) = self.repack {
            params = params.with_use_extra_bufts(repack);
        }
        params
    }

    /// Apply load mode, lazy mode, `no_host`, `check_tensors`, `repack` and the buffer type
    /// overrides to `params`.
    ///
    /// The overrides are the `override_tensor` entries in order, then the expert patterns of
    /// `cpu_moe` / `n_cpu_moe` (CPU buffer type); llama.cpp uses the first one that matches.
    ///
    /// Buffer type names are checked against what the devices offer, so the backend must be
    /// initialized. A bad buffer type fails here, before any model is loaded. So does an invalid
    /// pattern, but only with the `common` feature: without it llama.cpp rejects the pattern
    /// when the model loads.
    fn apply(&self, params: LlamaModelParams) -> Result<LlamaModelParams, LLMError> {
        let mut params = self.apply_file_options(params);
        if let Some(mode) = self.lazy_mode {
            params = params.with_lazy_mode(mode.into());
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
    /// The MoE cache fit that runs before the load (`moe_cache_fit = true`), with every input
    /// it measures or keeps. Independent of `offload`: it also runs with a fixed offload.
    pub moe_cache_fit: Option<MoeCacheFitSettings>,
    /// Device selection, tensor split, split mode and main GPU. The sidecar's
    /// placement is derived from this, so it needs no separate key field.
    pub placement: ResolvedPlacement,
    /// Whether bundled MTP (NextN) tensors are loaded into the target model.
    pub load_mtp: bool,
    /// Resolved MTP sidecar path, when configured.
    pub mtp_model_path: Option<PathBuf>,
    /// Sidecar GPU layers.
    pub mtp_n_gpu_layers: Option<u32>,
    /// The speculative type the sidecar is loaded for: MTP layers are loaded only for `mtp`,
    /// so an MTP load and a DFlash load of the same file are not the same model.
    pub sidecar_kind: SpeculativeType,
    /// Resolved adapter paths in config order. Scales are deliberately not
    /// part of the key: they are applied per generation.
    pub lora_paths: Box<[PathBuf]>,
    /// No projector is loaded (`text_only`): the cached multimodal context follows it.
    pub text_only: bool,
    /// The `revision` a projector is fetched at (`mmproj_path` or the one found in the model's
    /// repository). A model given by a local path keeps its path when only the revision
    /// changes, so without this a cache hit would keep the projector of the old revision.
    pub projector_revision: Option<String>,
}

/// Load params for the target model, and what a fit decided.
pub(crate) struct TargetParams {
    pub params: std::pin::Pin<Box<LlamaModelParams>>,
    /// The context size a fit chose when `n_ctx` is not configured.
    pub fitted_n_ctx: Option<u32>,
    /// Whether a fit ran and set `params`: not when none was configured, it was skipped, or it
    /// found no allocation.
    pub fit_applied: bool,
    /// Whether a fit ran and found no allocation, so `params` are the unfitted ones and the
    /// model may not fit the device: a failed load is then explained by it.
    pub fit_failed: bool,
    /// What a MoE cache fit changed, when one ran and changed something.
    pub fitted_moe: Option<FittedMoeCache>,
}

impl TargetParams {
    /// Params no fit has touched.
    fn unfitted(params: std::pin::Pin<Box<LlamaModelParams>>) -> Self {
        Self {
            params,
            fitted_n_ctx: None,
            fit_applied: false,
            fit_failed: false,
            fitted_moe: None,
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
    /// Whether a fit to free device memory is configured for the target and runs at load time:
    /// the layer fit or the MoE cache fit. Generation uses [`Self::gates_generations`].
    fn is_fitted(&self) -> bool {
        matches!(self.offload, Offload::Fit(_)) || self.moe_cache_fit.is_some()
    }

    /// Whether generations on the loaded model run one at a time; see [`GenerationGate`].
    ///
    /// A layer fit sizes memory for one context, and a model configured for it is gated even
    /// when it found nothing: it is then loaded with the default offload, and concurrent
    /// contexts would each claim the free memory. A MoE cache fit gates only when it changed
    /// something (`fitted_moe`): a model it left unchanged is loaded as configured.
    fn gates_generations(&self, fitted_moe: Option<&FittedMoeCache>) -> bool {
        matches!(self.offload, Offload::Fit(_)) || fitted_moe.is_some()
    }

    /// Load params for the target model, and what the fits chose.
    ///
    /// One sequence: build the params (placement, a fixed `n_gpu_layers`, the load options),
    /// run the MoE cache fit when the key has one, then the layer fit when the offload is fitted.
    /// Both fits work on the same context params, so the layer fit sees the cache size and
    /// ubatch the MoE cache fit chose.
    fn target_params(&self) -> Result<TargetParams, LLMError> {
        let fixed_layers = match &self.offload {
            Offload::Fixed(n_gpu_layers) => *n_gpu_layers,
            Offload::Fit(_) => None,
        };
        let build =
            || target_model_params(&self.placement, fixed_layers, self.load_mtp, &self.load);
        let mut params = Box::pin(build()?);
        let (cparams, fitted_moe) = match &self.moe_cache_fit {
            Some(settings) => self.run_moe_cache_fit(settings, params.as_mut())?,
            None => (None, None),
        };
        // The params as built, with what the MoE cache fit put into the model params: a layer
        // fit that fails loads these, not the ones without the MoE cache choices.
        let rebuild = || Ok(with_moe_choices(build()?, fitted_moe));
        match &self.offload {
            Offload::Fixed(_) => Ok(TargetParams {
                fitted_moe,
                ..TargetParams::unfitted(params)
            }),
            Offload::Fit(fit) => fit_target_params(
                &self.model_path,
                &self.shard_paths,
                fit,
                FitStart {
                    params,
                    cparams,
                    fitted_moe,
                    rebuild: &rebuild,
                },
                self.load_mtp,
                &self.load,
            ),
        }
    }

    /// Run the MoE cache fit of `settings` on `params`. Returns the context params it worked on
    /// (for the layer fit that follows) and what it changed.
    #[cfg(feature = "common")]
    fn run_moe_cache_fit(
        &self,
        settings: &MoeCacheFitSettings,
        params: std::pin::Pin<&mut LlamaModelParams>,
    ) -> Result<
        (
            Option<llama_cpp_2::context::params::LlamaContextParams>,
            Option<FittedMoeCache>,
        ),
        LLMError,
    > {
        let mut cparams = moe_cache_fit_context_params(settings)?;
        let Some(paths) = fit_paths(&self.model_path, &self.shard_paths, "moe_cache_fit") else {
            return Ok((None, None));
        };
        let paths: Vec<&std::ffi::CStr> = paths.iter().map(|p| p.as_c_str()).collect();
        let margins = [settings.margin_bytes];
        let options = moe_cache_fit_options(
            settings,
            &margins,
            matches!(self.offload, Offload::Fit(_)),
            self.load_mtp,
        );
        let before = MoeCacheChoices::of(&params, &cparams);
        let started = std::time::Instant::now();
        let result = params
            .fit_moe_cache(&paths, &mut cparams, &options)
            .map(|report| MoeCacheChoices::from(&report));
        log::debug!("MoE cache fit took {:?}", started.elapsed());
        let fitted = settle_moe_cache_fit(result, &before);
        Ok((Some(cparams), fitted))
    }

    /// Without the `common` feature no key has a MoE cache fit ([`moe_cache_fit_settings`]).
    #[cfg(not(feature = "common"))]
    fn run_moe_cache_fit(
        &self,
        _settings: &MoeCacheFitSettings,
        _params: std::pin::Pin<&mut LlamaModelParams>,
    ) -> Result<
        (
            Option<llama_cpp_2::context::params::LlamaContextParams>,
            Option<FittedMoeCache>,
        ),
        LLMError,
    > {
        Ok((None, None))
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

/// Whether a parsed reply has neither answer text nor reasoning. A reply of chat-format
/// markers alone (`<think></think>`, an empty Inkling text block) has none.
fn said_nothing(parsed: &ParsedFormat) -> bool {
    parsed.content.trim().is_empty()
        && parsed
            .thinking
            .as_deref()
            .is_none_or(|thinking| thinking.trim().is_empty())
}

/// A cached model + multimodal context, shared across provider instances.
pub(crate) struct CachedModel {
    pub model: Arc<LlamaModel>,
    pub multimodal: Option<Arc<MultimodalContext>>,
    pub mtp_model: Option<Arc<LlamaModel>>,
    pub loras: Arc<LoraSet>,
    /// Context size chosen by the fit when `n_ctx` was not configured.
    pub fitted_n_ctx: Option<u32>,
    /// What a MoE cache fit changed, for every provider on this model.
    pub fitted_moe: Option<FittedMoeCache>,
    /// Present when the model was fitted; see [`GenerationGate`].
    pub generation_gate: Option<GenerationGate>,
    /// Owns the kept context of this model; see [`ModelWorker`].
    pub worker: Arc<ModelWorker>,
}

/// The models of a factory: the one asked for last, and replaced ones still in use.
pub(crate) type SharedModelCache = std::sync::Mutex<ModelCache<CachedModel>>;

/// A [`CachedModel`] that was replaced. Every provider built on the model holds all parts, so
/// they can be shared again while there is one. What is left of a request whose provider is
/// gone may hold the model alone: that is memory in use, but not a model to share.
pub(crate) struct ReplacedModel {
    model: Weak<LlamaModel>,
    multimodal: Option<Weak<MultimodalContext>>,
    mtp_model: Option<Weak<LlamaModel>>,
    loras: Weak<LoraSet>,
    fitted_n_ctx: Option<u32>,
    fitted_moe: Option<FittedMoeCache>,
    generation_gate: Option<GenerationGate>,
    worker: Weak<ModelWorker>,
}

impl Loaded for CachedModel {
    type Key = ModelCacheKey;
    type Replaced = ReplacedModel;

    fn in_use(&self) -> bool {
        // Every provider built on the model holds its worker.
        Arc::strong_count(&self.worker) > 1
    }

    /// Frees the kept context here, the model itself with the last provider built on it.
    fn replace(self) -> ReplacedModel {
        if let Some(worker) = self.worker.peek() {
            release_replaced_context(worker);
        }
        ReplacedModel {
            model: Arc::downgrade(&self.model),
            multimodal: self.multimodal.as_ref().map(Arc::downgrade),
            mtp_model: self.mtp_model.as_ref().map(Arc::downgrade),
            loras: Arc::downgrade(&self.loras),
            fitted_n_ctx: self.fitted_n_ctx,
            fitted_moe: self.fitted_moe,
            generation_gate: self.generation_gate,
            worker: Arc::downgrade(&self.worker),
        }
    }

    fn in_memory(replaced: &ReplacedModel) -> bool {
        replaced.model.strong_count() > 0
    }

    fn revive(replaced: &ReplacedModel) -> Option<Self> {
        /// `None` when the model has the part and it is gone.
        fn part<T>(part: Option<&Weak<T>>) -> Option<Option<Arc<T>>> {
            part.map_or(Some(None), |part| part.upgrade().map(Some))
        }
        Some(Self {
            model: replaced.model.upgrade()?,
            multimodal: part(replaced.multimodal.as_ref())?,
            mtp_model: part(replaced.mtp_model.as_ref())?,
            loras: replaced.loras.upgrade()?,
            fitted_n_ctx: replaced.fitted_n_ctx,
            fitted_moe: replaced.fitted_moe,
            generation_gate: replaced.generation_gate.clone(),
            worker: replaced.worker.upgrade()?,
        })
    }
}

/// How long a load waits, in steps, for replaced models to be let go of: a request that has
/// just finished drops its provider a moment after its last output.
const REPLACED_MODEL_WAIT: Duration = Duration::from_secs(2);
const REPLACED_MODEL_STEP: Duration = Duration::from_millis(20);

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
/// [`ResolvedPlacement::for_sidecar`]). Of the load options only those that say how a file is
/// read and held apply (`load_mode`, `no_host`, `check_tensors`, `repack`): lazy mode, tensor
/// overrides, expert placement and shards describe the target's files.
///
/// For an MTP run the MTP layers are loaded, as llama.cpp's `common` does for every model of
/// an MTP run: a sidecar is only ever a draft, and some architectures (NemoChonk) refuse to
/// load an MTP-only file without them. A DFlash draft is loaded without them, as llama.cpp's
/// `common_model_params_to_llama` does for `draft-dflash`.
fn sidecar_model_params(
    placement: &ResolvedPlacement,
    n_gpu_layers: Option<u32>,
    load: &LoadOptions,
    kind: SpeculativeType,
) -> Result<LlamaModelParams, LLMError> {
    let mut params = load.apply_file_options(LlamaModelParams::default());
    if kind == SpeculativeType::Mtp {
        params = params.with_load_mtp(true);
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
    } else if has_sidecar(cfg) {
        // Bundled MTP is measured with the target; a sidecar is a second model with its own
        // files and placement, which the fit does not handle.
        Some(SIDECAR_SKIP_REASON)
    } else if !cfg!(feature = "common") && cfg.fit.is_none() {
        Some("this build has no `common` feature")
    } else {
        None
    }
}

/// Whether `cfg` configures a speculative sidecar model (`speculative.model`), which neither fit
/// measures. Bundled MTP has none.
fn has_sidecar(cfg: &LlamaCppConfig) -> bool {
    cfg.speculative
        .as_ref()
        .is_some_and(|speculative| speculative.model.is_some())
}

const SIDECAR_SKIP_REASON: &str = "a speculative sidecar model is configured";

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
        margin_bytes: fit_margin_bytes(cfg),
        context: ContextSettings::from_config(cfg),
        mtp_n_max: bundled_mtp_n_max(cfg),
    })
}

/// The memory a fit leaves free on each device, in bytes (`fit_margin_mib`).
fn fit_margin_bytes(cfg: &LlamaCppConfig) -> usize {
    (cfg.fit_margin_mib.unwrap_or(DEFAULT_FIT_MARGIN_MIB) as usize) << 20
}

/// Draft tokens per step (`speculative.n_max`) when bundled MTP is configured.
fn bundled_mtp_n_max(cfg: &LlamaCppConfig) -> Option<u32> {
    cfg.speculative
        .as_ref()
        .filter(|speculative| speculative.uses_bundled_mtp())
        // An invalid value is rejected where the provider is built.
        .and_then(|speculative| speculative.params(None).ok())
        .and_then(|(params, _)| u32::try_from(params.n_max()).ok())
}

/// Settings of a MoE cache fit (`moe_cache_fit = true`): every input it measures or keeps, so
/// that all of them are part of the loaded model's identity.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(feature = "common"), allow(dead_code))]
pub(crate) struct MoeCacheFitSettings {
    /// Memory left free on each device (`fit_margin_mib`, shared with the layer fit).
    margin_bytes: usize,
    /// The target context it measures, as the layer fit does.
    context: ContextSettings,
    /// Draft tokens per step when bundled MTP is configured; see [`FitSettings::mtp_n_max`].
    mtp_n_max: Option<u32>,
    /// Configured thread counts, set on the context params the fit measures.
    n_threads: Option<i32>,
    n_threads_batch: Option<i32>,
    /// The choices to keep while they hold llama.cpp's default (design D3).
    #[cfg(feature = "common")]
    keep: enumflags2::BitFlags<llama_cpp_2::model::params::MoeCacheKeep>,
}

/// The fit choices that are kept while they hold llama.cpp's default: those whose option is
/// configured. A configured option counts as given whatever its value (llama.cpp itself only
/// sees values that differ from its defaults).
///
/// The batch size is always kept, so the fit never changes `n_batch` and the ubatch it picks
/// is at most the batch size. `lazy_mode = "on"` keeps the load mode, because on-demand reading
/// needs a memory-mapped load. The expert placement and the cache size need no flag: llama.cpp
/// keeps any tensor override and any cache size above 0.
#[cfg(feature = "common")]
fn moe_cache_keep(
    cfg: &LlamaCppConfig,
) -> enumflags2::BitFlags<llama_cpp_2::model::params::MoeCacheKeep> {
    use llama_cpp_2::model::params::MoeCacheKeep;
    let mut keep = enumflags2::BitFlags::from(MoeCacheKeep::Batch);
    if cfg.load_mode.is_some() || cfg.lazy_mode == Some(LazyMode::On) {
        keep |= MoeCacheKeep::LoadMode;
    }
    if cfg.n_ubatch.is_some() {
        keep |= MoeCacheKeep::Ubatch;
    }
    if cfg.n_threads.is_some() {
        keep |= MoeCacheKeep::Threads;
    }
    if cfg.n_threads_batch.is_some() {
        keep |= MoeCacheKeep::ThreadsBatch;
    }
    keep
}

/// Why no MoE cache fit can run for `cfg` although it is configured, or `None`.
fn moe_cache_fit_skip_reason(cfg: &LlamaCppConfig) -> Option<&'static str> {
    if has_sidecar(cfg) {
        Some(SIDECAR_SKIP_REASON)
    } else if cfg.split_mode == Some(SplitMode::Tensor) {
        Some("split_mode = \"tensor\" is configured")
    } else if !cfg!(feature = "common") {
        Some("this build has no `common` feature")
    } else {
        None
    }
}

/// The MoE cache fit to run for `cfg`, or `None` when it is not configured or cannot run (the
/// reason is logged: info for a sidecar model and tensor split mode, a warning for a build
/// without `common`).
fn moe_cache_fit_settings(cfg: &LlamaCppConfig) -> Option<MoeCacheFitSettings> {
    if cfg.moe_cache_fit != Some(true) {
        return None;
    }
    if let Some(why) = moe_cache_fit_skip_reason(cfg) {
        if cfg!(feature = "common") {
            log::info!("moe_cache_fit = true is skipped: {why}; loading as configured");
        } else {
            log::warn!(
                "moe_cache_fit = true needs the `common` feature and is ignored: {why}; loading \
                 as configured"
            );
        }
        return None;
    }
    #[cfg(feature = "common")]
    {
        Some(MoeCacheFitSettings {
            margin_bytes: fit_margin_bytes(cfg),
            context: ContextSettings::from_config(cfg),
            mtp_n_max: bundled_mtp_n_max(cfg),
            n_threads: cfg.n_threads,
            n_threads_batch: cfg.n_threads_batch,
            keep: moe_cache_keep(cfg),
        })
    }
    #[cfg(not(feature = "common"))]
    {
        None
    }
}

/// The options of the MoE cache fit of `settings`. `margins` holds the one margin, which
/// llama.cpp repeats for every device. `fit_after` tells it whether the layer fit follows; with
/// bundled MTP the draft is measured linked to the target, as generation creates it, with the
/// ubatch size generation gives it.
#[cfg(feature = "common")]
fn moe_cache_fit_options<'a>(
    settings: &MoeCacheFitSettings,
    margins: &'a [usize],
    fit_after: bool,
    bundled_mtp: bool,
) -> llama_cpp_2::model::params::MoeCacheFitOptions<'a> {
    use llama_cpp_2::model::params::{MoeCacheFitDraft, MoeCacheFitOptions};
    let options = MoeCacheFitOptions::default()
        .with_margins(margins)
        .with_fit_after(fit_after)
        .with_keep(settings.keep)
        .with_verbose(false);
    if bundled_mtp {
        options.with_draft(
            MoeCacheFitDraft::mtp()
                .with_paired(true)
                .with_n_ubatch(settings.context.draft_n_ubatch()),
        )
    } else {
        options
    }
}

/// The context params a MoE cache fit measures: those of the layer fit (see
/// [`fit_context_params`]) with the configured thread counts.
#[cfg(feature = "common")]
fn moe_cache_fit_context_params(
    settings: &MoeCacheFitSettings,
) -> Result<llama_cpp_2::context::params::LlamaContextParams, LLMError> {
    Ok(crate::context::with_threads(
        fit_context_params_for(&settings.context, settings.mtp_n_max)?,
        settings.n_threads,
        settings.n_threads_batch,
    ))
}

/// What a MoE cache fit changed, carried to every generation context on the model (design
/// D5). A value is `Some` only when the fit changed it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FittedMoeCache {
    /// The cache size in whole MiB, rounded down.
    pub cache_mib: Option<u32>,
    pub n_ubatch: Option<u32>,
    pub n_threads: Option<i32>,
    pub n_threads_batch: Option<i32>,
    /// The fit moved every expert tensor to host memory (an override in the model params).
    pub experts_on_cpu: bool,
    /// The load mode the fit chose (in the model params).
    pub load_mode: Option<llama_cpp_2::model::params::LlamaLoadMode>,
}

/// The values a MoE cache fit can change, as the params hold them: before the fit, or what it
/// reported. Plain data so that the outcome can be handled without a model.
#[cfg(feature = "common")]
#[derive(Debug, Clone, PartialEq)]
struct MoeCacheChoices {
    changed: bool,
    experts_on_cpu: bool,
    moe_cache_size: usize,
    n_batch: u32,
    n_ubatch: u32,
    load_mode: llama_cpp_2::model::params::LlamaLoadMode,
    n_threads: i32,
    n_threads_batch: i32,
}

#[cfg(feature = "common")]
impl MoeCacheChoices {
    /// The values `params` and `cparams` hold, before a fit.
    fn of(
        params: &LlamaModelParams,
        cparams: &llama_cpp_2::context::params::LlamaContextParams,
    ) -> Self {
        let n_threads_batch = match cparams.n_threads_batch() {
            // llama.cpp reads -1 as "follow n_threads", as the report does.
            -1 => cparams.n_threads(),
            n => n,
        };
        Self {
            changed: false,
            experts_on_cpu: false,
            moe_cache_size: cparams.moe_cache_size(),
            n_batch: cparams.n_batch(),
            n_ubatch: cparams.n_ubatch(),
            load_mode: params.load_mode(),
            n_threads: cparams.n_threads(),
            n_threads_batch,
        }
    }
}

#[cfg(feature = "common")]
impl From<&llama_cpp_2::model::params::MoeCacheFitReport> for MoeCacheChoices {
    fn from(report: &llama_cpp_2::model::params::MoeCacheFitReport) -> Self {
        Self {
            changed: report.changed,
            experts_on_cpu: report.experts_on_cpu,
            moe_cache_size: report.moe_cache_size,
            n_batch: report.n_batch,
            n_ubatch: report.n_ubatch,
            load_mode: report.load_mode,
            n_threads: report.n_threads,
            n_threads_batch: report.n_threads_batch,
        }
    }
}

/// llama.cpp's name of a load mode (`--load-mode`).
fn load_mode_name(mode: llama_cpp_2::model::params::LlamaLoadMode) -> &'static str {
    use llama_cpp_2::model::params::LlamaLoadMode;
    match mode {
        LlamaLoadMode::Auto => "auto",
        LlamaLoadMode::None => "none",
        LlamaLoadMode::Mmap => "mmap",
        LlamaLoadMode::Mlock => "mlock",
        LlamaLoadMode::MmapMlock => "mmap+mlock",
        LlamaLoadMode::DirectIo => "dio",
    }
}

/// The one log line for a MoE cache fit that changed something.
#[cfg(feature = "common")]
fn moe_cache_fit_summary(choices: &MoeCacheChoices) -> String {
    format!(
        "MoE cache fit: {}, cache {} MiB, n_batch={}, n_ubatch={}, load_mode={}, n_threads={}, \
         n_threads_batch={}",
        if choices.experts_on_cpu {
            "experts in RAM"
        } else {
            "expert placement unchanged"
        },
        choices.moe_cache_size >> 20,
        choices.n_batch,
        choices.n_ubatch,
        load_mode_name(choices.load_mode),
        choices.n_threads,
        choices.n_threads_batch,
    )
}

/// The info message for a MoE cache fit that changed nothing.
#[cfg(feature = "common")]
const MOE_CACHE_FIT_UNCHANGED: &str = "MoE cache fit changed nothing: the model fits the devices \
    with fit_margin_mib free, it has no experts, or the devices have no room for a cache. \
    llama.cpp names the cause in its own log on stderr. Loading with the configured parameters";

/// Turn the outcome of a MoE cache fit into what generation needs, and log it (design D6). An
/// error or an unchanged report leaves the params as they were (llama-cpp-2 changes nothing on
/// error) and returns `None`.
#[cfg(feature = "common")]
fn settle_moe_cache_fit(
    result: Result<MoeCacheChoices, llama_cpp_2::model::params::MoeCacheFitError>,
    before: &MoeCacheChoices,
) -> Option<FittedMoeCache> {
    let choices = match result {
        Err(err) => {
            log::warn!(
                "MoE cache fit failed ({err}); loading with the configured parameters, as \
                 without moe_cache_fit"
            );
            return None;
        }
        Ok(choices) if !choices.changed => {
            log::info!("{MOE_CACHE_FIT_UNCHANGED}");
            return None;
        }
        Ok(choices) => choices,
    };
    log::info!("{}", moe_cache_fit_summary(&choices));
    fn changed<T: PartialEq>(now: T, then: T) -> Option<T> {
        (now != then).then_some(now)
    }
    Some(FittedMoeCache {
        cache_mib: (choices.moe_cache_size != before.moe_cache_size)
            .then(|| u32::try_from(choices.moe_cache_size >> 20).unwrap_or(u32::MAX))
            .filter(|mib| *mib > 0),
        n_ubatch: changed(choices.n_ubatch, before.n_ubatch),
        n_threads: changed(choices.n_threads, before.n_threads),
        n_threads_batch: changed(choices.n_threads_batch, before.n_threads_batch),
        experts_on_cpu: choices.experts_on_cpu,
        load_mode: (choices.load_mode != before.load_mode).then_some(choices.load_mode),
    })
}

/// Every file of the model in load order, the first part then the shards, as C strings. `None`
/// when a path cannot be handed to llama.cpp (not UTF-8, or a NUL byte); `fit` names the fit
/// that is then skipped in the warning.
#[cfg(feature = "common")]
fn fit_paths(
    model_path: &Path,
    shard_paths: &[PathBuf],
    fit: &str,
) -> Option<Vec<std::ffi::CString>> {
    let paths: Option<Vec<std::ffi::CString>> = std::iter::once(model_path)
        .chain(shard_paths.iter().map(PathBuf::as_path))
        .map(|p| p.to_str().and_then(|p| std::ffi::CString::new(p).ok()))
        .collect();
    if paths.is_none() {
        log::warn!("{fit} skipped: a model path is not valid UTF-8 without NUL bytes");
    }
    paths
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
    let paths = fit_paths(model_path, shard_paths, "fit")?;
    // The draft context follows the target's and is built like generation builds it.
    let mtp = bundled_mtp.then(|| {
        (
            LlamaModelParams::default().with_load_mtp(true),
            settings.context.draft_params(
                SpeculativeType::Mtp,
                cparams.n_ctx(),
                cparams.n_batch(),
                0,
            ),
        )
    });
    Some(FitInputs { paths, mtp })
}

/// Where the tensor overrides a fit keeps come from, for its messages.
const OVERRIDE_SOURCES: &str = "override_tensor, cpu_moe, n_cpu_moe or moe_cache_fit";

/// The warning for a fit that found no allocation. With tensor overrides in the params (from
/// the configuration or a MoE cache fit) they are the likely reason: the fit keeps them and
/// would have to move layers.
#[cfg(feature = "common")]
fn fit_failure_warning(n_ctx_min: u32, has_overrides: bool) -> String {
    if has_overrides {
        format!(
            "No allocation fits the free device memory (fit_min_ctx={n_ctx_min}) with the \
             tensor overrides ({OVERRIDE_SOURCES}): the fit keeps them and would have to move \
             layers. Loading with those overrides, the MoE cache choices and the default offload"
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
        format!(" The tensor overrides ({OVERRIDE_SOURCES}) stop the fit from moving layers.")
    } else {
        String::new()
    };
    LLMError::ProviderError(format!(
        "{message}. The memory fit found no allocation for the free device memory, so the model \
         was loaded with every layer on the device, which it does not fit.{overrides} For a \
         Mixture-of-Experts model keep the expert weights in RAM with `cpu_moe = true` (or \
         `n_cpu_moe`), or let `moe_cache_fit = true` place them and size a GPU cache; otherwise \
         set `n_gpu_layers`, or lower `fit_min_ctx` or `fit_margin_mib`."
    ))
}

/// `params` with what a MoE cache fit put into the model params: its load mode and the override
/// that keeps every expert in host memory. The context-side choices travel in
/// [`FittedMoeCache`].
fn with_moe_choices(
    mut params: LlamaModelParams,
    fitted_moe: Option<FittedMoeCache>,
) -> std::pin::Pin<Box<LlamaModelParams>> {
    if let Some(mode) = fitted_moe.and_then(|moe| moe.load_mode) {
        params = params.with_load_mode(mode);
    }
    let mut params = Box::pin(params);
    if fitted_moe.is_some_and(|moe| moe.experts_on_cpu) {
        params.as_mut().add_cpu_moe_override();
    }
    params
}

/// Turn the outcome of a fit into the params to load with. A failed fit loads the params from
/// `rebuild`: the unfitted ones, with the configured overrides and what a MoE cache fit chose.
#[cfg(feature = "common")]
#[allow(clippy::too_many_arguments)]
fn settle_fit(
    fitted: Result<llama_cpp_2::model::params::FitResult, llama_cpp_2::model::params::FitError>,
    params: std::pin::Pin<Box<LlamaModelParams>>,
    rebuild: &dyn Fn() -> Result<std::pin::Pin<Box<LlamaModelParams>>, LLMError>,
    settings: &FitSettings,
    load: &LoadOptions,
    fitted_moe: Option<FittedMoeCache>,
    model_path: &Path,
    shard_paths: &[PathBuf],
) -> Result<TargetParams, LLMError> {
    use llama_cpp_2::model::params::FitError;

    match fitted {
        Ok(result) => {
            log::info!(
                "Fitted model to device memory: n_gpu_layers={}, n_ctx={}, tensor overrides={}",
                params.n_gpu_layers(),
                result.n_ctx,
                params.tensor_buft_override_patterns().len(),
            );
            Ok(TargetParams {
                params,
                fitted_n_ctx: settings.context.n_ctx.is_none().then_some(result.n_ctx),
                fit_applied: true,
                fit_failed: false,
                fitted_moe,
            })
        }
        Err(FitError::Failure) => {
            let has_overrides =
                load.has_overrides() || fitted_moe.is_some_and(|moe| moe.experts_on_cpu);
            log::warn!("{}", fit_failure_warning(settings.n_ctx_min, has_overrides));
            Ok(TargetParams {
                fitted_moe,
                ..TargetParams::fit_found_nothing(rebuild()?)
            })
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

/// The bundled-MTP draft as the layer fit measures it: a context on the target's weights
/// (`shares_model`) that generation creates linked to the target context (`LinkedContexts` in
/// `speculative.rs`), so llama.cpp may count the larger of the two compute buffers once
/// (`shares_compute`). Where the two contexts cannot share, llama.cpp counts both.
#[cfg(feature = "common")]
fn mtp_extra_model<'a>(
    paths: &'a [&'a std::ffi::CStr],
    model_params: &'a LlamaModelParams,
    context_params: &'a llama_cpp_2::context::params::LlamaContextParams,
) -> llama_cpp_2::model::params::FitExtraModel<'a> {
    llama_cpp_2::model::params::FitExtraModel::new(paths, model_params, context_params)
        .with_shares_model(true)
        .with_shares_compute(true)
}

/// The target context a fit measures: that of a text request, and with bundled MTP the one
/// MTP generation creates (see [`ContextSettings::mtp_target_params`]).
#[cfg(feature = "common")]
fn fit_context_params(
    settings: &FitSettings,
) -> Result<llama_cpp_2::context::params::LlamaContextParams, LLMError> {
    fit_context_params_for(&settings.context, settings.mtp_n_max)
}

/// [`fit_context_params`] for `context` and `mtp_n_max`, shared by both fits.
#[cfg(feature = "common")]
fn fit_context_params_for(
    context: &ContextSettings,
    mtp_n_max: Option<u32>,
) -> Result<llama_cpp_2::context::params::LlamaContextParams, LLMError> {
    let params = context.fit_params()?;
    Ok(match mtp_n_max {
        Some(n_max) => crate::context::mtp_target_params(params, n_max),
        None => params,
    })
}

/// What the layer fit starts from: the params as built (after a MoE cache fit, if one ran),
/// the context params that fit worked on, what it changed, and how to build the params again
/// when the layer fit finds no allocation.
struct FitStart<'a> {
    params: std::pin::Pin<Box<LlamaModelParams>>,
    cparams: Option<llama_cpp_2::context::params::LlamaContextParams>,
    fitted_moe: Option<FittedMoeCache>,
    rebuild: &'a dyn Fn() -> Result<std::pin::Pin<Box<LlamaModelParams>>, LLMError>,
}

/// Model-load params for the target, fitted to free device memory.
///
/// Measures the model as configured: every file (first part and shards), the load options and
/// the configured tensor overrides, which the fit keeps, and the MTP draft context when
/// bundled MTP is configured. After a MoE cache fit it measures the context params that fit
/// chose. Also returns the context size the fit chose, when `n_ctx` is not configured. When no
/// allocation fits, the params from `start.rebuild` are used and the load is left to succeed
/// or fail on its own, as `llama-cli` does.
#[cfg(feature = "common")]
fn fit_target_params(
    model_path: &Path,
    shard_paths: &[PathBuf],
    settings: &FitSettings,
    start: FitStart<'_>,
    load_mtp: bool,
    load: &LoadOptions,
) -> Result<TargetParams, LLMError> {
    let FitStart {
        mut params,
        cparams,
        fitted_moe,
        rebuild,
    } = start;
    let mut cparams = match cparams {
        Some(cparams) => cparams,
        None => fit_context_params(settings)?,
    };
    let Some(inputs) = fit_inputs(model_path, shard_paths, settings, load_mtp, &cparams) else {
        return Ok(TargetParams {
            fitted_moe,
            ..TargetParams::unfitted(params)
        });
    };
    let fitted = run_layer_fit(params.as_mut(), &inputs, &mut cparams, settings, true);
    settle_fit(
        fitted,
        params,
        rebuild,
        settings,
        load,
        fitted_moe,
        model_path,
        shard_paths,
    )
}

/// Run the layer fit on `params` and `cparams` with what `inputs` measures. `shares_compute`
/// says whether the bundled-MTP draft may share the target's compute buffers, as generation
/// creates it (see [`mtp_extra_model`]); `false` only for the live comparison.
#[cfg(feature = "common")]
fn run_layer_fit(
    params: std::pin::Pin<&mut LlamaModelParams>,
    inputs: &FitInputs,
    cparams: &mut llama_cpp_2::context::params::LlamaContextParams,
    settings: &FitSettings,
    shares_compute: bool,
) -> Result<llama_cpp_2::model::params::FitResult, llama_cpp_2::model::params::FitError> {
    let mut margins = vec![settings.margin_bytes; llama_cpp_2::max_devices()];
    let paths: Vec<&std::ffi::CStr> = inputs.paths.iter().map(|p| p.as_c_str()).collect();
    let extra = inputs.mtp.as_ref().map(|(model_params, context_params)| {
        mtp_extra_model(&paths, model_params, context_params).with_shares_compute(shares_compute)
    });
    // 4 is GGML_LOG_LEVEL_ERROR: fit output below it goes to llama.cpp's debug log.
    params.fit_params(&paths, extra, cparams, &mut margins, settings.n_ctx_min, 4)
}

/// The context size the layer fit picks for `cfg` (no device placement), with the bundled-MTP
/// draft measured as [`mtp_extra_model`] builds it, or with `shares_compute` turned off: both
/// compute buffers counted, as before the linked draft was measured. For the live comparison
/// in `live_tests.rs`; needs the backend.
#[cfg(all(test, feature = "common"))]
pub(crate) fn fitted_n_ctx_for_test(cfg: &LlamaCppConfig, shares_compute: bool) -> Option<u32> {
    let placement = ResolvedPlacement::default();
    let settings = fit_settings(cfg, &placement)?;
    let load = LoadOptions::from_config(cfg);
    let load_mtp = bundled_mtp_requested(cfg);
    let mut cparams = fit_context_params(&settings).ok()?;
    let inputs = fit_inputs(Path::new(&cfg.model), &[], &settings, load_mtp, &cparams)?;
    let mut params = Box::pin(target_model_params(&placement, None, load_mtp, &load).ok()?);
    run_layer_fit(
        params.as_mut(),
        &inputs,
        &mut cparams,
        &settings,
        shares_compute,
    )
    .ok()
    .map(|result| result.n_ctx)
}

/// What a load of `cfg` would use, without loading the weights: the target's model params after
/// both fits, and what they chose. For the live tests in `live_tests.rs`; needs the backend.
#[cfg(test)]
pub(crate) struct LoadPlan {
    pub n_gpu_layers: i32,
    pub overrides: Vec<String>,
    pub load_mode: llama_cpp_2::model::params::LlamaLoadMode,
    pub fit_applied: bool,
    pub fitted_moe: Option<FittedMoeCache>,
}

#[cfg(test)]
pub(crate) fn load_plan_for_test(cfg: &LlamaCppConfig) -> Result<LoadPlan, LLMError> {
    let key = cache_key(
        cfg,
        Path::new(&cfg.model),
        None,
        &[],
        &[],
        resolve_placement(cfg)?,
    );
    let target = key.target_params()?;
    Ok(LoadPlan {
        n_gpu_layers: target.params.n_gpu_layers(),
        overrides: target.params.tensor_buft_override_patterns(),
        load_mode: target.params.load_mode(),
        fit_applied: target.fit_applied,
        fitted_moe: target.fitted_moe,
    })
}

#[cfg(not(feature = "common"))]
fn fit_target_params(
    _model_path: &Path,
    _shard_paths: &[PathBuf],
    _settings: &FitSettings,
    start: FitStart<'_>,
    _load_mtp: bool,
    _load: &LoadOptions,
) -> Result<TargetParams, LLMError> {
    log::warn!("fit = true needs the `common` feature and is ignored");
    Ok(TargetParams {
        fitted_moe: start.fitted_moe,
        ..TargetParams::unfitted(start.params)
    })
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
    let reason = if cfg.fit == Some(false) {
        "fit = false".to_owned()
    } else if let Some(why) = fit_skip_reason(cfg, placement) {
        format!("the fit was skipped because {why}")
    } else if !cfg!(feature = "common") {
        // A configured `fit = true` has no skip reason (it is reported where
        // the fit would run), but this build still cannot fit.
        "the fit was skipped because this build has no `common` feature".to_owned()
    } else {
        "the fit picked no context size (no allocation fits free device memory)".to_owned()
    };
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

/// `cfg` with what the fits chose for the loaded model: the context size of the layer fit and
/// the MoE cache size, ubatch size and thread counts of a MoE cache fit, each only where the
/// option is not configured. The cache size becomes `moe_cache_mib`; the ubatch size and the
/// thread counts go to [`LlamaCppConfig::fitted`], so that they stay "not configured" for the
/// rules that depend on it (an image request's ubatch, a draft context's threads).
fn with_fitted(
    mut cfg: LlamaCppConfig,
    fitted_n_ctx: Option<u32>,
    fitted_moe: Option<FittedMoeCache>,
) -> LlamaCppConfig {
    if cfg.n_ctx.is_none() {
        cfg.n_ctx = fitted_n_ctx;
    }
    if let Some(moe) = fitted_moe {
        if cfg.moe_cache_mib.is_none() {
            cfg.moe_cache_mib = moe.cache_mib;
        }
        cfg.fitted = FittedContext {
            n_ubatch: moe.n_ubatch.filter(|_| cfg.n_ubatch.is_none()),
            n_threads: moe.n_threads.filter(|_| cfg.n_threads.is_none()),
            n_threads_batch: moe
                .n_threads_batch
                .filter(|_| cfg.n_threads_batch.is_none()),
        };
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
        moe_cache_fit: moe_cache_fit_settings(cfg),
        placement,
        load_mtp: bundled_mtp_requested(cfg),
        mtp_model_path: mtp_model_path.map(Path::to_path_buf),
        mtp_n_gpu_layers: cfg
            .speculative
            .as_ref()
            .and_then(|m| m.n_gpu_layers)
            .or(cfg.n_gpu_layers),
        sidecar_kind: cfg
            .speculative
            .as_ref()
            .map_or(SpeculativeType::Mtp, |m| m.kind),
        lora_paths: lora_paths.into(),
        text_only: cfg.text_only.unwrap_or(false),
        projector_revision: cfg
            .revision
            .clone()
            .filter(|_| !cfg.text_only.unwrap_or(false)),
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
    /// What a MoE cache fit changed.
    fitted_moe: Option<FittedMoeCache>,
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
        // The loaded hyper-parameters, so always known.
        #[cfg(feature = "common")]
        let is_moe = Some(model.n_expert() > 0);
        #[cfg(not(feature = "common"))]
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
    let mib = cfg.moe_cache_mib.filter(|mib| *mib > 0)?;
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
         there, or let `moe_cache_fit = true` (or `fit`) move them when the model does not fit \
         the GPU.",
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
        fit_applied,
        fit_failed,
        fitted_moe,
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
                &sidecar_model_params(
                    &key.placement,
                    key.mtp_n_gpu_layers,
                    &key.load,
                    key.sidecar_kind,
                )?,
            )
            .map_err(|e| {
                LLMError::ProviderError(format!("Failed to load {} sidecar: {e}", key.sidecar_kind))
            })?,
        )),
        None => None,
    };
    Ok(LoadedModels {
        model,
        mtp_model,
        loras,
        fitted_n_ctx,
        fitted_moe,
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

    /// Resolve and download a Hugging Face model at `revision`: Hugging Face names the file of a
    /// quantization tag, a split model is fetched whole, unless `first_part_only` (the model's
    /// other files are the configured `shards`). Returns the path of the first part.
    fn fetch_hf_model(
        model: &HfModelRef,
        first_part_only: bool,
        revision: Option<&str>,
    ) -> Result<PathBuf, ModelRefError> {
        let files = resolve_hf_model(model, first_part_only, revision)?;
        if first_part_only {
            download_hf_first_part_sync(&files, |label| terminal_progress(label))
        } else {
            download_hf_model_sync(&files, |label| terminal_progress(label))
        }
    }

    /// Fetch one shard from Hugging Face at `revision`. A shard is a single file, not
    /// split-expanded.
    fn fetch_hf_file(file: &HfFileRef, revision: Option<&str>) -> Result<PathBuf, ModelRefError> {
        let file = file.clone().or_revision(revision);
        download_hf_file_sync(&file, terminal_progress(&file.file))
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
        Self::new_with_cache(cfg, &SharedModelCache::default())
    }

    /// Build a provider, reusing a cached model if the cache key matches.
    ///
    /// Model loading (`LlamaModel::load_from_file`) is the expensive operation.
    /// The cache stores the loaded `Arc<LlamaModel>` and `Arc<MultimodalContext>`.
    /// Each call returns a cheap provider wrapper that shares the cached model
    /// but carries its own per-request config (system, temperature, etc.).
    pub(crate) fn new_with_cache(
        cfg: LlamaCppConfig,
        cache: &SharedModelCache,
    ) -> Result<Self, LLMError> {
        // Validate adapters before anything is resolved, downloaded or loaded.
        let lora_paths = Self::resolve_lora_paths(&cfg)?;
        let revision = cfg.revision.as_deref();
        let shard_paths =
            Self::resolve_shard_paths(&cfg, &|file| Self::fetch_hf_file(file, revision))?;
        install_abort_callback();

        let mut backend = llama_backend()?;
        apply_log_mode(&mut backend, cfg.log.unwrap_or(LlamaCppLogMode::Off));
        let model_path = Self::resolve_target_path(&cfg, &|model, first_part_only| {
            Self::fetch_hf_model(model, first_part_only, revision)
        })?;
        let mtp_model_path = Self::resolve_sidecar_path(&cfg, &|model| {
            Self::fetch_hf_model(model, false, revision)
        })?;
        let key = cache_key(
            &cfg,
            &model_path,
            mtp_model_path.as_deref(),
            &lora_paths,
            &shard_paths,
            resolve_placement(&cfg)?,
        );

        // Another model replaces the kept one. That one is given up before the new one is
        // fitted, so that the fit sees the memory it held as free; if loading then fails, it
        // is loaded again on its next use.
        let mut patience = REPLACED_MODEL_WAIT;
        let crowded = loop {
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.get(&key) {
                return Ok(Self {
                    model: Arc::clone(&cached.model),
                    cfg: with_fitted(cfg, cached.fitted_n_ctx, cached.fitted_moe),
                    multimodal: cached.multimodal.as_ref().map(Arc::clone),
                    mtp_model: cached.mtp_model.as_ref().map(Arc::clone),
                    loras: Arc::clone(&cached.loras),
                    generation_gate: cached.generation_gate.clone(),
                    worker: Arc::clone(&cached.worker),
                });
            }
            // Checked before the kept model is given up: a request for a model path that
            // does not exist leaves it as it is.
            for path in std::iter::once(&key.model_path).chain(key.mtp_model_path.as_ref()) {
                if !path.exists() {
                    return Err(LLMError::InvalidRequest(format!(
                        "Model path does not exist: {}",
                        path.display()
                    )));
                }
            }
            let crowded = guard.make_room();
            drop(guard);
            if !crowded || patience.is_zero() {
                break crowded;
            }
            // Without the backend: a request queued on a replaced model can run and end.
            drop(backend);
            thread::sleep(REPLACED_MODEL_STEP);
            patience = patience.saturating_sub(REPLACED_MODEL_STEP);
            backend = llama_backend()?;
        };
        if crowded {
            log::warn!(
                "A replaced model is still in use: the new one is loaded beside it, in the \
                 memory that is left"
            );
        }
        // Only a fit makes choices that a later load, with the memory free, would change.
        let squeezed = crowded && key.is_fitted();
        let LoadedModels {
            model,
            mtp_model,
            loras,
            fitted_n_ctx,
            fitted_moe,
            fit_applied,
            target_offload,
        } = load_models(&backend, &key)?;
        let cfg = with_fitted(cfg, fitted_n_ctx, fitted_moe);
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
        let generation_gate = key
            .gates_generations(fitted_moe.as_ref())
            .then(GenerationGate::default);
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
        let cached = CachedModel {
            model: Arc::clone(&model),
            multimodal: multimodal.as_ref().map(Arc::clone),
            mtp_model: mtp_model.as_ref().map(Arc::clone),
            loras: Arc::clone(&loras),
            fitted_n_ctx,
            fitted_moe,
            generation_gate: generation_gate.clone(),
            worker: Arc::clone(&worker),
        };
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keep(key, cached, squeezed);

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

/// Where a chat request's `max_tokens` comes from: the request's options, else the provider
/// config (a recipe) or the provider default. Only a default is capped at the context; a
/// request's own `max_tokens` that does not fit is refused, as the agent's compact-and-retry
/// expects (#109, #1381).
fn max_tokens_source(options: GenerationOptions) -> MaxTokensSource {
    if options.max_tokens.is_some() {
        MaxTokensSource::Request
    } else {
        MaxTokensSource::Default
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
        let max_tokens_source = max_tokens_source(call.options);

        // Extract media from messages (empty vec if none)
        let media = crate::multimodal::extract_media(messages);

        // Validate: if images present but no multimodal support, error
        if !media.is_empty() && self.multimodal.is_none() {
            return Err(LLMError::InvalidRequest(
                "Images or audio provided but model does not support multimodal input. \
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
                            OutputParams {
                                max_tokens,
                                max_tokens_source,
                                temperature: None,
                            },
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
                            OutputParams {
                                max_tokens,
                                max_tokens_source,
                                temperature: None,
                            },
                            media,
                            slot,
                        )
                    })?;
            // The schema constrains the whole reply and thinking is off: the reply is the
            // JSON the sampler accepted, returned without reading format markers in it.
            let finish_reason = generated.termination.finish_reason(false);
            return Ok(LlamaCppChatResponse {
                text: structured_output_text(&generated.text),
                thinking: None,
                tool_calls: None,
                finish_reason,
                usage: generated.usage,
            }
            .into());
        }

        // Standard generation (with or without images). The chat template is rendered as on
        // the streaming path, so the thinking settings, the reply format and whether the reply
        // starts inside reasoning are the same. A template that cannot be rendered falls back
        // to a plain-text prompt.
        let templated = if cfg.use_chat_template.unwrap_or(true) {
            match apply_template_for_thinking(&self.model, &cfg, messages, media_marker) {
                Ok(reply) => Some(reply),
                Err(err) => {
                    log::warn!("Chat template rendering failed; using a plain-text prompt: {err}");
                    None
                }
            }
        } else {
            None
        };
        let used_chat_template = templated.is_some();
        let plain_text = || -> Result<ChatTemplateResult, LLMError> {
            Ok(plain_text_reply(
                &self.model,
                &cfg,
                build_raw_prompt(&cfg, messages)?,
            ))
        };
        let mut reply = match templated {
            Some(reply) => reply,
            None => plain_text()?,
        };

        let dispatcher = self.dispatcher();
        // The chat format's markers come out as text (the reply's preserved tokens), as on the
        // streaming path, so the reply parser can read them.
        let run = |reply: &ChatTemplateResult| {
            let (job_cfg, job_reply) = (cfg.clone(), reply.clone());
            dispatcher.dispatch(&cfg, media_inputs, move |models, slot, media| {
                generate(
                    models,
                    &job_cfg,
                    &job_reply.prompt,
                    Some(&job_reply),
                    OutputParams {
                        max_tokens,
                        max_tokens_source,
                        temperature: None,
                    },
                    media,
                    slot,
                )
            })
        };
        // Each reply is read in the format of the prompt that produced it.
        let parse = |reply: &ChatTemplateResult, text: &str| {
            crate::chat_format::parse_assistant_format_with_state(
                text,
                reply.reasoning_format,
                reply.starts_in_thinking,
            )
        };
        let mut generated = run(&reply)?;
        let mut parsed = parse(&reply, &generated.text);
        // Retry with a plain-text prompt only when the model ended at once with nothing to
        // say. A reply of format markers alone says nothing.
        if used_chat_template
            && said_nothing(&parsed)
            && generated.termination == crate::response::GenerationTermination::Eog
        {
            reply = plain_text()?;
            generated = run(&reply)?;
            parsed = parse(&reply, &generated.text);
        }
        Ok(LlamaCppChatResponse {
            text: parsed.content,
            thinking: parsed.thinking,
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
        let max_tokens_source = max_tokens_source(call.options);
        let (tx, rx) = mpsc::unbounded();

        // Extract media from messages
        let media = crate::multimodal::extract_media(messages);

        // Validate multimodal support
        if !media.is_empty() && self.multimodal.is_none() {
            return Err(LLMError::InvalidRequest(
                "Images or audio provided but model does not support multimodal input.".into(),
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
                            OutputParams {
                                max_tokens,
                                max_tokens_source,
                                temperature: None,
                            },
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
                        OutputParams {
                            max_tokens,
                            max_tokens_source,
                            temperature: None,
                        },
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
        let max_tokens_source = if req.max_tokens.is_some() {
            MaxTokensSource::Request
        } else {
            MaxTokensSource::Default
        };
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
                    None,
                    OutputParams {
                        max_tokens,
                        max_tokens_source,
                        temperature,
                    },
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
        missing_context_size_warning, moe_cache_unused_warning, offload, sidecar_model_params,
        target_model_params, with_fitted,
    };
    use crate::config::{
        LlamaCppConfig, LoraAdapterConfig, LoraScale, SpeculativeConfig, SpeculativeType,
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
        speculative_of(SpeculativeType::Mtp, model)
    }

    fn speculative_of(kind: SpeculativeType, model: Option<&str>) -> Option<SpeculativeConfig> {
        Some(SpeculativeConfig {
            kind,
            model: model.map(str::to_string),
            n_max: None,
            n_min: None,
            p_min: None,
            n_gpu_layers: None,
            main_gpu: None,
            probabilistic: None,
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
        let params =
            sidecar_model_params(&p, Some(7), &LoadOptions::default(), SpeculativeType::Mtp)
                .unwrap();
        assert!(params.tensor_split().is_empty(), "sidecar is not split");
        assert_eq!(params.n_gpu_layers(), 7);
        assert!(params.load_mtp(), "a sidecar is loaded with its MTP layers");
    }

    #[test]
    fn cache_key_distinguishes_placement() {
        let base = ModelCacheKey {
            model_path: PathBuf::from("/path/to/model.gguf"),
            offload: Offload::Fixed(None),
            moe_cache_fit: None,
            placement: placement_for(r#""tensor_split":[3,1]"#),
            load_mtp: false,
            mtp_model_path: None,
            mtp_n_gpu_layers: None,
            sidecar_kind: SpeculativeType::Mtp,
            lora_paths: Box::default(),
            load: LoadOptions::default(),
            shard_paths: Box::default(),
            text_only: false,
            projector_revision: None,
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

    /// `text_only` decides whether the cached model has a projector: the same model with and
    /// without it is two cache entries, so neither load reuses the other's multimodal state.
    #[test]
    fn cache_key_distinguishes_text_only() {
        let mut text_only = base_config();
        text_only.text_only = Some(true);
        let mut with_projector = base_config();
        with_projector.text_only = Some(false);
        assert_ne!(key_for(&text_only, &[]), key_for(&with_projector, &[]));
        assert_eq!(
            key_for(&with_projector, &[]),
            key_for(&base_config(), &[]),
            "unset is false"
        );
    }

    /// A local model with a Hugging Face projector: only the revision tells the projectors of
    /// two revisions apart, so it is part of the key; with `text_only` no projector is loaded
    /// and the revision does not matter.
    #[test]
    fn cache_key_distinguishes_the_projector_revision() {
        let with = |revision: Option<&str>, text_only: Option<bool>| {
            let mut cfg = base_config();
            cfg.model = "/models/local.gguf".into();
            cfg.mmproj_path = Some("hf:o/r:mmproj-F16.gguf".into());
            cfg.revision = revision.map(str::to_string);
            cfg.text_only = text_only;
            key_for(&cfg, &[])
        };
        let a = "29b3d2c34632b7d5f2df1a915c00cba1657d00b2";
        let b = "8078d149286eec7193795413b9e0643da6d11fa1";
        assert_ne!(with(Some(a), None), with(Some(b), None));
        assert_ne!(with(Some(a), None), with(None, None));
        assert_eq!(with(Some(a), None), with(Some(a), None));
        assert_eq!(with(Some(a), Some(true)), with(Some(b), Some(true)));
    }

    /// A request's own `max_tokens` is kept apart from the config's: only the config default
    /// is capped at the context (#1410), a request's is refused when it does not fit.
    #[test]
    fn max_tokens_on_the_request_is_not_the_default() {
        use crate::tools::prefill::MaxTokensSource;
        use querymt::chat::GenerationOptions;
        assert_eq!(
            super::max_tokens_source(GenerationOptions::NONE),
            MaxTokensSource::Default
        );
        assert_eq!(
            super::max_tokens_source(GenerationOptions::NONE.with_max_tokens(32_768)),
            MaxTokensSource::Request
        );
        // A reasoning effort alone leaves max_tokens to the config.
        let effort = GenerationOptions {
            reasoning_effort: Some(querymt::chat::ReasoningEffort::Low),
            ..GenerationOptions::NONE
        };
        assert_eq!(super::max_tokens_source(effort), MaxTokensSource::Default);
    }

    #[test]
    fn cache_key_distinguishes_bundled_mtp() {
        let base = ModelCacheKey {
            model_path: PathBuf::from("/path/to/model.gguf"),
            offload: Offload::Fixed(None),
            moe_cache_fit: None,
            placement: ResolvedPlacement::default(),
            load_mtp: false,
            mtp_model_path: None,
            mtp_n_gpu_layers: None,
            sidecar_kind: SpeculativeType::Mtp,
            lora_paths: Box::default(),
            load: LoadOptions::default(),
            shard_paths: Box::default(),
            text_only: false,
            projector_revision: None,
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
        assert_eq!(with_fitted(cfg, Some(4096), None).n_ctx, Some(65_536));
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
        let cfg = with_fitted(base_config(), Some(24_576), None);
        assert_eq!(
            chat_capabilities(cfg.n_ctx).context_window,
            NonZeroU64::new(24_576)
        );
    }

    #[test]
    fn configured_n_ctx_wins_over_a_fit() {
        let mut cfg = fit_config();
        cfg.n_ctx = Some(8192);
        let cfg = with_fitted(cfg, Some(24_576), None);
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
        assert_eq!(key.sidecar_kind, SpeculativeType::Mtp);
        // The same file loaded for DFlash is another load: `load_mtp` differs.
        let mut dflash = cfg.clone();
        dflash.speculative = speculative_of(SpeculativeType::Dflash2, Some("/models/draft.gguf"));
        let dflash_key = cache_key(
            &dflash,
            Path::new("/path/to/model.gguf"),
            Some(Path::new("/models/draft.gguf")),
            &[],
            &[],
            ResolvedPlacement::default(),
        );
        assert_eq!(dflash_key.sidecar_kind, SpeculativeType::Dflash2);
        assert_ne!(key, dflash_key, "the kind is part of the key");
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
            with_fitted(cfg.clone(), Some(32_768), None).n_ctx,
            Some(32_768)
        );
        assert_eq!(with_fitted(cfg.clone(), None, None).n_ctx, None);
        cfg.n_ctx = Some(8192);
        assert_eq!(with_fitted(cfg, Some(32_768), None).n_ctx, Some(8192));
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

    /// llama-cpp-speculative-decoding / DFlash target loads without MTP tensors
    #[test]
    fn dflash_target_loads_without_mtp_tensors() {
        let p = ResolvedPlacement::default();
        for kind in [SpeculativeType::Dflash, SpeculativeType::Dflash2] {
            let mut cfg = base_config();
            cfg.speculative = speculative_of(kind, Some("/models/draft.gguf"));
            assert!(!bundled_mtp_requested(&cfg), "{kind}: no bundled MTP");
            let key = key_for(&cfg, &[]);
            assert!(!key.load_mtp, "{kind}: the key does not load MTP layers");
            let target = target_model_params(&p, None, key.load_mtp, &key.load).unwrap();
            assert!(!target.load_mtp(), "{kind}: the target loads without MTP");
            let sidecar = sidecar_model_params(&p, None, &key.load, key.sidecar_kind).unwrap();
            assert!(!sidecar.load_mtp(), "{kind}: the sidecar loads without MTP");
        }
        // An MTP sidecar keeps its MTP layers.
        let mtp =
            sidecar_model_params(&p, None, &LoadOptions::default(), SpeculativeType::Mtp).unwrap();
        assert!(mtp.load_mtp());
        // The target of a bundled-MTP config does load them, so the check is not vacuous.
        let mut cfg = base_config();
        cfg.speculative = speculative(None);
        let key = key_for(&cfg, &[]);
        assert!(key.load_mtp);
        assert!(
            target_model_params(&p, None, key.load_mtp, &key.load)
                .unwrap()
                .load_mtp()
        );
    }

    /// llama-cpp-speculative-decoding / DFlash sidecar skips the fit
    #[test]
    fn dflash_sidecar_skips_the_fit() {
        for kind in [SpeculativeType::Dflash, SpeculativeType::Dflash2] {
            let mut cfg = base_config();
            cfg.speculative = speculative_of(kind, Some("/models/draft.gguf"));
            assert_eq!(
                super::fit_skip_reason(&cfg, &ResolvedPlacement::default()),
                Some("a speculative sidecar model is configured"),
                "{kind}"
            );
            assert!(fit_settings(&cfg, &ResolvedPlacement::default()).is_none());
            assert!(matches!(
                offload(&cfg, &ResolvedPlacement::default()),
                Offload::Fixed(None)
            ));
            let warning = missing_context_size_warning(&cfg, &ResolvedPlacement::default())
                .expect("a warning");
            assert!(
                warning.contains("a speculative sidecar model is configured"),
                "{kind}: {warning}"
            );
        }
    }

    /// hf-gguf-model-resolution / DFlash draft reference fetched like the model
    #[test]
    fn dflash_draft_reference_fetched_like_the_model() {
        use querymt_provider_common::{HfModelRef, HfSelector, resolve_hf_model};
        use std::cell::RefCell;

        let requested = RefCell::new(Vec::new());
        let resolved = RefCell::new(Vec::new());
        let mut cfg = base_config();
        cfg.revision = Some("29b3d2c3".to_string());
        cfg.speculative = speculative_of(
            SpeculativeType::Dflash2,
            Some("hf:owner/draft-GGUF:dflash2/draft-Q8_0.gguf"),
        );
        let revision = cfg.revision.clone();
        // What the provider's fetch does, minus the download: it resolves the reference at the
        // configured revision. A file reference at a revision is never sent to Hugging Face,
        // so an unpinned or tag request would fail here instead of resolving.
        let fetch = |model: &HfModelRef| {
            requested.borrow_mut().push(model.clone());
            let files = resolve_hf_model(model, false, revision.as_deref())?;
            resolved.borrow_mut().push(files);
            Ok(PathBuf::from("/cache/dflash2/draft-Q8_0.gguf"))
        };

        let path = super::LlamaCppProvider::resolve_sidecar_path(&cfg, &fetch).unwrap();
        assert_eq!(
            path.as_deref(),
            Some(Path::new("/cache/dflash2/draft-Q8_0.gguf"))
        );
        assert_eq!(
            requested.borrow().clone(),
            vec![HfModelRef {
                repo: "owner/draft-GGUF".to_string(),
                selector: HfSelector::File("dflash2/draft-Q8_0.gguf".to_string()),
            }],
            "exactly the named file is requested, and never as a tag"
        );
        let resolved = resolved.borrow();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].repo, "owner/draft-GGUF");
        assert_eq!(resolved[0].revision.as_deref(), Some("29b3d2c3"));
        assert_eq!(resolved[0].files, ["dflash2/draft-Q8_0.gguf"]);

        // A draft given by tag cannot be pinned to a revision: it is refused, not resolved.
        cfg.speculative = speculative_of(SpeculativeType::Dflash2, Some("owner/draft-GGUF:Q8_0"));
        assert!(super::LlamaCppProvider::resolve_sidecar_path(&cfg, &fetch).is_err());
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
    fn sidecar_takes_only_the_file_options() {
        use crate::config::CpuExperts;
        use llama_cpp_2::model::params::{LlamaLazyMode, LlamaLoadMode};
        let load = LoadOptions {
            load_mode: Some(crate::config::LoadMode::Mlock),
            no_host: Some(true),
            check_tensors: Some(true),
            repack: Some(false),
            // The target's files and expert placement do not apply to a sidecar.
            lazy_mode: Some(crate::config::LazyMode::On),
            cpu_experts: CpuExperts::All,
            ..overrides(&[("token_embd", "CPU")])
        };
        let params = sidecar_model_params(
            &ResolvedPlacement::default(),
            None,
            &load,
            SpeculativeType::Mtp,
        )
        .unwrap();
        assert_eq!(params.load_mode(), LlamaLoadMode::Mlock);
        assert!(params.no_host());
        assert!(params.check_tensors());
        assert!(!params.use_extra_bufts());
        assert_eq!(params.lazy_mode(), LlamaLazyMode::Auto);
        assert!(params.tensor_buft_override_patterns().is_empty());
    }

    fn sidecar_with(load: &LoadOptions) -> llama_cpp_2::model::params::LlamaModelParams {
        sidecar_model_params(
            &ResolvedPlacement::default(),
            None,
            load,
            SpeculativeType::Mtp,
        )
        .unwrap()
    }

    fn load_of(edit: impl FnOnce(&mut LlamaCppConfig)) -> LoadOptions {
        let mut cfg = base_config();
        edit(&mut cfg);
        LoadOptions::from_config(&cfg)
    }

    /// llama-cpp-model-loading / Tensor validation unset keeps the llama.cpp default
    #[test]
    fn tensor_validation_unset_keeps_the_llama_cpp_default() {
        let defaults = llama_cpp_2::model::params::LlamaModelParams::default();
        assert!(!defaults.check_tensors(), "llama.cpp's default is off");
        let load = load_of(|_| {});
        assert_eq!(load.check_tensors, None);
        assert!(!params_with(&load).unwrap().check_tensors());
        assert!(!sidecar_with(&load).check_tensors());
    }

    /// llama-cpp-model-loading / Tensor validation is applied
    #[test]
    fn tensor_validation_is_applied() {
        let load = load_of(|c| c.check_tensors = Some(true));
        assert!(params_with(&load).unwrap().check_tensors(), "target");
        assert!(sidecar_with(&load).check_tensors(), "MTP sidecar");
    }

    /// llama-cpp-model-loading / Repacking unset keeps the llama.cpp default
    #[test]
    fn repacking_unset_keeps_the_llama_cpp_default() {
        let defaults = llama_cpp_2::model::params::LlamaModelParams::default();
        assert!(defaults.use_extra_bufts(), "llama.cpp's default is on");
        let load = load_of(|_| {});
        assert_eq!(load.repack, None);
        assert!(params_with(&load).unwrap().use_extra_bufts());
        assert!(sidecar_with(&load).use_extra_bufts());
    }

    /// llama-cpp-model-loading / Repacking off is applied
    #[test]
    fn repacking_off_is_applied() {
        let load = load_of(|c| c.repack = Some(false));
        assert!(!params_with(&load).unwrap().use_extra_bufts(), "target");
        assert!(!sidecar_with(&load).use_extra_bufts(), "MTP sidecar");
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

    fn cached(mib: Option<u32>) -> LlamaCppConfig {
        let mut cfg = base_config();
        cfg.moe_cache_mib = mib;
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

    /// llama-cpp-model-loading / Tensor validation and repacking reload the model
    #[test]
    fn tensor_validation_and_repacking_reload_the_model() {
        let none = key_with(|_| {}, &[]);
        let checked = key_with(|c| c.check_tensors = Some(true), &[]);
        let no_repack = key_with(|c| c.repack = Some(false), &[]);
        assert_ne!(none, checked, "check_tensors");
        assert_ne!(none, no_repack, "repack");
        assert_ne!(checked, no_repack);
        assert_eq!(checked, key_with(|c| c.check_tensors = Some(true), &[]));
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
        let cache = super::SharedModelCache::default();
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
        let cache = super::SharedModelCache::default();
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
        cfg.moe_cache_mib = Some(2048);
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
    fn linked_draft_compute_buffers_are_counted_once() {
        let mut cfg = fit_config();
        cfg.speculative = speculative(None);
        let settings = fit_settings(&cfg, &ResolvedPlacement::default()).unwrap();
        let cparams = super::fit_context_params(&settings).unwrap();
        let inputs =
            super::fit_inputs(Path::new("/cache/m.gguf"), &[], &settings, true, &cparams).unwrap();
        let paths: Vec<&std::ffi::CStr> = inputs.paths.iter().map(|p| p.as_c_str()).collect();
        let (model, draft) = inputs.mtp.as_ref().expect("bundled MTP is measured");
        let extra = super::mtp_extra_model(&paths, model, draft);
        assert!(extra.shares_model, "the draft runs on the target's weights");
        assert!(
            extra.shares_compute,
            "the draft is linked to the target context, as generation creates it"
        );
        assert_eq!(extra.paths.len(), 1);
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
                .mtp_target_params(std::num::NonZeroU32::new(16_384).unwrap(), n_max, false)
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
            Ok(FitResult { n_ctx: 24_576 }),
            params,
            &unfitted,
            &settings,
            &load,
            None,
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
                None,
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
            None,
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

/// The MoE cache fit (`moe_cache_fit`): configuration, identity, the fit's outcome and where its
/// choices take effect. The scenarios are those of the `llama-cpp-moe-cache-fit` capability.
#[cfg(test)]
mod moe_cache_fit_tests {
    use super::*;

    fn base() -> LlamaCppConfig {
        LlamaCppConfig {
            moe_cache_fit: Some(true),
            ..LlamaCppConfig::new("/path/to/model.gguf")
        }
    }

    fn with(edit: impl FnOnce(&mut LlamaCppConfig)) -> LlamaCppConfig {
        let mut cfg = base();
        edit(&mut cfg);
        cfg
    }

    fn key_of(cfg: &LlamaCppConfig) -> ModelCacheKey {
        cache_key(
            cfg,
            Path::new("/path/to/model.gguf"),
            None,
            &[],
            &[],
            ResolvedPlacement::default(),
        )
    }

    fn bundled_mtp() -> Option<SpeculativeConfig> {
        Some(SpeculativeConfig {
            kind: crate::config::SpeculativeType::Mtp,
            model: None,
            n_max: None,
            n_min: None,
            p_min: None,
            n_gpu_layers: None,
            main_gpu: None,
            probabilistic: None,
        })
    }

    // -- 3.2: options that exclude each other

    /// llama-cpp-moe-cache-fit / Cache size zero with the fit rejected
    #[test]
    fn cache_size_zero_with_the_fit_rejected() {
        let cfg = LlamaCppConfig {
            model: "nonexistent-owner/nonexistent-repo-GGUF:Q4_K_M".to_owned(),
            moe_cache_fit: Some(true),
            moe_cache_mib: Some(0),
            ..LlamaCppConfig::default()
        };
        // Rejected when the provider is built, before the (missing) model is fetched.
        let cache = super::SharedModelCache::default();
        let message = LlamaCppProvider::new_with_cache(cfg.clone(), &cache)
            .err()
            .expect("rejected")
            .to_string();
        assert!(
            message.contains("moe_cache_fit") && message.contains("moe_cache_mib"),
            "{message}"
        );
        // Either option alone is fine.
        for edit in [
            |c: &mut LlamaCppConfig| c.moe_cache_fit = None,
            |c: &mut LlamaCppConfig| c.moe_cache_mib = Some(4096),
            |c: &mut LlamaCppConfig| c.moe_cache_fit = Some(false),
        ] {
            let mut ok = cfg.clone();
            edit(&mut ok);
            ok.validate_load_options().unwrap();
        }
    }

    // -- 3.3: the keep flags

    #[cfg(feature = "common")]
    fn keeps(cfg: &LlamaCppConfig, flag: llama_cpp_2::model::params::MoeCacheKeep) -> bool {
        moe_cache_keep(cfg).contains(flag)
    }

    /// llama-cpp-moe-cache-fit / Configured ubatch equal to the llama.cpp default is kept
    #[cfg(feature = "common")]
    #[test]
    fn configured_ubatch_equal_to_the_llama_cpp_default_is_kept() {
        use llama_cpp_2::model::params::MoeCacheKeep;
        let cfg = with(|c| c.n_ubatch = Some(512));
        assert!(keeps(&cfg, MoeCacheKeep::Ubatch));
        assert!(
            !keeps(&base(), MoeCacheKeep::Ubatch),
            "not without n_ubatch"
        );
        // The fit measures the configured 512 and every context gets it.
        let settings = moe_cache_fit_settings(&cfg).unwrap();
        assert!(settings.keep.contains(MoeCacheKeep::Ubatch));
        assert_eq!(
            moe_cache_fit_context_params(&settings).unwrap().n_ubatch(),
            512
        );
        let fitted = with_fitted(
            cfg,
            None,
            Some(FittedMoeCache {
                n_ubatch: Some(2048),
                ..FittedMoeCache::default()
            }),
        );
        assert_eq!(
            ContextSettings::from_config(&fitted).n_ubatch(4096, false),
            512
        );
    }

    /// llama-cpp-moe-cache-fit / Configured load mode is kept
    #[cfg(feature = "common")]
    #[test]
    fn configured_load_mode_is_kept() {
        use llama_cpp_2::model::params::{LlamaLoadMode, MoeCacheKeep};
        let cfg = with(|c| c.load_mode = Some(LoadMode::Mmap));
        assert!(keeps(&cfg, MoeCacheKeep::LoadMode));
        assert!(
            !keeps(&base(), MoeCacheKeep::LoadMode),
            "not without load_mode"
        );
        let params = target_model_params(
            &ResolvedPlacement::default(),
            None,
            false,
            &LoadOptions::from_config(&cfg),
        )
        .unwrap();
        assert_eq!(params.load_mode(), LlamaLoadMode::Mmap);
    }

    /// llama-cpp-moe-cache-fit / Batch size is never changed
    #[cfg(feature = "common")]
    #[test]
    fn batch_size_is_never_changed() {
        use llama_cpp_2::model::params::MoeCacheKeep;
        assert!(base().n_batch.is_none());
        assert!(keeps(&base(), MoeCacheKeep::Batch), "kept without n_batch");
        assert!(keeps(
            &with(|c| c.n_batch = Some(2048)),
            MoeCacheKeep::Batch
        ));
        // The batch size the fit measures is the one contexts get with the fit unset.
        let cfg = with(|c| c.n_ctx = Some(65_536));
        let measured = moe_cache_fit_context_params(&moe_cache_fit_settings(&cfg).unwrap())
            .unwrap()
            .n_batch();
        let unset = ContextSettings::from_config(&LlamaCppConfig {
            moe_cache_fit: None,
            ..cfg
        });
        assert_eq!(measured, unset.n_batch(65_536));
    }

    /// llama-cpp-moe-cache-fit / Lazy mode on keeps the default load mode
    #[cfg(feature = "common")]
    #[test]
    fn lazy_mode_on_keeps_the_default_load_mode() {
        use llama_cpp_2::model::params::MoeCacheKeep;
        let cfg = with(|c| c.lazy_mode = Some(LazyMode::On));
        assert!(cfg.load_mode.is_none());
        assert!(keeps(&cfg, MoeCacheKeep::LoadMode));
        for mode in [LazyMode::Auto, LazyMode::Off] {
            assert!(
                !keeps(&with(|c| c.lazy_mode = Some(mode)), MoeCacheKeep::LoadMode),
                "{mode:?}"
            );
        }
        assert!(
            keeps(&with(|c| c.n_threads = Some(8)), MoeCacheKeep::Threads)
                && !keeps(&base(), MoeCacheKeep::Threads)
        );
        assert!(
            keeps(
                &with(|c| c.n_threads_batch = Some(8)),
                MoeCacheKeep::ThreadsBatch
            ) && !keeps(&base(), MoeCacheKeep::ThreadsBatch)
        );
    }

    // -- 3.4: when it runs, and the model's identity

    /// llama-cpp-moe-cache-fit / MoE cache fit unset does not run
    #[test]
    fn moe_cache_fit_unset_does_not_run() {
        let unset = LlamaCppConfig::new("/path/to/model.gguf");
        assert!(moe_cache_fit_settings(&unset).is_none());
        let key = key_of(&unset);
        assert!(key.moe_cache_fit.is_none());
        // `false` loads exactly what an unset key loads.
        assert_eq!(key, key_of(&with(|c| c.moe_cache_fit = Some(false))));
    }

    /// The `common` build runs the fit for these; without it no key has one.
    fn runs(cfg: &LlamaCppConfig) -> bool {
        let key = key_of(cfg);
        assert_eq!(key.moe_cache_fit.is_some(), cfg!(feature = "common"));
        key.moe_cache_fit.is_some() || !cfg!(feature = "common")
    }

    /// llama-cpp-moe-cache-fit / MoE cache fit runs with the layer fit off
    #[test]
    fn moe_cache_fit_runs_with_the_layer_fit_off() {
        let cfg = with(|c| c.fit = Some(false));
        assert!(runs(&cfg));
        assert!(
            matches!(key_of(&cfg).offload, Offload::Fixed(None)),
            "no layer fit"
        );
        #[cfg(feature = "common")]
        {
            let settings = moe_cache_fit_settings(&cfg).unwrap();
            let options = moe_cache_fit_options(&settings, &[1 << 30], false, false);
            assert!(
                !options.fit_after(),
                "llama.cpp is told no layer fit follows"
            );
        }
    }

    /// llama-cpp-moe-cache-fit / MoE cache fit runs with n_gpu_layers set
    #[test]
    fn moe_cache_fit_runs_with_n_gpu_layers_set() {
        let cfg = with(|c| c.n_gpu_layers = Some(99));
        assert!(runs(&cfg));
        let key = key_of(&cfg);
        assert_eq!(key.offload, Offload::Fixed(Some(99)));
        // The fit measures the params built with 99 layers offloaded: a file it cannot read
        // changes nothing, so the params that come back are those it measured.
        let _backend = crate::backend::llama_backend().expect("backend");
        let target = key.target_params().unwrap();
        assert_eq!(target.params.n_gpu_layers(), 99);
        assert!(target.fitted_moe.is_none());
    }

    /// llama-cpp-moe-cache-fit / MoE cache fit runs with a device placement
    #[test]
    fn moe_cache_fit_runs_with_a_device_placement() {
        let cfg = with(|c| c.devices = Some(vec!["CUDA0".into(), "CUDA1".into()]));
        assert!(runs(&cfg));
        // The placement only decides the layer fit, which it skips.
        assert!(fit_skip_reason(&cfg, &non_default_placement()).is_some());
        let key = cache_key(
            &cfg,
            Path::new("/path/to/model.gguf"),
            None,
            &[],
            &[],
            non_default_placement(),
        );
        assert!(matches!(key.offload, Offload::Fixed(_)));
        assert_eq!(key.moe_cache_fit.is_some(), cfg!(feature = "common"));
    }

    /// The placement of `devices = ["CUDA0", "CUDA1"]` on a machine with those two devices.
    fn non_default_placement() -> ResolvedPlacement {
        use crate::placement::DeviceInfo;
        let cfg: LlamaCppConfig =
            serde_json::from_str(r#"{"model": "m.gguf", "devices": ["CUDA0", "CUDA1"]}"#).unwrap();
        let devices: Vec<DeviceInfo> = (0..2)
            .map(|index| DeviceInfo {
                index,
                name: format!("CUDA{index}"),
            })
            .collect();
        ResolvedPlacement::resolve(&cfg, &devices).unwrap()
    }

    /// llama-cpp-moe-cache-fit / Margin is shared with the layer fit
    #[cfg(feature = "common")]
    #[test]
    fn margin_is_shared_with_the_layer_fit() {
        let cfg = with(|c| c.fit_margin_mib = Some(2816));
        let moe = moe_cache_fit_settings(&cfg).unwrap();
        let layer = fit_settings(&cfg, &ResolvedPlacement::default()).unwrap();
        assert_eq!(moe.margin_bytes, 2816 << 20);
        assert_eq!(moe.margin_bytes, layer.margin_bytes);
        let margins = [moe.margin_bytes];
        let options = moe_cache_fit_options(&moe, &margins, true, false);
        assert_eq!(options.margins(), [2816 << 20]);
        // Unset leaves the default 1024 MiB on each device.
        assert_eq!(
            moe_cache_fit_settings(&base()).unwrap().margin_bytes,
            1024 << 20
        );
    }

    /// llama-cpp-moe-cache-fit / Sidecar model skips the MoE cache fit
    #[test]
    fn sidecar_model_skips_the_moe_cache_fit() {
        let mut speculative = bundled_mtp();
        speculative.as_mut().unwrap().model = Some("/models/draft.gguf".into());
        let cfg = with(|c| c.speculative = speculative);
        assert_eq!(
            moe_cache_fit_skip_reason(&cfg),
            Some("a speculative sidecar model is configured")
        );
        assert!(moe_cache_fit_settings(&cfg).is_none());
        assert!(key_of(&cfg).moe_cache_fit.is_none());
    }

    /// llama-cpp-moe-cache-fit / Tensor split mode skips the MoE cache fit
    #[test]
    fn tensor_split_mode_skips_the_moe_cache_fit() {
        let cfg = with(|c| c.split_mode = Some(SplitMode::Tensor));
        let why = moe_cache_fit_skip_reason(&cfg).unwrap();
        assert!(why.contains("split_mode"), "{why}");
        assert!(moe_cache_fit_settings(&cfg).is_none());
        // Layer split keeps it.
        let layer = with(|c| c.split_mode = Some(SplitMode::Layer));
        assert_eq!(
            moe_cache_fit_skip_reason(&layer).is_none(),
            cfg!(feature = "common")
        );
    }

    /// llama-cpp-moe-cache-fit / Concurrent requests wait: a model with only the MoE cache fit
    /// gets the generation gate when the fit changed something (see
    /// `a_fitted_model_runs_one_generation_at_a_time`).
    #[cfg(feature = "common")]
    #[test]
    fn concurrent_requests_wait() {
        let key = key_of(&with(|c| c.fit = Some(false)));
        assert!(matches!(key.offload, Offload::Fixed(_)));
        assert!(key.is_fitted());
        let fitted = FittedMoeCache {
            cache_mib: Some(9000),
            experts_on_cpu: true,
            ..FittedMoeCache::default()
        };
        assert!(
            key.gates_generations(Some(&fitted)),
            "a MoE cache fit sizes memory for one context"
        );
        let unfitted = key_of(&LlamaCppConfig {
            fit: Some(false),
            ..LlamaCppConfig::new("/path/to/model.gguf")
        });
        assert!(!unfitted.is_fitted());
        assert!(!unfitted.gates_generations(None));
    }

    /// llama-cpp-moe-cache-fit / Unchanged MoE cache fit does not serialize generations: a
    /// model the fit left unchanged (it fits, has no experts, or the fit failed) is loaded as
    /// configured, so its generations run concurrently unless the layer fit is configured.
    #[cfg(feature = "common")]
    #[test]
    fn unchanged_moe_cache_fit_does_not_serialize_generations() {
        let key = key_of(&with(|c| c.fit = Some(false)));
        assert!(key.moe_cache_fit.is_some());
        assert!(!key.gates_generations(None));
        // The layer fit still gates, whatever the MoE cache fit did.
        let layer = key_of(&base());
        assert!(matches!(layer.offload, Offload::Fit(_)));
        assert!(layer.gates_generations(None));
    }

    /// llama-cpp-moe-cache-fit / MoE cache fit reloads the model
    #[cfg(feature = "common")]
    #[test]
    fn moe_cache_fit_reloads_the_model() {
        let off = LlamaCppConfig::new("/path/to/model.gguf");
        assert_ne!(key_of(&base()), key_of(&off));
        assert_eq!(key_of(&base()), key_of(&base()), "same options reuse it");
    }

    /// llama-cpp-moe-cache-fit / Different MoE cache fit inputs reload the model
    #[cfg(feature = "common")]
    #[test]
    fn different_moe_cache_fit_inputs_reload_the_model() {
        // The layer fit is off, so only the MoE cache fit makes these part of the identity.
        let edits: [fn(&mut LlamaCppConfig); 4] = [
            |c| c.n_ubatch = Some(1024),
            |c| c.moe_cache_mib = Some(4096),
            |c| c.fit_margin_mib = Some(2816),
            |c| c.n_threads = Some(6),
        ];
        let fitted = |edit: fn(&mut LlamaCppConfig), moe: bool| {
            key_of(&with(|c| {
                c.fit = Some(false);
                c.moe_cache_fit = moe.then_some(true);
                edit(c);
            }))
        };
        let same = |_: &mut LlamaCppConfig| {};
        for (i, edit) in edits.into_iter().enumerate() {
            assert_ne!(fitted(same, true), fitted(edit, true), "input #{i}");
        }
        // Without the fit, threads and the margin do not change the loaded model.
        assert_eq!(fitted(same, false), fitted(edits[3], false));
        assert_eq!(fitted(same, false), fitted(edits[2], false));
    }

    // -- 3.5: a build without `common`

    /// llama-cpp-moe-cache-fit / Build without the common feature ignores the option
    #[cfg(not(feature = "common"))]
    #[test]
    fn build_without_the_common_feature_ignores_the_option() {
        let cfg = base();
        assert_eq!(
            moe_cache_fit_skip_reason(&cfg),
            Some("this build has no `common` feature")
        );
        assert!(moe_cache_fit_settings(&cfg).is_none());
        let key = key_of(&with(|c| c.fit = Some(false)));
        assert!(key.moe_cache_fit.is_none(), "loaded as configured");
        assert!(!key.is_fitted());
    }

    // -- 4.1: the options and context params of the fit

    /// llama-cpp-moe-cache-fit / Bundled MTP draft is measured with the target
    #[cfg(feature = "common")]
    #[test]
    fn bundled_mtp_draft_is_measured_with_the_target() {
        let mtp = with(|c| c.speculative = bundled_mtp());
        let key = key_of(&mtp);
        assert!(key.load_mtp);
        let settings = key.moe_cache_fit.as_ref().unwrap();
        let options = moe_cache_fit_options(settings, &[1 << 30], true, key.load_mtp);
        let draft = format!("{:?}", options.draft().expect("the MTP draft is measured"));
        assert!(draft.contains("Mtp"), "{draft}");
        assert!(
            draft.contains("paired: true"),
            "linked to the target: {draft}"
        );
        assert!(
            draft.contains("n_ubatch: 512"),
            "generation's draft ubatch: {draft}"
        );
        // The target context is the MTP one generation creates.
        let n_max = settings.mtp_n_max.expect("n_max of bundled MTP");
        assert_eq!(
            moe_cache_fit_context_params(settings).unwrap().n_rs_seq(),
            n_max
        );

        let plain = key_of(&base());
        assert!(!plain.load_mtp);
        let settings = plain.moe_cache_fit.as_ref().unwrap();
        let options = moe_cache_fit_options(settings, &[1 << 30], true, plain.load_mtp);
        assert!(options.draft().is_none(), "no draft without speculative");
    }

    /// llama-cpp-moe-cache-fit / Configured cache size is kept
    #[cfg(feature = "common")]
    #[test]
    fn configured_cache_size_is_kept() {
        let cfg = with(|c| {
            c.cpu_moe = Some(true);
            c.moe_cache_mib = Some(4096);
        });
        let settings = moe_cache_fit_settings(&cfg).unwrap();
        let cparams = moe_cache_fit_context_params(&settings).unwrap();
        assert_eq!(
            cparams.moe_cache_size(),
            4096 << 20,
            "the fit sees the size as given"
        );
        let fitted = with_fitted(
            cfg,
            None,
            Some(FittedMoeCache {
                cache_mib: Some(9000),
                ..FittedMoeCache::default()
            }),
        );
        assert_eq!(fitted.moe_cache_mib, Some(4096));
        assert_eq!(
            ContextSettings::from_config(&fitted)
                .apply(llama_cpp_2::context::params::LlamaContextParams::default())
                .unwrap()
                .moe_cache_size(),
            4096 << 20
        );
    }

    // -- 4.2: the outcome

    #[cfg(feature = "common")]
    fn choices(changed: bool) -> MoeCacheChoices {
        MoeCacheChoices {
            changed,
            experts_on_cpu: changed,
            moe_cache_size: if changed { 9000 << 20 } else { 0 },
            n_batch: 4096,
            n_ubatch: if changed { 2048 } else { 512 },
            load_mode: if changed {
                llama_cpp_2::model::params::LlamaLoadMode::None
            } else {
                llama_cpp_2::model::params::LlamaLoadMode::Auto
            },
            n_threads: 4,
            n_threads_batch: 4,
        }
    }

    /// llama-cpp-moe-cache-fit / Failed MoE cache fit loads the configured parameters
    #[cfg(feature = "common")]
    #[test]
    fn failed_moe_cache_fit_loads_the_configured_parameters() {
        use llama_cpp_2::model::params::{MoeCacheFitDraft, MoeCacheFitError, MoeCacheFitOptions};
        let _backend = crate::backend::llama_backend().expect("backend");
        let cfg = base();
        let settings = moe_cache_fit_settings(&cfg).unwrap();
        let load = LoadOptions::from_config(&cfg);
        let build = || target_model_params(&ResolvedPlacement::default(), None, false, &load);
        let mut params = Box::pin(build().unwrap());
        let mut cparams = moe_cache_fit_context_params(&settings).unwrap();
        let before = MoeCacheChoices::of(&params, &cparams);
        // A draft model without files is an error from llama-cpp-2.
        let options = MoeCacheFitOptions::default().with_draft(MoeCacheFitDraft::model(&[]));
        let result = params
            .as_mut()
            .fit_moe_cache(&[c"/path/to/model.gguf"], &mut cparams, &options)
            .map(|report| MoeCacheChoices::from(&report));
        assert_eq!(result.clone().err(), Some(MoeCacheFitError::Failed));
        assert!(
            settle_moe_cache_fit(result, &before).is_none(),
            "nothing fitted"
        );
        // The params are the ones the model loads with `moe_cache_fit` unset.
        let unfitted = build().unwrap();
        assert_eq!(MoeCacheChoices::of(&params, &cparams), before);
        assert_eq!(
            params.tensor_buft_override_patterns(),
            unfitted.tensor_buft_override_patterns()
        );
        assert_eq!(params.load_mode(), unfitted.load_mode());
        assert_eq!(params.n_gpu_layers(), unfitted.n_gpu_layers());
    }

    /// llama-cpp-moe-cache-fit / Unchanged MoE cache fit is reported
    #[cfg(feature = "common")]
    #[test]
    fn unchanged_moe_cache_fit_is_reported() {
        let before = choices(false);
        assert!(settle_moe_cache_fit(Ok(choices(false)), &before).is_none());
        let message = MOE_CACHE_FIT_UNCHANGED;
        assert!(message.contains("changed nothing"), "{message}");
        for cause in ["fits", "no experts", "no room for a cache"] {
            assert!(message.contains(cause), "{cause}: {message}");
        }
        // A real fit on a file it cannot read reports that nothing changed.
        let _backend = crate::backend::llama_backend().expect("backend");
        let target = key_of(&with(|c| c.fit = Some(false)))
            .target_params()
            .unwrap();
        assert!(target.fitted_moe.is_none());
        assert!(target.params.tensor_buft_override_patterns().is_empty());
    }

    /// llama-cpp-moe-cache-fit / Choices are logged
    #[cfg(feature = "common")]
    #[test]
    fn choices_are_logged() {
        let summary = moe_cache_fit_summary(&choices(true));
        for part in [
            "experts in RAM",
            "9000 MiB",
            "n_ubatch=2048",
            "load_mode=none",
        ] {
            assert!(summary.contains(part), "{part}: {summary}");
        }
        let fitted = settle_moe_cache_fit(Ok(choices(true)), &choices(false)).unwrap();
        assert_eq!(
            fitted,
            FittedMoeCache {
                cache_mib: Some(9000),
                n_ubatch: Some(2048),
                n_threads: None,
                n_threads_batch: None,
                experts_on_cpu: true,
                load_mode: Some(llama_cpp_2::model::params::LlamaLoadMode::None),
            },
            "only what changed is carried"
        );
    }

    // -- 4.3: where the choices take effect

    fn fitted_cfg(edit: impl FnOnce(&mut LlamaCppConfig)) -> LlamaCppConfig {
        with_fitted(
            with(edit),
            None,
            Some(FittedMoeCache {
                cache_mib: Some(9000),
                n_ubatch: Some(2048),
                n_threads: Some(3),
                n_threads_batch: Some(5),
                experts_on_cpu: true,
                load_mode: None,
            }),
        )
    }

    /// llama-cpp-moe-cache-fit / Fitted cache size reaches the generation context
    #[cfg(feature = "common")]
    #[test]
    fn fitted_cache_size_reaches_the_generation_context() {
        let mut fit = choices(true);
        fit.moe_cache_size = 9_437_184_000;
        let fitted = settle_moe_cache_fit(Ok(fit), &choices(false)).unwrap();
        assert_eq!(fitted.cache_mib, Some(9000), "whole MiB, rounded down");
        let cfg = with_fitted(base(), None, Some(fitted));
        let params = ContextSettings::from_config(&cfg)
            .apply(llama_cpp_2::context::params::LlamaContextParams::default())
            .unwrap();
        assert_eq!(params.moe_cache_size(), 9000 << 20);
    }

    /// llama-cpp-moe-cache-fit / Fitted ubatch reaches the generation context
    #[test]
    fn fitted_ubatch_reaches_the_generation_context() {
        let cfg = fitted_cfg(|c| c.n_ctx = Some(65_536));
        let settings = ContextSettings::from_config(&cfg);
        assert_eq!(settings.n_ubatch(4096, false), 2048);
        // The MTP target context too, and the thread counts of target contexts.
        let mtp = settings
            .mtp_target_params(std::num::NonZeroU32::new(65_536).unwrap(), 3, false)
            .unwrap();
        assert_eq!(mtp.n_ubatch(), 2048);
        assert_eq!(cfg.target_n_threads(), Some(3));
        assert_eq!(cfg.target_n_threads_batch(), Some(5));
        assert_eq!(cfg.n_ubatch, None, "still not configured");
        // A request context sized to a short prompt caps it at its batch size.
        assert_eq!(settings.n_ubatch(1024, false), 1024);
        // Without a fit the default stays.
        assert_eq!(
            ContextSettings::from_config(&base()).n_ubatch(4096, false),
            512
        );
    }

    /// The MTP target context caps a fitted ubatch at the batch it gets, which is raised to hold
    /// the draft tokens: not at the smaller configured batch.
    #[test]
    fn mtp_target_ubatch_is_capped_at_the_raised_batch() {
        let cfg = fitted_cfg(|c| {
            c.n_ctx = Some(65_536);
            c.n_batch = Some(4);
        });
        let mtp = ContextSettings::from_config(&cfg)
            .mtp_target_params(std::num::NonZeroU32::new(65_536).unwrap(), 15, false)
            .unwrap();
        assert_eq!(mtp.n_batch(), 16, "n_max + 1");
        assert_eq!(
            mtp.n_ubatch(),
            16,
            "the fitted 2048 capped at the raised batch"
        );
    }

    /// llama-cpp-moe-cache-fit / Second provider on the same model uses the fitted values
    #[test]
    fn second_provider_on_the_same_model_uses_the_fitted_values() {
        let first = base();
        let second = base();
        let key = key_of(&first);
        assert_eq!(
            key,
            key_of(&second),
            "the second provider finds the cached model"
        );
        let fitted = Some(FittedMoeCache {
            cache_mib: Some(9000),
            n_ubatch: Some(2048),
            ..FittedMoeCache::default()
        });
        // `new_with_cache` builds the second provider's config from the cached values.
        let first = with_fitted(first, None, fitted);
        let second = with_fitted(second, None, fitted);
        let params = |cfg: &LlamaCppConfig| {
            let settings = ContextSettings::from_config(cfg);
            settings
                .apply(
                    llama_cpp_2::context::params::LlamaContextParams::default()
                        .with_n_ubatch(settings.n_ubatch(4096, false)),
                )
                .unwrap()
        };
        assert_eq!(
            params(&first).moe_cache_size(),
            params(&second).moe_cache_size()
        );
        assert_eq!(params(&second).moe_cache_size(), 9000 << 20);
        assert_eq!(params(&first).n_ubatch(), params(&second).n_ubatch());
        assert_eq!(params(&second).n_ubatch(), 2048);
        assert_eq!(
            crate::slot::ContextKey::from_config(&first),
            crate::slot::ContextKey::from_config(&second),
            "both providers share the kept context"
        );
    }

    /// llama-cpp-moe-cache-fit / Draft context has no fitted cache
    #[test]
    fn draft_context_has_no_fitted_cache() {
        let cfg = fitted_cfg(|c| c.speculative = bundled_mtp());
        let settings = ContextSettings::from_config(&cfg);
        let draft = settings.draft_params(
            SpeculativeType::Mtp,
            std::num::NonZeroU32::new(8192),
            4096,
            3,
        );
        assert_eq!(draft.moe_cache_size(), 0);
        assert_eq!(draft.n_ubatch(), 512, "not the fitted ubatch");
        assert_eq!(
            cfg.n_threads, None,
            "the draft keeps the configured threads"
        );
        assert_eq!(cfg.target_n_threads(), Some(3));
    }

    /// llama-cpp-moe-cache-fit / Image request keeps its ubatch rule
    #[test]
    fn image_request_keeps_its_ubatch_rule() {
        let settings = ContextSettings::from_config(&fitted_cfg(|_| {}));
        assert_eq!(settings.n_batch(65_536), 4096);
        assert_eq!(settings.n_ubatch(4096, true), 4096);
        assert_eq!(settings.n_ubatch(4096, false), 2048);
    }

    /// llama-cpp-moe-cache-fit / CPU share is not chosen
    #[test]
    fn cpu_share_is_not_chosen() {
        let cfg = fitted_cfg(|_| {});
        assert_eq!(cfg.moe_cache_cpu_share, None);
        let default = llama_cpp_2::context::params::LlamaContextParams::default();
        let params = ContextSettings::from_config(&cfg)
            .apply(llama_cpp_2::context::params::LlamaContextParams::default())
            .unwrap();
        assert_eq!(params.moe_cache_cpu_share(), default.moe_cache_cpu_share());
        // A configured share stays as configured.
        let cfg = fitted_cfg(|c| c.moe_cache_cpu_share = Some(0.25));
        assert_eq!(cfg.moe_cache_cpu_share, Some(0.25));
    }

    // -- 4.4: a layer fit that fails after the MoE cache fit

    #[cfg(feature = "common")]
    #[test]
    fn layer_fit_failure_keeps_the_moe_cache_choices() {
        use crate::config::FFN_EXPS_REGEX;
        use llama_cpp_2::model::params::{FitError, LlamaLoadMode};
        let cfg = base();
        let settings = fit_settings(&cfg, &ResolvedPlacement::default()).unwrap();
        let load = LoadOptions::from_config(&cfg);
        let fitted_moe = Some(FittedMoeCache {
            cache_mib: Some(9000),
            experts_on_cpu: true,
            load_mode: Some(LlamaLoadMode::None),
            ..FittedMoeCache::default()
        });
        let build = || target_model_params(&ResolvedPlacement::default(), None, false, &load);
        let rebuild = || Ok(with_moe_choices(build()?, fitted_moe));
        let target = settle_fit(
            Err(FitError::Failure),
            rebuild().unwrap(),
            &rebuild,
            &settings,
            &load,
            fitted_moe,
            Path::new("/path/to/model.gguf"),
            &[],
        )
        .unwrap();
        assert!(target.fit_failed);
        assert_eq!(
            target.fitted_moe, fitted_moe,
            "the cache still reaches generation"
        );
        assert_eq!(
            target.params.tensor_buft_override_patterns(),
            vec![FFN_EXPS_REGEX.to_owned()],
            "the model loads with the experts in RAM"
        );
        assert_eq!(target.params.load_mode(), LlamaLoadMode::None);
        assert!(fit_failure_warning(4096, true).contains("moe_cache_fit"));
        let error =
            fit_failed_load_error(LLMError::ProviderError("null result".into()), true).to_string();
        assert!(error.contains("moe_cache_fit = true"), "{error}");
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
                probabilistic: None,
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
}
