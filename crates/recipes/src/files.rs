//! The files of a recipe and whether they are in the Hugging Face cache.

use std::path::Path;

use querymt_provider_common::{
    HfFileRef, cached_hf_file_at, cached_hf_files_together, split_parts,
};

use crate::document::{HfFile, Recipe};

/// Whether a recipe can be run without downloading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    Ready,
    Missing,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Ready => "ready",
            State::Missing => "missing",
        }
    }
}

/// The parts of the recipe's model file: all of a split one, only the first when the recipe has
/// shards.
pub fn model_parts(recipe: &Recipe) -> Vec<String> {
    let model = &recipe.model;
    if model.shards.is_empty() {
        split_parts(&model.model.path)
    } else {
        vec![model.model.path.clone()]
    }
}

/// Every file the recipe needs: the parts of the model file ([`model_parts`]), the projector,
/// the shards and the draft model.
pub fn needed_files(recipe: &Recipe) -> Vec<HfFile> {
    let model = &recipe.model;
    let mut files: Vec<HfFile> = model_parts(recipe)
        .into_iter()
        .map(|path| HfFile {
            repo: model.model.repo.clone(),
            path,
        })
        .collect();
    files.extend(model.mmproj.clone());
    files.extend(model.shards.iter().cloned());
    files.extend(model.draft.clone());
    files
}

/// The files of the recipe that are not in the cache at `cache_root`, at the recipe's revision
/// when it has one (a file of another snapshot does not count).
pub fn missing_files(recipe: &Recipe, cache_root: &Path) -> Vec<HfFile> {
    missing_files_at(recipe, cache_root, recipe.model.revision.as_deref())
}

/// [`missing_files`] at `revision` instead of the recipe's: the revision a provider fetches the
/// files at ([`crate::provider::fetch_revision`]). `None` looks in any snapshot, as for a recipe
/// without a revision. The parts of a split model are opened from one snapshot: without a
/// revision, all of them are missing while no snapshot has them all, so that one download
/// brings them together (a part that did not change is not transferred again).
pub fn missing_files_at(recipe: &Recipe, cache_root: &Path, revision: Option<&str>) -> Vec<HfFile> {
    let parts = model_parts(recipe);
    let scattered = revision.is_none()
        && parts.len() > 1
        && cached_hf_files_together(cache_root, &recipe.model.model.repo, &parts, None).is_none();
    needed_files(recipe)
        .into_iter()
        .enumerate()
        .filter(|(at, file)| {
            (scattered && *at < parts.len())
                || cached_hf_file_at(cache_root, &file.repo, &file.path, revision).is_none()
        })
        .map(|(_, file)| file)
        .collect()
}

/// Bytes of the recipe's files a download at `revision` finds in the cache. Without a revision
/// it fetches at `main`, so of a split model that no snapshot has whole only the parts there
/// count.
pub fn cached_bytes_at(recipe: &Recipe, cache_root: &Path, revision: Option<&str>) -> u64 {
    let missing = missing_files_at(recipe, cache_root, revision);
    needed_files(recipe)
        .iter()
        .filter_map(|file| {
            let at = if missing.contains(file) {
                revision.or(Some("main"))
            } else {
                revision
            };
            cached_hf_file_at(cache_root, &file.repo, &file.path, at)
        })
        .filter_map(|path| std::fs::metadata(path).ok())
        .map(|file| file.len())
        .sum()
}

/// `ready` when every file is cached, `missing` otherwise.
pub fn state(recipe: &Recipe, cache_root: &Path) -> State {
    state_at(recipe, cache_root, recipe.model.revision.as_deref())
}

/// [`state`] at `revision` (see [`missing_files_at`]).
pub fn state_at(recipe: &Recipe, cache_root: &Path, revision: Option<&str>) -> State {
    if missing_files_at(recipe, cache_root, revision).is_empty() {
        State::Ready
    } else {
        State::Missing
    }
}

/// [`state`] on a provider that may need its pinned artifact: `pin_fetched` is `None` on a
/// configured provider, and on a host-added one whether the pinned artifact has been fetched.
/// The files are looked for at `revision` (see [`missing_files_at`]).
pub fn state_with_pin(
    recipe: &Recipe,
    cache_root: &Path,
    pin_fetched: Option<bool>,
    revision: Option<&str>,
) -> State {
    if pin_fetched == Some(false) {
        return State::Missing;
    }
    state_at(recipe, cache_root, revision)
}

