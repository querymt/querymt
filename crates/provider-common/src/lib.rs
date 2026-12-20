use hf_hub::progress::{DownloadEvent, ProgressEvent, ProgressHandler};
use hf_hub::{HFClient, HFClientSync, split_id};
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use log::debug;
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

mod audio;
mod hf_files;
mod hf_gguf;

pub use audio::audio_file_mime;

pub use hf_files::{
    cached_hf_file, cached_hf_file_at, cached_hf_file_in, download_files_with, download_hf_files,
    hf_cache_root,
};

pub use hf_gguf::{
    HfModelFiles, download_hf_first_part_sync, download_hf_model_sync, resolve_hf_model,
    split_parts,
};

/// What follows `<repo>:` in a Hugging Face model reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HfSelector {
    /// A file path in the repository, possibly in a subfolder.
    File(String),
    /// A quantization tag that Hugging Face resolves to a file.
    Tag(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HfModelRef {
    pub repo: String,
    pub selector: HfSelector,
}

impl HfModelRef {
    /// The file this reference names by repository-name convention: a `File` as is,
    /// a `Tag` as `<repo name without -GGUF>-<tag>.gguf` at the repository root.
    ///
    /// Used for references that are not quantization tags (LoRA adapters, `mmproj_path`,
    /// the `mistralrs` provider). The llama-cpp `model` does not use this: it asks
    /// Hugging Face through [`resolve_hf_model`].
    pub fn conventional_file_ref(&self) -> HfFileRef {
        let file = match &self.selector {
            HfSelector::File(file) => file.clone(),
            HfSelector::Tag(tag) => infer_gguf_filename(&self.repo, tag),
        };
        HfFileRef::new(&self.repo, file)
    }
}

/// Check that `tag` is usable as a quantization tag: letters, digits, `.`, `_` and `-`.
pub fn validate_hf_tag(tag: &str) -> Result<(), ModelRefError> {
    if !tag.is_empty()
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        Ok(())
    } else {
        Err(ModelRefError::Invalid(format!(
            "invalid model selector '{tag}': the selector must be a .gguf file path or a quantization tag \
             (letters, digits, '.', '_' and '-')"
        )))
    }
}

/// Check a Hugging Face revision (branch, tag or commit) before it is used as a path in the
/// cache, where a branch or tag is read from `refs/<revision>`. Git ref names may contain `/`
/// (`refs/pr/5`), so `/` is allowed inside; a revision that is empty, starts with `/`, has an
/// empty, `.` or `..` component, or contains a backslash or a NUL is refused.
pub fn validate_hf_revision(revision: &str) -> Result<(), ModelRefError> {
    let bad_component = revision
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..");
    if revision.is_empty() || bad_component || revision.contains(['\\', '\0']) {
        return Err(ModelRefError::Invalid(format!(
            "invalid Hugging Face revision {revision:?}: a branch, tag or commit may not be \
             empty, start with '/', contain an empty, '.' or '..' path component, a backslash \
             or a NUL"
        )));
    }
    Ok(())
}

