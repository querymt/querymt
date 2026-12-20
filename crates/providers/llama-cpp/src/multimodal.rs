//! Multimodal support for llama.cpp provider.
//!
//! This module provides utilities for handling vision and audio models via llama.cpp's
//! MTMD (multimodal) API. It supports:
//! - Explicit mmproj loading via `mmproj_path` config
//! - Auto-discovery of mmproj files from Hugging Face repos
//! - Auto-detection of built-in vision models via rope type heuristic
//! - Image extraction and conversion from ChatMessages
//! - Bitmap management for MTMD API

use crate::config::LlamaCppConfig;
use crate::context::ContextSettings;
use llama_cpp_2::model::{LlamaModel, RopeType};
use llama_cpp_2::mtmd::{
    MtmdBitmap, MtmdContext, MtmdContextParams, MtmdInputChunkType, MtmdInputText,
    mtmd_default_marker,
};
use querymt::chat::{ChatInputPart, ChatMessage, MediaKind, MediaSource, ToolResultPart};
use querymt::error::LLMError;
use querymt_provider_common::{
    HfFileRef, ModelRef, ModelRefError, download_hf_file_sync, parse_model_ref, terminal_progress,
};
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// Optional multimodal inputs for one generation call: the context plus the
/// bitmaps that its media markers refer to.
#[derive(Clone, Copy, Default)]
pub(crate) struct MediaInputs<'a> {
    pub(crate) ctx: Option<&'a MultimodalContext>,
    pub(crate) bitmaps: &'a [MtmdBitmap],
}

/// Wrapper around MtmdContext with provider-specific utilities.
pub(crate) struct MultimodalContext {
    ctx: Mutex<MtmdContext>,
    pub(crate) marker: String,
}

