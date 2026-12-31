//! Several Hugging Face files as one download, and a lookup of what is already cached.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::{
    DownloadProgress, DownloadStatus, HfFileRef, ModelRefError, ProgressCallback, download_hf_file,
};

/// The Hugging Face cache directory, the one files are downloaded to: `HF_HUB_CACHE`, else
/// `hub` in `HF_HOME`, else `~/.cache/huggingface/hub` (or under `XDG_CACHE_HOME`).
pub fn hf_cache_root() -> PathBuf {
    hf_hub::resolve_cache_dir()
}

/// The cached file `file` of repository `repo` in the cache directory `root`, in any snapshot.
pub fn cached_hf_file_in(root: &Path, repo: &str, file: &str) -> Option<PathBuf> {
    let snapshots = root
        .join(format!("models--{}", repo.replace('/', "--")))
        .join("snapshots");
    let mut found: Vec<PathBuf> = std::fs::read_dir(snapshots)
        .ok()?
        .flatten()
        .map(|snapshot| snapshot.path().join(file))
        // `metadata` follows the symlinks the cache uses for snapshot files.
        .filter(|path| std::fs::metadata(path).is_ok_and(|m| m.is_file()))
        .collect();
    found.sort();
    found.pop()
}

/// The cached `file` in the cache directory `root`, in any snapshot. A part of a split model
/// counts only in a snapshot that has all parts: they are opened from one.
fn cached_whole(root: &Path, file: &HfFileRef) -> Option<PathBuf> {
    let parts = crate::split_parts(&file.file);
    let at = parts.iter().position(|part| *part == file.file)?;
    let cached = cached_hf_files_together(root, &file.repo, &parts, None)?;
    cached.files.into_iter().nth(at)
}

/// The cached file `file` of repository `repo` in the cache directory `root` at `revision`: in the
/// snapshot of that commit, or of the commit the cache records for that branch or tag. Without a
/// revision, in any snapshot ([`cached_hf_file_in`]).
pub fn cached_hf_file_at(
    root: &Path,
    repo: &str,
    file: &str,
    revision: Option<&str>,
) -> Option<PathBuf> {
    let Some(revision) = revision else {
        return cached_hf_file_in(root, repo, file);
    };
    let path = snapshot_dir(root, repo, revision)?.join(file);
    std::fs::metadata(&path)
        .is_ok_and(|m| m.is_file())
        .then_some(path)
}

/// The snapshot directory of `revision` (the repository default, `main`, when `None`): the commit
/// itself when `revision` is a full commit hash, else the commit `refs/<revision>` records.
fn snapshot_dir(root: &Path, repo: &str, revision: &str) -> Option<PathBuf> {
    let commit = cached_commit(root, repo, revision)?;
    Some(repo_dir(root, repo).join("snapshots").join(commit))
}

/// The directory of the exact cached revision, never falling back to another snapshot.
pub fn cached_hf_snapshot_dir(root: &Path, repo: &str, revision: &str) -> Option<PathBuf> {
    snapshot_dir(root, repo, revision).filter(|dir| dir.is_dir())
}

/// Resolve a model revision to one commit and get its file listing without changing cache refs.
pub async fn hf_revision_files(
    repo: &str,
    revision: &str,
) -> Result<(String, std::collections::BTreeMap<String, Option<u64>>), ModelRefError> {
    crate::validate_hf_revision(revision)?;
    if crate::hf_hub_offline() {
        return Err(ModelRefError::Download(crate::offline_error(
            "the repository listing",
        )));
    }
    let error = |e: hf_hub::HFError| ModelRefError::Download(e.to_string());
    let client = hf_hub::HFClient::builder()
        .retry_max_attempts(0)
        .build()
        .map_err(error)?;
    let info = crate::model_repository(&client, repo)
        .info()
        .revision(revision)
        .send()
        .await
        .map_err(error)?;
    let sha = info
        .sha
        .filter(|commit| {
            crate::is_commit_hash(commit)
                && (!crate::is_commit_hash(revision) || commit.eq_ignore_ascii_case(revision))
        })
        .ok_or_else(|| {
            ModelRefError::Download(format!(
                "Hugging Face did not report the commit for {repo} at {revision}"
            ))
        })?;
    let files = info
        .siblings
        .unwrap_or_default()
        .into_iter()
        .map(|file| (file.rfilename, file.size))
        .collect();
    Ok((sha, files))
}

