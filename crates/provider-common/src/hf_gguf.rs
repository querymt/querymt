//! Resolution of Hugging Face GGUF model references into local files.
//!
//! A `File` selector names a file in the repository. A `Tag` selector (a quantization tag such
//! as `UD-Q5_K_M`) is resolved by Hugging Face itself: `GET <endpoint>/v2/<repo>/manifests/<tag>`
//! answers, for a llama.cpp client, with the GGUF file the tag names. Nothing here derives a file
//! name from a repository name or matches a tag against a listing.
//!
//! A model split into parts (`<name>-00001-of-00002.gguf`) is expanded to all of its parts, pinned
//! to one repository commit, and loaded from its first part.

use crate::{
    HfFileRef, HfModelRef, HfSelector, ModelRefError, ProgressCallback, download_hf_file_sync,
    model_repository_sync, validate_hf_tag,
};
use hf_hub::HFClient;
use log::{debug, info, warn};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const DEFAULT_HF_ENDPOINT: &str = "https://huggingface.co";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The files of a resolved Hugging Face model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HfModelFiles {
    pub repo: String,
    /// Repository commit the parts are pinned to. `None` for a single file that is not pinned.
    pub revision: Option<String>,
    /// Repository-relative paths. `files[0]` is the file the model is loaded from.
    pub files: Vec<String>,
}

/// `(prefix, index, total)` of a path named `<prefix>-<index>-of-<total>.gguf` with five-digit
/// `index` and `total`.
pub(crate) fn split_part_info(path: &str) -> Option<(&str, u32, u32)> {
    const TAIL: usize = "-00001-of-00002".len();
    let stem = path.strip_suffix(".gguf")?;
    let tail = stem.get(stem.len().checked_sub(TAIL)?..)?;
    // Compare bytes, not `str` slices: a non-ASCII name must not hit a char boundary panic.
    let bytes = tail.as_bytes();
    let digits = |b: &[u8]| {
        b.iter()
            .all(u8::is_ascii_digit)
            .then(|| b.iter().fold(0u32, |n, d| n * 10 + u32::from(d - b'0')))
    };
    if bytes[0] != b'-' || &bytes[6..10] != b"-of-" {
        return None;
    }
    let index = digits(&bytes[1..6])?;
    let total = digits(&bytes[10..15])?;
    Some((&stem[..stem.len() - TAIL], index, total))
}

/// The parts of the model `path` belongs to, in order: `<name>-00001-of-<n>.gguf` to
/// `<name>-<n>-of-<n>.gguf` for a split name, the path itself otherwise.
pub fn split_parts(path: &str) -> Vec<String> {
    match split_part_info(path) {
        Some((prefix, index, total)) if index >= 1 && index <= total => (1..=total)
            .map(|i| format!("{prefix}-{i:05}-of-{total:05}.gguf"))
            .collect(),
        _ => vec![path.to_string()],
    }
}

/// Whether the file has the name of a part of a split GGUF.
pub fn is_split_gguf(path: &str) -> bool {
    split_part_info(path).is_some()
}

/// True for a part of a split model other than the first.
pub(crate) fn is_later_part(path: &str) -> bool {
    matches!(split_part_info(path), Some((_, index, _)) if index != 1)
}

/// Commit and files of a repository.
#[derive(Debug, Clone)]
pub(crate) struct RepoListing {
    pub sha: Option<String>,
    pub files: Vec<String>,
}

/// Seam for the one repository lookup resolution needs.
pub(crate) trait RepoLookup {
    fn lookup(&self, repo: &str) -> Result<RepoListing, String>;

    /// Whether nothing may ask the Hub ([`crate::hf_hub_offline`]): resolution then uses only
    /// what the machine remembers and the files come from the cache.
    fn offline(&self) -> bool {
        false
    }

    /// Offline: the commit the local cache records for the repository's default branch.
    fn cached_default_commit(&self, _repo: &str) -> Option<String> {
        None
    }
}

/// Lookup under `HF_HUB_OFFLINE`: never asks the Hub.
struct OfflineLookup;

impl RepoLookup for OfflineLookup {
    fn lookup(&self, _repo: &str) -> Result<RepoListing, String> {
        Err(crate::offline_error("the repository listing"))
    }

    fn offline(&self) -> bool {
        true
    }

    fn cached_default_commit(&self, repo: &str) -> Option<String> {
        crate::hf_files::cached_commit(&hf_hub::resolve_cache_dir(), repo, "main")
    }
}

/// Production lookup: one `hf-hub` `info()` call.
struct HubLookup;

impl RepoLookup for HubLookup {
    fn lookup(&self, repo: &str) -> Result<RepoListing, String> {
        let client = HFClient::builder()
            .build_sync()
            .map_err(|e| e.to_string())?;
        let info = model_repository_sync(&client, repo)
            .info()
            .send()
            .map_err(|e| e.to_string())?;
        Ok(RepoListing {
            sha: info.sha,
            files: info
                .siblings
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.rfilename)
                .collect(),
        })
    }
}

/// Token in `hf-hub`'s order: none when `HF_HUB_DISABLE_IMPLICIT_TOKEN` is set, else `HF_TOKEN`,
/// the file named by `HF_TOKEN_PATH`, then `<hf_home>/token`.
fn resolve_token(get: &dyn Fn(&str) -> Option<String>, hf_home: &Path) -> Option<String> {
    let non_empty = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if get("HF_HUB_DISABLE_IMPLICIT_TOKEN").is_some_and(|v| !v.is_empty()) {
        return None;
    }
    if let Some(token) = non_empty(get("HF_TOKEN")) {
        return Some(token);
    }
    if let Some(path) = get("HF_TOKEN_PATH")
        && let Some(token) = non_empty(std::fs::read_to_string(path).ok())
    {
        return Some(token);
    }
    non_empty(std::fs::read_to_string(hf_home.join("token")).ok())
}

/// Remembered answer of a tag resolution.
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    files: Vec<String>,
    revision: Option<String>,
    /// Written by a `first_part_only` resolution of a split model: only the first part was
    /// checked and the parts need not share a commit, so a full-model request must not reuse it.
    #[serde(default)]
    partial: bool,
}

fn record_path(dir: &Path, repo: &str, tag: &str) -> PathBuf {
    dir.join(repo.replace('/', "--"))
        .join(format!("{tag}.json"))
}

fn read_record(dir: Option<&Path>, repo: &str, tag: &str) -> Option<Record> {
    let text = std::fs::read_to_string(record_path(dir?, repo, tag)).ok()?;
    let record: Record = serde_json::from_str(&text).ok()?;
    (!record.files.is_empty()).then_some(record)
}

fn write_record(dir: &Path, repo: &str, tag: &str, record: &Record) -> std::io::Result<()> {
    let path = record_path(dir, repo, tag);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Unique per write: concurrent resolutions in one process must not share a temporary file.
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp-{}-{n}", std::process::id()));
    let json = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// `GET <endpoint>/v2/<repo>/manifests/<tag>`. `Ok((status, body))` for any HTTP response,
/// `Err` when the request got no response (connect, DNS, timeout).
fn request_manifest(
    endpoint: &str,
    token: Option<&str>,
    repo: &str,
    tag: &str,
) -> Result<(u16, String), String> {
    let url = format!(
        "{}/v2/{repo}/manifests/{tag}",
        endpoint.trim_end_matches('/')
    );
    // reqwest's blocking client must not be created or dropped on an async runtime thread.
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let client = reqwest::blocking::Client::builder()
                    .user_agent(concat!("qmt-llama-cpp/", env!("CARGO_PKG_VERSION")))
                    .connect_timeout(CONNECT_TIMEOUT)
                    .timeout(REQUEST_TIMEOUT)
                    .build()
                    .map_err(|e| e.to_string())?;
                let mut request = client
                    .get(&url)
                    .header(reqwest::header::ACCEPT, "application/json");
                if let Some(token) = token {
                    request = request.bearer_auth(token);
                }
                let response = request.send().map_err(|e| e.to_string())?;
                let status = response.status().as_u16();
                // A 200 whose body cannot be read (cut off, timed out) carries no answer: treat it
                // like a timeout so a remembered answer can be used. For an error status the
                // status alone decides, so an unreadable body only loses Hugging Face's message.
                let body = match response.text() {
                    Ok(body) => body,
                    Err(e) if status == 200 => {
                        return Err(format!("reading the answer failed: {e}"));
                    }
                    Err(_) => String::new(),
                };
                Ok((status, body))
            })
            .join()
            .unwrap_or_else(|_| Err("manifest request panicked".to_string()))
    })
}