impl MultimodalContext {
    pub(crate) fn lock(&self) -> Result<MutexGuard<'_, MtmdContext>, LLMError> {
        self.ctx
            .lock()
            .map_err(|_| LLMError::ProviderError("multimodal context lock poisoned".into()))
    }

    /// Initialize multimodal context from config.
    ///
    /// Resolution strategy (first match wins):
    /// 1. Explicit `mmproj_path` in config
    /// 2. Auto-discover mmproj from the Hugging Face repo the model was loaded from
    /// 3. Rope-type heuristic (Vision/MRope) — logs a warning, still requires mmproj
    /// 4. No multimodal support
    pub fn new(
        model: &LlamaModel,
        cfg: &LlamaCppConfig,
        model_hf_repo: Option<&str>,
    ) -> Result<Option<Self>, LLMError> {
        if cfg.text_only.unwrap_or(false) {
            log::info!("text_only mode: skipping multimodal projection loading");
            return Ok(None);
        }

        let marker = cfg
            .media_marker
            .clone()
            .unwrap_or_else(|| mtmd_default_marker().to_string());

        if let Some(ctx) = Self::load_projection(model, cfg, model_hf_repo)? {
            Ok(Some(Self {
                ctx: Mutex::new(ctx),
                marker,
            }))
        } else {
            Ok(None)
        }
    }

    /// Check if model likely has built-in vision support via rope type heuristic.
    ///
    /// Models with Vision or MRope rope types often have multimodal projectors
    /// (e.g., Llama 3.2 Vision, Qwen2-VL). This is an informational heuristic —
    /// even these models require a separate mmproj file for the MTMD API.
    fn detect_builtin_vision(model: &LlamaModel) -> bool {
        matches!(
            model.rope_type(),
            Some(RopeType::Vision) | Some(RopeType::MRope)
        )
    }

    /// Load MTMD projection, trying each strategy in priority order.
    fn load_projection(
        model: &LlamaModel,
        cfg: &LlamaCppConfig,
        model_hf_repo: Option<&str>,
    ) -> Result<Option<MtmdContext>, LLMError> {
        let revision = cfg.revision.as_deref();
        // 1. Explicit mmproj_path takes precedence
        if let Some(ref path_str) = cfg.mmproj_path {
            let path = Self::resolve_mmproj_path(path_str, revision)?;
            let ctx = Self::init_mtmd_from_path(&path, model, cfg)?;
            log::info!(
                "Multimodal projection loaded: vision={}, audio={}",
                ctx.support_vision(),
                ctx.support_audio()
            );
            return Ok(Some(ctx));
        }

        // 2. Auto-discover mmproj from the HF repo the model came from, at its revision
        if let Some(repo) = model_hf_repo {
            match querymt_provider_common::discover_mmproj_in_hf_repo(repo, revision) {
                Ok(Some(mmproj_filename)) => {
                    log::info!(
                        "Auto-discovered multimodal projection in {}: {}",
                        repo,
                        mmproj_filename
                    );
                    log::info!("Downloading {} from {}...", mmproj_filename, repo);
                    let file = HfFileRef::new(repo, &mmproj_filename).or_revision(revision);
                    match download_hf_file_sync(&file, terminal_progress(&mmproj_filename))
                        .map_err(Self::map_model_ref_error)
                    {
                        Ok(path) => {
                            let ctx = Self::init_mtmd_from_path(&path, model, cfg)?;
                            log::info!(
                                "Multimodal projection loaded: vision={}, audio={}",
                                ctx.support_vision(),
                                ctx.support_audio()
                            );
                            return Ok(Some(ctx));
                        }
                        Err(e) => {
                            // Non-fatal: log and fall through to other strategies
                            log::warn!(
                                "Failed to download auto-discovered mmproj '{}' from {}: {}. \
                                 Set mmproj_path explicitly to enable vision.",
                                mmproj_filename,
                                repo,
                                e
                            );
                        }
                    }
                }
                Ok(None) => {
                    log::debug!("No mmproj files found in HF repo {}", repo);
                }
                Err(e) => {
                    // Non-fatal: offline, auth issues, etc.
                    log::debug!("Could not query HF repo {} for mmproj files: {}", repo, e);
                }
            }
        }

        // 3. Rope-type heuristic — model architecture suggests vision capability
        if Self::detect_builtin_vision(model) {
            log::warn!(
                "Model rope type ({:?}) suggests vision capability but no mmproj file was found. \
                 Set mmproj_path in config to enable multimodal support.",
                model.rope_type()
            );
            return Ok(None);
        }

        // 4. No multimodal support detected
        log::debug!(
            "No multimodal support detected for this model (rope_type={:?})",
            model.rope_type()
        );
        Ok(None)
    }

    /// Build MtmdContextParams from config and initialize an MtmdContext from a local path.
    fn init_mtmd_from_path(
        path: &Path,
        model: &LlamaModel,
        cfg: &LlamaCppConfig,
    ) -> Result<MtmdContext, LLMError> {
        let media_marker_cstr =
            CString::new(cfg.media_marker.as_deref().unwrap_or(mtmd_default_marker()))
                .map_err(|e| LLMError::InvalidRequest(format!("Invalid media marker: {}", e)))?;

        let use_gpu = cfg
            .mmproj_use_gpu
            // When n_gpu_layers is None the model backend defaults to full GPU offload
            // (e.g. Metal on Apple Silicon), so the mmproj should follow suit.
            .unwrap_or_else(|| cfg.n_gpu_layers.is_none_or(|n| n > 0));

        let mut params = MtmdContextParams {
            use_gpu,
            print_timings: false,
            n_threads: cfg
                .mmproj_threads
                .or(cfg.n_threads)
                .unwrap_or_else(cpu_num_math),
            media_marker: media_marker_cstr,
            image_min_tokens: -1,
            image_max_tokens: -1,
        };

        log::info!(
            "Loading multimodal projection from: {} (use_gpu={}, n_threads={})",
            path.display(),
            use_gpu,
            params.n_threads
        );
        let load = |params: &MtmdContextParams| {
            MtmdContext::init_from_file(&path.to_string_lossy(), model, params)
                .map_err(|e| LLMError::ProviderError(format!("Failed to load mmproj: {}", e)))
        };
        let ctx = load(&params)?;

        // llama-server: the image must fit in one ubatch if the projector needs
        // non-causal attention on it, so its image token budget is capped at n_ubatch.
        if !ctx.decode_use_non_causal() || !ctx.support_vision() {
            return Ok(ctx);
        }
        let settings = ContextSettings::from_config(cfg);
        // A media request's ubatch (`ContextSettings::n_ubatch`); without a configured
        // `n_ctx` its batch is at most the default cap, and at least the prompt that holds
        // the image.
        let n_ubatch = settings.n_ubatch(settings.n_batch(cfg.n_ctx.unwrap_or(u32::MAX)), true);
        let marker = params.media_marker.to_string_lossy().into_owned();
        let Some(cap) = image_token_cap(largest_image_tokens(&ctx, &marker), n_ubatch) else {
            return Ok(ctx);
        };
        log::warn!(
            "cap image_max_tokens to {cap} (n_ubatch = {n_ubatch}) because the model needs \
             non-causal attention on images; increase n_ubatch to increase the vision token budget"
        );
        params.image_max_tokens = cap;
        params.image_min_tokens = params.image_min_tokens.min(cap);
        drop(ctx);
        load(&params)
    }

    /// Resolve an explicit mmproj_path value (local path or hf: ref, fetched at `revision`) to a
    /// local PathBuf.
    fn resolve_mmproj_path(raw: &str, revision: Option<&str>) -> Result<PathBuf, LLMError> {
        let model_ref = parse_model_ref(raw).map_err(Self::map_model_ref_error)?;
        match model_ref {
            ModelRef::LocalPath(path) => {
                if !path.exists() {
                    return Err(LLMError::InvalidRequest(format!(
                        "Multimodal projection file does not exist: {}",
                        path.display()
                    )));
                }
                Ok(path)
            }
            ModelRef::Hf(hf_ref) => {
                let file = hf_ref.conventional_file_ref().or_revision(revision);
                download_hf_file_sync(&file, terminal_progress(&file.file))
                    .map_err(Self::map_model_ref_error)
            }
            ModelRef::HfRepo(repo) => Err(LLMError::InvalidRequest(format!(
                "mmproj_path must include a file selector for Hugging Face repos: {}:<filename.gguf>",
                repo
            ))),
        }
    }

    fn map_model_ref_error(err: ModelRefError) -> LLMError {
        match err {
            ModelRefError::Invalid(msg) => LLMError::InvalidRequest(msg),
            ModelRefError::Download(msg) => LLMError::ProviderError(msg),
        }
    }

    /// Get the media marker string for this context.
    pub fn marker(&self) -> &str {
        &self.marker
    }
}

/// Represents an image or audio attachment extracted from messages.
pub(crate) struct MediaAttachment {
    pub data: Vec<u8>,
    pub mime: String,
    pub is_audio: bool,
}

impl MediaAttachment {
    /// Validate that the image data matches the claimed MIME type.
    fn validate_mime(&self) -> Result<(), LLMError> {
        let is_valid = match self.mime.as_str() {
            "image/jpeg" => infer::image::is_jpeg(&self.data),
            "image/png" => infer::image::is_png(&self.data),
            "image/gif" => infer::image::is_gif(&self.data),
            "image/webp" => infer::image::is_webp(&self.data),
            // For unknown/other MIME types, skip strict validation.
            _ => return Ok(()),
        };

        if is_valid {
            Ok(())
        } else {
            let actual = infer::get(&self.data)
                .map(|t| t.mime_type().to_string())
                .unwrap_or_else(|| "unknown".to_string());

            Err(LLMError::ProviderError(format!(
                "Image data does not match MIME type {}. Detected: {}",
                self.mime, actual
            )))
        }
    }