/// Find transfer sizes for missing files at an immutable commit.
pub async fn hf_file_sizes(
    repo: &str,
    commit: &str,
    paths: Vec<String>,
) -> Result<std::collections::BTreeMap<String, u64>, ModelRefError> {
    if crate::hf_hub_offline() {
        return Err(ModelRefError::Download(crate::offline_error(
            "the file sizes",
        )));
    }
    let error = |e: hf_hub::HFError| ModelRefError::Download(e.to_string());
    let client = hf_hub::HFClient::builder()
        .retry_max_attempts(0)
        .build()
        .map_err(error)?;
    // Resolve URLs can redirect to a CDN that doesn't return Hub metadata. Ask the
    // repository for sizes at the pinned commit instead.
    let entries = crate::model_repository(&client, repo)
        .get_paths_info()
        .paths(paths)
        .revision(commit)
        .send()
        .await
        .map_err(error)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| match entry {
            hf_hub::repository::RepoTreeEntry::File { path, size, .. } => Some((path, size)),
            _ => None,
        })
        .collect())
}

/// Atomically record a verified snapshot's branch/tag. Commit pins need no ref.
pub fn publish_hf_ref(
    root: &Path,
    repo: &str,
    revision: &str,
    commit: &str,
) -> Result<(), ModelRefError> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    crate::validate_hf_revision(revision)?;
    if !crate::is_commit_hash(commit)
        || (crate::is_commit_hash(revision) && !revision.eq_ignore_ascii_case(commit))
    {
        return Err(ModelRefError::Invalid(format!(
            "invalid commit {commit:?} for {repo} at {revision}"
        )));
    }
    if crate::is_commit_hash(revision) {
        return Ok(());
    }
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let dir = repo_dir(root, repo);
    let target = dir.join("refs").join(revision);
    // Stage outside `refs` so the temporary file cannot be mistaken for another branch.
    let temp = dir.join(format!(
        ".qmt-ref-{}-{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let publish = || -> std::io::Result<()> {
        std::fs::create_dir_all(
            dir.join("refs")
                .join(Path::new(revision).parent().unwrap_or(Path::new(""))),
        )?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        let result = file
            .write_all(commit.as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        let result = result.and_then(|()| std::fs::rename(&temp, &target));
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    };
    publish().map_err(|e| {
        ModelRefError::Download(format!(
            "cannot publish Hugging Face ref {repo} at {revision}: {e}"
        ))
    })
}

fn repo_dir(root: &Path, repo: &str) -> PathBuf {
    root.join(format!("models--{}", repo.replace('/', "--")))
}

/// The commit `revision` names in the cache at `root`: the revision itself when it is a full
/// commit hash, else the commit the cache records in `refs/<revision>`. `None` when the cache
/// has no such ref, when `revision` is not a valid revision ([`crate::validate_hf_revision`]:
/// it is joined to the cache path) or when the ref holds anything but a full commit hash (it
/// names the snapshot directory).
pub(crate) fn cached_commit(root: &Path, repo: &str, revision: &str) -> Option<String> {
    if crate::is_commit_hash(revision) {
        return Some(revision.to_string());
    }
    if let Err(err) = crate::validate_hf_revision(revision) {
        log::warn!("not reading the cache of {repo}: {err}");
        return None;
    }
    let recorded =
        std::fs::read_to_string(repo_dir(root, repo).join("refs").join(revision)).ok()?;
    let commit = recorded.trim();
    if !crate::is_commit_hash(commit) {
        log::warn!("ignoring refs/{revision} of {repo} in the Hugging Face cache: not a commit");
        return None;
    }
    Some(commit.to_string())
}

/// Files of one repository that are cached together in one snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedHfFiles {
    /// The path of each file that was asked for, in that order.
    pub files: Vec<PathBuf>,
    /// The projector the same snapshot holds, picked as
    /// [`crate::discover_mmproj_in_hf_repo`] picks one.
    pub mmproj: Option<PathBuf>,
}

