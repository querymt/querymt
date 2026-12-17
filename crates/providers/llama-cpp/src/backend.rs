use crate::config::LlamaCppLogMode;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::{LogOptions, send_logs_to_tracing};
use querymt::error::LLMError;
use std::collections::VecDeque;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Get the global llama backend instance.
///
/// The backend is initialized once and shared across all provider instances.
pub(crate) fn llama_backend() -> Result<std::sync::MutexGuard<'static, LlamaBackend>, LLMError> {
    static BACKEND: OnceLock<Result<Mutex<LlamaBackend>, String>> = OnceLock::new();
    let backend = BACKEND
        .get_or_init(|| {
            LlamaBackend::init()
                .map(Mutex::new)
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|e| LLMError::ProviderError(e.clone()))?;
    backend
        .lock()
        .map_err(|_| LLMError::ProviderError("Llama backend lock poisoned".to_string()))
}

/// Route llama.cpp's logs as `mode` says, once per mode.
///
/// The logger is a process-global callback and data pointer that llama.cpp swaps without a
/// lock. A provider built while a model on another thread is generating would swap it while
/// that thread logs, and the thread can read a callback paired with the wrong data pointer.
/// So a provider that asks for the mode already in place changes nothing. `Stderr` is
/// llama.cpp's own default and is only applied when a different mode was set before.
///
/// `Off` drops llama.cpp's logs but keeps the last error lines (see [`install_error_capture`]),
/// so a fatal abort can show what ggml reported just before it. Leaving `Off` drops the kept
/// lines: they are no longer added to, so they would only describe older operations.
///
/// Takes the backend guard so callers hold it, as for every other use of the backend.
pub(crate) fn apply_log_mode(_backend: &mut LlamaBackend, mode: LlamaCppLogMode) {
    static APPLIED: Mutex<Option<LlamaCppLogMode>> = Mutex::new(None);
    let mut applied = APPLIED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *applied == Some(mode) || (applied.is_none() && mode == LlamaCppLogMode::Stderr) {
        return;
    }
    match mode {
        // llama.cpp offers no call that restores its default stderr logger. Switching back to
        // it after another mode ran is not possible; keep what is in place and say so.
        LlamaCppLogMode::Stderr => {
            log::warn!(
                "log = \"stderr\" cannot be restored after another log mode was applied in this \
                 process; keeping the current one"
            );
            return;
        }
        LlamaCppLogMode::Tracing => {
            send_logs_to_tracing(LogOptions::default());
            recent_errors_lock().clear();
        }
        LlamaCppLogMode::Off => install_error_capture(),
    }
    *applied = Some(mode);
}

// ---------------------------------------------------------------------------
// Error lines kept while llama.cpp's logs are off
// ---------------------------------------------------------------------------

/// `GGML_LOG_LEVEL_ERROR`.
const GGML_LOG_LEVEL_ERROR: c_int = 4;
/// How many error lines are kept, and how long each may be.
const RECENT_ERRORS: usize = 16;
const ERROR_LINE_BYTES: usize = 512;
/// How old a kept error line may be and still be shown with an abort and used to explain it.
/// The buffer is process-wide, so older lines most likely belong to another operation, such
/// as an earlier failed model load.
const RECENT_ERROR_WINDOW: Duration = Duration::from_secs(30);

type GgmlLogCallbackT = Option<unsafe extern "C" fn(c_int, *const c_char, *mut c_void)>;

unsafe extern "C" {
    /// llama.cpp's own `llama_log_set`; it also sets ggml's logger. The level is an enum, an
    /// `int` to the C ABI.
    fn llama_log_set(callback: GgmlLogCallbackT, user_data: *mut c_void);
}

/// The last error lines llama.cpp and ggml logged, oldest first, with the time each was logged.
/// Only filled in log mode `off`; in the other modes the lines already go to stderr or to
/// tracing.
static RECENT_ERROR_LINES: Mutex<VecDeque<(Instant, String)>> = Mutex::new(VecDeque::new());