/// Expand `file` to its parts and pin them to one repository commit.
///
/// A split model needs the pin: every part must come from the same commit, so a failed lookup,
/// or one without a commit, is an error unless `remembered` supplies the commit an earlier
/// resolution pinned. Every part must exist in the repository. A single file is pinned only when
/// `pin_single` is set, and best effort: without a commit it stays unpinned.
///
/// With `first_part_only` only the first part is loaded (the model's other files are replaced by
/// the configured shards), so only that part must exist and the parts need no common commit.
fn expand_and_pin(
    repo: &str,
    file: &str,
    lookup: &dyn RepoLookup,
    pin_single: bool,
    remembered: Option<&str>,
    first_part_only: bool,
) -> Result<HfModelFiles, ModelRefError> {
    let files = split_parts(file);
    let split = files.len() > 1;
    let loaded = if first_part_only { 1 } else { files.len() };
    let mut revision = None;
    // Offline the parts come from the cache: read the commit of the default branch once and
    // fetch every part from that snapshot, so a branch pointer that moves between two parts
    // cannot mix commits. A remembered pin (a tag's record) is used as it is.
    if split && lookup.offline() {
        revision = remembered
            .map(str::to_string)
            .or_else(|| lookup.cached_default_commit(repo));
    }
    if (split || pin_single) && !lookup.offline() {
        match lookup.lookup(repo) {
            Ok(listing) => {
                if split
                    && let Some(missing) =
                        files[..loaded].iter().find(|f| !listing.files.contains(f))
                {
                    return Err(ModelRefError::Download(format!(
                        "part '{missing}' of the split model '{file}' is not in {repo}"
                    )));
                }
                revision = listing.sha.filter(|sha| !sha.is_empty());
                if revision.is_none() {
                    warn!("{repo} reported no commit to pin '{file}' to");
                }
            }
            Err(err) => {
                warn!("could not look up {repo} to pin '{file}': {err}");
            }
        }
        if revision.is_none() {
            revision = remembered.map(str::to_string);
        }
        if loaded > 1 && revision.is_none() {
            return Err(ModelRefError::Download(format!(
                "could not pin the parts of the split model '{file}' of {repo} to one commit; \
                 try again when Hugging Face can be reached"
            )));
        }
    }
    Ok(HfModelFiles {
        repo: repo.to_string(),
        revision,
        files,
    })
}

fn validate_repo(repo: &str) -> Result<(), ModelRefError> {
    let ok = repo.split('/').count() == 2
        && repo.split('/').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        });
    if ok {
        Ok(())
    } else {
        Err(ModelRefError::Invalid(format!(
            "invalid Hugging Face repository '{repo}': expected <owner>/<repo>"
        )))
    }
}

fn manifest_error_message(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
        .unwrap_or_else(|| body.trim().to_string())
}

fn rejected_tag_error(repo: &str, tag: &str, body: &str, lookup: &dyn RepoLookup) -> ModelRefError {
    let mut message = format!(
        "Hugging Face rejected the tag '{tag}' for {repo}: {}.",
        manifest_error_message(body)
    );
    if let Ok(listing) = lookup.lookup(repo) {
        let mut ggufs: Vec<&String> = listing
            .files
            .iter()
            .filter(|f| f.ends_with(".gguf") && !is_later_part(f))
            .collect();
        ggufs.sort();
        if !ggufs.is_empty() {
            message.push_str(&format!(" GGUF files in {repo}:"));
            for file in ggufs {
                message.push_str(&format!("\n  {file}"));
            }
        }
    }
    message.push_str("\nTo load a specific file, use `<repo>:<path>.gguf`.");
    ModelRefError::Invalid(message)
}

fn resolve_core(
    model: &HfModelRef,
    endpoint: &str,
    token: Option<&str>,
    records: Option<&Path>,
    lookup: &dyn RepoLookup,
    first_part_only: bool,
) -> Result<HfModelFiles, ModelRefError> {
    let repo = model.repo.as_str();
    let tag = match &model.selector {
        HfSelector::File(file) => {
            return expand_and_pin(repo, file, lookup, false, None, first_part_only);
        }
        HfSelector::Tag(tag) => tag.as_str(),
    };
    validate_hf_tag(tag)?;
    validate_repo(repo)?;

    // The answer remembered from an earlier resolution, when Hugging Face cannot answer now.
    let remembered_answer = |err: String| match read_record(records, repo, tag)
        .filter(|record| first_part_only || !record.partial)
    {
        Some(record) => {
            info!(
                "Hugging Face could not be reached ({err}); using the remembered answer for {repo}:{tag}"
            );
            Ok(HfModelFiles {
                repo: repo.to_string(),
                revision: record.revision,
                files: record.files,
            })
        }
        None => Err(ModelRefError::Download(format!(
            "Hugging Face could not be reached ({err}) and the tag '{tag}' of {repo} \
             has not been resolved before on this machine"
        ))),
    };
    if lookup.offline() {
        return remembered_answer(crate::offline_error("the tag"));
    }
    let (status, body) = match request_manifest(endpoint, token, repo, tag) {
        Ok(answer) => answer,
        Err(err) => return remembered_answer(err),
    };

    match status {
        200 => {}
        400 => return Err(rejected_tag_error(repo, tag, &body, lookup)),
        401 | 404 => {
            return Err(ModelRefError::Invalid(format!(
                "Hugging Face repository {repo} does not exist or needs access (status {status}); \
                 set HF_TOKEN to a token that can read it"
            )));
        }
        other => {
            return Err(ModelRefError::Download(format!(
                "Hugging Face answered status {other} when resolving the tag '{tag}' of {repo}"
            )));
        }
    }

    let rfilename = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.pointer("/ggufFile/rfilename")
                .and_then(|f| f.as_str())
                .map(str::to_string)
        })
        .filter(|f| !f.is_empty());
    let Some(rfilename) = rfilename else {
        return Err(ModelRefError::Download(format!(
            "Hugging Face named no GGUF file for the tag '{tag}' of {repo}"
        )));
    };

    // The commit an earlier resolution pinned the same files to, for when the lookup fails.
    let previous = read_record(records, repo, tag);
    let remembered = previous
        .as_ref()
        .filter(|record| first_part_only || !record.partial)
        .filter(|record| record.files == split_parts(&rfilename))
        .and_then(|record| record.revision.clone());
    let resolved = expand_and_pin(
        repo,
        &rfilename,
        lookup,
        true,
        remembered.as_deref(),
        first_part_only,
    )?;
    if let Some(dir) = records {
        // A full record for the same files at the same commit stays full: that earlier
        // resolution already checked every part at this commit.
        let keeps_full = previous.as_ref().is_some_and(|prev| {
            !prev.partial
                && prev.files == resolved.files
                && prev.revision.is_some()
                && prev.revision == resolved.revision
        });
        let record = Record {
            files: resolved.files.clone(),
            revision: resolved.revision.clone(),
            partial: first_part_only && resolved.files.len() > 1 && !keeps_full,
        };
        if let Err(err) = write_record(dir, repo, tag, &record) {
            warn!("could not remember the resolution of {repo}:{tag}: {err}");
        }
    }
    info!(
        "Resolved {repo}:{tag} to {} ({} parts)",
        resolved.files[0],
        resolved.files.len()
    );
    Ok(resolved)
}