/// `files` of repository `repo` in the cache directory `root`, all from one snapshot: that of
/// `revision`, or without one that of `main` (what a download would give), else any that has
/// them all. `None` when no such snapshot does. Nothing asks the Hub.
pub fn cached_hf_files_together(
    root: &Path,
    repo: &str,
    files: &[String],
    revision: Option<&str>,
) -> Option<CachedHfFiles> {
    let mut snapshots: Vec<PathBuf> = snapshot_dir(root, repo, revision.unwrap_or("main"))
        .into_iter()
        .collect();
    if revision.is_none() {
        let mut others: Vec<PathBuf> = std::fs::read_dir(repo_dir(root, repo).join("snapshots"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|snapshot| snapshot.path())
            .collect();
        others.sort();
        snapshots.extend(others.into_iter().rev());
    }
    snapshots.into_iter().find_map(|dir| {
        let paths: Vec<PathBuf> = files.iter().map(|file| dir.join(file)).collect();
        paths
            .iter()
            .all(|path| path.is_file())
            .then(|| CachedHfFiles {
                files: paths,
                mmproj: crate::pick_mmproj(files_in(&dir)).map(|file| dir.join(file)),
            })
    })
}

/// Repository-relative paths of the files in the cached snapshot of `revision` (`main` when
/// `None`). Empty when that snapshot is not cached.
pub(crate) fn cached_snapshot_files(
    root: &Path,
    repo: &str,
    revision: Option<&str>,
) -> Vec<String> {
    snapshot_dir(root, repo, revision.unwrap_or("main"))
        .map(|dir| files_in(&dir))
        .unwrap_or_default()
}

/// Paths of the files under the snapshot directory `dir`, relative to it, sorted.
fn files_in(dir: &Path) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            // `metadata` follows the symlinks the cache uses for snapshot files.
            match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() => walk(&path, &format!("{prefix}{name}/"), out),
                Ok(m) if m.is_file() => out.push(format!("{prefix}{name}")),
                _ => {}
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, "", &mut files);
    files.sort();
    files
}

#[derive(Clone, Copy, Default)]
struct FileState {
    downloaded: u64,
    total: Option<u64>,
}

fn aggregate(
    states: &[FileState],
    total_hint: Option<u64>,
    status: DownloadStatus,
) -> DownloadProgress {
    let downloaded: u64 = states.iter().map(|s| s.downloaded).sum();
    let total = if states.iter().all(|s| s.total.is_some()) {
        Some(states.iter().filter_map(|s| s.total).sum())
    } else {
        total_hint
    };
    let percent = total
        .filter(|t| *t > 0)
        .map(|t| (downloaded as f64 / t as f64 * 100.0).min(100.0) as f32);
    DownloadProgress {
        bytes_downloaded: downloaded,
        bytes_total: total,
        percent,
        speed_bps: None,
        eta_seconds: None,
        status,
    }
}

