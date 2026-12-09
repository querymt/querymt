//! Fakes and fixtures for the recipe tests: a temporary recipes folder and Hugging Face cache,
//! fixed machine facts, a scripted transport, a fake downloader and a scripted prompter.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use querymt_provider_common::{DownloadProgress, DownloadStatus, HfFileRef, ProgressCallback};
use querymt_recipes::catalog::CatalogManager;
use querymt_recipes::machine::MachineFacts;
use querymt_recipes::reference::fake::FakeTransport;
use querymt_recipes::store::Store;
use tempfile::TempDir;

use super::Env;
use super::plan::{PlanInput, ProviderRef};
use super::step::{Downloader, Prompter};

pub const REPO: &str = "unsloth/Qwen4-35B-A3B-GGUF";
pub const FILE: &str = "Qwen4-35B-A3B-UD-Q4_K_XL.gguf";
pub const EMPTY_CATALOG: &str = r#"{"format":1,"name":"querymt","recipes":[]}"#;

/// A valid recipe document. `extra` is appended after `[model]`.
pub fn recipe_doc(id: &str, extra: &str) -> String {
    format!(
        "format = 1\nid = \"{id}\"\ntitle = \"Recipe {id}\"\n[provider]\nfactory = \"llama_cpp\"\n[model]\nref = \"hf:{REPO}:{FILE}\"\nsize_bytes = 2000000000\n{extra}"
    )
}

pub fn machine_24gb() -> MachineFacts {
    MachineFacts {
        ram_gb: Some(64.0),
        gpus_gb: Some(vec![24.0]),
        unified: false,
    }
}

pub struct Fx {
    pub env: Env,
    pub transport: Arc<FakeTransport>,
    pub dir: TempDir,
    pub cache: TempDir,
}

impl Fx {
    pub fn new() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let transport = Arc::new(FakeTransport::default());
        let env = Env {
            store: Store::new(dir.path()),
            catalogs: CatalogManager::with_embedded(dir.path(), EMPTY_CATALOG),
            cache_root: cache.path().to_path_buf(),
            machine: machine_24gb(),
            transport: transport.clone(),
        };
        Fx {
            env,
            transport,
            dir,
            cache,
        }
    }

    pub fn save(&self, doc: &str) {
        std::fs::create_dir_all(self.dir.path()).unwrap();
        let recipe = querymt_recipes::document::Recipe::parse(doc).unwrap();
        self.env.store.save(&recipe, true).unwrap();
    }

    /// Put `path` of `repo` into the fake Hugging Face cache.
    pub fn cache_file(&self, repo: &str, path: &str) {
        cache_file(self.cache.path(), repo, path);
    }

    /// Cache the files of the standard recipe.
    pub fn cache_model(&self) {
        self.cache_file(REPO, FILE);
    }

    /// Write a catalog copy (as if fetched) for `name`.
    pub fn catalog_copy(&self, name: &str, json: &str) {
        let path = self
            .dir
            .path()
            .join("catalogs")
            .join(format!("{name}.json"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, json).unwrap();
    }
}

pub fn cache_file(root: &Path, repo: &str, path: &str) {
    let file = root
        .join(format!("models--{}", repo.replace('/', "--")))
        .join("snapshots/abc")
        .join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, b"gguf").unwrap();
}

pub fn providers() -> Vec<ProviderRef> {
    vec![ProviderRef {
        name: "llama_cpp".into(),
        factory: None,
    }]
}

pub fn input() -> PlanInput {
    PlanInput {
        providers: providers(),
        interactive: true,
        ..PlanInput::default()
    }
}

/// Answers the question with a fixed value and records what was asked.
pub struct Prompt {
    pub answer: bool,
    pub asked: Vec<String>,
}

impl Prompt {
    pub fn new(answer: bool) -> Self {
        Self {
            answer,
            asked: Vec::new(),
        }
    }
}

impl Prompter for Prompt {
    fn confirm(&mut self, question: &str) -> bool {
        self.asked.push(question.to_string());
        self.answer
    }
}

/// Scripted progress and an optional hang, recording whether it was dropped midway.
#[derive(Default)]
pub struct FakeDownloader {
    pub calls: Mutex<Vec<Vec<HfFileRef>>>,
    pub hang: bool,
    pub started: Arc<AtomicBool>,
    pub dropped: Arc<AtomicBool>,
    pub fail: Option<String>,
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl Downloader for FakeDownloader {
    async fn download(
        &self,
        files: &[HfFileRef],
        _revision: Option<&str>,
        _total_hint: Option<u64>,
        progress: ProgressCallback,
    ) -> Result<(), String> {
        self.calls.lock().unwrap().push(files.to_vec());
        self.started.store(true, Ordering::SeqCst);
        let _guard = DropFlag(self.dropped.clone());
        progress(DownloadProgress {
            bytes_downloaded: 1_500_000_000,
            bytes_total: Some(3_000_000_000),
            percent: Some(50.0),
            speed_bps: Some(50_000_000),
            eta_seconds: Some(30),
            status: DownloadStatus::Downloading,
        });
        if self.hang {
            std::future::pending::<()>().await;
        }
        match &self.fail {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
}