/// Resolve a Hugging Face model reference to the files it names, without downloading them.
///
/// A `File` selector is not sent to Hugging Face. A `Tag` selector is resolved with
/// `GET <HF_ENDPOINT>/v2/<repo>/manifests/<tag>` and the answer's `ggufFile.rfilename` is used
/// unchanged. When that request gets no HTTP response, the answer remembered from an earlier
/// resolution is used.
///
/// With `first_part_only` only the first part of a split model is validated (it must exist), as
/// the caller loads just that part; see [`HfModelFiles::first_part_only`].
///
/// `revision` pins the files to that branch, tag or commit: a `File` selector is then not sent
/// to Hugging Face at all. A quantization tag cannot be pinned: Hugging Face's manifest endpoint
/// resolves a tag only at the repository's default branch, so the file it names, and its split
/// parts, may not exist at `revision`; a tag with a revision is refused. With `HF_HUB_OFFLINE`
/// ([`crate::hf_hub_offline`]) nothing asks the Hub: a tag uses its remembered answer.
pub fn resolve_hf_model(
    model: &HfModelRef,
    first_part_only: bool,
    revision: Option<&str>,
) -> Result<HfModelFiles, ModelRefError> {
    match (revision, &model.selector) {
        (Some(revision), HfSelector::File(file)) => {
            return Ok(HfModelFiles {
                repo: model.repo.clone(),
                revision: Some(revision.to_string()),
                files: split_parts(file),
            });
        }
        (Some(revision), HfSelector::Tag(tag)) => {
            return Err(tag_with_revision(model, tag, revision));
        }
        (None, _) => {}
    }
    let endpoint = std::env::var("HF_ENDPOINT")
        .ok()
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| DEFAULT_HF_ENDPOINT.to_string());
    let token = resolve_token(&|key| std::env::var(key).ok(), &hf_hub::hf_home());
    let records = dirs::cache_dir().map(|d| d.join("querymt").join("hf-gguf-tags"));
    let lookup: &dyn RepoLookup = if crate::hf_hub_offline() {
        &OfflineLookup
    } else {
        &HubLookup
    };
    resolve_core(
        model,
        &endpoint,
        token.as_deref(),
        records.as_deref(),
        lookup,
        first_part_only,
    )
}

fn tag_with_revision(model: &HfModelRef, tag: &str, revision: &str) -> ModelRefError {
    let repo = &model.repo;
    ModelRefError::Invalid(format!(
        "the quantization tag '{tag}' of {repo} cannot be fetched at revision '{revision}': \
         Hugging Face resolves tags only at the default branch. Name the file instead \
         ({repo}:<path>.gguf) to pin it, or unset `revision`"
    ))
}

/// Fetch every file of `files` in order with `fetch`, all at `files.revision`. Returns the path of
/// the first part.
fn download_core(
    files: &HfModelFiles,
    fetch: &mut dyn FnMut(&HfFileRef) -> Result<PathBuf, ModelRefError>,
) -> Result<PathBuf, ModelRefError> {
    let mut first = None;
    for file in &files.files {
        let mut file_ref = HfFileRef::new(&files.repo, file);
        file_ref.revision.clone_from(&files.revision);
        let path = fetch(&file_ref).map_err(|err| {
            ModelRefError::Download(format!(
                "failed to fetch '{file}' from {}: {err}",
                files.repo
            ))
        })?;
        first.get_or_insert(path);
    }
    first
        .ok_or_else(|| ModelRefError::Invalid(format!("no model file resolved for {}", files.repo)))
}

/// Download all files of a resolved model, one after another, and return the path of the first.
/// `progress` makes the callback for one file from its label `<file name> (<i>/<n>)`.
pub fn download_hf_model_sync(
    files: &HfModelFiles,
    progress: impl Fn(&str) -> ProgressCallback,
) -> Result<PathBuf, ModelRefError> {
    let total = files.files.len();
    let mut done = 0;
    let path = download_core(files, &mut |file_ref| {
        done += 1;
        let name = file_ref.file.rsplit('/').next().unwrap_or(&file_ref.file);
        debug!("downloading {} ({done}/{total})", file_ref.file);
        download_hf_file_sync(file_ref, progress(&format!("{name} ({done}/{total})")))
    })?;
    Ok(path)
}

impl HfModelFiles {
    /// Only the first part of the model: `files[0]`, at the same repository and pinned revision.
    ///
    /// Used when extra files (llama.cpp `--shard`) replace the later parts of a split model.
    pub fn first_part_only(&self) -> HfModelFiles {
        HfModelFiles {
            repo: self.repo.clone(),
            revision: self.revision.clone(),
            files: self.files.iter().take(1).cloned().collect(),
        }
    }
}