/// Whether `text` is a full commit hash: 40 hexadecimal digits.
pub fn is_commit_hash(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HfFileRef {
    pub repo: String,
    pub file: String,
    pub revision: Option<String>,
}

impl HfFileRef {
    pub fn new(repo: impl Into<String>, file: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            file: file.into(),
            revision: None,
        }
    }

    pub fn with_revision(mut self, revision: impl Into<String>) -> Self {
        self.revision = Some(revision.into());
        self
    }

    /// This file at `revision` unless it names a revision of its own.
    pub fn or_revision(mut self, revision: Option<&str>) -> Self {
        if self.revision.is_none() {
            self.revision = revision.map(str::to_string);
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelRef {
    LocalPath(PathBuf),
    Hf(HfModelRef),
    HfRepo(String),
}

#[derive(Debug, Clone)]
pub enum ModelRefError {
    Invalid(String),
    Download(String),
}

#[derive(Debug, Clone)]
pub struct CachedGgufModel {
    pub repo: String,
    pub filename: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub modified: SystemTime,
}

#[derive(Debug, Clone)]
pub struct GgufMetadata {
    pub family: String,
    pub quant: String,
}

#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub bytes_downloaded: u64,
    pub bytes_total: Option<u64>,
    pub percent: Option<f32>,
    pub speed_bps: Option<u64>,
    pub eta_seconds: Option<u64>,
    pub status: DownloadStatus,
}

#[derive(Debug, Clone)]
pub enum DownloadStatus {
    Starting,
    Downloading,
    Verifying,
    Completed,
    Failed(String),
}

pub type ProgressCallback = Box<dyn Fn(DownloadProgress) + Send + Sync>;

pub const QMT_HF_DOWNLOAD_CONCURRENCY: &str = "QMT_HF_DOWNLOAD_CONCURRENCY";
pub const DEFAULT_HF_DOWNLOAD_CONCURRENCY: usize = 8;

const XET_INITIAL_DOWNLOAD_CONCURRENCY: &str = "HF_XET_CLIENT_AC_INITIAL_DOWNLOAD_CONCURRENCY";
const XET_MIN_DOWNLOAD_CONCURRENCY: &str = "HF_XET_CLIENT_AC_MIN_DOWNLOAD_CONCURRENCY";
const XET_MAX_DOWNLOAD_CONCURRENCY: &str = "HF_XET_CLIENT_AC_MAX_DOWNLOAD_CONCURRENCY";
const XET_DOWNLOAD_CONCURRENCY_VARS: [&str; 3] = [
    XET_INITIAL_DOWNLOAD_CONCURRENCY,
    XET_MIN_DOWNLOAD_CONCURRENCY,
    XET_MAX_DOWNLOAD_CONCURRENCY,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HfDownloadConcurrencySource {
    XetEnvironment,
    QueryMtEnvironment,
    QueryMtDefault,
    PartialXetEnvironment,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HfDownloadConcurrencyConfig {
    pub source: HfDownloadConcurrencySource,
    pub concurrency: Option<usize>,
}

/// Configure Xet download concurrency before the first Hugging Face client is created.
///
/// Explicit low-level Xet settings take precedence. Otherwise QueryMT applies
/// `QMT_HF_DOWNLOAD_CONCURRENCY`, falling back to eight concurrent downloads.
pub fn configure_hf_download_concurrency() -> HfDownloadConcurrencyConfig {
    let xet_values = XET_DOWNLOAD_CONCURRENCY_VARS.map(std::env::var_os);
    let configured_xet_vars = xet_values.iter().filter(|value| value.is_some()).count();

    if configured_xet_vars == XET_DOWNLOAD_CONCURRENCY_VARS.len() {
        let parsed = xet_values
            .iter()
            .map(|value| {
                value
                    .as_ref()
                    .and_then(|value| value.to_str())
                    .and_then(|value| value.parse::<usize>().ok())
            })
            .collect::<Option<Vec<_>>>();
        let concurrency = parsed.and_then(|values| {
            (values.iter().all(|value| *value > 0)
                && values.windows(2).all(|pair| pair[0] == pair[1]))
            .then_some(values[0])
        });
        return HfDownloadConcurrencyConfig {
            source: HfDownloadConcurrencySource::XetEnvironment,
            concurrency,
        };
    }

    if configured_xet_vars > 0 {
        return HfDownloadConcurrencyConfig {
            source: HfDownloadConcurrencySource::PartialXetEnvironment,
            concurrency: None,
        };
    }

    let (source, concurrency) = match std::env::var(QMT_HF_DOWNLOAD_CONCURRENCY) {
        Ok(value) => match value.parse::<usize>() {
            Ok(value) if value > 0 => (HfDownloadConcurrencySource::QueryMtEnvironment, value),
            _ => {
                log::warn!(
                    "Ignoring invalid {QMT_HF_DOWNLOAD_CONCURRENCY}={value:?}; using {DEFAULT_HF_DOWNLOAD_CONCURRENCY}"
                );
                (
                    HfDownloadConcurrencySource::QueryMtDefault,
                    DEFAULT_HF_DOWNLOAD_CONCURRENCY,
                )
            }
        },
        Err(_) => (
            HfDownloadConcurrencySource::QueryMtDefault,
            DEFAULT_HF_DOWNLOAD_CONCURRENCY,
        ),
    };
    let value = concurrency.to_string();
    for variable in XET_DOWNLOAD_CONCURRENCY_VARS {
        // SAFETY: Callers must invoke this during single-threaded process startup,
        // before constructing a Hugging Face client or spawning worker threads.
        unsafe { std::env::set_var(variable, &value) };
    }

    HfDownloadConcurrencyConfig {
        source,
        concurrency: Some(concurrency),
    }
}

pub fn log_hf_download_concurrency(config: &HfDownloadConcurrencyConfig) {
    match config.source {
        HfDownloadConcurrencySource::PartialXetEnvironment => log::warn!(
            "Partial Xet download concurrency configuration detected; set all of {}, {}, and {}",
            XET_INITIAL_DOWNLOAD_CONCURRENCY,
            XET_MIN_DOWNLOAD_CONCURRENCY,
            XET_MAX_DOWNLOAD_CONCURRENCY,
        ),
        HfDownloadConcurrencySource::XetEnvironment if config.concurrency.is_none() => log::warn!(
            "Xet download concurrency variables must be positive and equal to define a fixed QueryMT profile"
        ),
        _ => log::debug!(
            "Hugging Face download concurrency: {:?}, value={:?}",
            config.source,
            config.concurrency
        ),
    }
}

type SharedProgressCallback = Arc<dyn Fn(DownloadProgress) + Send + Sync>;

struct HfDownloadProgressHandler {
    callback: SharedProgressCallback,
    files: Mutex<HashMap<String, (u64, u64)>>,
}

impl HfDownloadProgressHandler {
    fn new(callback: SharedProgressCallback) -> Self {
        Self {
            callback,
            files: Mutex::new(HashMap::new()),
        }
    }

    fn emit(&self, bytes_downloaded: u64, bytes_total: u64, speed_bps: Option<f64>) {
        let bytes_downloaded = if bytes_total > 0 {
            bytes_downloaded.min(bytes_total)
        } else {
            bytes_downloaded
        };
        let percent =
            (bytes_total > 0).then_some(bytes_downloaded as f32 * 100.0 / bytes_total as f32);
        let eta_seconds = speed_bps
            .filter(|speed| *speed > 0.0)
            .map(|speed| ((bytes_total.saturating_sub(bytes_downloaded)) as f64 / speed) as u64);
        (self.callback)(DownloadProgress {
            bytes_downloaded,
            bytes_total: (bytes_total > 0).then_some(bytes_total),
            percent,
            speed_bps: speed_bps.map(|speed| speed as u64),
            eta_seconds,
            status: DownloadStatus::Downloading,
        });
    }
}

impl ProgressHandler for HfDownloadProgressHandler {
    fn on_progress(&self, event: &ProgressEvent) {
        match event {
            ProgressEvent::Download(DownloadEvent::Start { total_bytes, .. }) => {
                if let Ok(mut files) = self.files.lock() {
                    files.clear();
                }
                self.emit(0, *total_bytes, None);
            }
            ProgressEvent::Download(DownloadEvent::Progress { files }) => {
                let Ok(mut tracked) = self.files.lock() else {
                    return;
                };
                for file in files {
                    tracked.insert(
                        file.filename.clone(),
                        (file.bytes_completed, file.total_bytes),
                    );
                }
                let (bytes_downloaded, bytes_total) = tracked.values().fold(
                    (0_u64, 0_u64),
                    |(downloaded, total), (file_downloaded, file_total)| {
                        (
                            downloaded.saturating_add(*file_downloaded),
                            total.saturating_add(*file_total),
                        )
                    },
                );
                drop(tracked);
                self.emit(bytes_downloaded, bytes_total, None);
            }
            ProgressEvent::Download(DownloadEvent::AggregateProgress {
                bytes_completed,
                total_bytes,
                bytes_per_sec,
            }) => self.emit(*bytes_completed, *total_bytes, *bytes_per_sec),
            ProgressEvent::Download(DownloadEvent::Complete) | ProgressEvent::Upload(_) => {}
        }
    }
}

pub fn no_progress() -> ProgressCallback {
    Box::new(|_| {})
}

struct TerminalProgressState {
    bar: ProgressBar,
    interactive: bool,
    determinate: bool,
    finished: bool,
    last_log: Instant,
}

pub fn terminal_progress(label: impl Into<String>) -> ProgressCallback {
    let label = label.into();
    let interactive = std::io::stderr().is_terminal();
    let bar = ProgressBar::new_spinner();
    if interactive {
        bar.set_draw_target(ProgressDrawTarget::stderr());
        bar.set_style(
            ProgressStyle::with_template("{spinner:.cyan} {msg}")
                .expect("valid spinner progress template"),
        );
        bar.enable_steady_tick(Duration::from_millis(100));
        bar.set_message(format!("Downloading {label}"));
    } else {
        bar.set_draw_target(ProgressDrawTarget::hidden());
    }
    let state = Arc::new(Mutex::new(TerminalProgressState {
        bar,
        interactive,
        determinate: false,
        finished: false,
        last_log: Instant::now(),
    }));

    Box::new(move |progress| {
        let Ok(mut state) = state.lock() else {
            return;
        };
        if state.finished {
            return;
        }

        match progress.status {
            DownloadStatus::Starting => {
                if !state.interactive {
                    eprintln!("Downloading {label}...");
                }
            }
            DownloadStatus::Downloading => {
                if state.interactive {
                    if let Some(total) = progress.bytes_total.filter(|total| *total > 0) {
                        if !state.determinate {
                            state.bar.disable_steady_tick();
                            state.bar.set_style(
                                ProgressStyle::with_template(
                                    "{msg} [{bar:40.cyan/blue}] {bytes}/{total_bytes} \
                                     ({bytes_per_sec}, {eta})",
                                )
                                .expect("valid download progress template")
                                .progress_chars("=>-"),
                            );
                            state.determinate = true;
                        }
                        state.bar.set_length(total);
                    }
                    state.bar.set_position(progress.bytes_downloaded);
                    state.bar.set_message(format!("Downloading {label}"));
                } else if state.last_log.elapsed() >= Duration::from_secs(10) {
                    if let Some(percent) = progress.percent {
                        eprintln!("Downloading {label}: {percent:.1}%");
                    } else {
                        eprintln!("Downloading {label}: {} bytes", progress.bytes_downloaded);
                    }
                    state.last_log = Instant::now();
                }
            }
            DownloadStatus::Verifying => {
                if state.interactive {
                    state.bar.set_message(format!("Verifying {label}"));
                }
            }
            DownloadStatus::Completed => {
                if state.interactive {
                    state.bar.finish_with_message(format!("Downloaded {label}"));
                } else {
                    eprintln!("Downloaded {label}");
                }
                state.finished = true;
            }
            DownloadStatus::Failed(message) => {
                if state.interactive {
                    state
                        .bar
                        .abandon_with_message(format!("Failed to download {label}: {message}"));
                } else {
                    eprintln!("Failed to download {label}: {message}");
                }
                state.finished = true;
            }
        }
    })
}

fn model_repository(
    client: &HFClient,
    repo_id: &str,
) -> hf_hub::HFRepository<hf_hub::RepoTypeModel> {
    let (owner, name) = split_id(repo_id);
    client.model(owner, name)
}

fn model_repository_sync(
    client: &HFClientSync,
    repo_id: &str,
) -> hf_hub::HFRepositorySync<hf_hub::RepoTypeModel> {
    let (owner, name) = split_id(repo_id);
    client.model(owner, name)
}

impl std::fmt::Display for ModelRefError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(msg) => write!(f, "{msg}"),
            Self::Download(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ModelRefError {}

pub fn parse_model_ref(input: &str) -> Result<ModelRef, ModelRefError> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err(ModelRefError::Invalid("model cannot be empty".to_string()));
    }

    if raw.starts_with("hf:") {
        if let Some(rest) = raw.strip_prefix("hf:")
            && let Some((repo, filename)) = rest.split_once(':')
        {
            return Ok(ModelRef::Hf(HfModelRef {
                repo: repo.to_string(),
                selector: HfSelector::File(filename.to_string()),
            }));
        }
        return Err(ModelRefError::Invalid(
            "hf: model refs must be formatted as hf:<repo>:<filename>".to_string(),
        ));
    }

    if raw.starts_with("file:") {
        let file = raw.trim_start_matches("file:").trim();
        if file.is_empty() {
            return Err(ModelRefError::Invalid(
                "file: model refs must include a path".to_string(),
            ));
        }
        return Ok(ModelRef::LocalPath(PathBuf::from(file)));
    }

    if is_windows_abs_path(raw) {
        return Ok(ModelRef::LocalPath(PathBuf::from(raw)));
    }

    // Parse HF refs before generic local path heuristics so `<repo>:<file.gguf>`
    // doesn't get misclassified as a local path.
    if let Some((left, right)) = raw.rsplit_once(':') {
        let repo = left.trim();
        let selector = right.trim();
        if repo.is_empty() || selector.is_empty() {
            return Err(ModelRefError::Invalid(
                "model must be formatted as <repo>:<selector>".to_string(),
            ));
        }
        if !repo.contains('/') {
            return Err(ModelRefError::Invalid(
                "Hugging Face model repo must include owner/name".to_string(),
            ));
        }
        let selector = if selector.ends_with(".gguf") {
            HfSelector::File(selector.to_string())
        } else {
            HfSelector::Tag(selector.to_string())
        };
        return Ok(ModelRef::Hf(HfModelRef {
            repo: repo.to_string(),
            selector,
        }));
    }

    let path = Path::new(raw);
    let looks_like_path = raw.ends_with(".gguf")
        || raw.starts_with('.')
        || raw.starts_with('/')
        || raw.starts_with("\\\\")
        || raw.contains('\\')
        || path.exists();

    if looks_like_path {
        return Ok(ModelRef::LocalPath(PathBuf::from(raw)));
    }

    if raw.contains('/') {
        return Ok(ModelRef::HfRepo(raw.to_string()));
    }

    Err(ModelRefError::Invalid(
        "model must be a local .gguf path, <repo>:<selector>, or <owner>/<repo>".to_string(),
    ))
}

/// A reference to one file: a local path or a file of a Hugging Face repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileRef {
    Local(PathBuf),
    Hf(HfFileRef),
}

/// Parse a reference to one file of any extension: a local path, `hf:<owner>/<repo>:<path>` or
/// `<owner>/<repo>:<path>`.
///
/// Unlike [`parse_model_ref`], what follows `<repo>:` is always a file path, never a
/// quantization tag, whatever its extension. It is the reference form for files that are not a
/// model's weights, such as llama.cpp `--shard` / `--ple` files. A repository without
/// `:<path>` is an error.
pub fn parse_file_ref(input: &str) -> Result<FileRef, ModelRefError> {
    let raw = input.trim();
    // Paths first, so a `:` inside a local path is not read as `<repo>:<path>`.
    if raw.starts_with('/') || raw.starts_with('.') || raw.starts_with("\\\\") {
        return Ok(FileRef::Local(PathBuf::from(raw)));
    }
    match parse_model_ref(raw)? {
        ModelRef::Hf(HfModelRef { repo, selector }) => {
            let (HfSelector::File(file) | HfSelector::Tag(file)) = selector;
            if file.trim().is_empty() {
                return Err(ModelRefError::Invalid(format!(
                    "a Hugging Face file needs a path: {repo}:<path>"
                )));
            }
            Ok(FileRef::Hf(HfFileRef::new(repo, file)))
        }
        ModelRef::HfRepo(repo) => Err(ModelRefError::Invalid(format!(
            "a Hugging Face file needs a path: {repo}:<path>"
        ))),
        ModelRef::LocalPath(path) => Ok(FileRef::Local(path)),
    }
}

pub fn canonical_id_from_hf(repo: &str, filename: &str) -> String {
    format!("hf:{repo}:{filename}")
}

pub fn canonical_id_from_file(path: &Path) -> String {
    format!("file:{}", path.display())
}

pub fn parse_canonical_id(id: &str) -> Result<ModelRef, ModelRefError> {
    parse_model_ref(id)
}

/// Family and quantization of a GGUF file, from its name. A folder and the `-00001-of-00002`
/// suffix of a split model are ignored.
pub fn parse_gguf_metadata(filename: &str) -> GgufMetadata {
    let name = filename.rsplit('/').next().unwrap_or(filename);
    let stem = name.strip_suffix(".gguf").unwrap_or(name);
    let stem = match hf_gguf::split_part_info(name) {
        Some((prefix, _, _)) => prefix,
        None => stem,
    };
    let mut quant = "unknown".to_string();
    let mut family = stem.to_string();

    let segments: Vec<&str> = stem.split('-').collect();
    if let Some(last) = segments.last() {
        let upper = last.to_ascii_uppercase();
        if is_quant_segment(&upper) {
            quant = upper;
            family = segments[..segments.len().saturating_sub(1)].join("-");
            if family.is_empty() {
                family = stem.to_string();
            }
        }
    }

    GgufMetadata { family, quant }
}

/// GGUF models in the Hugging Face cache (`~/.cache/huggingface/hub`), including files in
/// subfolders. `filename` is the repository-relative path. A split model is listed once, as its
/// first part.
pub fn list_cached_hf_gguf_models() -> Result<Vec<CachedGgufModel>, ModelRefError> {
    let home = dirs::home_dir()
        .ok_or_else(|| ModelRefError::Invalid("failed to resolve home directory".to_string()))?;
    list_cached_gguf_models_in(&home.join(".cache").join("huggingface").join("hub"))
}

/// [`list_cached_hf_gguf_models`] for the cache directory `root`.
pub fn list_cached_gguf_models_in(root: &Path) -> Result<Vec<CachedGgufModel>, ModelRefError> {
    if !root.exists() {
        return Ok(Vec::new());
    }

    let mut deduped: HashMap<(String, String), CachedGgufModel> = HashMap::new();
    let model_dirs = std::fs::read_dir(root)
        .map_err(|e| ModelRefError::Invalid(format!("failed to read HF cache root: {e}")))?;

    for entry in model_dirs.flatten() {
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }

        let dirname = entry.file_name();
        let dirname = dirname.to_string_lossy();
        if !dirname.starts_with("models--") {
            continue;
        }
        let repo = dirname.trim_start_matches("models--").replace("--", "/");
        let snapshots_dir = entry.path().join("snapshots");
        let Ok(snapshots) = std::fs::read_dir(&snapshots_dir) else {
            continue;
        };
        for snapshot in snapshots.flatten() {
            let snapshot_path = snapshot.path();
            if !snapshot_path.is_dir() {
                continue;
            }
            let mut relative_paths = Vec::new();
            collect_gguf_files(&snapshot_path, "", 0, &mut relative_paths);
            for relative in relative_paths {
                if hf_gguf::is_later_part(&relative) {
                    continue;
                }
                let Some(model) = cached_model_at(&repo, &snapshot_path, &relative) else {
                    continue;
                };
                let key = (repo.clone(), relative);
                match deduped.get(&key) {
                    Some(existing) if existing.modified >= model.modified => {}
                    _ => {
                        deduped.insert(key, model);
                    }
                }
            }
        }
    }

    let mut models: Vec<CachedGgufModel> = deduped.into_values().collect();
    models.sort_by_key(|b| std::cmp::Reverse(b.modified));
    Ok(models)
}

/// Collect the `.gguf` files below `dir` as `/`-separated paths relative to the snapshot.
fn collect_gguf_files(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<String>) {
    const MAX_DEPTH: usize = 8;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let relative = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        if path.is_dir() {
            if depth < MAX_DEPTH {
                collect_gguf_files(&path, &relative, depth + 1, out);
            }
        } else if path.is_file() && name.ends_with(".gguf") {
            out.push(relative);
        }
    }
}

