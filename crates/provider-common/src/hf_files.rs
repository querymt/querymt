//! Several Hugging Face files as one download, and a lookup of what is already cached.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::{
    DownloadProgress, DownloadStatus, HfFileRef, ModelRefError, ProgressCallback, download_hf_file,
};

/// The Hugging Face cache directory (`~/.cache/huggingface/hub`), the one
/// [`crate::list_cached_hf_gguf_models`] reads.
pub fn hf_cache_root() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".cache").join("huggingface").join("hub"))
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

/// [`cached_hf_file_in`] for the default cache directory.
pub fn cached_hf_file(repo: &str, file: &str) -> Option<PathBuf> {
    cached_hf_file_in(&hf_cache_root()?, repo, file)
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

/// Download `files` from Hugging Face into the cache, one after the other, with one aggregated
/// progress. `revision` applies to files that name none. A file already cached (when no revision
/// is asked for) is not fetched again. Dropping the returned future cancels the download.
pub async fn download_hf_files(
    files: &[HfFileRef],
    revision: Option<&str>,
    total_hint: Option<u64>,
    progress: ProgressCallback,
) -> Result<Vec<PathBuf>, ModelRefError> {
    let files: Vec<HfFileRef> = files
        .iter()
        .map(|file| match (&file.revision, revision) {
            (None, Some(revision)) => file.clone().with_revision(revision),
            _ => file.clone(),
        })
        .collect();
    download_files_with(&files, total_hint, progress, |file, report| async move {
        if file.revision.is_none()
            && let Some(path) = cached_hf_file(&file.repo, &file.file)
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
}