    /// Create a bitmap from this attachment.
    pub fn to_bitmap(&self, ctx: &MtmdContext) -> Result<MtmdBitmap, LLMError> {
        if self.is_audio {
            return self.audio_bitmap(ctx);
        }

        // Validate MIME type matches actual image data
        self.validate_mime()?;

        // llama.cpp decodes webp only through ffmpeg, which this build lacks (its still
        // image decoder, Wuffs, is built without webp), so decode it here and pass the
        // pixels. The check is on the bytes, not the claimed MIME type.
        if infer::image::is_webp(&self.data) {
            let (width, height, rgb) = decode_webp_rgb(&self.data)?;
            return MtmdBitmap::from_image_data(width, height, &rgb).map_err(|e| {
                LLMError::ProviderError(format!("Failed to create image bitmap: {}", e))
            });
        }

        // Create bitmap from image buffer
        MtmdBitmap::from_buffer(ctx, &self.data, false)
            .map_err(|e| LLMError::ProviderError(format!("Failed to create image bitmap: {}", e)))
    }

    /// An audio bitmap: llama.cpp's mtmd helper decodes the wav, mp3 or flac file and
    /// resamples it to the projector's rate, as for `llama-server` and `mtmd-cli`.
    fn audio_bitmap(&self, ctx: &MtmdContext) -> Result<MtmdBitmap, LLMError> {
        if !ctx.support_audio() {
            return Err(LLMError::InvalidRequest(
                "Audio provided but the model's multimodal projector does not support audio \
                 input."
                    .into(),
            ));
        }
        if querymt_provider_common::audio_file_mime(&self.data).is_none() {
            let actual = infer::get(&self.data).map_or("unknown", |t| t.mime_type());
            return Err(LLMError::InvalidRequest(format!(
                "Unsupported audio data ({}, detected: {actual}); wav, mp3 and flac are supported",
                self.mime
            )));
        }
        MtmdBitmap::from_buffer(ctx, &self.data, false)
            .map_err(|e| LLMError::ProviderError(format!("Failed to create audio bitmap: {e}")))
    }
}

/// Decodes a webp image to packed RGB8, as `(width, height, pixels)`.
///
/// Transparency is dropped, as it is for the png/gif images llama.cpp decodes itself. For an
/// animated webp this is the first frame.
fn decode_webp_rgb(data: &[u8]) -> Result<(u32, u32, Vec<u8>), LLMError> {
    let image = image::load_from_memory_with_format(data, image::ImageFormat::WebP)
        .map_err(|e| LLMError::ProviderError(format!("Failed to decode webp image: {e}")))?;
    let rgb = image.into_rgb8();
    Ok((rgb.width(), rgb.height(), rgb.into_raw()))
}

/// The number of CPUs that are useful for math, the thread count llama.cpp's tools give the
/// projector when none is set (`common_cpu_get_num_math`, used by llama-server and mtmd-cli).
///
/// On Linux that is the number of physical cores: the distinct
/// `/sys/devices/system/cpu/cpuN/topology/thread_siblings` sets
/// (`common_cpu_get_num_physical_cores`), and on a hybrid Intel CPU only the performance
/// cores, see [`linux_num_math`]. Elsewhere, or when sysfs cannot be read, it is
/// llama.cpp's fallback: all logical CPUs up to 4, else half of them.
fn cpu_num_math() -> i32 {
    #[cfg(target_os = "linux")]
    if let Some(cores) = linux_num_math(Path::new("/sys/devices")) {
        return cores;
    }
    let logical = std::thread::available_parallelism().map_or(0, usize::from);
    fallback_num_math(logical)
}

/// llama.cpp's fallback when it cannot count physical cores.
fn fallback_num_math(logical: usize) -> i32 {
    match i32::try_from(logical).unwrap_or(i32::MAX) {
        0 => 4,
        n @ 1..=4 => n,
        n => n / 2,
    }
}

/// Math CPUs from sysfs under `devices` (`/sys/devices`). `None` when there are none.
///
/// A hybrid Intel CPU lists its performance and efficiency cores in `cpu_core/cpus` and
/// `cpu_atom/cpus`. llama.cpp (x86-64 Linux, CPUID hybrid flag) pins itself to each CPU and
/// counts the non-Atom cores, one per hyperthread pair: efficiency cores harm lockstep
/// threading. Here that is the physical cores among the `cpu_core` CPUs. Every other CPU
/// counts all physical cores (`common_cpu_get_num_physical_cores`).
#[cfg(any(target_os = "linux", test))]
fn linux_num_math(devices: &Path) -> Option<i32> {
    let cpu_dir = devices.join("system/cpu");
    let read = |path: PathBuf| std::fs::read_to_string(path).ok();
    let performance = read(devices.join("cpu_core/cpus"))
        .filter(|_| devices.join("cpu_atom/cpus").exists())
        .and_then(|list| parse_cpu_list(&list));
    let cpus: Box<dyn Iterator<Item = usize>> = match performance {
        Some(cpus) => Box::new(cpus.into_iter()),
        // cpu0, cpu1, ... up to the first CPU without a topology, as llama.cpp reads them.
        None => Box::new(0..),
    };
    let mut siblings = std::collections::HashSet::new();
    for cpu in cpus {
        let Some(mask) = read(cpu_dir.join(format!("cpu{cpu}/topology/thread_siblings"))) else {
            break;
        };
        siblings.insert(mask.lines().next().unwrap_or_default().to_string());
    }
    i32::try_from(siblings.len()).ok().filter(|&n| n > 0)
}