/// The cached model whose first (or only) file is `relative` in `snapshot`. For a split model the
/// size is the sum of the parts present and the modification time the newest of them.
fn cached_model_at(repo: &str, snapshot: &Path, relative: &str) -> Option<CachedGgufModel> {
    let path = snapshot.join(relative);
    let mut size_bytes = 0;
    let mut modified = SystemTime::UNIX_EPOCH;
    let mut found = false;
    for part in hf_gguf::split_parts(relative) {
        // `metadata` follows the symlinks the Hugging Face cache uses for snapshot files.
        let Ok(metadata) = std::fs::metadata(snapshot.join(&part)) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        found = true;
        size_bytes += metadata.len();
        modified = modified.max(metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH));
    }
    found.then(|| CachedGgufModel {
        repo: repo.to_string(),
        filename: relative.to_string(),
        path,
        size_bytes,
        modified,
    })
}

fn is_windows_abs_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn is_quant_segment(seg: &str) -> bool {
    seg.starts_with('Q') && seg.chars().skip(1).any(|c| c.is_ascii_digit())
}

pub fn infer_gguf_filename(repo: &str, selector: &str) -> String {
    if selector.ends_with(".gguf") {
        return selector.to_string();
    }
    let repo_name = repo.rsplit('/').next().unwrap_or(repo);
    let base = repo_name.strip_suffix("-GGUF").unwrap_or(repo_name);
    format!("{base}-{selector}.gguf")
}