/// Download only the first part of a resolved model, at its pinned revision, and return its path.
/// The other parts are not fetched. `progress` is as for [`download_hf_model_sync`].
pub fn download_hf_first_part_sync(
    files: &HfModelFiles,
    progress: impl Fn(&str) -> ProgressCallback,
) -> Result<PathBuf, ModelRefError> {
    download_hf_model_sync(&files.first_part_only(), progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    const REPO: &str = "unsloth/Qwen4-35B-A3B-GGUF";
    const PART1: &str = "UD-Q5_K_M/Qwen4-35B-A3B-UD-Q5_K_M-00001-of-00002.gguf";
    const PART2: &str = "UD-Q5_K_M/Qwen4-35B-A3B-UD-Q5_K_M-00002-of-00002.gguf";

    /// Loopback HTTP server that answers each connection with the next canned response (the last
    /// one repeats) and records the raw requests. With no responses it still records connections.
    struct MockHf {
        endpoint: String,
        stop: Arc<AtomicBool>,
        requests: Arc<Mutex<Vec<String>>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl MockHf {
        fn start(responses: Vec<(u16, String)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let stop = Arc::new(AtomicBool::new(false));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let (stop2, requests2) = (Arc::clone(&stop), Arc::clone(&requests));
            let handle = std::thread::spawn(move || {
                let mut served = 0usize;
                while !stop2.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            stream
                                .set_read_timeout(Some(Duration::from_secs(2)))
                                .unwrap();
                            let mut raw = Vec::new();
                            let mut buf = [0u8; 1024];
                            while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                                match stream.read(&mut buf) {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => raw.extend_from_slice(&buf[..n]),
                                }
                            }
                            requests2
                                .lock()
                                .unwrap()
                                .push(String::from_utf8_lossy(&raw).into_owned());
                            if let Some((status, body)) =
                                responses.get(served.min(responses.len().saturating_sub(1)))
                            {
                                let reply = format!(
                                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = stream.write_all(reply.as_bytes());
                            }
                            served += 1;
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
            });
            Self {
                endpoint,
                stop,
                requests,
                handle: Some(handle),
            }
        }

        fn answering(status: u16, body: &str) -> Self {
            Self::start(vec![(status, body.to_string())])
        }

        fn answering_file(rfilename: &str) -> Self {
            Self::answering(
                200,
                &format!(r#"{{"ggufFile":{{"rfilename":"{rfilename}"}}}}"#),
            )
        }

        /// Stop the server and return the raw requests it received.
        fn finish(mut self) -> Vec<String> {
            self.stop.store(true, Ordering::SeqCst);
            self.handle.take().unwrap().join().unwrap();
            self.requests.lock().unwrap().clone()
        }
    }

    /// An endpoint where nothing listens: the request gets no HTTP response.
    fn unreachable_endpoint() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        endpoint
    }

    struct FakeLookup {
        listing: Result<RepoListing, String>,
        calls: Cell<usize>,
    }

    impl FakeLookup {
        fn with(sha: &str, files: &[&str]) -> Self {
            Self {
                listing: Ok(RepoListing {
                    sha: Some(sha.to_string()),
                    files: files.iter().map(|f| f.to_string()).collect(),
                }),
                calls: Cell::new(0),
            }
        }

        fn failing() -> Self {
            Self {
                listing: Err("listing failed".to_string()),
                calls: Cell::new(0),
            }
        }
    }

    impl RepoLookup for FakeLookup {
        fn lookup(&self, _repo: &str) -> Result<RepoListing, String> {
            self.calls.set(self.calls.get() + 1);
            self.listing.clone()
        }
    }

    fn tag_ref(repo: &str, tag: &str) -> HfModelRef {
        HfModelRef {
            repo: repo.to_string(),
            selector: HfSelector::Tag(tag.to_string()),
        }
    }

    fn file_ref(repo: &str, file: &str) -> HfModelRef {
        HfModelRef {
            repo: repo.to_string(),
            selector: HfSelector::File(file.to_string()),
        }
    }

    fn resolve_tag(
        endpoint: &str,
        records: Option<&Path>,
        lookup: &dyn RepoLookup,
        tag: &str,
    ) -> Result<HfModelFiles, ModelRefError> {
        resolve_core(&tag_ref(REPO, tag), endpoint, None, records, lookup, false)
    }

    fn error_text(result: Result<HfModelFiles, ModelRefError>) -> String {
        result.expect_err("expected an error").to_string()
    }

    #[test]
    fn split_parts_expands_a_split_name() {
        assert_eq!(
            split_parts("Q8_0/model-Q8_0-00002-of-00003.gguf"),
            vec![
                "Q8_0/model-Q8_0-00001-of-00003.gguf",
                "Q8_0/model-Q8_0-00002-of-00003.gguf",
                "Q8_0/model-Q8_0-00003-of-00003.gguf",
            ]
        );
        assert_eq!(split_parts("model-Q8_0.gguf"), vec!["model-Q8_0.gguf"]);
        assert_eq!(split_parts("model-1-of-3.gguf"), vec!["model-1-of-3.gguf"]);
        assert_eq!(
            split_parts("model-00004-of-00003.gguf"),
            vec!["model-00004-of-00003.gguf"]
        );
        assert_eq!(split_parts("é.gguf"), vec!["é.gguf"]);
        // A multi-byte character across the `-of-` position must not panic.
        assert_eq!(
            split_parts("x-0000éf-000000.gguf"),
            vec!["x-0000éf-000000.gguf"]
        );
        assert!(!is_later_part("x-0000éf-000000.gguf"));
    }

    #[test]
    fn token_order_follows_hf_hub() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("token"), "from_home\n").unwrap();
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(
            resolve_token(&env(&[("HF_TOKEN", "env")]), home.path()).as_deref(),
            Some("env")
        );
        assert_eq!(
            resolve_token(&env(&[]), home.path()).as_deref(),
            Some("from_home")
        );
        assert_eq!(
            resolve_token(
                &env(&[("HF_TOKEN", "env"), ("HF_HUB_DISABLE_IMPLICIT_TOKEN", "1")]),
                home.path()
            ),
            None
        );
    }

    #[test]
    fn tag_request_identifies_a_llama_cpp_client_and_carries_the_token() {
        let hf = MockHf::answering_file("model-Q4_K_M.gguf");
        let answer = request_manifest(&hf.endpoint, Some("hf_abc"), REPO, "Q4_K_M").unwrap();
        assert_eq!(answer.0, 200);
        let requests = hf.finish();
        assert_eq!(requests.len(), 1);
        let raw = requests[0].to_ascii_lowercase();
        assert!(
            raw.starts_with(&format!(
                "get /v2/{}/manifests/q4_k_m ",
                REPO.to_lowercase()
            )),
            "{raw}"
        );
        let user_agent = raw
            .lines()
            .find(|l| l.starts_with("user-agent:"))
            .expect("user-agent header");
        assert!(user_agent.contains("llama-cpp"), "{user_agent}");
        assert!(raw.contains("authorization: bearer hf_abc"), "{raw}");
    }

    #[test]
    fn tag_request_without_a_token_sends_no_authorization() {
        let hf = MockHf::answering_file("model-Q4_K_M.gguf");
        request_manifest(&hf.endpoint, None, REPO, "Q4_K_M").unwrap();
        let requests = hf.finish();
        assert!(!requests[0].to_ascii_lowercase().contains("authorization"));
    }

    #[test]
    fn tag_request_goes_to_the_configured_endpoint() {
        let hf = MockHf::answering_file("model-Q4_K_M.gguf");
        // A trailing slash on the endpoint does not double up in the path.
        let endpoint = format!("{}/", hf.endpoint);
        let lookup = FakeLookup::failing();
        let files = resolve_tag(&endpoint, None, &lookup, "Q4_K_M").unwrap();
        assert_eq!(files.files, vec!["model-Q4_K_M.gguf"]);
        let requests = hf.finish();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].starts_with(&format!("GET /v2/{REPO}/manifests/Q4_K_M ")),
            "{}",
            requests[0]
        );
    }

    #[test]
    fn explicit_file_in_a_subfolder_is_fetched_as_named() {
        let hf = MockHf::start(Vec::new());
        let lookup = FakeLookup::failing();
        let model = file_ref(REPO, "Q8_0/Qwen4-35B-A3B-Q8_0.gguf");
        let files = resolve_core(&model, &hf.endpoint, None, None, &lookup, false).unwrap();
        assert_eq!(files.files, vec!["Q8_0/Qwen4-35B-A3B-Q8_0.gguf"]);
        assert_eq!(files.revision, None);
        assert!(hf.finish().is_empty(), "no tag request must be sent");
        assert_eq!(lookup.calls.get(), 0);
    }

    #[test]
    fn tag_resolves_to_a_file_in_a_subfolder() {
        let hf = MockHf::answering_file(PART1);
        let lookup = FakeLookup::with("c0ffee", &[PART1, PART2]);
        let files = resolve_tag(&hf.endpoint, None, &lookup, "UD-Q5_K_M").unwrap();
        hf.finish();
        assert_eq!(files.files, vec![PART1, PART2]);
        assert!(
            !files
                .files
                .iter()
                .any(|f| f == "Qwen4-35B-A3B-UD-Q5_K_M.gguf"),
            "the conventional root-level name must not be requested"
        );
    }

    #[test]
    fn hugging_faces_choice_is_used_for_a_partial_tag() {
        let chosen = "UD-Q4_K_XL/Qwen4-35B-A3B-UD-Q4_K_XL.gguf";
        let hf = MockHf::answering_file(chosen);
        let lookup = FakeLookup::failing();
        let files = resolve_tag(&hf.endpoint, None, &lookup, "Q4_K_XL").unwrap();
        let requests = hf.finish();
        assert!(requests[0].starts_with(&format!("GET /v2/{REPO}/manifests/Q4_K_XL ")));
        assert_eq!(files.files, vec![chosen]);
    }

    #[test]
    fn missing_part_fails_the_load() {
        let third = "Q8_0/model-Q8_0-00003-of-00003.gguf";
        let hf = MockHf::answering_file("Q8_0/model-Q8_0-00001-of-00003.gguf");
        let lookup = FakeLookup::with(
            "c0ffee",
            &[
                "Q8_0/model-Q8_0-00001-of-00003.gguf",
                "Q8_0/model-Q8_0-00002-of-00003.gguf",
            ],
        );
        let fetched = Cell::new(false);
        let result = resolve_tag(&hf.endpoint, None, &lookup, "Q8_0").and_then(|files| {
            download_core(&files, &mut |_| {
                fetched.set(true);
                Ok(PathBuf::new())
            })
        });
        hf.finish();
        let err = result.expect_err("missing part").to_string();
        assert!(err.contains(third), "{err}");
        assert!(!fetched.get(), "nothing may be fetched");
    }

    #[test]
    fn single_file_model_fetches_one_file() {
        let hf = MockHf::answering_file("Qwen2.5-Coder-32B-Instruct-Q6_K.gguf");
        let lookup = FakeLookup::failing();
        let files = resolve_tag(&hf.endpoint, None, &lookup, "Q6_K").unwrap();
        hf.finish();
        assert_eq!(
            files.revision, None,
            "a failed lookup leaves one file unpinned"
        );
        let fetched = RefCell::new(Vec::new());
        let path = download_core(&files, &mut |f| {
            fetched.borrow_mut().push(f.clone());
            Ok(PathBuf::from("/cache").join(&f.file))
        })
        .unwrap();
        assert_eq!(fetched.borrow().len(), 1);
        assert_eq!(
            path,
            PathBuf::from("/cache/Qwen2.5-Coder-32B-Instruct-Q6_K.gguf")
        );
    }

    #[test]
    fn single_file_tag_is_pinned_to_the_commit_it_is_fetched_at() {
        let hf = MockHf::answering_file("model-Q4_K_M.gguf");
        let lookup = FakeLookup::with("c0ffee", &["model-Q4_K_M.gguf"]);
        let files = resolve_tag(&hf.endpoint, None, &lookup, "Q4_K_M").unwrap();
        hf.finish();
        assert_eq!(files.revision.as_deref(), Some("c0ffee"));
        let revisions = RefCell::new(Vec::new());
        download_core(&files, &mut |f| {
            revisions.borrow_mut().push(f.revision.clone());
            Ok(PathBuf::from(&f.file))
        })
        .unwrap();
        assert_eq!(revisions.into_inner(), vec![Some("c0ffee".to_string())]);
    }

    #[test]
    fn remembered_single_file_keeps_its_commit_after_the_branch_moves() {
        let records = tempfile::tempdir().unwrap();
        let file = "model-Q4_K_M.gguf";
        let hf = MockHf::answering_file(file);
        resolve_tag(
            &hf.endpoint,
            Some(records.path()),
            &FakeLookup::with("old111", &[file]),
            "Q4_K_M",
        )
        .unwrap();
        hf.finish();

        // Hugging Face answers the tag but the repository lookup fails: the pin is kept.
        let hf = MockHf::answering_file(file);
        let files = resolve_tag(
            &hf.endpoint,
            Some(records.path()),
            &FakeLookup::failing(),
            "Q4_K_M",
        )
        .unwrap();
        hf.finish();
        assert_eq!(files.revision.as_deref(), Some("old111"));

        // The branch moved and the lookup works: the new commit replaces the pin.
        let hf = MockHf::answering_file(file);
        resolve_tag(
            &hf.endpoint,
            Some(records.path()),
            &FakeLookup::with("new222", &[file]),
            "Q4_K_M",
        )
        .unwrap();
        hf.finish();
        let offline = resolve_tag(
            &unreachable_endpoint(),
            Some(records.path()),
            &FakeLookup::failing(),
            "Q4_K_M",
        )
        .unwrap();
        assert_eq!(offline.revision.as_deref(), Some("new222"));
    }

    #[test]
    fn split_model_without_a_commit_is_an_error() {
        let hf = MockHf::answering_file(PART1);
        let err = error_text(resolve_tag(
            &hf.endpoint,
            None,
            &FakeLookup::failing(),
            "UD-Q5_K_M",
        ));
        hf.finish();
        assert!(err.contains("one commit") && err.contains(PART1), "{err}");

        let no_sha = FakeLookup {
            listing: Ok(RepoListing {
                sha: None,
                files: vec![PART1.to_string(), PART2.to_string()],
            }),
            calls: Cell::new(0),
        };
        let hf = MockHf::answering_file(PART1);
        let err = error_text(resolve_tag(&hf.endpoint, None, &no_sha, "UD-Q5_K_M"));
        hf.finish();
        assert!(err.contains("one commit"), "{err}");

        let model = file_ref(REPO, PART2);
        let err = resolve_core(
            &model,
            &unreachable_endpoint(),
            None,
            None,
            &FakeLookup::failing(),
            false,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("one commit"), "{err}");
    }

    #[test]
    fn split_model_with_a_failed_lookup_uses_the_pinned_record() {
        let records = tempfile::tempdir().unwrap();
        let hf = MockHf::answering_file(PART1);
        let lookup = FakeLookup::with("c0ffee", &[PART1, PART2]);
        resolve_tag(&hf.endpoint, Some(records.path()), &lookup, "UD-Q5_K_M").unwrap();
        hf.finish();

        let hf = MockHf::answering_file(PART1);
        let files = resolve_tag(
            &hf.endpoint,
            Some(records.path()),
            &FakeLookup::failing(),
            "UD-Q5_K_M",
        )
        .unwrap();
        hf.finish();
        assert_eq!(files.revision.as_deref(), Some("c0ffee"));
        assert_eq!(files.files, vec![PART1, PART2]);

        // The record still holds the pin.
        let offline = resolve_tag(
            &unreachable_endpoint(),
            Some(records.path()),
            &FakeLookup::failing(),
            "UD-Q5_K_M",
        )
        .unwrap();
        assert_eq!(offline.revision.as_deref(), Some("c0ffee"));
    }

    #[test]
    fn concurrent_record_writes_do_not_share_a_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            for i in 0..8 {
                let dir = dir.path();
                scope.spawn(move || {
                    for _ in 0..25 {
                        let record = Record {
                            files: vec![format!("model-{i}.gguf")],
                            revision: None,
                            partial: false,
                        };
                        write_record(dir, REPO, "Q4_K_M", &record).unwrap();
                    }
                });
            }
        });
        assert!(read_record(Some(dir.path()), REPO, "Q4_K_M").is_some());
        let entries = std::fs::read_dir(dir.path().join(REPO.replace('/', "--")))
            .unwrap()
            .count();
        assert_eq!(entries, 1, "no temporary file may be left behind");
    }

    #[test]
    fn resolved_split_model_fetches_every_part() {
        let hf = MockHf::answering_file(PART1);
        let lookup = FakeLookup::with("c0ffee", &[PART1, PART2]);
        let files = resolve_tag(&hf.endpoint, None, &lookup, "UD-Q5_K_M").unwrap();
        hf.finish();
        assert_eq!(files.revision.as_deref(), Some("c0ffee"));
        let fetched = RefCell::new(Vec::new());
        let path = download_core(&files, &mut |f| {
            fetched.borrow_mut().push(f.clone());
            Ok(PathBuf::from("/snap/c0ffee").join(&f.file))
        })
        .unwrap();
        let fetched = fetched.into_inner();
        assert_eq!(
            fetched.iter().map(|f| f.file.as_str()).collect::<Vec<_>>(),
            vec![PART1, PART2]
        );
        assert!(
            fetched
                .iter()
                .all(|f| f.revision.as_deref() == Some("c0ffee") && f.repo == REPO)
        );
        assert_eq!(path, PathBuf::from("/snap/c0ffee").join(PART1));
    }

    #[test]
    fn explicit_reference_to_a_later_part_loads_the_whole_model() {
        let parts: Vec<String> = (1..=3)
            .map(|i| format!("Q8_0/model-Q8_0-{i:05}-of-00003.gguf"))
            .collect();
        let listing: Vec<&str> = parts.iter().map(String::as_str).collect();
        let lookup = FakeLookup::with("abc123", &listing);
        let model = file_ref("owner/repo-GGUF", "Q8_0/model-Q8_0-00002-of-00003.gguf");
        let files =
            resolve_core(&model, &unreachable_endpoint(), None, None, &lookup, false).unwrap();
        assert_eq!(files.files, parts);
        assert_eq!(files.revision.as_deref(), Some("abc123"));
        let path =
            download_core(&files, &mut |f| Ok(PathBuf::from("/snap").join(&f.file))).unwrap();
        assert_eq!(
            path,
            PathBuf::from("/snap/Q8_0/model-Q8_0-00001-of-00003.gguf")
        );
    }

    /// Run `download_core` on the first part of `files` with a fake fetch; returns the requested
    /// `(file, revision)` pairs and the returned path.
    fn fetch_first_part(files: &HfModelFiles) -> (Vec<(String, Option<String>)>, PathBuf) {
        let requested = RefCell::new(Vec::new());
        let path = download_core(&files.first_part_only(), &mut |f| {
            requested
                .borrow_mut()
                .push((f.file.clone(), f.revision.clone()));
            Ok(PathBuf::from("/snap").join(&f.file))
        })
        .unwrap();
        (requested.into_inner(), path)
    }

    #[test]
    fn shards_replace_the_later_split_parts() {
        // A tag that resolves to a split model; the engram shard is fetched separately by the
        // caller, so the model itself only needs its first part.
        let hf = MockHf::answering_file(PART1);
        let lookup = FakeLookup::with("abc123", LISTING);
        let files = resolve_core(
            &tag_ref(REPO, "UD-Q5_K_M"),
            &hf.endpoint,
            None,
            None,
            &lookup,
            false,
        )
        .unwrap();
        hf.finish();
        assert_eq!(files.files, vec![PART1.to_string(), PART2.to_string()]);

        let (requested, path) = fetch_first_part(&files);
        assert_eq!(
            requested,
            vec![(PART1.to_string(), Some("abc123".to_string()))],
            "only the first part is fetched, at the pinned commit"
        );
        assert!(!requested.iter().any(|(file, _)| file == PART2));
        assert_eq!(path, PathBuf::from("/snap").join(PART1));
        // The full set is still fetched without shards.
        let all = RefCell::new(Vec::new());
        download_core(&files, &mut |f| {
            all.borrow_mut().push(f.file.clone());
            Ok(PathBuf::from("x"))
        })
        .unwrap();
        assert_eq!(all.into_inner(), vec![PART1.to_string(), PART2.to_string()]);
    }

    #[test]
    fn shards_with_a_reference_to_a_later_part_fetch_the_first_part() {
        let parts: Vec<String> = (1..=3)
            .map(|i| format!("Q8_0/model-Q8_0-{i:05}-of-00003.gguf"))
            .collect();
        let listing: Vec<&str> = parts.iter().map(String::as_str).collect();
        let lookup = FakeLookup::with("abc123", &listing);
        let model = file_ref("owner/repo-GGUF", "Q8_0/model-Q8_0-00002-of-00003.gguf");
        let files =
            resolve_core(&model, &unreachable_endpoint(), None, None, &lookup, true).unwrap();

        let (requested, path) = fetch_first_part(&files);
        assert_eq!(
            requested,
            vec![(parts[0].clone(), Some("abc123".to_string()))]
        );
        assert_eq!(path, PathBuf::from("/snap").join(&parts[0]));
    }

    #[test]
    fn first_part_only_needs_only_the_first_part_in_the_repository() {
        // The repository ships the first part only: the later parts are replaced by shards.
        let lookup = FakeLookup::with("abc123", &[PART1]);
        let model = file_ref(REPO, PART1);
        let err = error_text(resolve_core(
            &model,
            &unreachable_endpoint(),
            None,
            None,
            &lookup,
            false,
        ));
        assert!(err.contains(PART2) && err.contains("is not in"), "{err}");

        let files =
            resolve_core(&model, &unreachable_endpoint(), None, None, &lookup, true).unwrap();
        assert_eq!(files.first_part_only().files, vec![PART1.to_string()]);
        assert_eq!(files.revision.as_deref(), Some("abc123"));

        // The first part itself must still exist.
        let lookup = FakeLookup::with("abc123", &[PART2]);
        let err = error_text(resolve_core(
            &model,
            &unreachable_endpoint(),
            None,
            None,
            &lookup,
            true,
        ));
        assert!(err.contains(PART1) && err.contains("is not in"), "{err}");
    }

    #[test]
    fn first_part_only_needs_no_common_commit() {
        let model = file_ref(REPO, PART1);
        let err = error_text(resolve_core(
            &model,
            &unreachable_endpoint(),
            None,
            None,
            &FakeLookup::failing(),
            false,
        ));
        assert!(err.contains("could not pin"), "{err}");
        let files = resolve_core(
            &model,
            &unreachable_endpoint(),
            None,
            None,
            &FakeLookup::failing(),
            true,
        )
        .unwrap();
        assert_eq!(files.revision, None);
    }

    #[test]
    fn first_part_only_record_is_not_replayed_for_the_full_model() {
        let records = tempfile::tempdir().unwrap();
        let hf = MockHf::answering_file(PART1);
        let partial = resolve_core(
            &tag_ref(REPO, "UD-Q5_K_M"),
            &hf.endpoint,
            None,
            Some(records.path()),
            &FakeLookup::failing(),
            true,
        )
        .unwrap();
        hf.finish();
        assert_eq!(partial.files.len(), 2);
        assert_eq!(partial.revision, None);

        // The same partial record still serves another first-part-only request offline.
        let again = resolve_core(
            &tag_ref(REPO, "UD-Q5_K_M"),
            &unreachable_endpoint(),
            None,
            Some(records.path()),
            &FakeLookup::failing(),
            true,
        )
        .unwrap();
        assert_eq!(again, partial);

        // A full-model request must not load parts that share no commit.
        let err = error_text(resolve_tag(
            &unreachable_endpoint(),
            Some(records.path()),
            &FakeLookup::failing(),
            "UD-Q5_K_M",
        ));
        assert!(err.contains("has not been resolved before"), "{err}");
    }

    #[test]
    fn first_part_only_resolution_keeps_a_full_record_at_the_same_commit() {
        let records = tempfile::tempdir().unwrap();
        let lookup = FakeLookup::with("abc123", &[PART1, PART2]);

        let hf = MockHf::answering_file(PART1);
        let full = resolve_core(
            &tag_ref(REPO, "UD-Q5_K_M"),
            &hf.endpoint,
            None,
            Some(records.path()),
            &lookup,
            false,
        )
        .unwrap();
        hf.finish();
        assert_eq!(full.files.len(), 2);

        // A first-part-only resolution of the same files at the same commit.
        let hf = MockHf::answering_file(PART1);
        resolve_core(
            &tag_ref(REPO, "UD-Q5_K_M"),
            &hf.endpoint,
            None,
            Some(records.path()),
            &lookup,
            true,
        )
        .unwrap();
        hf.finish();

        // The full record is still usable for a full-model request offline.
        let offline = resolve_tag(
            &unreachable_endpoint(),
            Some(records.path()),
            &FakeLookup::failing(),
            "UD-Q5_K_M",
        )
        .unwrap();
        assert_eq!(offline, full);
    }

    #[test]
    fn first_part_only_resolution_at_a_new_commit_replaces_a_full_record() {
        let records = tempfile::tempdir().unwrap();

        let hf = MockHf::answering_file(PART1);
        resolve_core(
            &tag_ref(REPO, "UD-Q5_K_M"),
            &hf.endpoint,
            None,
            Some(records.path()),
            &FakeLookup::with("abc123", &[PART1, PART2]),
            false,
        )
        .unwrap();
        hf.finish();

        let hf = MockHf::answering_file(PART1);
        resolve_core(
            &tag_ref(REPO, "UD-Q5_K_M"),
            &hf.endpoint,
            None,
            Some(records.path()),
            &FakeLookup::with("def456", &[PART1, PART2]),
            true,
        )
        .unwrap();
        hf.finish();

        // The parts at the new commit were not all checked, so no full replay.
        let err = error_text(resolve_tag(
            &unreachable_endpoint(),
            Some(records.path()),
            &FakeLookup::failing(),
            "UD-Q5_K_M",
        ));
        assert!(err.contains("has not been resolved before"), "{err}");
    }

    #[test]
    fn first_part_only_keeps_a_single_file_unchanged() {
        let files = HfModelFiles {
            repo: REPO.to_string(),
            revision: None,
            files: vec!["Q8_0/Qwen4-35B-A3B-Q8_0.gguf".to_string()],
        };
        assert_eq!(files.first_part_only(), files);
    }

    #[test]
    fn download_core_names_the_part_that_failed() {
        let files = HfModelFiles {
            repo: REPO.to_string(),
            revision: Some("c0ffee".to_string()),
            files: vec![PART1.to_string(), PART2.to_string()],
        };
        let err = download_core(&files, &mut |f| {
            if f.file == PART2 {
                Err(ModelRefError::Download("boom".to_string()))
            } else {
                Ok(PathBuf::from("x"))
            }
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains(PART2) && err.contains("boom"), "{err}");
    }

    const LISTING: &[&str] = &["README.md", "Q8_0/Qwen4-35B-A3B-Q8_0.gguf", PART1, PART2];

    #[test]
    fn unknown_tag_lists_the_available_files() {
        let hf = MockHf::answering(
            400,
            r#"{"error":"The specified tag is not a valid quantization scheme"}"#,
        );
        let lookup = FakeLookup::with("c0ffee", LISTING);
        let err = error_text(resolve_tag(&hf.endpoint, None, &lookup, "NOPE_9"));
        hf.finish();
        for expected in [
            REPO,
            "NOPE_9",
            "The specified tag is not a valid quantization scheme",
            "Q8_0/Qwen4-35B-A3B-Q8_0.gguf",
            PART1,
            "<repo>:<path>.gguf",
        ] {
            assert!(err.contains(expected), "missing {expected:?} in {err}");
        }
        assert!(!err.contains(PART2), "later parts are not listed: {err}");
        assert!(!err.contains("README.md"), "{err}");
    }

    #[test]
    fn unknown_tag_still_reports_when_the_listing_fails() {
        let hf = MockHf::answering(
            400,
            r#"{"error":"The specified tag is not a valid quantization scheme"}"#,
        );
        let err = error_text(resolve_tag(
            &hf.endpoint,
            None,
            &FakeLookup::failing(),
            "NOPE_9",
        ));
        hf.finish();
        assert!(err.contains(REPO) && err.contains("NOPE_9"), "{err}");
        assert!(
            err.contains("The specified tag is not a valid quantization scheme"),
            "{err}"
        );
        assert!(!err.contains("GGUF files in"), "{err}");
    }

    #[test]
    fn missing_or_private_repository_names_the_token() {
        for status in [401, 404] {
            let hf = MockHf::answering(status, "{}");
            let err = error_text(resolve_core(
                &tag_ref("nope/does-not-exist-GGUF", "Q4_K_M"),
                &hf.endpoint,
                None,
                None,
                &FakeLookup::failing(),
                false,
            ));
            hf.finish();
            assert!(err.contains("does not exist or needs access"), "{err}");
            assert!(err.contains("HF_TOKEN"), "{err}");
        }
    }

    #[test]
    fn answer_without_a_gguf_file_is_an_error() {
        for body in [r#"{"schemaVersion":2}"#, r#"{"ggufFile":{}}"#, "not json"] {
            let hf = MockHf::answering(200, body);
            let err = error_text(resolve_tag(
                &hf.endpoint,
                None,
                &FakeLookup::failing(),
                "Q4_K_M",
            ));
            hf.finish();
            assert!(err.contains("named no GGUF file"), "{err}");
        }
    }

    #[test]
    fn other_status_is_a_download_error() {
        let hf = MockHf::answering(500, "oops");
        let err = resolve_tag(&hf.endpoint, None, &FakeLookup::failing(), "Q4_K_M").unwrap_err();
        hf.finish();
        assert!(
            matches!(&err, ModelRefError::Download(m) if m.contains("500")),
            "{err}"
        );
    }

    #[test]
    fn remembered_tag_loads_without_network() {
        let records = tempfile::tempdir().unwrap();
        let hf = MockHf::answering_file(PART1);
        let lookup = FakeLookup::with("c0ffee", &[PART1, PART2]);
        let online = resolve_tag(&hf.endpoint, Some(records.path()), &lookup, "UD-Q5_K_M").unwrap();
        hf.finish();

        let offline_lookup = FakeLookup::failing();
        let offline = resolve_tag(
            &unreachable_endpoint(),
            Some(records.path()),
            &offline_lookup,
            "UD-Q5_K_M",
        )
        .unwrap();
        assert_eq!(offline, online);
        assert_eq!(offline_lookup.calls.get(), 0);

        let revisions = RefCell::new(Vec::new());
        download_core(&offline, &mut |f| {
            revisions.borrow_mut().push(f.revision.clone());
            Ok(PathBuf::from(&f.file))
        })
        .unwrap();
        assert_eq!(
            revisions.into_inner(),
            vec![Some("c0ffee".to_string()), Some("c0ffee".to_string())]
        );
    }

    #[test]
    fn offline_resolution_asks_nothing() {
        let records = tempfile::tempdir().unwrap();
        let hf = MockHf::answering_file(PART1);
        let lookup = FakeLookup::with("c0ffee", &[PART1, PART2]);
        let online = resolve_tag(&hf.endpoint, Some(records.path()), &lookup, "UD-Q5_K_M").unwrap();
        hf.finish();

        // A tag uses its remembered answer without sending the manifest request.
        let hf = MockHf::answering_file("other.gguf");
        let offline = resolve_tag(
            &hf.endpoint,
            Some(records.path()),
            &OfflineLookup,
            "UD-Q5_K_M",
        )
        .unwrap();
        assert!(hf.finish().is_empty(), "a request was sent offline");
        assert_eq!(offline, online);

        // A split file is not looked up to be pinned: every part is read from the snapshot of
        // the commit the cache records for the default branch, read once.
        let cached = CachedOffline::at(Some("a".repeat(40)));
        let files = resolve_core(
            &file_ref(REPO, PART1),
            &unreachable_endpoint(),
            None,
            None,
            &cached,
            false,
        )
        .unwrap();
        assert_eq!(files.files, [PART1, PART2]);
        assert_eq!(files.revision, Some("a".repeat(40)));
        assert_eq!(cached.reads.get(), 1, "the branch pointer is read once");
        assert_eq!(cached.lookups.get(), 0);
    }

    /// An offline lookup over a cache whose default branch records `commit`.
    struct CachedOffline {
        commit: Option<String>,
        reads: Cell<u32>,
        lookups: Cell<u32>,
    }

    impl CachedOffline {
        fn at(commit: Option<String>) -> Self {
            Self {
                commit,
                reads: Cell::new(0),
                lookups: Cell::new(0),
            }
        }
    }

    impl RepoLookup for CachedOffline {
        fn lookup(&self, _repo: &str) -> Result<RepoListing, String> {
            self.lookups.set(self.lookups.get() + 1);
            Err("offline".into())
        }
        fn offline(&self) -> bool {
            true
        }
        fn cached_default_commit(&self, _repo: &str) -> Option<String> {
            self.reads.set(self.reads.get() + 1);
            self.commit.clone()
        }
    }

    #[test]
    fn offline_split_parts_come_from_one_commit() {
        // Every part is fetched at the commit read once, not through the branch per part.
        let cached = CachedOffline::at(Some("b".repeat(40)));
        let files = resolve_core(
            &file_ref(REPO, PART2),
            &unreachable_endpoint(),
            None,
            None,
            &cached,
            false,
        )
        .unwrap();
        let mut fetched = Vec::new();
        download_core(&files, &mut |f| {
            fetched.push(f.revision.clone());
            Ok(PathBuf::from(&f.file))
        })
        .unwrap();
        assert_eq!(fetched, [Some("b".repeat(40)), Some("b".repeat(40))]);
        // A cache without the branch pointer leaves the parts unpinned (they are not cached).
        let empty = CachedOffline::at(None);
        let files = resolve_core(
            &file_ref(REPO, PART1),
            &unreachable_endpoint(),
            None,
            None,
            &empty,
            false,
        )
        .unwrap();
        assert_eq!(files.revision, None);
        // A single file needs no pin.
        let single = CachedOffline::at(Some("b".repeat(40)));
        let files = resolve_core(
            &file_ref(REPO, "single.gguf"),
            &unreachable_endpoint(),
            None,
            None,
            &single,
            false,
        )
        .unwrap();
        assert_eq!(files.revision, None);
        assert_eq!(single.reads.get(), 0);
    }

    #[test]
    fn a_given_revision_pins_a_file_without_asking_the_hub() {
        let files = resolve_hf_model(&file_ref(REPO, PART2), false, Some("29b3d2c3")).unwrap();
        assert_eq!(files.files, [PART1, PART2]);
        assert_eq!(files.revision.as_deref(), Some("29b3d2c3"));
    }

    /// Hugging Face resolves a tag only at the default branch: the file it names at another
    /// revision is a guess, so a tag with a revision is refused before anything is asked.
    #[test]
    fn a_tag_with_a_revision_is_refused() {
        let err =
            resolve_hf_model(&tag_ref(REPO, "UD-Q5_K_M"), false, Some("29b3d2c3")).unwrap_err();
        let ModelRefError::Invalid(message) = err else {
            panic!("expected Invalid, got {err:?}");
        };
        assert!(
            message.contains("UD-Q5_K_M")
                && message.contains("29b3d2c3")
                && message.contains("Name the file"),
            "{message}"
        );
    }

    #[test]
    fn cut_off_answer_uses_the_remembered_answer() {
        let records = tempfile::tempdir().unwrap();
        let hf = MockHf::answering_file(PART1);
        let lookup = FakeLookup::with("c0ffee", &[PART1, PART2]);
        let online = resolve_tag(&hf.endpoint, Some(records.path()), &lookup, "UD-Q5_K_M").unwrap();
        hf.finish();

        // A 200 that promises more body than it sends, then closes the connection.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                  Content-Length: 500\r\nConnection: close\r\n\r\n{\"ggufFile\":",
            );
        });
        let offline = resolve_tag(
            &endpoint,
            Some(records.path()),
            &FakeLookup::failing(),
            "UD-Q5_K_M",
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(offline, online);
    }

    #[test]
    fn unresolved_tag_without_network_fails() {
        let records = tempfile::tempdir().unwrap();
        let err = error_text(resolve_tag(
            &unreachable_endpoint(),
            Some(records.path()),
            &FakeLookup::failing(),
            "UD-Q5_K_M",
        ));
        assert!(err.contains("could not be reached"), "{err}");
        assert!(err.contains("has not been resolved before"), "{err}");
    }

    #[test]
    fn rejected_tag_ignores_the_remembered_answer() {
        let records = tempfile::tempdir().unwrap();
        let hf = MockHf::answering_file("model-Q4_K_M.gguf");
        resolve_tag(
            &hf.endpoint,
            Some(records.path()),
            &FakeLookup::failing(),
            "Q4_K_M",
        )
        .unwrap();
        hf.finish();

        let hf = MockHf::answering(
            400,
            r#"{"error":"The specified tag is not a valid quantization scheme"}"#,
        );
        let err = error_text(resolve_tag(
            &hf.endpoint,
            Some(records.path()),
            &FakeLookup::failing(),
            "Q4_K_M",
        ));
        hf.finish();
        assert!(err.contains("rejected the tag"), "{err}");
    }

    #[test]
    fn newer_answer_replaces_the_remembered_one() {
        let records = tempfile::tempdir().unwrap();
        let lookup = FakeLookup::failing();
        let hf = MockHf::answering_file("model-A-Q4_K_M.gguf");
        resolve_tag(&hf.endpoint, Some(records.path()), &lookup, "Q4_K_M").unwrap();
        hf.finish();
        let hf = MockHf::answering_file("model-B-Q4_K_M.gguf");
        let now = resolve_tag(&hf.endpoint, Some(records.path()), &lookup, "Q4_K_M").unwrap();
        hf.finish();
        assert_eq!(now.files, vec!["model-B-Q4_K_M.gguf"]);

        let offline = resolve_tag(
            &unreachable_endpoint(),
            Some(records.path()),
            &lookup,
            "Q4_K_M",
        )
        .unwrap();
        assert_eq!(offline.files, vec!["model-B-Q4_K_M.gguf"]);
    }

    #[test]
    fn unwritable_record_directory_does_not_fail_the_load() {
        let blocker = tempfile::NamedTempFile::new().unwrap();
        let hf = MockHf::answering_file("model-Q4_K_M.gguf");
        // A file where the record directory should be: creating the record fails.
        let files = resolve_tag(
            &hf.endpoint,
            Some(blocker.path()),
            &FakeLookup::failing(),
            "Q4_K_M",
        )
        .unwrap();
        hf.finish();
        assert_eq!(files.files, vec!["model-Q4_K_M.gguf"]);
    }

    #[test]
    fn invalid_tag_is_rejected_without_a_request() {
        let hf = MockHf::start(Vec::new());
        let err = error_text(resolve_tag(
            &hf.endpoint,
            None,
            &FakeLookup::failing(),
            "some folder/Q4",
        ));
        assert!(err.contains("quantization tag"), "{err}");
        assert!(hf.finish().is_empty());
    }

    /// Requires network access. Resolves a real tag without downloading anything:
    /// `QMT_RUN_LIVE_HF_GGUF=1 cargo nextest run -p querymt-provider-common \
    ///   --run-ignored only -E 'test(/live_tag_resolves_split_model/)'`
    #[test]
    #[ignore]
    fn live_tag_resolves_split_model() {
        if std::env::var("QMT_RUN_LIVE_HF_GGUF").as_deref() != Ok("1") {
            eprintln!("QMT_RUN_LIVE_HF_GGUF=1 is not set; skipping");
            return;
        }
        let files = resolve_hf_model(
            &tag_ref("unsloth/Qwen4-35B-A3B-GGUF", "UD-Q5_K_M"),
            false,
            None,
        )
        .expect("live resolution");
        assert_eq!(files.files.len(), 2, "{files:?}");
        assert!(
            files.files.iter().all(|f| f.starts_with("UD-Q5_K_M/")),
            "{files:?}"
        );
        assert!(files.revision.is_some(), "{files:?}");
    }
}