/// A sysfs CPU list (`0-7,16,18-19`). `None` when it is malformed or empty.
#[cfg(any(target_os = "linux", test))]
fn parse_cpu_list(list: &str) -> Option<Vec<usize>> {
    let mut cpus = Vec::new();
    for range in list.trim().split(',').filter(|range| !range.is_empty()) {
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        let (first, last) = (first.parse::<usize>().ok()?, last.parse::<usize>().ok()?);
        cpus.extend(first..=last);
    }
    (!cpus.is_empty()).then_some(cpus)
}

/// The image token budget a projector that needs non-causal attention gets: `n_ubatch`, when
/// its largest image (`largest`) has more tokens, as llama-server caps it
/// (`server-context.cpp`, "cap image_max_tokens"). `None` keeps the model's own budget.
fn image_token_cap(largest: Option<usize>, n_ubatch: u32) -> Option<i32> {
    let n_max = i32::try_from(n_ubatch).ok()?;
    (largest? > n_ubatch as usize).then_some(n_max)
}

/// Side of the blank image whose tokens measure a context's image token budget: larger than
/// the pixel limit of any projector, so it is downscaled to the most tokens an image gets.
const PROBE_IMAGE_SIDE: u32 = 4096;

/// The most tokens one image chunk gets with `ctx`'s image token budget, measured by
/// tokenizing a large blank image. llama-server reads the budget from
/// `mtmd_get_memory_usage`, a C++-only API that llama-cpp-2 does not expose.
fn largest_image_tokens(ctx: &MtmdContext, marker: &str) -> Option<usize> {
    let side = PROBE_IMAGE_SIDE;
    let pixels = vec![0u8; (side * side * 3) as usize];
    let bitmap = MtmdBitmap::from_image_data(side, side, &pixels).ok()?;
    let text = MtmdInputText {
        text: marker.to_string(),
        add_special: false,
        parse_special: true,
    };
    let chunks = ctx.tokenize(text, &[&bitmap]).ok()?;
    (0..chunks.len())
        .filter_map(|i| chunks.get(i))
        .filter(|chunk| chunk.chunk_type() == MtmdInputChunkType::Image)
        .map(|chunk| chunk.n_tokens())
        .max()
}

