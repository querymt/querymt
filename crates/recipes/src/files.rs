//! The files of a recipe and whether they are in the Hugging Face cache.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};

use querymt_provider_common::{
    DownloadProgress, DownloadStatus, HfFileRef, ProgressCallback, cached_hf_file_at,
    cached_hf_files_together, cached_hf_snapshot_dir, download_hf_files, hf_file_sizes,
    hf_revision_files, publish_hf_ref, split_parts,
};
use serde_json::{Map, Value};

use crate::document::{HfFile, ModelArtifact, Recipe, VLLM_PROVIDER};

const REQUIRED: &[&str] = &["config.json", "tokenizer.json"];
const OPTIONAL: &[&str] = &[
    "tokenizer_config.json",
    "generation_config.json",
    "chat_template.jinja",
];
const WEIGHTS: &str = "model.safetensors";
const INDEX_FILE: &str = "model.safetensors.index.json";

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
    let Some(file) = model.model.file() else {
        return Vec::new();
    };
    if model.shards.is_empty() {
        split_parts(&file.path)
    } else {
        vec![file.path.clone()]
    }
}

/// Every file the recipe needs: the parts of the model file ([`model_parts`]), the projector,
/// the shards and the draft model.
pub fn needed_files(recipe: &Recipe) -> Vec<HfFile> {
    let model = &recipe.model;
    let mut files: Vec<HfFile> = model_parts(recipe)
        .into_iter()
        .map(|path| HfFile {
            repo: model.model.repo().to_owned(),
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
        && cached_hf_files_together(cache_root, recipe.model.model.repo(), &parts, None).is_none();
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
    if recipe.provider.base() == VLLM_PROVIDER {
        let artifact = &recipe.model.model;
        let Some(dir) =
            cached_hf_snapshot_dir(cache_root, artifact.repo(), revision.unwrap_or("main"))
        else {
            return 0;
        };
        let files = match artifact {
            ModelArtifact::File(file) => vec![file.path.clone()],
            ModelArtifact::Snapshot(_) => snapshot_files_in(&dir).unwrap_or_default(),
        };
        return files
            .iter()
            .filter_map(|file| std::fs::metadata(dir.join(file)).ok())
            .map(|file| file.len())
            .sum();
    }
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
    let ready = if recipe.provider.base() == VLLM_PROVIDER {
        cached_vllm_model(recipe, cache_root, revision).is_some()
    } else {
        missing_files_at(recipe, cache_root, revision).is_empty()
    };
    if ready { State::Ready } else { State::Missing }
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

fn indexed_shards(path: &Path) -> Result<Vec<String>, String> {
    let read = || -> Result<Value, Box<dyn std::error::Error>> {
        Ok(serde_json::from_reader(std::io::BufReader::new(
            std::fs::File::open(path)?,
        ))?)
    };
    let index = read().map_err(|e| format!("invalid {INDEX_FILE}: {e}"))?;
    let weights = index["weight_map"]
        .as_object()
        .filter(|weights| !weights.is_empty())
        .ok_or_else(|| format!("missing or empty weight_map in {INDEX_FILE}"))?;
    let mut shards = BTreeSet::new();
    for value in weights.values() {
        let name = value
            .as_str()
            .filter(|name| {
                name.ends_with(".safetensors") && !name.contains(['/', '\\', '\0', ':', '?', '#'])
            })
            .ok_or_else(|| {
                format!(
                    "invalid shard name {value} in {INDEX_FILE}; expected a root .safetensors file"
                )
            })?;
        shards.insert(name.to_owned());
    }
    Ok(shards.into_iter().collect())
}

fn snapshot_files_in(dir: &Path) -> Result<Vec<String>, String> {
    let mut names: Vec<_> = REQUIRED.iter().map(|name| (*name).to_owned()).collect();
    let index = dir.join(INDEX_FILE);
    if index.is_file() {
        names.push(INDEX_FILE.to_owned());
        names.extend(indexed_shards(&index)?);
    } else {
        names.push(WEIGHTS.to_owned());
    }
    names.extend(
        OPTIONAL
            .iter()
            .filter(|name| dir.join(name).is_file())
            .map(|name| (*name).to_owned()),
    );
    Ok(names)
}

fn cached_vllm_model(recipe: &Recipe, root: &Path, revision: Option<&str>) -> Option<PathBuf> {
    let artifact = &recipe.model.model;
    let dir = cached_hf_snapshot_dir(root, artifact.repo(), revision.unwrap_or("main"))?;
    match artifact {
        ModelArtifact::File(file) => {
            let path = dir.join(&file.path);
            path.is_file().then_some(path)
        }
        ModelArtifact::Snapshot(_) => snapshot_files_in(&dir)
            .ok()?
            .iter()
            .all(|file| dir.join(file).is_file())
            .then_some(dir),
    }
}

/// Bind vLLM recipe options to the cached model without following the path's final symlink
/// (its .gguf extension matters). Explicit nulls clear inherited Hub settings in the host merge.
pub fn bind_vllm_cached_model(
    recipe: &Recipe,
    root: &Path,
    options: &mut Map<String, Value>,
) -> Option<()> {
    let path = cached_vllm_model(recipe, root, recipe.model.revision.as_deref())?;
    let path = std::path::absolute(path).ok()?;
    options.insert("model".into(), Value::String(path.to_str()?.to_owned()));
    for key in ["revision", "hf_revision", "hf_file", "hf_cache_dir"] {
        options.insert(key.into(), Value::Null);
    }
    Some(())
}

/// One pinned vLLM download, resolved before any weight transfer. Only `finish` publishes it.
pub struct VllmDownload {
    repo: String,
    revision: String,
    commit: String,
    needed: Vec<String>,
    index_bytes: u64,
    pub missing: Vec<HfFileRef>,
    pub bytes: u64,
}

impl VllmDownload {
    /// Keep the bytes fetched during index discovery in subsequent progress reports.
    pub fn transfer_progress(&self, report: ProgressCallback) -> ProgressCallback {
        let prefix = self.index_bytes;
        Box::new(move |mut p| {
            p.bytes_downloaded = p.bytes_downloaded.saturating_add(prefix);
            p.bytes_total = p.bytes_total.map(|total| total.saturating_add(prefix));
            if p.percent.is_some() {
                p.percent = p
                    .bytes_total
                    .filter(|&total| total != 0)
                    .map(|total| 100. * (p.bytes_downloaded.min(total) as f32 / total as f32));
            }
            report(p);
        })
    }

    /// Publish only once the entire planned set is present in the immutable snapshot.
    pub fn finish(self, root: &Path) -> Result<(), String> {
        let dir = cached_hf_snapshot_dir(root, &self.repo, &self.commit);
        for file in &self.needed {
            if !dir.as_ref().is_some_and(|dir| dir.join(file).is_file()) {
                return Err(format!(
                    "missing {file} in {} at {}",
                    self.repo, self.commit
                ));
            }
        }
        publish_hf_ref(root, &self.repo, &self.revision, &self.commit).map_err(|e| e.to_string())
    }
}

/// Resolve the exact model revision and discover missing files and their transfer size. Fetch
/// the index, if needed, by commit first. Dropping this future does not publish a ref.
pub async fn discover_vllm_download(
    recipe: &Recipe,
    root: &Path,
    progress: ProgressCallback,
) -> Result<Option<VllmDownload>, String> {
    if state(recipe, root) == State::Ready {
        return Ok(None);
    }
    let revision = recipe.model.revision.as_deref().unwrap_or("main");
    let (commit, listing) = hf_revision_files(recipe.model.model.repo(), revision)
        .await
        .map_err(|e| e.to_string())?;
    discover_at(
        recipe,
        root,
        commit,
        listing,
        |index| async move {
            let hint = recipe.model.size_bytes;
            let progress = Box::new(move |mut p: DownloadProgress| {
                if matches!(p.status, DownloadStatus::Completed) {
                    p.status = DownloadStatus::Downloading;
                }
                p.bytes_total = hint;
                p.percent = None;
                p.eta_seconds = None;
                progress(p);
            });
            download_hf_files(&[index], None, None, progress)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        },
        |commit, paths| async move {
            hf_file_sizes(recipe.model.model.repo(), &commit, paths)
                .await
                .map_err(|e| e.to_string())
        },
    )
    .await
    .map(Some)
}

async fn discover_at<F, Index, G, Size>(
    recipe: &Recipe,
    root: &Path,
    commit: String,
    listing: BTreeMap<String, Option<u64>>,
    fetch_index: F,
    file_size: G,
) -> Result<VllmDownload, String>
where
    F: FnOnce(HfFileRef) -> Index,
    Index: Future<Output = Result<(), String>>,
    G: FnOnce(String, Vec<String>) -> Size,
    Size: Future<Output = Result<BTreeMap<String, u64>, String>>,
{
    let artifact = &recipe.model.model;
    let repo = artifact.repo();
    let listed = |file: &str| {
        listing
            .get(file)
            .ok_or_else(|| format!("missing {file} in {repo} at {commit}"))
    };
    let reference = |file: &str| HfFileRef::new(repo, file).with_revision(&commit);
    let cached = |file: &str| cached_hf_file_at(root, repo, file, Some(&commit));
    let mut index_bytes = 0;
    let needed = match artifact {
        ModelArtifact::File(file) => vec![file.path.clone()],
        ModelArtifact::Snapshot(_) => {
            for name in REQUIRED {
                listed(name)?;
            }
            let mut names: Vec<_> = REQUIRED.iter().map(|name| (*name).to_owned()).collect();
            if listing.contains_key(INDEX_FILE) {
                let fetch = cached(INDEX_FILE).is_none();
                if fetch {
                    fetch_index(reference(INDEX_FILE)).await?;
                }
                let index = cached(INDEX_FILE)
                    .ok_or_else(|| format!("missing {INDEX_FILE} in {repo} at {commit}"))?;
                if fetch {
                    index_bytes = index
                        .metadata()
                        .map_err(|e| format!("cannot read {INDEX_FILE}: {e}"))?
                        .len();
                }
                names.push(INDEX_FILE.to_owned());
                names.extend(indexed_shards(&index)?);
            } else {
                names.push(WEIGHTS.to_owned());
            }
            names.extend(
                OPTIONAL
                    .iter()
                    .filter(|name| listing.contains_key(**name))
                    .map(|name| (*name).to_owned()),
            );
            names
        }
    };
    // Validate the entire set before doing any weight transfer or probing file sizes.
    for file in &needed {
        listed(file)?;
    }
    let missing: Vec<_> = needed
        .iter()
        .filter(|file| cached(file).is_none())
        .map(|file| reference(file))
        .collect();
    let unsized_files: Vec<_> = missing
        .iter()
        .filter(|file| listing[&file.file].is_none())
        .map(|file| file.file.clone())
        .collect();
    let sizes = if unsized_files.is_empty() {
        BTreeMap::new()
    } else {
        file_size(commit.clone(), unsized_files).await?
    };
    let mut bytes = 0u64;
    for file in &missing {
        let size = listing[&file.file]
            .or_else(|| sizes.get(&file.file).copied())
            .ok_or_else(|| format!("missing size for {} in {repo} at {commit}", file.file))?;
        bytes = bytes
            .checked_add(size)
            .ok_or_else(|| format!("download size overflow for {repo}"))?;
    }
    Ok(VllmDownload {
        repo: repo.to_owned(),
        revision: recipe
            .model
            .revision
            .clone()
            .unwrap_or_else(|| "main".into()),
        commit,
        needed,
        index_bytes,
        missing,
        bytes,
    })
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
    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const INDEX: &str = r#"{"weight_map":{"a":"part-1.safetensors","b":"part-2.safetensors","c":"part-2.safetensors"}}"#;

    fn vllm_recipe(reference: &str, extra: &str) -> Recipe {
        Recipe::parse(&format!("format = 1\nid = 'v'\ntitle = 'V'\n[provider]\nfactory = 'vllm_cpp'\n[model]\nref = 'hf:o/r{reference}'\n{extra}")).unwrap()
    }

    fn snapshot_file(root: &Path, commit: &str, file: &str, text: &str) {
        let path = root.join("models--o--r/snapshots").join(commit).join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn snapshot_requires_a_single_complete_revision() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let refs = root.join("models--o--r/refs");
        std::fs::create_dir_all(&refs).unwrap();
        std::fs::write(refs.join("main"), A).unwrap();
        let recipe = vllm_recipe("", "");
        for (file, text) in [
            ("config.json", "{}"),
            ("tokenizer.json", "{}"),
            ("part-1.safetensors", "a"),
            ("model.safetensors.index.json", INDEX),
        ] {
            snapshot_file(root, A, file, text);
        }
        snapshot_file(root, B, "part-2.safetensors", "b");
        assert_eq!(state(&recipe, root), State::Missing);
        snapshot_file(root, A, "part-2.safetensors", "b");
        assert_eq!(state(&recipe, root), State::Ready);
        for bad in [
            "bad JSON",
            r#"{"weight_map":{}}"#,
            r#"{"weight_map":{"a":"../part-2.safetensors"}}"#,
        ] {
            snapshot_file(root, A, "model.safetensors.index.json", bad);
            assert_eq!(state(&recipe, root), State::Missing);
        }
        snapshot_file(root, B, "config.json", "{}");
        snapshot_file(root, B, "tokenizer.json", "{}");
        snapshot_file(root, B, "model.safetensors", "single");
        assert_eq!(state(&recipe, root), State::Missing);
        assert_eq!(state_at(&recipe, root, Some(B)), State::Ready);
        snapshot_file(root, B, "standalone.gguf", "GGUF");
        let gguf = vllm_recipe(":standalone.gguf", "");
        assert_eq!(state(&gguf, root), State::Missing);
        assert_eq!(state_at(&gguf, root, Some(B)), State::Ready);
    }

    fn listing(files: &[&str]) -> BTreeMap<String, Option<u64>> {
        files
            .iter()
            .map(|name| (name.to_string(), Some(4)))
            .collect()
    }

    #[tokio::test]
    async fn completed_pull_makes_the_requested_revision_ready() {
        for (requested, extra) in [("main", ""), ("release/test", "revision = 'release/test'")] {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            let recipe = vllm_recipe("", extra);
            let present = [
                "config.json",
                "tokenizer.json",
                INDEX_FILE,
                "part-1.safetensors",
                "part-2.safetensors",
                "tokenizer_config.json",
                "generation_config.json",
                "chat_template.jinja",
                "README.md",
            ];
            let make_plan = || {
                discover_at(
                    &recipe,
                    root,
                    B.to_string(),
                    listing(&present),
                    |file| async move {
                        assert_eq!(file.file, INDEX_FILE);
                        assert_eq!(file.revision.as_deref(), Some(B));
                        snapshot_file(root, B, INDEX_FILE, INDEX);
                        Ok(())
                    },
                    |_, _| async { panic!("the listing already included sizes") },
                )
            };
            let plan = make_plan().await.unwrap();
            assert_eq!(plan.bytes, 28);
            assert_eq!(
                plan.missing
                    .iter()
                    .map(|f| f.file.as_str())
                    .collect::<Vec<_>>(),
                [
                    "config.json",
                    "tokenizer.json",
                    "part-1.safetensors",
                    "part-2.safetensors",
                    "tokenizer_config.json",
                    "generation_config.json",
                    "chat_template.jinja"
                ]
            );
            assert!(
                plan.missing
                    .iter()
                    .all(|f| f.revision.as_deref() == Some(B))
            );
            let ref_path = root.join("models--o--r/refs").join(requested);
            assert!(!ref_path.exists());
            assert_eq!(state(&recipe, root), State::Missing);
            for name in ["config.json", "tokenizer.json", WEIGHTS] {
                snapshot_file(root, A, name, "old");
            }
            publish_hf_ref(root, "o/r", requested, A).unwrap();
            assert!(
                plan.finish(root)
                    .unwrap_err()
                    .contains("missing config.json")
            );
            assert_eq!(std::fs::read_to_string(&ref_path).unwrap(), A);
            let plan = make_plan().await.unwrap();
            for file in &plan.missing {
                snapshot_file(root, B, &file.file, "data");
            }
            drop(plan); // cancelled after transfer, before publication
            assert_eq!(std::fs::read_to_string(&ref_path).unwrap(), A);
            let done = make_plan().await.unwrap();
            assert!(done.missing.is_empty());
            done.finish(root).unwrap();
            assert_eq!(std::fs::read_to_string(&ref_path).unwrap(), B);
            let reopened = vllm_recipe("", extra);
            assert_eq!(state(&reopened, root), State::Ready);
            // The production warm path exits before consulting even the listing.
            assert!(
                discover_vllm_download(&reopened, root, Box::new(|_| panic!("warm download")))
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn failed_discovery_does_not_publish_a_ref_or_fetch_weights() {
        let recipe = vllm_recipe("", "");
        for (index, error) in [
            (None, "missing model.safetensors"),
            (Some("bad"), "invalid model.safetensors.index.json"),
            (Some(INDEX), "missing part-2.safetensors"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            let mut list = listing(&["config.json", "tokenizer.json", "part-1.safetensors"]);
            if index.is_some() {
                list.insert(INDEX_FILE.to_string(), Some(4));
            }
            let result = discover_at(
                &recipe,
                root,
                A.to_string(),
                list,
                |file| async move {
                    assert_eq!(file.file, INDEX_FILE);
                    snapshot_file(root, A, INDEX_FILE, index.unwrap());
                    Ok(())
                },
                |_, _| async { panic!("invalid listing cannot probe sizes") },
            )
            .await;
            assert!(result.err().unwrap().contains(error));
            assert!(!root.join("models--o--r/refs/main").exists());
        }
    }

    #[tokio::test]
    async fn pinned_single_weights_and_gguf_need_only_their_own_files() {
        for (reference, files) in [
            ("", vec!["config.json", "tokenizer.json", WEIGHTS]),
            (":small.gguf", vec!["small.gguf"]),
        ] {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            let recipe = vllm_recipe(reference, &format!("revision = '{A}'"));
            let list = files.iter().map(|f| (f.to_string(), None)).collect();
            let plan = discover_at(
                &recipe,
                root,
                A.to_string(),
                list,
                |_| async { panic!("no index in either model form") },
                |commit, paths| async move {
                    assert_eq!(commit, A);
                    Ok(paths.into_iter().map(|file| (file, 5)).collect())
                },
            )
            .await
            .unwrap();
            assert_eq!(plan.missing.len(), files.len());
            assert_eq!(plan.bytes, files.len() as u64 * 5);
            for name in files {
                snapshot_file(root, A, name, "bytes");
            }
            plan.finish(root).unwrap();
            assert_eq!(state(&recipe, root), State::Ready);
            assert!(!root.join("models--o--r/refs").exists());
        }
    }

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