fn recent_errors_lock() -> std::sync::MutexGuard<'static, VecDeque<(Instant, String)>> {
    RECENT_ERROR_LINES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keep `line`, logged at `at`, dropping the oldest when the list is full.
fn push_error_line(lines: &mut VecDeque<(Instant, String)>, at: Instant, line: &str) {
    let line = line.trim_end();
    if line.is_empty() {
        return;
    }
    if lines.len() == RECENT_ERRORS {
        lines.pop_front();
    }
    let mut end = line.len().min(ERROR_LINE_BYTES);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    lines.push_back((at, line[..end].to_owned()));
}

/// The kept lines logged within [`RECENT_ERROR_WINDOW`] before `now`, oldest first.
fn lines_before(lines: &VecDeque<(Instant, String)>, now: Instant) -> Vec<String> {
    lines
        .iter()
        .filter(|(at, _)| now.saturating_duration_since(*at) <= RECENT_ERROR_WINDOW)
        .map(|(_, line)| line.clone())
        .collect()
}

/// A log callback that drops everything but error lines, which it keeps for the abort
/// callback. Errors are rare, so taking a lock for them costs nothing.
unsafe extern "C" fn capture_error_log(level: c_int, text: *const c_char, _user_data: *mut c_void) {
    if level != GGML_LOG_LEVEL_ERROR || text.is_null() {
        return;
    }
    let text = unsafe { std::ffi::CStr::from_ptr(text) }.to_string_lossy();
    push_error_line(&mut recent_errors_lock(), Instant::now(), &text);
}

/// Replace llama.cpp's logger with [`capture_error_log`]. The caller holds the backend guard.
fn install_error_capture() {
    unsafe { llama_log_set(Some(capture_error_log), std::ptr::null_mut()) };
}

// ---------------------------------------------------------------------------
// GGML abort callback — capture fatal error messages before abort()
// ---------------------------------------------------------------------------

/// FFI declaration for the ggml abort callback API.
///
/// This is not re-exported by the llama-cpp-2 crate, so we declare it ourselves.
/// The function has a stable C ABI and is always linked via llama-cpp-sys-2.
type GgmlAbortCallbackT = Option<unsafe extern "C" fn(*const std::os::raw::c_char)>;

unsafe extern "C" {
    fn ggml_set_abort_callback(callback: GgmlAbortCallbackT) -> GgmlAbortCallbackT;
}

/// Whether the ggml abort callback has been installed.
static ABORT_CALLBACK_INSTALLED: AtomicBool = AtomicBool::new(false);

/// C callback that ggml calls right before `abort()` on a fatal error.
///
/// This cannot prevent the abort — it is strictly for logging purposes so that
/// the user sees a meaningful error message (e.g. Metal "out of memory") instead
/// of only a raw stack trace.
unsafe extern "C" fn ggml_fatal_error_callback(error_message: *const std::os::raw::c_char) {
    if !error_message.is_null() {
        let msg = unsafe { std::ffi::CStr::from_ptr(error_message) }.to_string_lossy();
        let recent = lines_before(&recent_errors_lock(), Instant::now());
        // Use eprintln! directly since we're about to abort — log infrastructure
        // may not flush in time.
        eprintln!("\n[qmt-llama-cpp] FATAL: ggml/llama.cpp abort: {}", msg);
        if !recent.is_empty() {
            eprintln!(
                "[qmt-llama-cpp] ggml errors logged in the last {} s (this process; possibly \
                 by another operation):",
                RECENT_ERROR_WINDOW.as_secs()
            );
            for line in &recent {
                eprintln!("[qmt-llama-cpp]   {line}");
            }
        }
        eprintln!("[qmt-llama-cpp] {}", fatal_hint(&msg, &recent));
        // Also log through the log crate in case it flushes
        log::error!("FATAL: ggml/llama.cpp abort: {}", msg);
    }
}

/// What a fatal abort is likely to be, from its message and the error lines before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FatalKind {
    OutOfMemory,
    /// The binary has no code the GPU can run: a missing architecture, or PTX the driver
    /// cannot compile.
    UnsupportedGpu,
    Unknown,
}