/// The references to download for the files that are missing, at the recipe's revision.
pub fn download_refs(recipe: &Recipe, cache_root: &Path) -> Vec<HfFileRef> {
    download_refs_at(recipe, cache_root, recipe.model.revision.as_deref())
}

/// [`download_refs`] at `revision`: the files missing there (see [`missing_files_at`]), to
/// download at it.
pub fn download_refs_at(
    recipe: &Recipe,
    cache_root: &Path,
    revision: Option<&str>,
) -> Vec<HfFileRef> {
    missing_files_at(recipe, cache_root, revision)
        .iter()
        .map(|file| file.to_ref(revision))
        .collect()
}

#[cfg(test)]
pub(crate) fn cache_file(root: &Path, repo: &str, path: &str) {
    let file = root
        .join(format!("models--{}", repo.replace('/', "--")))
        .join("snapshots/abc")
        .join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, b"gguf").unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::fixtures::doc;

    const REPO: &str = "unsloth/Qwen4-35B-A3B-GGUF";

    fn recipe(model_extra: &str, model_ref: &str) -> Recipe {
        let text = doc("").replace("Qwen4-35B-A3B-UD-Q4_K_XL.gguf", model_ref);
        Recipe::parse(&text.replace("[model]\n", &format!("[model]\n{model_extra}"))).unwrap()
    }

    #[test]
    fn all_files_cached() {
        let root = tempfile::tempdir().unwrap();
        let r = recipe(&format!("mmproj = \"hf:{REPO}:mmproj.gguf\"\n"), "m.gguf");
        cache_file(root.path(), REPO, "m.gguf");
        cache_file(root.path(), REPO, "mmproj.gguf");
        assert_eq!(state(&r, root.path()), State::Ready);
        assert!(download_refs(&r, root.path()).is_empty());
    }

    #[test]
    fn projector_not_cached() {
        let root = tempfile::tempdir().unwrap();
        let r = recipe(&format!("mmproj = \"hf:{REPO}:mmproj.gguf\"\n"), "m.gguf");
        cache_file(root.path(), REPO, "m.gguf");
        assert_eq!(state(&r, root.path()), State::Missing);
        let refs = download_refs(&r, root.path());
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].file, "mmproj.gguf");
    }

    #[test]
    fn pinned_artifact_not_fetched() {
        let root = tempfile::tempdir().unwrap();
        let r = recipe("", "m.gguf");
        cache_file(root.path(), REPO, "m.gguf");
        // Every file is cached; only the artifact of a host-added provider is missing.
        assert_eq!(
            state_with_pin(&r, root.path(), Some(false), None),
            State::Missing
        );
        assert_eq!(
            state_with_pin(&r, root.path(), Some(true), None),
            State::Ready
        );
        assert_eq!(state_with_pin(&r, root.path(), None, None), State::Ready);
        // The artifact is not a file to download from Hugging Face.
        assert!(download_refs(&r, root.path()).is_empty());
    }

    #[test]
    fn later_split_part_not_cached() {
        let root = tempfile::tempdir().unwrap();
        let r = recipe("", "m-00001-of-00002.gguf");
        cache_file(root.path(), REPO, "m-00001-of-00002.gguf");
        assert_eq!(state(&r, root.path()), State::Missing);
        // With shards only the first part counts.
        let with_shards = recipe(
            &format!("shards = [\"hf:{REPO}:extra.bin\"]\n"),
            "m-00001-of-00002.gguf",
        );
        cache_file(root.path(), REPO, "extra.bin");
        assert_eq!(state(&with_shards, root.path()), State::Ready);
    }

    /// Parts of an unpinned split model in different snapshots are no model to open: all of them
    /// are fetched again, and only those at `main` count as there already.
    #[test]
    fn split_parts_count_only_together() {
        let main = "29b3d2c34632b7d5f2df1a915c00cba1657d00b2";
        let root = tempfile::tempdir().unwrap();
        let repo = root
            .path()
            .join(format!("models--{}", REPO.replace('/', "--")));
        let r = recipe("", "m-00001-of-00002.gguf");
        std::fs::create_dir_all(repo.join("refs")).unwrap();
        std::fs::write(repo.join("refs/main"), main).unwrap();
        std::fs::create_dir_all(repo.join("snapshots").join(main)).unwrap();
        let at_main = |part: &str| {
            std::fs::write(repo.join("snapshots").join(main).join(part), b"gguf").unwrap();
        };
        at_main("m-00001-of-00002.gguf");
        cache_file(root.path(), REPO, "m-00002-of-00002.gguf");
        assert_eq!(state(&r, root.path()), State::Missing);
        assert_eq!(download_refs(&r, root.path()).len(), 2);
        assert_eq!(cached_bytes_at(&r, root.path(), None), 4);

        at_main("m-00002-of-00002.gguf");
        assert_eq!(state(&r, root.path()), State::Ready);
        assert!(download_refs(&r, root.path()).is_empty());
        assert_eq!(cached_bytes_at(&r, root.path(), None), 8);
    }

    #[test]
    fn pinned_files_count_only_in_their_snapshot() {
        let root = tempfile::tempdir().unwrap();
        // `cache_file` writes to the snapshot `abc`; the recipe pins another commit.
        cache_file(root.path(), REPO, "m.gguf");
        let pinned = "29b3d2c34632b7d5f2df1a915c00cba1657d00b2";
        let r = recipe(&format!("revision = \"{pinned}\"\n"), "m.gguf");
        assert_eq!(state(&r, root.path()), State::Missing);
        let refs = download_refs(&r, root.path());
        assert_eq!(refs[0].revision.as_deref(), Some(pinned));

        let snapshot = root
            .path()
            .join(format!("models--{}", REPO.replace('/', "--")))
            .join("snapshots")
            .join(pinned);
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::write(snapshot.join("m.gguf"), b"gguf").unwrap();
        assert_eq!(state(&r, root.path()), State::Ready);
    }

    /// A provider that cannot pin revisions fetches at the repository default: its lookup
    /// (revision `None`) finds the file in the snapshot it downloaded, and the download it
    /// would need is unpinned.
    #[test]
    fn files_for_a_provider_that_drops_the_revision() {
        let root = tempfile::tempdir().unwrap();
        let pinned = "29b3d2c34632b7d5f2df1a915c00cba1657d00b2";
        let r = recipe(&format!("revision = \"{pinned}\"\n"), "m.gguf");
        assert_eq!(state_at(&r, root.path(), None), State::Missing);
        let refs = download_refs_at(&r, root.path(), None);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].revision, None);
        // The old build downloaded the file into the snapshot of the default branch.
        cache_file(root.path(), REPO, "m.gguf");
        assert_eq!(state_at(&r, root.path(), None), State::Ready);
        assert_eq!(state_with_pin(&r, root.path(), None, None), State::Ready);
        assert!(download_refs_at(&r, root.path(), None).is_empty());
        // At the pin it is still missing: a build that pins fetches it there.
        assert_eq!(state(&r, root.path()), State::Missing);
        assert_eq!(
            state_with_pin(&r, root.path(), None, Some(pinned)),
            State::Missing
        );
    }
}