/// Download `files` one after the other, reporting one total over all of them.
///
/// `fetch` downloads one file and reports its own progress. Until every file has reported its
/// size, the total is `total_hint` (for example the recipe's `size_bytes`), or unknown. The last
/// report is `Completed`, or `Failed` when a file failed.
pub async fn download_files_with<F, Fut>(
    files: &[HfFileRef],
    total_hint: Option<u64>,
    progress: ProgressCallback,
    mut fetch: F,
) -> Result<Vec<PathBuf>, ModelRefError>
where
    F: FnMut(HfFileRef, ProgressCallback) -> Fut,
    Fut: Future<Output = Result<PathBuf, ModelRefError>>,
{
    let progress: Arc<dyn Fn(DownloadProgress) + Send + Sync> = Arc::from(progress);
    let states = Arc::new(Mutex::new(vec![FileState::default(); files.len()]));
    progress(aggregate(
        &states.lock().unwrap(),
        total_hint,
        DownloadStatus::Starting,
    ));
    let mut paths = Vec::with_capacity(files.len());
    for (index, file) in files.iter().enumerate() {
        let per_file: ProgressCallback = {
            let states = Arc::clone(&states);
            let progress = Arc::clone(&progress);
            Box::new(move |event: DownloadProgress| {
                if matches!(event.status, DownloadStatus::Failed(_)) {
                    return;
                }
                let snapshot = {
                    let mut states = states.lock().unwrap();
                    let state = &mut states[index];
                    state.downloaded = event.bytes_downloaded.max(state.downloaded);
                    state.total = event.bytes_total.or(state.total);
                    states.clone()
                };
                let mut aggregated = aggregate(&snapshot, total_hint, DownloadStatus::Downloading);
                // Files download one after the other, so the running file's speed is the speed.
                aggregated.speed_bps = event.speed_bps;
                aggregated.eta_seconds = event
                    .speed_bps
                    .filter(|speed| *speed > 0)
                    .zip(aggregated.bytes_total)
                    .map(|(speed, total)| {
                        total.saturating_sub(aggregated.bytes_downloaded) / speed
                    });
                progress(aggregated);
            })
        };
        match fetch(file.clone(), per_file).await {
            Ok(path) => {
                let mut states = states.lock().unwrap();
                let state = &mut states[index];
                state.total = Some(
                    state
                        .total
                        .unwrap_or(state.downloaded)
                        .max(state.downloaded),
                );
                state.downloaded = state.total.unwrap_or(0);
                paths.push(path);
            }
            Err(error) => {
                let message = error.to_string();
                let mut last = aggregate(
                    &states.lock().unwrap(),
                    total_hint,
                    DownloadStatus::Failed(message),
                );
                last.percent = None;
                progress(last);
                return Err(error);
            }
        }
    }
    progress(aggregate(
        &states.lock().unwrap(),
        total_hint,
        DownloadStatus::Completed,
    ));
    Ok(paths)
}

/// Worker threads of the runtime one download runs on.
const DOWNLOAD_WORKER_THREADS: usize = 4;

/// Shuts its runtime down without waiting when dropped, which is safe in an async context.
struct IsolatedRuntime(Option<tokio::runtime::Runtime>);

impl Drop for IsolatedRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

/// Run `work` on a runtime of its own, and stop everything it started when the returned future
/// is dropped.
///
/// Dropping a future does not stop what it spawned. Hugging Face's client hands a transfer to
/// background tasks (the byte ranges and a progress poller) that run on until the transfer ends,
/// so a cancelled download kept fetching, kept logging, and sent progress of the old download
/// into a new one. Those tasks live on this runtime, and dropping it ends them.
async fn run_isolated<T, F>(work: F) -> Result<T, ModelRefError>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(DOWNLOAD_WORKER_THREADS)
        .thread_name("qmt-hf-download")
        .enable_all()
        .build()
        .map_err(|e| ModelRefError::Download(format!("cannot start the download runtime: {e}")))?;
    let task = runtime.spawn(work);
    let _stop = IsolatedRuntime(Some(runtime));
    task.await
        .map_err(|e| ModelRefError::Download(format!("the download stopped: {e}")))
}

/// Download `files` from Hugging Face into the cache, one after the other, with one aggregated
/// progress. `revision` applies to files that name none. A file already cached (when no revision
/// is asked for) is not fetched again, a part of a split model only when one snapshot has all of
/// them. Dropping the returned future cancels the download: the
/// transfer stops, not only the wait for it.
pub async fn download_hf_files(
    files: &[HfFileRef],
    revision: Option<&str>,
    total_hint: Option<u64>,
    progress: ProgressCallback,
) -> Result<Vec<PathBuf>, ModelRefError> {
    let files: Vec<HfFileRef> = files
        .iter()
        .map(|file| file.clone().or_revision(revision))
        .collect();
    run_isolated(download_cached_files(files, total_hint, progress)).await?
}