fn classify_fatal(message: &str, recent: &[String]) -> FatalKind {
    let text = std::iter::once(message)
        .chain(recent.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| text.contains(n));
    // The architecture errors first: their text can also mention "memory" or "allocate".
    if has(&[
        "unsupported toolchain",
        "unsupported ptx",
        "no kernel image",
        "invalid device function",
        "invalid ptx",
        "unsupported gpu architecture",
        "device kernel image is invalid",
    ]) {
        FatalKind::UnsupportedGpu
    } else if has(&[
        "out of memory",
        "outofmemory",
        "failed to allocate",
        "unable to allocate",
        "cudamalloc failed",
        "insufficient memory",
    ]) {
        FatalKind::OutOfMemory
    } else {
        FatalKind::Unknown
    }
}

/// The advice printed after a fatal abort.
fn fatal_hint(message: &str, recent: &[String]) -> String {
    match classify_fatal(message, recent) {
        FatalKind::OutOfMemory => "This looks like a GPU out-of-memory error.\n\
             Suggestions:\n\
             - Reduce n_ctx (context window size)\n\
             - Enable KV cache quantization: kv_cache_type_k=q4_0 kv_cache_type_v=q4_0\n\
             - Enable flash attention: flash_attention=enabled\n\
             - Use a smaller model quantization (e.g. Q4_K_M instead of Q8_0)\n\
             - Set n_gpu_layers to offload fewer layers to GPU"
            .to_owned(),
        FatalKind::UnsupportedGpu => "This is not a memory error: this build of the plugin has no \
             code this GPU and driver can run (a missing GPU architecture, or PTX the driver is too \
             old to compile). Use a plugin build made for this GPU: for example a Jetson Orin \
             (sm_87) needs the cuda12.6 build, other arm64 NVIDIA GPUs (Jetson Thor, GB200, DGX \
             Spark) the cuda13.0 build, which needs a driver 580 or newer. Updating the GPU \
             driver can also help."
            .to_owned(),
        FatalKind::Unknown => "The cause is not clear from this message. GPU out-of-memory is one \
             possible cause, so is a plugin build with no code for this GPU's architecture or \
             a driver that is too old for it. Set log = \"tracing\" or log = \"stderr\" in the \
             provider config to see llama.cpp's own error line before the abort; with log = \
             \"off\" the last error lines are listed above when there were any."
            .to_owned(),
    }
}