fn starting_progress() -> DownloadProgress {
    DownloadProgress {
        bytes_downloaded: 0,
        bytes_total: None,
        percent: None,
        speed_bps: None,
        eta_seconds: None,
        status: DownloadStatus::Starting,
    }
}

fn finish_download<E: std::fmt::Display>(
    result: Result<PathBuf, E>,
    progress_cb: &SharedProgressCallback,
) -> Result<PathBuf, ModelRefError> {
    match result {
        Ok(path) => {
            let bytes_downloaded = std::fs::metadata(&path)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            for status in [DownloadStatus::Verifying, DownloadStatus::Completed] {
                progress_cb(DownloadProgress {
                    bytes_downloaded,
                    bytes_total: Some(bytes_downloaded),
                    percent: Some(100.0),
                    speed_bps: None,
                    eta_seconds: Some(0),
                    status,
                });
            }
            Ok(path)
        }
        Err(error) => {
            let message = error.to_string();
            progress_cb(DownloadProgress {
                bytes_downloaded: 0,
                bytes_total: None,
                percent: None,
                speed_bps: None,
                eta_seconds: None,
                status: DownloadStatus::Failed(message.clone()),
            });
            Err(ModelRefError::Download(message))
        }
    }
}

/// Whether `HF_HUB_OFFLINE` is set to a true value (`1`, `ON`, `YES` or `TRUE`, any case), as
/// huggingface_hub reads it. Then files come only from the local cache and nothing asks the Hub.
pub fn hf_hub_offline() -> bool {
    std::env::var("HF_HUB_OFFLINE").is_ok_and(|value| is_true(&value))
}