/// Extract media attachments from messages.
/// Returns Vec of attachments in the order they appear in messages.
pub(crate) fn extract_media(messages: &[ChatMessage]) -> Vec<MediaAttachment> {
    let mut attachments = Vec::new();

    for msg in messages {
        for part in msg.portable_input_parts() {
            match part {
                ChatInputPart::Attachment(media) => match (&media.kind, media.source()) {
                    (
                        kind @ (MediaKind::Image | MediaKind::Audio),
                        MediaSource::Inline { data },
                    ) => {
                        attachments.push(MediaAttachment {
                            data: data.clone(),
                            mime: media
                                .media_type()
                                .map(ToString::to_string)
                                .unwrap_or_default(),
                            is_audio: *kind == MediaKind::Audio,
                        });
                    }
                    (_, MediaSource::DataUrl { .. } | MediaSource::Url { .. }) => {
                        // Future: fetch from URL
                        log::warn!("Referenced media not yet supported, skipping");
                    }
                    _ => {}
                },
                ChatInputPart::ToolResult(result) => {
                    // Also extract images nested in tool results.
                    for inner in &result.parts {
                        if let ToolResultPart::Attachment(media) = inner
                            && media.kind == MediaKind::Image
                            && let MediaSource::Inline { data } = media.source()
                        {
                            attachments.push(MediaAttachment {
                                data: data.clone(),
                                mime: media
                                    .media_type()
                                    .map(ToString::to_string)
                                    .unwrap_or_default(),
                                is_audio: false,
                            });
                        }
                    }
                }
                ChatInputPart::Text { .. } | ChatInputPart::ToolChange(_) => {}
            }
        }
    }

    attachments
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt::chat::{
        ChatInputPart, MediaKind, MediaPart, MediaSource, MediaType, ToolResult, ToolResultPart,
    };

    /// Build a canonical inline attachment input part.
    fn attach(kind: MediaKind, mime: &str, data: Vec<u8>) -> ChatInputPart {
        ChatInputPart::attachment(
            MediaPart::new(
                kind,
                Some(mime.parse::<MediaType>().unwrap()),
                MediaSource::Inline { data },
            )
            .expect("valid inline attachment"),
        )
    }

    fn user_msg(parts: Vec<ChatInputPart>) -> ChatMessage {
        let mut builder = ChatMessage::user();
        for part in parts {
            builder = builder.part(part);
        }
        builder.build()
    }

    /// Build a tool-result input part wrapping the given result parts.
    fn tool_result_msg(
        call_id: &str,
        name: Option<&str>,
        parts: Vec<ToolResultPart>,
    ) -> ChatInputPart {
        let mut result = ToolResult::new(call_id.to_string());
        result.name = name.map(str::to_string);
        result.parts = parts;
        ChatInputPart::tool_result(result)
    }

    /// Build an inline image result part.
    fn image_result_part(mime: &str, data: Vec<u8>) -> ToolResultPart {
        ToolResultPart::Attachment(Box::new(
            MediaPart::new(
                MediaKind::Image,
                Some(mime.parse::<MediaType>().unwrap()),
                MediaSource::Inline { data },
            )
            .expect("valid inline attachment"),
        ))
    }

    /// Math CPUs of a fake `/sys/devices` with one `thread_siblings` mask per CPU and,
    /// for a hybrid CPU, the `cpu_core` and `cpu_atom` lists.
    fn num_math_of(name: &str, masks: &[&str], hybrid: Option<(&str, &str)>) -> Option<i32> {
        let dir = std::env::temp_dir().join(format!("qmt-cpu-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (cpu, mask) in masks.iter().enumerate() {
            let topology = dir.join(format!("system/cpu/cpu{cpu}/topology"));
            std::fs::create_dir_all(&topology).unwrap();
            std::fs::write(topology.join("thread_siblings"), format!("{mask}\n")).unwrap();
        }
        if let Some((core, atom)) = hybrid {
            for (pmu, list) in [("cpu_core", core), ("cpu_atom", atom)] {
                std::fs::create_dir_all(dir.join(pmu)).unwrap();
                std::fs::write(dir.join(pmu).join("cpus"), format!("{list}\n")).unwrap();
            }
        }
        let cores = linux_num_math(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        cores
    }

    fn physical_cores_of(name: &str, masks: &[&str]) -> Option<i32> {
        num_math_of(name, masks, None)
    }

    /// An Alder Lake i9-12900K: 8 performance cores with 2 threads (cpu0-15, siblings
    /// adjacent) and 8 efficiency cores (cpu16-23). llama.cpp counts 8.
    #[test]
    fn hybrid_intel_counts_only_performance_cores() {
        let mut masks: Vec<String> = (0..16)
            .map(|cpu| format!("{:06x}", 3u32 << (cpu & !1)))
            .collect();
        masks.extend((16..24).map(|cpu| format!("{:06x}", 1u32 << cpu)));
        let masks: Vec<&str> = masks.iter().map(String::as_str).collect();
        assert_eq!(
            num_math_of("hybrid", &masks, Some(("0-15", "16-23"))),
            Some(8)
        );
        assert_eq!(
            physical_cores_of("hybrid-all", &masks),
            Some(16),
            "all physical cores"
        );
        // Without an efficiency-core list the CPU is not hybrid.
        let dir = std::env::temp_dir().join(format!("qmt-cpu-core-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("cpu_core")).unwrap();
        std::fs::write(dir.join("cpu_core/cpus"), "0-1\n").unwrap();
        for cpu in 0..4 {
            let topology = dir.join(format!("system/cpu/cpu{cpu}/topology"));
            std::fs::create_dir_all(&topology).unwrap();
            std::fs::write(
                topology.join("thread_siblings"),
                format!("{:x}\n", 1 << cpu),
            )
            .unwrap();
        }
        assert_eq!(linux_num_math(&dir), Some(4));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cpu_lists_parse_like_sysfs() {
        assert_eq!(parse_cpu_list("0-3\n"), Some(vec![0, 1, 2, 3]));
        assert_eq!(parse_cpu_list("0-1,4,6-7"), Some(vec![0, 1, 4, 6, 7]));
        assert_eq!(parse_cpu_list("\n"), None);
        assert_eq!(parse_cpu_list("0-x"), None);
    }

    #[test]
    fn physical_cores_count_distinct_sibling_sets() {
        // 12 cores without SMT (Jetson AGX Orin).
        let masks: Vec<String> = (0..12).map(|cpu| format!("{:03x}", 1u32 << cpu)).collect();
        let masks: Vec<&str> = masks.iter().map(String::as_str).collect();
        assert_eq!(physical_cores_of("no-smt", &masks), Some(12));
        // 4 cores with 2 threads each: cpuN and cpuN+4 are siblings.
        let smt = ["11", "22", "44", "88", "11", "22", "44", "88"];
        assert_eq!(physical_cores_of("smt", &smt), Some(4));
        assert_eq!(physical_cores_of("none", &[]), None);
    }

    #[test]
    fn fallback_thread_count_follows_llama_cpp() {
        assert_eq!(fallback_num_math(0), 4);
        assert_eq!(fallback_num_math(3), 3);
        assert_eq!(fallback_num_math(4), 4);
        assert_eq!(fallback_num_math(12), 6);
        assert!(cpu_num_math() >= 1);
    }

    #[test]
    fn image_budget_is_capped_only_above_the_ubatch() {
        assert_eq!(image_token_cap(Some(1600), 512), Some(512));
        assert_eq!(image_token_cap(Some(513), 512), Some(512));
        assert_eq!(image_token_cap(Some(512), 512), None, "fits exactly");
        assert_eq!(image_token_cap(Some(280), 2048), None, "never raised");
        assert_eq!(image_token_cap(None, 512), None, "probe failed");
        assert_eq!(image_token_cap(Some(usize::MAX), u32::MAX), None);
    }

    fn wav_header() -> Vec<u8> {
        let mut data = b"RIFF\x24\0\0\0WAVEfmt ".to_vec();
        data.resize(44, 0);
        data
    }

    #[test]
    fn extract_media_includes_inline_audio_in_order() {
        let messages = vec![user_msg(vec![
            ChatInputPart::text("Transcribe, then describe."),
            attach(MediaKind::Audio, "audio/wav", wav_header()),
            attach(MediaKind::Image, "image/png", vec![0x89, 0x50, 0x4E, 0x47]),
        ])];
        let media = extract_media(&messages);
        let kinds: Vec<(bool, &str)> = media
            .iter()
            .map(|m| (m.is_audio, m.mime.as_str()))
            .collect();
        assert_eq!(kinds, [(true, "audio/wav"), (false, "image/png")]);

        // Every collected part has its marker.
        let cfg = LlamaCppConfig {
            model: "test.gguf".to_string(),
            ..Default::default()
        };
        let (_, markers) =
            crate::messages::messages_to_json(&cfg, &messages, Some("<__media__>")).unwrap();
        assert_eq!(markers, media.len());
    }

    #[test]
    fn extract_media_skips_audio_in_tool_results() {
        let messages = vec![user_msg(vec![tool_result_msg(
            "call_1",
            Some("record"),
            vec![ToolResultPart::Attachment(Box::new(
                MediaPart::new(
                    MediaKind::Audio,
                    Some("audio/wav".parse::<MediaType>().unwrap()),
                    MediaSource::Inline { data: wav_header() },
                )
                .unwrap(),
            ))],
        )])];
        assert!(extract_media(&messages).is_empty());
        let cfg = LlamaCppConfig {
            model: "test.gguf".to_string(),
            ..Default::default()
        };
        let (_, markers) =
            crate::messages::messages_to_json(&cfg, &messages, Some("<__media__>")).unwrap();
        assert_eq!(markers, 0);
    }

    /// For each media marker of the prompt `messages` render to, in order, the label of the
    /// media it stands for: the last `<<label>>` text before it in the prompt (`start`
    /// before any label).
    fn marker_owners(messages: &[ChatMessage]) -> Vec<String> {
        const MARKER: &str = "<__media__>";
        let cfg = LlamaCppConfig {
            model: "test.gguf".to_string(),
            ..Default::default()
        };
        let (json, count) =
            crate::messages::messages_to_json(&cfg, messages, Some(MARKER)).unwrap();
        let json: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
        let prompt: String = json
            .iter()
            .filter_map(|message| message["content"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let mut owners = Vec::new();
        let mut label = "start".to_string();
        let mut rest = prompt.as_str();
        loop {
            let next_label = rest.find("<<");
            let next_marker = rest.find(MARKER);
            match (next_label, next_marker) {
                (Some(l), Some(m)) if l < m => {
                    let end = rest[l..].find(">>").unwrap() + l;
                    label = rest[l + 2..end].to_string();
                    rest = &rest[end + 2..];
                }
                (_, Some(m)) => {
                    owners.push(label.clone());
                    rest = &rest[m + MARKER.len()..];
                }
                (Some(l), None) => {
                    let end = rest[l..].find(">>").unwrap() + l;
                    label = rest[l + 2..end].to_string();
                    rest = &rest[end + 2..];
                }
                (None, None) => break,
            }
        }
        assert_eq!(owners.len(), count, "every marker is counted");
        owners
    }

    fn labelled_result(call: &str, label: &str, data: Vec<u8>) -> ChatInputPart {
        tool_result_msg(
            call,
            Some("screenshot"),
            vec![
                ToolResultPart::Text {
                    text: format!("<<{label}>>"),
                },
                image_result_part("image/png", data),
            ],
        )
    }

    /// The n-th marker of the prompt stands for the n-th bitmap of extract_media(): a
    /// message's own media before a tool result in it come before the result's images.
    #[test]
    fn media_markers_follow_the_bitmap_order() {
        let png = |byte: u8| vec![0x89, b'P', b'N', b'G', byte];
        let mut audio = wav_header();
        audio.push(0xA1);
        let label_of = |media: &[MediaAttachment], table: &[(&[u8], &str)]| -> Vec<String> {
            media
                .iter()
                .map(|m| {
                    let (_, label) = table.iter().find(|(data, _)| *data == m.data).unwrap();
                    label.to_string()
                })
                .collect()
        };

        // Audio, then a tool result with an image (the reviewed case).
        let messages = vec![user_msg(vec![
            attach(MediaKind::Audio, "audio/wav", audio.clone()),
            labelled_result("call_1", "I", png(1)),
        ])];
        let bitmaps = label_of(
            &extract_media(&messages),
            &[(&audio, "start"), (&png(1), "I")],
        );
        assert_eq!(bitmaps, ["start", "I"]);
        assert_eq!(marker_owners(&messages), bitmaps);

        // Text, media and tool results mixed, in one message and across messages.
        let messages = vec![
            user_msg(vec![
                ChatInputPart::text("<<X>> look at this"),
                attach(MediaKind::Image, "image/png", png(2)),
                labelled_result("call_2", "J", png(3)),
                ChatInputPart::text("<<B>> and listen"),
                attach(MediaKind::Audio, "audio/wav", audio.clone()),
                labelled_result("call_3", "K", png(4)),
            ]),
            user_msg(vec![
                ChatInputPart::text("<<Y>>"),
                attach(MediaKind::Image, "image/png", png(5)),
            ]),
        ];
        let table: [(&[u8], &str); 5] = [
            (&png(2), "X"),
            (&png(3), "J"),
            (&audio, "B"),
            (&png(4), "K"),
            (&png(5), "Y"),
        ];
        let bitmaps = label_of(&extract_media(&messages), &table);
        assert_eq!(bitmaps, ["X", "J", "B", "K", "Y"]);
        assert_eq!(marker_owners(&messages), bitmaps);
    }

    /// The provider accepts as audio what qmt detects as audio: the shared rules of
    /// `audio_file_mime`, so text that starts like an mp3 is refused, not decoded.
    #[test]
    fn audio_files_are_recognized_by_the_shared_rules() {
        let is_audio = |data: &[u8]| querymt_provider_common::audio_file_mime(data).is_some();
        assert!(is_audio(&wav_header()));
        assert!(is_audio(b"fLaC\0\0\0\x22\x10\0\x10\0"));
        assert!(is_audio(b"ID3\x04\0\0\0\0\x04\x57\0\0"));
        assert!(is_audio(&[0xFF, 0xFB, 0x90, 0x64, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!is_audio(b"RIFF\x24\0\0\0WEBPVP8 "));
        assert!(!is_audio(b"OggS\0\x02\0\0\0\0\0\0"));
        assert!(!is_audio(b"RIFF"), "too short");
        assert!(!is_audio(b"ID3 tag notes: artist"));
        assert!(!is_audio(&[
            0xFF, 0xFE, b'h', 0, b'i', 0, b'!', 0, b'\n', 0, 0, 0
        ]));
    }

    #[test]
    fn extract_media_no_images() {
        let messages = vec![user_msg(vec![ChatInputPart::text("Hello")])];
        let media = extract_media(&messages);
        assert_eq!(media.len(), 0);
    }

    #[test]
    fn extract_media_single_image() {
        let messages = vec![user_msg(vec![
            attach(MediaKind::Image, "image/jpeg", vec![0xFF, 0xD8, 0xFF]),
            ChatInputPart::text("Describe this"),
        ])];

        let media = extract_media(&messages);
        assert_eq!(media.len(), 1);
        assert!(!media[0].is_audio);
        assert_eq!(media[0].mime, "image/jpeg");
        assert_eq!(media[0].data, vec![0xFF, 0xD8, 0xFF]);
    }

    #[test]
    fn extract_media_multiple_images_across_messages() {
        let messages = vec![
            user_msg(vec![
                attach(MediaKind::Image, "image/jpeg", vec![0xFF, 0xD8, 0xFF]),
                ChatInputPart::text("First image"),
            ]),
            user_msg(vec![ChatInputPart::text("Some text")]),
            user_msg(vec![
                attach(MediaKind::Image, "image/png", vec![0x89, 0x50, 0x4E, 0x47]),
                ChatInputPart::text("Second image"),
            ]),
        ];

        let media = extract_media(&messages);
        assert_eq!(media.len(), 2);
        assert_eq!(media[0].mime, "image/jpeg");
        assert_eq!(media[1].mime, "image/png");
    }

    #[test]
    fn extract_media_multiple_images_in_single_message() {
        let messages = vec![user_msg(vec![
            attach(MediaKind::Image, "image/png", vec![1]),
            attach(MediaKind::Image, "image/jpeg", vec![2]),
            attach(MediaKind::Image, "image/png", vec![3]),
            ChatInputPart::text("Three images"),
        ])];

        let media = extract_media(&messages);
        assert_eq!(media.len(), 3);
        assert_eq!(media[0].data, vec![1]);
        assert_eq!(media[1].data, vec![2]);
        assert_eq!(media[2].data, vec![3]);
    }

    #[test]
    fn extract_media_skips_image_url() {
        let messages = vec![user_msg(vec![
            ChatInputPart::attachment(
                MediaPart::new(
                    MediaKind::Image,
                    None,
                    MediaSource::Url {
                        url: "https://example.com/photo.jpg".to_string(),
                    },
                )
                .expect("valid url media"),
            ),
            ChatInputPart::text("Describe this"),
        ])];

        let media = extract_media(&messages);
        assert_eq!(media.len(), 0);
    }

    #[test]
    fn extract_media_from_tool_result() {
        let messages = vec![user_msg(vec![tool_result_msg(
            "call_1",
            Some("photos"),
            vec![
                ToolResultPart::text("metadata"),
                image_result_part("image/png", vec![0x89, 0x50]),
            ],
        )])];

        let media = extract_media(&messages);
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].mime, "image/png");
        assert_eq!(media[0].data, vec![0x89, 0x50]);
    }

    #[test]
    fn extract_media_tool_result_multiple_images() {
        let messages = vec![user_msg(vec![tool_result_msg(
            "call_1",
            Some("photos_search"),
            vec![
                ToolResultPart::text("metadata"),
                image_result_part("image/png", vec![1]),
                image_result_part("image/jpeg", vec![2]),
            ],
        )])];

        let media = extract_media(&messages);
        assert_eq!(media.len(), 2);
        assert_eq!(media[0].data, vec![1]);
        assert_eq!(media[1].data, vec![2]);
    }

    #[test]
    fn extract_media_tool_result_skips_image_url() {
        let messages = vec![user_msg(vec![tool_result_msg(
            "call_1",
            Some("tool"),
            vec![
                ToolResultPart::text("result"),
                ToolResultPart::Attachment(Box::new(
                    MediaPart::new(
                        MediaKind::Image,
                        None,
                        MediaSource::Url {
                            url: "https://example.com/img.png".to_string(),
                        },
                    )
                    .expect("valid url media"),
                )),
            ],
        )])];

        let media = extract_media(&messages);
        assert_eq!(media.len(), 0);
    }

    /// Verify that extract_media and messages_to_json agree on media count.
    /// This is the critical invariant for MTMD tokenization.
    #[test]
    fn extract_media_count_matches_messages_to_json_count() {
        use crate::config::LlamaCppConfig;
        use crate::messages::messages_to_json;

        let cfg = LlamaCppConfig {
            model: "test.gguf".to_string(),
            ..Default::default()
        };

        // Case: multiple top-level images + tool result with nested images
        let messages = vec![
            user_msg(vec![
                attach(MediaKind::Image, "image/png", vec![1]),
                attach(MediaKind::Image, "image/jpeg", vec![2]),
                ChatInputPart::text("Two images above"),
            ]),
            user_msg(vec![tool_result_msg(
                "call_1",
                Some("photos"),
                vec![
                    ToolResultPart::text("metadata"),
                    image_result_part("image/png", vec![3]),
                    image_result_part("image/png", vec![4]),
                ],
            )]),
            user_msg(vec![
                attach(MediaKind::Image, "image/png", vec![5]),
                ChatInputPart::text("One more"),
                // ImageUrl should be skipped in both paths
                ChatInputPart::attachment(
                    MediaPart::new(
                        MediaKind::Image,
                        None,
                        MediaSource::Url {
                            url: "https://example.com/skip.jpg".to_string(),
                        },
                    )
                    .expect("valid url media"),
                ),
            ]),
        ];

        let extracted = extract_media(&messages);
        let (_, marker_count) = messages_to_json(&cfg, &messages, Some("<__media__>")).unwrap();

        assert_eq!(
            extracted.len(),
            marker_count,
            "extract_media count ({}) must equal messages_to_json marker count ({})",
            extracted.len(),
            marker_count
        );
        assert_eq!(extracted.len(), 5); // 2 top-level + 2 nested + 1 top-level
    }

    const LOSSY_WEBP: &[u8] = include_bytes!("../tests/fixtures/lossy_128x96.webp");
    const ANIMATED_WEBP: &[u8] = include_bytes!("../tests/fixtures/animated_128x96.webp");

    /// A lossy (VP8) webp, the kind browsers and screenshot tools produce, decodes to RGB8 of
    /// the right size and content. The picture is a gradient: red grows with x, green with y,
    /// blue is a constant 160, with a red circle.
    #[test]
    fn webp_lossy_decodes_to_rgb() {
        let (w, h, rgb) = decode_webp_rgb(LOSSY_WEBP).expect("lossy webp decodes");
        assert_eq!((w, h), (128, 96));
        assert_eq!(rgb.len(), 128 * 96 * 3);
        // Top-left pixel: (0, 0, 160) before lossy compression.
        let px = &rgb[0..3];
        assert!(
            px[0] < 30 && px[1] < 30 && (px[2] as i32 - 160).abs() < 30,
            "{px:?}"
        );
    }

    /// An animated webp decodes to its first frame. This pins the behaviour the doc comment of
    /// `decode_webp_rgb` states. The fixture's second frame is the first rotated by 10 degrees,
    /// so its top-left corner is black fill, while the first frame's is blue (about 160).
    #[test]
    fn webp_animated_decodes_to_the_first_frame() {
        let (w, h, rgb) = decode_webp_rgb(ANIMATED_WEBP).expect("animated webp decodes");
        assert_eq!((w, h), (128, 96));
        assert_eq!(rgb.len(), 128 * 96 * 3);
        assert!(
            rgb[2] > 100,
            "the corner is not the first frame's: {:?}",
            &rgb[0..3]
        );
    }

    /// A lossless webp round-trips exactly, and transparency is dropped rather than rejected.
    #[test]
    fn webp_lossless_rgba_round_trips_without_alpha() {
        let mut rgba = image::RgbaImage::new(4, 3);
        for (x, y, p) in rgba.enumerate_pixels_mut() {
            *p = image::Rgba([
                x as u8 * 60,
                y as u8 * 80,
                200,
                if x == 0 { 0 } else { 255 },
            ]);
        }
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(rgba.clone())
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::WebP,
            )
            .expect("encode lossless webp");
        assert!(infer::image::is_webp(&bytes));

        let (w, h, rgb) = decode_webp_rgb(&bytes).expect("decodes");
        assert_eq!((w, h), (4, 3));
        assert_eq!(rgb.len(), 4 * 3 * 3);
        // A fully opaque pixel keeps its colour.
        let i = (1 + 4) * 3; // (x = 1, y = 1)
        assert_eq!(&rgb[i..i + 3], &[60, 80, 200]);
    }

    /// A webp attachment reaches a real projector and becomes an image chunk. llama.cpp cannot
    /// decode webp itself in this build, so this goes through `decode_webp_rgb`.
    ///
    /// ```text
    /// QMT_LLAMA_VISION_MODEL=/path/vision.gguf QMT_LLAMA_VISION_MMPROJ=/path/mmproj.gguf \
    ///   cargo test -p qmt-llama-cpp --no-default-features --features metal --lib \
    ///   -- --ignored webp_attachment
    /// ```
    #[test]
    #[ignore = "needs QMT_LLAMA_VISION_MODEL and QMT_LLAMA_VISION_MMPROJ"]
    fn webp_attachment_becomes_an_image_chunk() {
        use llama_cpp_2::model::params::LlamaModelParams;
        use llama_cpp_2::mtmd::{MtmdInputChunkType, MtmdInputText};

        let var = |name: &str| {
            std::env::var(name).unwrap_or_else(|_| panic!("set {name} to a local GGUF"))
        };
        let backend = crate::backend::llama_backend().expect("backend");
        let model = LlamaModel::load_from_file(
            &backend,
            var("QMT_LLAMA_VISION_MODEL"),
            &LlamaModelParams::default(),
        )
        .expect("load vision model");
        let ctx = MtmdContext::init_from_file(
            &var("QMT_LLAMA_VISION_MMPROJ"),
            &model,
            &MtmdContextParams::default(),
        )
        .expect("init projector");

        for (name, data) in [("lossy", LOSSY_WEBP), ("animated", ANIMATED_WEBP)] {
            let attachment = MediaAttachment {
                data: data.to_vec(),
                mime: "image/webp".to_string(),
                is_audio: false,
            };
            let bitmap = attachment
                .to_bitmap(&ctx)
                .unwrap_or_else(|e| panic!("{name} webp: {e}"));
            assert_eq!((bitmap.nx(), bitmap.ny()), (128, 96), "{name}");

            let text = MtmdInputText {
                text: format!("Describe {}", mtmd_default_marker()),
                add_special: true,
                parse_special: true,
            };
            let chunks = ctx
                .tokenize(text, &[&bitmap])
                .unwrap_or_else(|e| panic!("{name} webp: tokenize: {e}"));
            let has_image = (0..chunks.len()).any(|i| {
                chunks.get(i).is_some_and(|c| {
                    matches!(c.chunk_type(), MtmdInputChunkType::Image) && c.n_tokens() > 0
                })
            });
            assert!(has_image, "{name} webp produced no image chunk");
        }
    }

    /// Bytes that look like webp but are not, or are cut short, are an error and not a panic.
    #[test]
    fn webp_corrupt_data_is_an_error() {
        let truncated = &LOSSY_WEBP[..LOSSY_WEBP.len() / 2];
        let err = decode_webp_rgb(truncated).expect_err("truncated webp");
        assert!(err.to_string().contains("Failed to decode webp"), "{err}");

        let mut garbage = b"RIFF\x10\x00\x00\x00WEBPVP8 ".to_vec();
        garbage.extend_from_slice(&[0xAB; 8]);
        assert!(decode_webp_rgb(&garbage).is_err());
    }
}