/// Install the ggml abort callback (idempotent — only installs once).
pub(crate) fn install_abort_callback() {
    if ABORT_CALLBACK_INSTALLED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        unsafe {
            ggml_set_abort_callback(Some(ggml_fatal_error_callback));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|t| (*t).to_owned()).collect()
    }

    /// #1384: the abort message is only "CUDA error"; the cause is in the line ggml logged
    /// just before it. It is not memory, and the hint must not say so.
    #[test]
    fn an_unsupported_ptx_error_is_not_blamed_on_memory() {
        let recent = lines(&[
            "CUDA error: the provided PTX was compiled with an unsupported toolchain.",
            "  current device: 0, in function ggml_cuda_kernel_can_use_pdl at ggml-cuda.cu:1234",
        ]);
        let abort = "ggml-cuda.cu:117: CUDA error";
        assert_eq!(classify_fatal(abort, &recent), FatalKind::UnsupportedGpu);
        let hint = fatal_hint(abort, &recent);
        assert!(hint.contains("not a memory error"), "{hint}");
        assert!(!hint.contains("kv_cache_type_k"), "{hint}");
    }

    #[test]
    fn a_missing_kernel_image_is_an_architecture_problem() {
        let recent =
            lines(&["CUDA error: no kernel image is available for execution on the device"]);
        assert_eq!(
            classify_fatal("ggml-cuda.cu:117: CUDA error", &recent),
            FatalKind::UnsupportedGpu
        );
    }

    #[test]
    fn an_out_of_memory_error_keeps_the_memory_advice() {
        let recent =
            lines(&["ggml_metal_buffer_init: failed to allocate buffer, size = 8192.00 MiB"]);
        assert_eq!(
            classify_fatal("GGML_ASSERT", &recent),
            FatalKind::OutOfMemory
        );
        assert_eq!(
            classify_fatal("CUDA error: out of memory", &[]),
            FatalKind::OutOfMemory
        );
        assert!(fatal_hint("CUDA error: out of memory", &[]).contains("kv_cache_type_k"));
    }

    /// With nothing to go on the hint names every likely cause, so it cannot send the user the
    /// wrong way as the memory-only text did.
    #[test]
    fn an_unclear_abort_does_not_claim_a_cause() {
        let hint = fatal_hint("ggml-cuda.cu:117: CUDA error", &[]);
        assert_eq!(
            classify_fatal("ggml-cuda.cu:117: CUDA error", &[]),
            FatalKind::Unknown
        );
        assert!(hint.contains("not clear"), "{hint}");
        assert!(hint.contains("architecture"), "{hint}");
        assert!(hint.contains("tracing"), "{hint}");
    }

    /// With llama.cpp's logs off (the default), a failed model load still leaves llama.cpp's
    /// error lines for the abort callback.
    #[test]
    fn error_lines_are_kept_while_logs_are_off() {
        let path =
            std::env::temp_dir().join(format!("qmt-not-a-model-{}.gguf", std::process::id()));
        std::fs::write(&path, b"this is not a gguf file").unwrap();
        let cfg = crate::config::LlamaCppConfig {
            model: path.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let result = crate::provider::LlamaCppProvider::new(cfg);
        let _ = std::fs::remove_file(&path);
        assert!(result.is_err(), "a text file is not a model");
        let recent = lines_before(&recent_errors_lock(), Instant::now());
        assert!(
            !recent.is_empty(),
            "llama.cpp logged an error for the failed load"
        );
    }

    #[test]
    fn the_error_buffer_keeps_the_newest_lines_and_cuts_long_ones() {
        let now = Instant::now();
        let mut buffer = VecDeque::new();
        for i in 0..RECENT_ERRORS + 4 {
            push_error_line(&mut buffer, now, &format!("error {i}\n"));
        }
        assert_eq!(buffer.len(), RECENT_ERRORS);
        assert_eq!(buffer.front().map(|(_, l)| l.as_str()), Some("error 4"));
        assert_eq!(
            buffer.back().map(|(_, l)| l.as_str()),
            Some(format!("error {}", RECENT_ERRORS + 3).as_str())
        );

        push_error_line(&mut buffer, now, "   \n");
        assert_eq!(buffer.len(), RECENT_ERRORS, "a blank line is not kept");

        // A cut inside a multi-byte character moves back to the boundary.
        let long = "é".repeat(ERROR_LINE_BYTES);
        push_error_line(&mut buffer, now, &long);
        let (_, kept) = buffer.back().unwrap();
        assert!(kept.len() <= ERROR_LINE_BYTES);
        assert!(kept.chars().all(|c| c == 'é'));
    }

    /// A line from an earlier operation, such as a failed load minutes ago, is neither shown
    /// with a later abort nor used to explain it.
    #[test]
    fn old_error_lines_do_not_explain_a_later_abort() {
        let start = Instant::now();
        let mut buffer = VecDeque::new();
        push_error_line(&mut buffer, start, "CUDA error: out of memory");
        push_error_line(
            &mut buffer,
            start + RECENT_ERROR_WINDOW,
            "CUDA error: no kernel image is available for execution on the device",
        );
        let abort_at = start + RECENT_ERROR_WINDOW + Duration::from_secs(1);
        let recent = lines_before(&buffer, abort_at);
        assert_eq!(
            recent,
            ["CUDA error: no kernel image is available for execution on the device"]
        );
        assert_eq!(
            classify_fatal("ggml-cuda.cu:117: CUDA error", &recent),
            FatalKind::UnsupportedGpu
        );
        let later = lines_before(&buffer, abort_at + RECENT_ERROR_WINDOW);
        assert!(later.is_empty());
    }
}