fn is_true(value: &str) -> bool {
    matches!(
        value.to_ascii_uppercase().as_str(),
        "1" | "ON" | "YES" | "TRUE"
    )
}

/// The error for a Hub request that [`hf_hub_offline`] forbids.
fn offline_error(what: &str) -> String {
    format!("HF_HUB_OFFLINE is set, so {what} is not asked from Hugging Face")
}

/// Download `file` into the Hugging Face cache, or find it there: at its revision when it names
/// one, else at the repository default. With [`hf_hub_offline`] only the cache is read.
pub async fn download_hf_file(
    file: &HfFileRef,
    progress_cb: ProgressCallback,
) -> Result<PathBuf, ModelRefError> {
    let progress_cb: SharedProgressCallback = Arc::from(progress_cb);
    debug!(
        "download_hf_file: async download for {}/{}",
        file.repo, file.file
    );
    let client = HFClient::builder()
        .build()
        .map_err(|e| ModelRefError::Download(e.to_string()))?;
    progress_cb(starting_progress());
    let result = model_repository(&client, &file.repo)
        .download_file()
        .filename(&file.file)
        .progress(HfDownloadProgressHandler::new(Arc::clone(&progress_cb)))
        .maybe_revision(file.revision.clone())
        .local_files_only(hf_hub_offline())
        .send()
        .await;

    finish_download(result, &progress_cb)
}