#[cfg(test)]
mod live_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use querymt_provider_common::{
        DownloadProgress, HfFileRef, ProgressCallback, download_hf_files,
    };

    /// Downloads a few kilobytes from Hugging Face, then aborts a second download midway.
    /// Runs only with `QMT_RUN_LIVE_RECIPES=1` (and `--run-ignored`).
    #[ignore = "needs the network; set QMT_RUN_LIVE_RECIPES=1"]
    #[tokio::test]
    async fn live_download_and_cancel() {
        if std::env::var("QMT_RUN_LIVE_RECIPES").as_deref() != Ok("1") {
            eprintln!("skipped: QMT_RUN_LIVE_RECIPES is not 1");
            return;
        }
        let home = tempfile::tempdir().unwrap();
        // SAFETY: this test is the only one that touches the environment, and nextest runs
        // each test in its own process.
        unsafe { std::env::set_var("HF_HOME", home.path()) };

        let small = [HfFileRef::new(
            "hf-internal-testing/tiny-random-gpt2",
            "config.json",
        )];
        let total = Arc::new(AtomicU64::new(0));
        let seen = Arc::clone(&total);
        let progress: ProgressCallback = Box::new(move |p: DownloadProgress| {
            seen.store(p.bytes_downloaded, Ordering::SeqCst);
        });
        let paths = download_hf_files(&small, None, None, progress)
            .await
            .unwrap();
        assert!(paths[0].is_file());
        assert!(total.load(Ordering::SeqCst) > 0);

        let big = [HfFileRef::new(
            "hf-internal-testing/tiny-random-gpt2",
            "pytorch_model.bin",
        )];
        let task = tokio::spawn(async move {
            let progress: ProgressCallback = Box::new(|_| {});
            download_hf_files(&big, None, None, progress).await
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        task.abort();
        let outcome = task.await;
        assert!(outcome.is_err_and(|e| e.is_cancelled()));
    }
}
