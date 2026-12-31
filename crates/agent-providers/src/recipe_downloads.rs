//! Recipe downloads (design D7): at most one running download, cancelled by aborting its task,
//! a free-space check before it starts, throttled `querymt/recipes/downloadProgress`
//! notifications, and a model list refresh when it ends.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use querymt_provider_common::{DownloadProgress, HfFileRef, ProgressCallback};
use querymt_recipes::document::{Recipe, VLLM_PROVIDER};
use querymt_recipes::files;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use typeshare::typeshare;

use crate::model_inventory::ModelInventory;
use crate::recipes::{ActiveDownload, RecipeService, SelectError};
use querymt_agent_kernel::error::AgentError;
use querymt_agent_kernel::extension::Notifier;

/// The notification a client gets while a recipe downloads.
pub(crate) const DOWNLOAD_PROGRESS_METHOD: &str = "querymt/recipes/downloadProgress";

/// At most four progress notifications per second (the final one is always sent).
pub(crate) const MIN_PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// The body of `querymt/recipes/downloadProgress`.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct RecipeDownloadProgress {
    pub id: String,
    /// `downloading`, `completed`, `failed` or `cancelled`.
    pub state: String,
    #[typeshare(serialized_as = "number")]
    pub bytes_done: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<number>")]
    pub bytes_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<number>")]
    pub bytes_per_second: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `provider` while a pinned provider build is fetched, before the recipe's files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
}

impl RecipeDownloadProgress {
    fn new(id: &str, state: &str, bytes_done: u64, bytes_total: Option<u64>) -> Self {
        Self {
            id: id.to_string(),
            state: state.to_string(),
            bytes_done,
            bytes_total,
            bytes_per_second: None,
            error: None,
            phase: None,
        }
    }
}

/// Fetches files into the Hugging Face cache. Tests pass a scripted one.
#[async_trait]
pub(crate) trait Downloader: Send + Sync {
    async fn download(
        &self,
        files: Vec<HfFileRef>,
        revision: Option<String>,
        total_hint: Option<u64>,
        progress: ProgressCallback,
    ) -> Result<(), String>;
}

/// The real downloader.
pub(crate) struct HfDownloader;

#[async_trait]
impl Downloader for HfDownloader {
    async fn download(
        &self,
        files: Vec<HfFileRef>,
        revision: Option<String>,
        total_hint: Option<u64>,
        progress: ProgressCallback,
    ) -> Result<(), String> {
        querymt_provider_common::download_hf_files(
            &files,
            revision.as_deref(),
            total_hint,
            progress,
        )
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
    }
}

/// Free bytes on the volume of a folder.
pub(crate) type FreeSpace = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// What a download needs from the agent.
#[derive(Clone)]
pub(crate) struct DownloadContext {
    pub service: Arc<RecipeService>,
    /// The plugin registry pinned provider builds are fetched into.
    pub plugins: Arc<querymt::plugin::host::PluginRegistry>,
    /// Sends `querymt/recipes/downloadProgress`: what `b.notification::<DownloadProgress>()`
    /// returned at install.
    pub notifier: Notifier<crate::ext_recipes::DownloadProgress>,
    pub inventory: ModelInventory,
}

/// What a start did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartState {
    Downloading,
    Ready,
}

impl StartState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            StartState::Downloading => "downloading",
            StartState::Ready => "ready",
        }
    }
}

/// One per agent handle.
pub(crate) struct RecipeDownloads {
    downloader: Mutex<Arc<dyn Downloader>>,
    free_space: Mutex<FreeSpace>,
    interval: Duration,
    /// The task of the running download. Locked before `RecipeService::active`.
    task: Mutex<Option<RunningDownload>>,
}

struct RunningDownload {
    handle: JoinHandle<()>,
    cancelled: Arc<AtomicBool>,
}

enum DownloadFiles {
    Known(Vec<HfFileRef>, Option<String>),
    Vllm(Box<Recipe>, FreeSpace),
}