pub fn download_hf_file_sync(
    file: &HfFileRef,
    progress_cb: ProgressCallback,
) -> Result<PathBuf, ModelRefError> {
    let progress_cb: SharedProgressCallback = Arc::from(progress_cb);
    debug!(
        "download_hf_file_sync: blocking download for {}/{}",
        file.repo, file.file
    );
    let client = HFClient::builder()
        .build_sync()
        .map_err(|e| ModelRefError::Download(e.to_string()))?;
    progress_cb(starting_progress());
    let result = model_repository_sync(&client, &file.repo)
        .download_file()
        .filename(&file.file)
        .progress(HfDownloadProgressHandler::new(Arc::clone(&progress_cb)))
        .maybe_revision(file.revision.clone())
        .local_files_only(hf_hub_offline())
        .send();

    finish_download(result, &progress_cb)
}

/// Preferred mmproj filenames in priority order (best quality/size tradeoff first).
const MMPROJ_PREFERENCES: &[&str] = &["mmproj-F16.gguf", "mmproj-BF16.gguf", "mmproj-F32.gguf"];

/// Discover the mmproj GGUF file of a Hugging Face repo at `revision` (the repository default
/// when `None`).
///
/// Lists the repo's files and looks for names matching `mmproj*.gguf` (case-insensitive), then
/// returns the best match according to [`MMPROJ_PREFERENCES`], or the first one found. With
/// [`hf_hub_offline`] the files of the cached snapshot of that revision are listed instead, and
/// nothing asks the Hub.
///
/// Returns `Ok(None)` if no mmproj files are found. Fails if the repo cannot be listed.
pub fn discover_mmproj_in_hf_repo(
    repo: &str,
    revision: Option<&str>,
) -> Result<Option<String>, ModelRefError> {
    let files = if hf_hub_offline() {
        hf_files::cached_snapshot_files(&hf_hub::resolve_cache_dir(), repo, revision)
    } else {
        let client = HFClient::builder()
            .build_sync()
            .map_err(|e| ModelRefError::Download(e.to_string()))?;
        model_repository_sync(&client, repo)
            .info()
            .maybe_revision(revision.map(str::to_string))
            .send()
            .map_err(|e| ModelRefError::Download(e.to_string()))?
            .siblings
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.rfilename)
            .collect()
    };
    Ok(pick_mmproj(files))
}