async fn download_cached_files(
    files: Vec<HfFileRef>,
    total_hint: Option<u64>,
    progress: ProgressCallback,
) -> Result<Vec<PathBuf>, ModelRefError> {
    download_files_with(&files, total_hint, progress, |file, report| async move {
        if file.revision.is_none()
            && let Some(path) = cached_whole(&hf_cache_root(), &file)
        {
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            report(DownloadProgress {
                bytes_downloaded: size,
                bytes_total: Some(size),
                percent: Some(100.0),
                speed_bps: None,
                eta_seconds: None,
                status: DownloadStatus::Downloading,
            });
            return Ok(path);
        }
        download_hf_file(&file, report).await
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    #[tokio::test]
    async fn dropping_a_download_stops_the_tasks_it_spawned() {
        let ticks = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&ticks);
        let work = async move {
            // Detached, as the transfer of the Hugging Face client is.
            tokio::spawn(async move {
                loop {
                    counter.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
            std::future::pending::<()>().await
        };
        let outcome = tokio::time::timeout(Duration::from_millis(60), run_isolated(work)).await;
        assert!(
            outcome.is_err(),
            "the work never ends, so the wait times out"
        );
        let at_cancel = ticks.load(Ordering::SeqCst);
        assert!(at_cancel > 0, "the detached task ran");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            ticks.load(Ordering::SeqCst),
            at_cancel,
            "and stopped with the drop"
        );
    }

    #[tokio::test]
    async fn an_isolated_run_returns_its_result() {
        assert_eq!(run_isolated(async { 7 }).await.unwrap(), 7);
    }

    fn event(downloaded: u64, total: Option<u64>) -> DownloadProgress {
        DownloadProgress {
            bytes_downloaded: downloaded,
            bytes_total: total,
            percent: None,
            speed_bps: None,
            eta_seconds: None,
            status: DownloadStatus::Downloading,
        }
    }

    #[tokio::test]
    async fn download_hf_files_reports_one_total() {
        let files = [
            HfFileRef::new("o/r", "a.gguf"),
            HfFileRef::new("o/r", "b.gguf"),
        ];
        let seen: Arc<Mutex<Vec<DownloadProgress>>> = Arc::default();
        let sink = Arc::clone(&seen);
        let progress: ProgressCallback = Box::new(move |p| sink.lock().unwrap().push(p));
        let paths = download_files_with(&files, Some(400), progress, |file, report| async move {
            let (size, steps): (u64, &[u64]) = if file.file == "a.gguf" {
                (100, &[50, 100])
            } else {
                (300, &[100, 300])
            };
            for step in steps {
                report(event(*step, Some(size)));
            }
            Ok(PathBuf::from(&file.file))
        })
        .await
        .unwrap();
        assert_eq!(paths, [PathBuf::from("a.gguf"), PathBuf::from("b.gguf")]);

        let seen = seen.lock().unwrap();
        // The total is the hint until both files have reported, then the sum; never a per-file one.
        assert!(seen.iter().all(|p| p.bytes_total == Some(400)));
        let downloaded: Vec<u64> = seen.iter().map(|p| p.bytes_downloaded).collect();
        assert!(
            downloaded.windows(2).all(|w| w[0] <= w[1]),
            "{downloaded:?}"
        );
        let last = seen.last().unwrap();
        assert!(matches!(last.status, DownloadStatus::Completed));
        assert_eq!(last.bytes_downloaded, 400);
        assert_eq!(last.percent, Some(100.0));
        // 50 of file a, nothing of file b yet.
        assert_eq!(seen[1].bytes_downloaded, 50);
        assert_eq!(seen[1].percent, Some(12.5));
    }

    #[tokio::test]
    async fn download_hf_files_passes_the_speed_on() {
        let files = [HfFileRef::new("o/r", "a.gguf")];
        let seen: Arc<Mutex<Vec<DownloadProgress>>> = Arc::default();
        let sink = Arc::clone(&seen);
        let progress: ProgressCallback = Box::new(move |p| sink.lock().unwrap().push(p));
        download_files_with(&files, None, progress, |file, report| async move {
            let mut step = event(100, Some(400));
            step.speed_bps = Some(50);
            report(step);
            Ok(PathBuf::from(&file.file))
        })
        .await
        .unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[1].speed_bps, Some(50));
        assert_eq!(seen[1].eta_seconds, Some(6));
    }

    #[tokio::test]
    async fn download_failure_is_reported_once_and_stops() {
        let files = [
            HfFileRef::new("o/r", "a.gguf"),
            HfFileRef::new("o/r", "b.gguf"),
        ];
        let seen: Arc<Mutex<Vec<DownloadProgress>>> = Arc::default();
        let sink = Arc::clone(&seen);
        let progress: ProgressCallback = Box::new(move |p| sink.lock().unwrap().push(p));
        let result = download_files_with(&files, None, progress, |file, report| async move {
            if file.file == "a.gguf" {
                report(event(10, Some(100)));
                Err(ModelRefError::Download("boom".into()))
            } else {
                panic!("second file must not start");
            }
        })
        .await;
        assert!(result.is_err());
        let seen = seen.lock().unwrap();
        assert!(
            matches!(&seen.last().unwrap().status, DownloadStatus::Failed(m) if m.contains("boom"))
        );
    }

    #[test]
    fn cached_hf_file_finds_a_cached_file() {
        let root = tempfile::tempdir().unwrap();
        let snapshot = root.path().join("models--o--r/snapshots/abc/sub");
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::write(snapshot.join("m.gguf"), b"x").unwrap();
        let found = cached_hf_file_in(root.path(), "o/r", "sub/m.gguf").unwrap();
        assert!(found.ends_with("snapshots/abc/sub/m.gguf"));
        assert!(cached_hf_file_in(root.path(), "o/r", "other.gguf").is_none());
        assert!(cached_hf_file_in(root.path(), "o/other", "sub/m.gguf").is_none());
    }

    /// A download skips a part of a split model only when one snapshot has every part.
    #[test]
    fn a_split_part_is_cached_only_with_the_others() {
        let root = tempfile::tempdir().unwrap();
        let cache = |snapshot: &str, file: &str| {
            let dir = root.path().join("models--o--r/snapshots").join(snapshot);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(file), b"x").unwrap();
        };
        let found = |file: &str| cached_whole(root.path(), &HfFileRef::new("o/r", file));
        let (first, second) = ("m-00001-of-00002.gguf", "m-00002-of-00002.gguf");
        cache("a", "single.gguf");
        cache("a", first);
        cache("b", second);
        assert!(found("single.gguf").is_some());
        assert_eq!(found(first), None);
        assert_eq!(found(second), None);
        cache("b", first);
        assert!(found(first).unwrap().ends_with(format!("b/{first}")));
        assert!(found(second).unwrap().ends_with(format!("b/{second}")));
    }

    /// A revision is joined to the cache path: one that could leave the repository's `refs`
    /// folder is not read, and a ref is used as a snapshot directory only when it holds a
    /// commit.
    #[test]
    fn revisions_and_refs_are_checked_before_they_become_paths() {
        let commit = "29b3d2c34632b7d5f2df1a915c00cba1657d00b2";
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("models--o--r");
        std::fs::create_dir_all(repo.join("snapshots").join(commit)).unwrap();
        std::fs::write(repo.join("snapshots").join(commit).join("m.gguf"), b"x").unwrap();
        std::fs::create_dir_all(repo.join("refs/pr")).unwrap();
        std::fs::write(repo.join("refs/pr/5"), format!("{commit}\n")).unwrap();
        // A file outside `refs` that a `..` revision would reach.
        std::fs::write(repo.join("outside"), commit).unwrap();
        std::fs::write(repo.join("refs/bad"), "../../../etc").unwrap();

        let commit_of = |revision| cached_commit(root.path(), "o/r", revision);
        assert_eq!(
            commit_of("pr/5").as_deref(),
            Some(commit),
            "`/` inside is a ref name"
        );
        assert_eq!(commit_of(commit).as_deref(), Some(commit));
        for bad in [
            "../outside",
            "pr/../../outside",
            "/etc/passwd",
            "a\\b",
            "a\0b",
            "",
            "pr//5",
        ] {
            assert_eq!(commit_of(bad), None, "{bad:?}");
            assert!(crate::validate_hf_revision(bad).is_err(), "{bad:?}");
        }
        assert_eq!(commit_of("bad"), None, "a ref that holds no commit");
        assert!(cached_hf_file_at(root.path(), "o/r", "m.gguf", Some("bad")).is_none());
        assert!(cached_hf_file_at(root.path(), "o/r", "m.gguf", Some("pr/5")).is_some());
        for good in ["main", "v1.2", "refs/pr/5", "release/2026-12", commit] {
            assert!(crate::validate_hf_revision(good).is_ok(), "{good}");
        }
    }

    #[test]
    fn a_revision_reads_only_its_own_snapshot() {
        let pinned = "29b3d2c34632b7d5f2df1a915c00cba1657d00b2";
        let newer = "2dd5a0f81302c37277e463196ef0f0fe71d331ee";
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("models--o--r");
        for (commit, files) in [
            (pinned, &["m.gguf"][..]),
            (newer, &["m.gguf", "mmproj-BF16.gguf"][..]),
        ] {
            std::fs::create_dir_all(repo.join("snapshots").join(commit)).unwrap();
            for file in files {
                std::fs::write(repo.join("snapshots").join(commit).join(file), b"x").unwrap();
            }
        }
        std::fs::create_dir_all(repo.join("refs")).unwrap();
        std::fs::write(repo.join("refs/main"), newer).unwrap();

        let at = |file, revision| cached_hf_file_at(root.path(), "o/r", file, revision);
        assert!(
            at("m.gguf", Some(pinned))
                .unwrap()
                .ends_with(format!("{pinned}/m.gguf"))
        );
        // A file only a newer snapshot has is not cached at the pinned commit.
        assert!(at("mmproj-BF16.gguf", Some(pinned)).is_none());
        // A branch is read through the commit the cache records for it.
        assert!(at("mmproj-BF16.gguf", Some("main")).is_some());
        assert!(at("mmproj-BF16.gguf", None).is_some());

        let files = |revision| cached_snapshot_files(root.path(), "o/r", revision);
        assert_eq!(files(Some(pinned)), ["m.gguf"]);
        assert_eq!(files(None), ["m.gguf", "mmproj-BF16.gguf"]);
        assert!(files(Some("v2")).is_empty());
    }

    #[test]
    fn files_cached_together_come_from_one_snapshot() {
        let main = "29b3d2c34632b7d5f2df1a915c00cba1657d00b2";
        let other = "f0dd5a0f81302c37277e463196ef0f0fe71d331e";
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("models--o--r");
        let cache = |commit: &str, file: &str| {
            let dir = repo.join("snapshots").join(commit);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(file), b"x").unwrap();
        };
        std::fs::create_dir_all(repo.join("refs")).unwrap();
        std::fs::write(repo.join("refs/main"), main).unwrap();
        let files = ["a.gguf".to_string(), "b.gguf".to_string()];
        let found = |revision| cached_hf_files_together(root.path(), "o/r", &files, revision);

        cache(main, "a.gguf");
        cache(other, "b.gguf");
        assert_eq!(found(None), None, "one part in each snapshot is no model");
        cache(other, "a.gguf");
        let any = found(None).expect("another snapshot has both");
        assert!(
            any.files
                .iter()
                .all(|path| path.starts_with(repo.join("snapshots").join(other)))
        );
        assert_eq!(any.mmproj, None);
        assert_eq!(
            found(Some(main)),
            None,
            "a revision reads only its own snapshot"
        );
        cache(main, "b.gguf");
        cache(main, "mmproj-F16.gguf");
        let main_dir = repo.join("snapshots").join(main);
        let preferred = found(None).unwrap();
        assert_eq!(
            preferred.files[0],
            main_dir.join("a.gguf"),
            "main comes first"
        );
        assert_eq!(preferred.mmproj, Some(main_dir.join("mmproj-F16.gguf")));
    }

    /// Files are looked for where they are downloaded to, also when the environment moves it.
    #[test]
    fn the_cache_root_is_the_download_directory() {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: nextest runs each test in its own process.
        unsafe { std::env::set_var("HF_HUB_CACHE", dir.path()) };
        assert_eq!(hf_cache_root(), dir.path());
    }
}