impl Default for RecipeDownloads {
    fn default() -> Self {
        Self::new(
            Arc::new(HfDownloader),
            Arc::new(querymt_recipes::machine::free_disk_bytes),
        )
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn rejected(message: String, data: serde_json::Value) -> AgentError {
    AgentError::ModelSelectionRejected { message, data }
}

impl RecipeDownloads {
    pub(crate) fn new(downloader: Arc<dyn Downloader>, free_space: FreeSpace) -> Self {
        Self {
            downloader: Mutex::new(downloader),
            free_space: Mutex::new(free_space),
            interval: MIN_PROGRESS_INTERVAL,
            task: Mutex::new(None),
        }
    }

    /// Another minimum time between progress notifications (tests).
    #[cfg(test)]
    pub(crate) fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// Start downloading the missing files of `recipe`. Returns at once.
    pub(crate) fn start(
        &self,
        ctx: &DownloadContext,
        recipe: &Recipe,
    ) -> Result<StartState, AgentError> {
        let service = &ctx.service;
        // A recipe on a host-added provider needs its pinned artifact first, and only a trusted
        // one is ever fetched.
        let pin = service
            .pin_to_fetch(recipe, &ctx.plugins)
            .map_err(SelectError::into_agent_error)?;
        if pin.is_none() && files::state(recipe, service.cache_root()) == files::State::Ready {
            return Ok(StartState::Ready);
        }
        let mut task = lock(&self.task);
        {
            let active = lock(&service.active);
            if let Some(active) = active.as_ref() {
                if active.id == recipe.id {
                    return Ok(StartState::Downloading);
                }
                return Err(rejected(
                    format!(
                        "recipe `{}` is downloading; wait for it or cancel it",
                        active.id
                    ),
                    json!({"error": "download_in_progress", "recipe": active.id}),
                ));
            }
        }
        let vllm = recipe.provider.base() == VLLM_PROVIDER;
        if !vllm
            && recipe.model.size_bytes.is_some()
            && let Some(needed) = service.missing_bytes(recipe)
            && needed > 0
        {
            let free_space = Arc::clone(&lock(&self.free_space));
            if let Some(free) = free_space(service.cache_root())
                && free < needed
            {
                return Err(rejected(
                    format!("not enough disk space: {needed} bytes needed, {free} free"),
                    json!({
                        "error": "not_enough_disk_space",
                        "recipe": recipe.id,
                        "needed_bytes": needed,
                        "free_bytes": free,
                    }),
                ));
            }
        }
        let files = if vllm {
            DownloadFiles::Vllm(
                Box::new(recipe.clone()),
                Arc::clone(&lock(&self.free_space)),
            )
        } else {
            DownloadFiles::Known(
                files::download_refs(recipe, service.cache_root()),
                recipe.model.revision.clone(),
            )
        };
        let id = recipe.id.clone();
        let total_hint = recipe.model.size_bytes;
        *lock(&service.active) = Some(ActiveDownload {
            id: id.clone(),
            bytes_done: 0,
            bytes_total: total_hint,
        });
        let downloader = Arc::clone(&lock(&self.downloader));
        let ctx = ctx.clone();
        let interval = self.interval;
        let cancelled = Arc::new(AtomicBool::new(false));
        let handle = tokio::spawn(run_download(
            ctx,
            downloader,
            id,
            pin,
            files,
            total_hint,
            interval,
            cancelled.clone(),
        ));
        *task = Some(RunningDownload { handle, cancelled });
        Ok(StartState::Downloading)
    }

    /// Stop the download of `id`. `false` (and nothing sent) when `id` is not downloading.
    pub(crate) async fn cancel(&self, ctx: &DownloadContext, id: &str) -> bool {
        let last = {
            let mut task = lock(&self.task);
            let mut active = lock(&ctx.service.active);
            if !active.as_ref().is_some_and(|a| a.id == id) {
                return false;
            }
            let last = active.take();
            if let Some(task) = task.take() {
                task.cancelled.store(true, Ordering::Relaxed);
                task.handle.abort();
            }
            last
        };
        let (done, total) = last.map_or((0, None), |a| (a.bytes_done, a.bytes_total));
        ctx.notifier
            .send(&RecipeDownloadProgress::new(id, "cancelled", done, total))
            .await;
        ctx.inventory.invalidate_local().await;
        true
    }
}

/// The first phase of a download for a host-added provider: fetch the pinned artifact, load it
/// and check the type it reports. `Err` is the text of the failure.
async fn fetch_pinned_provider(
    ctx: &DownloadContext,
    id: &str,
    entry: &querymt_recipes::provider::TrustedPin,
    total: Option<u64>,
) -> Result<(), String> {
    let mut message = RecipeDownloadProgress::new(id, "downloading", 0, total);
    message.phase = Some("provider".to_string());
    ctx.notifier.send(&message).await;
    ctx.service
        .load_pinned(&ctx.plugins, entry)
        .await
        .map(|_| ())
        .map_err(|error| match error {
            SelectError::PinUnavailable { message, .. } => message,
            other => format!("{other:?}"),
        })
}

#[expect(
    clippy::too_many_arguments,
    reason = "baseline debt; use a parameter struct"
)]
async fn run_download(
    ctx: DownloadContext,
    downloader: Arc<dyn Downloader>,
    id: String,
    pin: Option<querymt_recipes::provider::TrustedPin>,
    files: DownloadFiles,
    total_hint: Option<u64>,
    interval: Duration,
    cancelled: Arc<AtomicBool>,
) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<RecipeDownloadProgress>();
    let callback: Arc<dyn Fn(DownloadProgress) + Send + Sync> = {
        let service = Arc::clone(&ctx.service);
        let id = id.clone();
        let last_sent: Mutex<Option<Instant>> = Mutex::new(None);
        let cancelled = cancelled.clone();
        Arc::new(move |progress: DownloadProgress| {
            {
                let mut active = lock(&service.active);
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(active) = active.as_mut().filter(|a| a.id == id) {
                    active.bytes_done = progress.bytes_downloaded;
                    active.bytes_total = progress.bytes_total.or(active.bytes_total);
                }
            }
            let now = Instant::now();
            let mut last = lock(&last_sent);
            if last.is_none_or(|t| now.duration_since(t) >= interval) {
                *last = Some(now);
                let mut message = RecipeDownloadProgress::new(
                    &id,
                    "downloading",
                    progress.bytes_downloaded,
                    progress.bytes_total.or(total_hint),
                );
                message.bytes_per_second = progress.speed_bps;
                let _ = tx.send(message);
            }
        })
    };
    let discovery_ctx = &ctx;
    let discovery_id = &id;
    let forward = async {
        while let Some(message) = rx.recv().await {
            ctx.notifier.send(&message).await;
        }
    };
    let provider_phase = match &pin {
        Some(entry) => fetch_pinned_provider(&ctx, &id, entry, total_hint).await,
        None => Ok(()),
    };
    let (result, ()) = tokio::join!(
        async move {
            // Resolve and fetch model data only after the pinned provider is ready.
            provider_phase?;
            match files {
                DownloadFiles::Known(refs, revision) => {
                    if !refs.is_empty() {
                        downloader
                            .download(refs, revision, total_hint, Box::new(move |p| callback(p)))
                            .await?;
                    }
                    Ok(None)
                }
                DownloadFiles::Vllm(recipe, free_space) => {
                    let mut message =
                        RecipeDownloadProgress::new(discovery_id, "downloading", 0, total_hint);
                    message.phase = Some("discovering".to_owned());
                    discovery_ctx.notifier.send(&message).await;
                    let root = discovery_ctx.service.cache_root();
                    let index_progress = callback.clone();
                    let plan = files::discover_vllm_download(
                        &recipe,
                        root,
                        Box::new(move |p| index_progress(p)),
                    )
                    .await?;
                    if let Some(plan) = &plan {
                        if let Some(free) = free_space(root)
                            && free < plan.bytes
                        {
                            return Err(format!(
                                "not enough disk space: {} bytes needed, {free} free",
                                plan.bytes
                            ));
                        }
                        if !plan.missing.is_empty() {
                            downloader
                                .download(
                                    plan.missing.clone(),
                                    None,
                                    Some(plan.bytes),
                                    plan.transfer_progress(Box::new(move |p| callback(p))),
                                )
                                .await?;
                        }
                    }
                    Ok(plan)
                }
            }
        },
        forward
    );
    // A cancel has already taken the entry (and is aborting this task).
    let (last, result) = {
        let mut active = lock(&ctx.service.active);
        if cancelled.load(Ordering::Relaxed) || !active.as_ref().is_some_and(|a| a.id == id) {
            return;
        }
        let Some(last) = active.take() else { return };
        // Finalization and cancellation both hold the active lock: an accepted cancellation
        // cannot advance the ref, even if a new download for the same id has already started.
        let result =
            result.and_then(|plan| plan.map_or(Ok(()), |p| p.finish(ctx.service.cache_root())));
        (last, result)
    };
    let message = match result {
        Ok(()) => {
            let total = last.bytes_total.unwrap_or(last.bytes_done);
            RecipeDownloadProgress::new(
                &id,
                "completed",
                total.max(last.bytes_done),
                last.bytes_total,
            )
        }
        Err(error) => {
            let mut message =
                RecipeDownloadProgress::new(&id, "failed", last.bytes_done, last.bytes_total);
            message.error = Some(error);
            message
        }
    };
    ctx.notifier.send(&message).await;
    // The entry turns `ready` (or back to `missing`) and `querymt/models/changed` follows.
    ctx.inventory.invalidate_local().await;
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use tokio::sync::{Notify, broadcast};

    use super::*;
    use crate::recipes::test_support::*;
    use querymt_agent_kernel::acp::protocol::ExtNotification;
    use querymt_agent_kernel::test_utils::TestAgent;

    /// Emits scripted `(bytes_done, bytes_total)` events, then waits for `gate` when there is
    /// one, then writes the files (when `write`) and returns `result`.
    struct Scripted {
        events: Vec<(u64, Option<u64>)>,
        pause: Duration,
        gate: Option<Arc<Notify>>,
        result: Result<(), String>,
        write: Vec<String>,
        cache: std::path::PathBuf,
        calls: Arc<AtomicUsize>,
    }

    impl Scripted {
        fn new(f: &Fixture) -> Self {
            Self {
                events: Vec::new(),
                pause: Duration::ZERO,
                gate: None,
                result: Ok(()),
                write: Vec::new(),
                cache: f.cache.path().to_path_buf(),
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    #[async_trait]
    impl Downloader for Scripted {
        async fn download(
            &self,
            _files: Vec<HfFileRef>,
            _revision: Option<String>,
            _total_hint: Option<u64>,
            progress: ProgressCallback,
        ) -> Result<(), String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            for (done, total) in &self.events {
                progress(DownloadProgress {
                    bytes_downloaded: *done,
                    bytes_total: *total,
                    percent: None,
                    speed_bps: Some(1_000),
                    eta_seconds: None,
                    status: querymt_provider_common::DownloadStatus::Downloading,
                });
                if !self.pause.is_zero() {
                    tokio::time::sleep(self.pause).await;
                }
            }
            if let Some(gate) = &self.gate {
                gate.notified().await;
            }
            for path in &self.write {
                let file = self
                    .cache
                    .join(format!("models--{}", REPO.replace('/', "--")))
                    .join("snapshots/abc")
                    .join(path);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, b"gguf").unwrap();
            }
            self.result.clone()
        }
    }

    struct Rig {
        agent: TestAgent,
        f: Fixture,
        ctx: DownloadContext,
        rx: broadcast::Receiver<ExtNotification>,
    }

    async fn rig() -> Rig {
        let agent = TestAgent::new().await.with_extensions(crate::extensions());
        agent.handle.start_extensions().await.unwrap();
        let f = fixture();
        crate::ext_recipes::RecipeState::of(&agent.config.provider)
            .set(f.service.clone(), &agent.config.provider.plugin_registry());
        let ctx = DownloadContext {
            service: f.service.clone(),
            plugins: agent.config.provider.plugin_registry(),
            notifier: crate::ext_recipes::RecipeState::of(&agent.config.provider)
                .progress()
                .expect("the recipes extension is installed"),
            inventory: ModelInventory::of(&agent.handle).expect("the models extension"),
        };
        let rx = agent.handle.subscribe_ext_notifications();
        Rig { agent, f, ctx, rx }
    }

    fn recipe(r: &Rig, id: &str, file: &str, extra: &str) -> Recipe {
        save(&r.f, id, file, extra);
        r.f.service.store().get(id).unwrap()
    }

    fn plenty() -> FreeSpace {
        Arc::new(|_| Some(u64::MAX))
    }

    /// Notifications of `method` until `stop` matches one, within five seconds.
    async fn until(
        rx: &mut broadcast::Receiver<ExtNotification>,
        stop: impl Fn(&str, &serde_json::Value) -> bool,
    ) -> Vec<(String, serde_json::Value)> {
        let mut seen = Vec::new();
        let deadline = tokio::time::sleep(Duration::from_secs(5));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                () = &mut deadline => panic!("timed out; saw {seen:?}"),
                n = rx.recv() => {
                    let n = n.unwrap();
                    let params: serde_json::Value = serde_json::from_str(n.params.get()).unwrap();
                    let method = n.method.to_string();
                    let done = stop(&method, &params);
                    seen.push((method, params));
                    if done {
                        return seen;
                    }
                }
            }
        }
    }

    fn progress_of(seen: &[(String, serde_json::Value)]) -> Vec<&serde_json::Value> {
        seen.iter()
            .filter(|(m, _)| m == DOWNLOAD_PROGRESS_METHOD)
            .map(|(_, p)| p)
            .collect()
    }

    fn is_final(method: &str, params: &serde_json::Value) -> bool {
        method == DOWNLOAD_PROGRESS_METHOD && params["state"] != "downloading"
    }

    /// A recipe `p` pinned to the build, saved in the rig's folder; its artifact is trusted
    /// (and the pin registered as a provider) when `trusted`.
    fn pinned_recipe(r: &Rig, trusted: bool) -> Recipe {
        save_typed(&r.f, "p", BUILD, Some(""), "");
        if trusted {
            trust_artifact(&r.f, BUILD, querymt_recipes::provider::Trust::Digest);
            r.f.service.register_pins(&r.ctx.plugins);
        }
        r.f.service.store().get("p").unwrap()
    }

    #[tokio::test]
    async fn download_fetches_the_pinned_artifact_first() {
        let mut r = rig().await;
        let recipe = pinned_recipe(&r, true);
        let loader = FakeLoader::new(BUILD);
        r.f.service.set_pin_loader(loader.clone());
        let mut scripted = Scripted::new(&r.f);
        scripted.events = vec![(10, Some(20)), (20, Some(20))];
        scripted.write = vec!["m.gguf".to_string()];
        let calls = scripted.calls.clone();
        let downloads =
            RecipeDownloads::new(Arc::new(scripted), plenty()).with_interval(Duration::ZERO);
        assert_eq!(
            downloads.start(&r.ctx, &recipe).unwrap(),
            StartState::Downloading
        );
        let seen = until(&mut r.rx, is_final).await;
        let progress = progress_of(&seen);
        assert_eq!(progress[0]["phase"], "provider");
        assert!(progress[1..].iter().all(|p| p.get("phase").is_none()));
        assert_eq!(progress.last().unwrap()["state"], "completed");
        assert_eq!(loader.loads(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // The entry is ready, and its support is known now that the build is loaded.
        let models = crate::model_registry::enumerate_local_catalog(&r.agent.config)
            .await
            .models;
        let entry = models
            .iter()
            .find(|m| m.source == "recipe" && m.provider == PINNED_PROVIDER)
            .expect("the recipe is listed under the pinned provider");
        let summary = entry.recipe.as_ref().unwrap();
        assert_eq!(summary.state, "ready");
        assert_eq!(summary.support, "supported");
        assert!(summary.pin.as_ref().unwrap().trusted);
    }

    #[tokio::test]
    async fn download_for_an_untrusted_pin() {
        let r = rig().await;
        let recipe = pinned_recipe(&r, false);
        let loader = FakeLoader::new(BUILD);
        r.f.service.set_pin_loader(loader.clone());
        let scripted = Scripted::new(&r.f);
        let calls = scripted.calls.clone();
        let downloads = RecipeDownloads::new(Arc::new(scripted), plenty());
        let AgentError::ModelSelectionRejected { data, .. } =
            downloads.start(&r.ctx, &recipe).unwrap_err()
        else {
            panic!("expected a rejection");
        };
        assert_eq!(data["error"], "provider_not_trusted");
        assert_eq!(data["artifact"], ARTIFACT);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(loader.loads(), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(r.f.service.active_download().is_none());
    }

    #[tokio::test]
    async fn fetched_artifact_reports_another_type() {
        let mut r = rig().await;
        let recipe = pinned_recipe(&r, true);
        r.f.service.set_pin_loader(FakeLoader::new("llama_cpp"));
        let scripted = Scripted::new(&r.f);
        let calls = scripted.calls.clone();
        let downloads = RecipeDownloads::new(Arc::new(scripted), plenty());
        downloads.start(&r.ctx, &recipe).unwrap();
        let seen = until(&mut r.rx, is_final).await;
        let last = progress_of(&seen).last().cloned().unwrap().clone();
        assert_eq!(last["state"], "failed");
        let error = last["error"].as_str().unwrap();
        assert!(
            error.contains(BUILD) && error.contains("llama_cpp"),
            "{error}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0, "no file is downloaded");
    }

    #[tokio::test]
    async fn start_a_download() {
        let r = rig().await;
        let recipe = recipe(&r, "a", "m.gguf", "");
        let mut scripted = Scripted::new(&r.f);
        scripted.gate = Some(Arc::new(Notify::new()));
        let downloads = RecipeDownloads::new(Arc::new(scripted), plenty());
        let state = downloads.start(&r.ctx, &recipe).unwrap();
        assert_eq!(state, StartState::Downloading);
        assert_eq!(r.f.service.active_download().unwrap().id, "a");
        let _ = &r.agent;
    }

    #[tokio::test]
    async fn download_of_a_ready_recipe() {
        let r = rig().await;
        let recipe = recipe(&r, "a", "m.gguf", "");
        cache_file(&r.f, "m.gguf");
        let scripted = Scripted::new(&r.f);
        let calls = scripted.calls.clone();
        let downloads = RecipeDownloads::new(Arc::new(scripted), plenty());
        assert_eq!(downloads.start(&r.ctx, &recipe).unwrap(), StartState::Ready);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(r.f.service.active_download().is_none());
    }

    #[tokio::test]
    async fn second_recipe_while_one_downloads() {
        let r = rig().await;
        let a = recipe(&r, "a", "a.gguf", "");
        let b = recipe(&r, "b", "b.gguf", "");
        let mut scripted = Scripted::new(&r.f);
        scripted.gate = Some(Arc::new(Notify::new()));
        let downloads = RecipeDownloads::new(Arc::new(scripted), plenty());
        downloads.start(&r.ctx, &a).unwrap();
        let AgentError::ModelSelectionRejected { data, .. } =
            downloads.start(&r.ctx, &b).unwrap_err()
        else {
            panic!("expected a rejection");
        };
        assert_eq!(data["error"], "download_in_progress");
        assert_eq!(data["recipe"], "a");
        // The same recipe again starts nothing and reports the state.
        assert_eq!(
            downloads.start(&r.ctx, &a).unwrap(),
            StartState::Downloading
        );
    }

    #[tokio::test]
    async fn volume_too_full() {
        let r = rig().await;
        let recipe = recipe(&r, "big", "m.gguf", "size_bytes = 15000000000\n");
        let scripted = Scripted::new(&r.f);
        let calls = scripted.calls.clone();
        let downloads = RecipeDownloads::new(Arc::new(scripted), Arc::new(|_| Some(4_000_000_000)));
        let AgentError::ModelSelectionRejected { data, .. } =
            downloads.start(&r.ctx, &recipe).unwrap_err()
        else {
            panic!("expected a rejection");
        };
        assert_eq!(data["error"], "not_enough_disk_space");
        assert_eq!(data["needed_bytes"], 15_000_000_000u64);
        assert_eq!(data["free_bytes"], 4_000_000_000u64);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(r.f.service.active_download().is_none());
    }

    #[tokio::test]
    async fn progress_during_a_download() {
        let mut r = rig().await;
        let recipe = recipe(
            &r,
            "two",
            "m.gguf",
            &format!("mmproj = \"hf:{REPO}:mmproj.gguf\"\n"),
        );
        let mut scripted = Scripted::new(&r.f);
        scripted.events = vec![
            (0, Some(10)),
            (10, Some(30)),
            (25, Some(30)),
            (30, Some(30)),
        ];
        scripted.write = vec!["m.gguf".into(), "mmproj.gguf".into()];
        let downloads =
            RecipeDownloads::new(Arc::new(scripted), plenty()).with_interval(Duration::ZERO);
        downloads.start(&r.ctx, &recipe).unwrap();
        let seen = until(&mut r.rx, is_final).await;
        let progress = progress_of(&seen);
        let done: Vec<u64> = progress
            .iter()
            .map(|p| p["bytes_done"].as_u64().unwrap())
            .collect();
        assert!(done.windows(2).all(|w| w[0] <= w[1]), "{done:?}");
        assert!(done.len() >= 4, "{done:?}");
        assert!(progress.iter().any(|p| p["bytes_total"] == 30));
        // The speed is sent while downloading.
        assert!(
            progress
                .iter()
                .filter(|p| p["state"] == "downloading")
                .all(|p| p["bytes_per_second"] == 1_000)
        );
    }

    #[tokio::test]
    async fn download_completes() {
        let mut r = rig().await;
        let recipe = recipe(&r, "a", "m.gguf", "");
        let mut scripted = Scripted::new(&r.f);
        scripted.events = vec![(2, Some(4)), (4, Some(4))];
        scripted.write = vec!["m.gguf".into()];
        let downloads = RecipeDownloads::new(Arc::new(scripted), plenty());
        downloads.start(&r.ctx, &recipe).unwrap();
        let seen = until(&mut r.rx, |m, _| m == "querymt/models/changed").await;
        let methods: Vec<(&str, &str)> = seen
            .iter()
            .map(|(m, p)| (m.as_str(), p["state"].as_str().unwrap_or("")))
            .collect();
        let completed = methods
            .iter()
            .position(|(m, s)| *m == DOWNLOAD_PROGRESS_METHOD && *s == "completed")
            .expect("completed was sent");
        assert_eq!(methods.last().unwrap().0, "querymt/models/changed");
        assert!(completed < methods.len() - 1);
        let summary = r.f.service.entries(&llama()).remove(0).recipe.unwrap();
        assert_eq!(summary.state, "ready");
    }

    /// The offer a peer is given flips from not ready to ready when the download ends,
    /// without a restart, and back when a download is cancelled.
    #[tokio::test]
    async fn offered_recipe_turns_ready_when_its_download_completes() {
        let mut r = rig().await;
        r.agent
            .config
            .provider
            .plugin_registry()
            .register_static_as("llama_cpp", Arc::new(Typed::new("llama_cpp", OPEN_SCHEMA)));
        let recipe = recipe(&r, "a", "m.gguf", "");
        let state = |r: &Rig| {
            r.ctx
                .inventory
                .local_recipe_offers_blocking()
                .into_iter()
                .find(|offer| offer.summary.id == "a")
                .map(|offer| offer.summary.state)
        };
        // A refresh made at start-up may still be in its debounce window: clear it, so that
        // the snapshot read below includes the recipe saved since.
        r.ctx.inventory.invalidate_local().await;
        r.ctx.inventory.refresh_snapshot(true).await;
        assert_eq!(state(&r).as_deref(), Some("missing"));

        let mut scripted = Scripted::new(&r.f);
        scripted.events = vec![(2, Some(4)), (4, Some(4))];
        scripted.write = vec!["m.gguf".into()];
        let downloads = RecipeDownloads::new(Arc::new(scripted), plenty());
        downloads.start(&r.ctx, &recipe).unwrap();
        until(&mut r.rx, |m, _| m == "querymt/models/changed").await;
        for _ in 0..100 {
            if state(&r).as_deref() == Some("ready") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the offer stayed {:?}", state(&r));
    }

    #[tokio::test]
    async fn download_fails() {
        let mut r = rig().await;
        let recipe = recipe(&r, "a", "m.gguf", "");
        let mut scripted = Scripted::new(&r.f);
        scripted.result = Err("m.gguf does not exist in unsloth/Qwen4-35B-A3B-GGUF".into());
        let downloads = RecipeDownloads::new(Arc::new(scripted), plenty());
        downloads.start(&r.ctx, &recipe).unwrap();
        let seen = until(&mut r.rx, is_final).await;
        let last = progress_of(&seen).pop().unwrap().clone();
        assert_eq!(last["state"], "failed");
        assert!(last["error"].as_str().unwrap().contains("m.gguf"));
        let summary = r.f.service.entries(&llama()).remove(0).recipe.unwrap();
        assert_eq!(summary.state, "missing");
    }

    #[tokio::test]
    async fn client_connects_during_a_download() {
        let r = rig().await;
        let recipe = recipe(&r, "a", "m.gguf", "size_bytes = 100\n");
        let mut scripted = Scripted::new(&r.f);
        scripted.events = vec![(40, Some(100))];
        scripted.gate = Some(Arc::new(Notify::new()));
        let downloads = RecipeDownloads::new(Arc::new(scripted), plenty());
        downloads.start(&r.ctx, &recipe).unwrap();
        for _ in 0..100 {
            if r.f
                .service
                .active_download()
                .is_some_and(|a| a.bytes_done == 40)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let summary = r.f.service.entries(&llama()).remove(0).recipe.unwrap();
        assert_eq!(summary.state, "downloading");
        assert_eq!(summary.download.unwrap().bytes_done, 40);
    }

    #[tokio::test]
    async fn cancel_a_running_download() {
        let mut r = rig().await;
        let a = recipe(&r, "a", "a.gguf", "");
        let b = recipe(&r, "b", "b.gguf", "");
        let mut scripted = Scripted::new(&r.f);
        scripted.gate = Some(Arc::new(Notify::new()));
        scripted.write = vec!["a.gguf".into()];
        let downloads = RecipeDownloads::new(Arc::new(scripted), plenty());
        downloads.start(&r.ctx, &a).unwrap();
        assert!(downloads.cancel(&r.ctx, "a").await);
        let seen = until(&mut r.rx, is_final).await;
        assert_eq!(progress_of(&seen).pop().unwrap()["state"], "cancelled");
        let summary = r.f.service.entries(&llama()).remove(0).recipe.unwrap();
        assert_eq!(summary.state, "missing");
        // No more files arrive, and a download of any recipe is accepted again.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(files::state(&a, r.f.cache.path()), files::State::Missing);
        assert_eq!(
            downloads.start(&r.ctx, &b).unwrap(),
            StartState::Downloading
        );
    }

    #[tokio::test]
    async fn cancel_when_nothing_downloads() {
        let mut r = rig().await;
        let _ = recipe(&r, "a", "a.gguf", "");
        let downloads = RecipeDownloads::new(Arc::new(Scripted::new(&r.f)), plenty());
        assert!(!downloads.cancel(&r.ctx, "a").await);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(matches!(
            r.rx.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn progress_is_throttled_and_the_final_one_is_sent() {
        let mut r = rig().await;
        let recipe = recipe(&r, "a", "m.gguf", "");
        let mut scripted = Scripted::new(&r.f);
        scripted.events = (1..=40).map(|i| (i, Some(40))).collect();
        scripted.pause = Duration::from_millis(20);
        scripted.write = vec!["m.gguf".into()];
        let downloads = RecipeDownloads::new(Arc::new(scripted), plenty());
        let started = Instant::now();
        downloads.start(&r.ctx, &recipe).unwrap();
        let seen = until(&mut r.rx, is_final).await;
        let elapsed = started.elapsed().as_secs_f64();
        let progress = progress_of(&seen);
        let during = progress.len() - 1;
        let allowed = (elapsed * 4.0).ceil() as usize + 1;
        assert!(during >= 1 && during <= allowed, "{during} in {elapsed}s");
        assert_eq!(progress.last().unwrap()["state"], "completed");
    }
}