/// The best mmproj file among `files` (repository-relative paths), see
/// [`discover_mmproj_in_hf_repo`].
fn pick_mmproj(files: Vec<String>) -> Option<String> {
    let base = |f: &str| f.rsplit('/').next().unwrap_or(f).to_string();
    let mmproj_files: Vec<String> = files
        .into_iter()
        .filter(|f| {
            let name = base(f).to_lowercase();
            name.starts_with("mmproj") && name.ends_with(".gguf")
        })
        .collect();
    MMPROJ_PREFERENCES
        .iter()
        .find_map(|pref| mmproj_files.iter().find(|f| base(f) == *pref))
        .or(mmproj_files.first())
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hf_with_quant() {
        let parsed = parse_model_ref("bartowski/Qwen2.5-Coder-32B-Instruct-GGUF:Q6_K").unwrap();
        assert_eq!(
            parsed,
            ModelRef::Hf(HfModelRef {
                repo: "bartowski/Qwen2.5-Coder-32B-Instruct-GGUF".to_string(),
                selector: HfSelector::Tag("Q6_K".to_string()),
            })
        );
    }

    #[test]
    fn parse_hf_tag_has_conventional_file_ref() {
        let Ok(ModelRef::Hf(model)) =
            parse_model_ref("bartowski/Qwen2.5-Coder-32B-Instruct-GGUF:Q6_K")
        else {
            panic!("expected an hf ref");
        };
        assert_eq!(
            model.conventional_file_ref(),
            HfFileRef::new(
                "bartowski/Qwen2.5-Coder-32B-Instruct-GGUF",
                "Qwen2.5-Coder-32B-Instruct-Q6_K.gguf"
            )
        );
    }

    #[test]
    fn parse_hf_file_in_subfolder() {
        let parsed = parse_model_ref("unsloth/X-GGUF:Q8_0/X-Q8_0.gguf").unwrap();
        assert_eq!(
            parsed,
            ModelRef::Hf(HfModelRef {
                repo: "unsloth/X-GGUF".to_string(),
                selector: HfSelector::File("Q8_0/X-Q8_0.gguf".to_string()),
            })
        );
    }

    #[test]
    fn engram_shard_from_hugging_face_is_accepted() {
        let file = "engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file";
        let expected = FileRef::Hf(HfFileRef::new("unsloth/Qwen4-35B-A3B-GGUF", file));
        // Both spellings name a file, even though the extension is not `.gguf`: with
        // `parse_model_ref` the second one would be read as a quantization tag.
        assert_eq!(
            parse_file_ref(&format!("hf:unsloth/Qwen4-35B-A3B-GGUF:{file}")).unwrap(),
            expected
        );
        assert_eq!(
            parse_file_ref(&format!("unsloth/Qwen4-35B-A3B-GGUF:{file}")).unwrap(),
            expected
        );
        assert!(matches!(
            parse_model_ref(&format!("unsloth/Qwen4-35B-A3B-GGUF:{file}")),
            Ok(ModelRef::Hf(HfModelRef {
                selector: HfSelector::Tag(_),
                ..
            }))
        ));
    }

    #[test]
    fn parse_file_ref_accepts_local_paths() {
        assert_eq!(
            parse_file_ref("/models/engram-Q8_0.gguf_file").unwrap(),
            FileRef::Local(PathBuf::from("/models/engram-Q8_0.gguf_file"))
        );
        assert_eq!(
            parse_file_ref("./engram.bin").unwrap(),
            FileRef::Local(PathBuf::from("./engram.bin"))
        );
    }

    #[test]
    fn shard_repo_without_path_rejected() {
        let err = parse_file_ref("unsloth/Qwen4-35B-A3B-GGUF").unwrap_err();
        assert!(err.to_string().contains(":<path>"), "{err}");
        assert!(parse_file_ref("unsloth/Qwen4-35B-A3B-GGUF:").is_err());
        for empty in [
            "hf:unsloth/Qwen4-35B-A3B-GGUF:",
            "hf:unsloth/Qwen4-35B-A3B-GGUF: ",
        ] {
            let err = parse_file_ref(empty).unwrap_err();
            assert!(err.to_string().contains(":<path>"), "{empty}: {err}");
        }
        assert!(parse_file_ref("").is_err());
    }

    #[test]
    fn parse_tag_validation() {
        assert!(validate_hf_tag("UD-Q5_K_M").is_ok());
        assert!(validate_hf_tag("Q4.0").is_ok());
        assert!(validate_hf_tag("some folder/Q4").is_err());
        assert!(validate_hf_tag("").is_err());
    }

    #[test]
    fn parse_hf_with_filename() {
        let parsed = parse_model_ref(
            "unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF:Qwen3-Coder-30B-A3B-Instruct-Q8_0.gguf",
        )
        .unwrap();
        assert_eq!(
            parsed,
            ModelRef::Hf(HfModelRef {
                repo: "unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF".to_string(),
                selector: HfSelector::File("Qwen3-Coder-30B-A3B-Instruct-Q8_0.gguf".to_string()),
            })
        );
    }

    #[test]
    fn parse_hf_prefix_for_canonical_id() {
        let parsed = parse_model_ref("hf:foo/bar:baz.gguf").unwrap();
        assert_eq!(
            parsed,
            ModelRef::Hf(HfModelRef {
                repo: "foo/bar".to_string(),
                selector: HfSelector::File("baz.gguf".to_string()),
            })
        );
    }

    #[test]
    fn parse_file_prefix_for_canonical_id() {
        let parsed = parse_model_ref("file:/tmp/test.gguf").unwrap();
        assert_eq!(parsed, ModelRef::LocalPath(PathBuf::from("/tmp/test.gguf")));
    }

    #[test]
    fn parse_relative_gguf_path() {
        let parsed = parse_model_ref("./models/Qwen3-Q8_0.gguf").unwrap();
        assert_eq!(
            parsed,
            ModelRef::LocalPath(PathBuf::from("./models/Qwen3-Q8_0.gguf"))
        );
    }

    #[test]
    fn parse_windows_abs_gguf_path() {
        let parsed = parse_model_ref("C:\\models\\Qwen3-Q8_0.gguf").unwrap();
        assert_eq!(
            parsed,
            ModelRef::LocalPath(PathBuf::from("C:\\models\\Qwen3-Q8_0.gguf"))
        );
    }

    #[test]
    fn canonical_id_helpers() {
        assert_eq!(
            canonical_id_from_hf("foo/bar", "model.gguf"),
            "hf:foo/bar:model.gguf"
        );
        assert_eq!(
            canonical_id_from_file(Path::new("/tmp/m.gguf")),
            "file:/tmp/m.gguf"
        );
    }

    #[test]
    fn parse_gguf_metadata_detects_quant_and_family() {
        let meta = parse_gguf_metadata("Qwen2.5-Coder-32B-Instruct-Q8_0.gguf");
        assert_eq!(meta.family, "Qwen2.5-Coder-32B-Instruct");
        assert_eq!(meta.quant, "Q8_0");

        let unknown = parse_gguf_metadata("model.gguf");
        assert_eq!(unknown.family, "model");
        assert_eq!(unknown.quant, "unknown");
    }

    /// Requires network access. Run with:
    /// `cargo test -p querymt-provider-common -- --ignored discover_mmproj`
    #[test]
    #[ignore]
    fn discover_mmproj_qwen3vl() {
        let result = discover_mmproj_in_hf_repo("unsloth/Qwen3-VL-8B-Instruct-GGUF", None);
        assert!(result.is_ok(), "API call failed: {:?}", result.err());
        let file = result.unwrap();
        assert_eq!(file.as_deref(), Some("mmproj-F16.gguf"));
    }

    #[test]
    #[ignore]
    fn discover_mmproj_text_only_repo() {
        // A text-only repo should return None
        let result = discover_mmproj_in_hf_repo("bartowski/Qwen2.5-Coder-32B-Instruct-GGUF", None);
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());
    }

    #[test]
    fn documented_model_references_parse() {
        let docs = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/docs/core/available-providers.md");
        // Not available when the crate is built outside the repository.
        let Ok(text) = std::fs::read_to_string(&docs) else {
            return;
        };
        let section = text
            .split("#### Model references")
            .nth(1)
            .expect("docs have a `Model references` section")
            .split("\n#### ")
            .next()
            .unwrap();
        let references: Vec<&str> = section
            .lines()
            .filter_map(|line| line.trim().strip_prefix("model = \""))
            .filter_map(|rest| rest.split('"').next())
            .collect();
        assert_eq!(references.len(), 4, "{references:?}");
        for reference in &references {
            parse_model_ref(reference).unwrap_or_else(|e| panic!("{reference}: {e}"));
        }
        assert!(matches!(
            parse_model_ref(references[0]),
            Ok(ModelRef::LocalPath(_))
        ));
        for explicit in &references[1..3] {
            assert!(
                matches!(
                    parse_model_ref(explicit),
                    Ok(ModelRef::Hf(HfModelRef {
                        selector: HfSelector::File(f), ..
                    })) if f == "Q8_0/Qwen4-35B-A3B-Q8_0.gguf"
                ),
                "{explicit}"
            );
        }
        assert!(matches!(
            parse_model_ref(references[3]),
            Ok(ModelRef::Hf(HfModelRef {
                selector: HfSelector::Tag(t), ..
            })) if t == "UD-Q5_K_M"
        ));
    }

    /// Lay out `<cache>/models--<owner>--<name>/snapshots/<sha>/<relative>` with `bytes` bytes.
    fn cache_file(cache: &Path, repo_dir: &str, relative: &str, bytes: usize) {
        let path = cache
            .join(repo_dir)
            .join("snapshots")
            .join("c0ffee")
            .join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![0u8; bytes]).unwrap();
    }

    #[test]
    fn cached_model_in_a_subfolder_is_listed_by_its_path() {
        let cache = tempfile::tempdir().unwrap();
        cache_file(
            cache.path(),
            "models--unsloth--Qwen4-35B-A3B-GGUF",
            "Q8_0/Qwen4-35B-A3B-Q8_0.gguf",
            8,
        );
        cache_file(
            cache.path(),
            "models--unsloth--Qwen4-35B-A3B-GGUF",
            "README.md",
            1,
        );
        let models = list_cached_gguf_models_in(cache.path()).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].repo, "unsloth/Qwen4-35B-A3B-GGUF");
        assert_eq!(models[0].filename, "Q8_0/Qwen4-35B-A3B-Q8_0.gguf");
        assert!(models[0].path.ends_with("Q8_0/Qwen4-35B-A3B-Q8_0.gguf"));
        assert_eq!(
            canonical_id_from_hf(&models[0].repo, &models[0].filename),
            "hf:unsloth/Qwen4-35B-A3B-GGUF:Q8_0/Qwen4-35B-A3B-Q8_0.gguf"
        );
    }

    #[test]
    fn cached_split_model_is_listed_once() {
        let cache = tempfile::tempdir().unwrap();
        let repo_dir = "models--unsloth--Qwen4-35B-A3B-GGUF";
        let part1 = "UD-Q5_K_M/Qwen4-35B-A3B-UD-Q5_K_M-00001-of-00002.gguf";
        let part2 = "UD-Q5_K_M/Qwen4-35B-A3B-UD-Q5_K_M-00002-of-00002.gguf";
        cache_file(cache.path(), repo_dir, part1, 10);
        cache_file(cache.path(), repo_dir, part2, 5);
        let models = list_cached_gguf_models_in(cache.path()).unwrap();
        assert_eq!(models.len(), 1, "{models:?}");
        assert_eq!(models[0].filename, part1);
        assert_eq!(
            models[0].size_bytes, 15,
            "sizes of the parts present are summed"
        );
    }

    #[test]
    fn cached_later_part_without_its_first_part_is_not_listed() {
        let cache = tempfile::tempdir().unwrap();
        cache_file(
            cache.path(),
            "models--o--r-GGUF",
            "m-00002-of-00002.gguf",
            5,
        );
        assert!(list_cached_gguf_models_in(cache.path()).unwrap().is_empty());
    }

    #[test]
    fn split_model_reports_its_quantization() {
        let meta = parse_gguf_metadata("Qwen4-35B-A3B-UD-Q5_K_M-00001-of-00002.gguf");
        assert_eq!(meta.quant, "Q5_K_M");
        assert_eq!(meta.family, "Qwen4-35B-A3B-UD");
        let meta = parse_gguf_metadata("UD-Q5_K_M/Qwen4-35B-A3B-UD-Q5_K_M-00001-of-00002.gguf");
        assert_eq!(meta.quant, "Q5_K_M");
        assert_eq!(meta.family, "Qwen4-35B-A3B-UD");
    }

    #[test]
    fn hf_hub_offline_reads_true_values_as_huggingface_hub_does() {
        for value in ["1", "on", "YES", "True"] {
            assert!(is_true(value), "{value}");
        }
        for value in ["", "0", "false", "off", " 1"] {
            assert!(!is_true(value), "{value}");
        }
    }

    #[test]
    fn mmproj_preference_picks_f16_then_the_first() {
        let files = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(
            pick_mmproj(files(&[
                "m.gguf",
                "mmproj-Q8_0.gguf",
                "sub/mmproj-F16.gguf"
            ])),
            Some("sub/mmproj-F16.gguf".to_string())
        );
        assert_eq!(
            pick_mmproj(files(&["mmproj-Q8_0.gguf", "MMPROJ-Q4.gguf"])),
            Some("mmproj-Q8_0.gguf".to_string())
        );
        assert_eq!(pick_mmproj(files(&["m.gguf", "mmproj.txt"])), None);
    }
}
