//! Recipes in the agent: the recipe service (saved recipes, catalogs, machine facts, files in the
//! Hugging Face cache), recipes as model list entries, and resolving a recipe model id when a
//! session selects it (design D4-D6).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use querymt::LLMParams;
use querymt::plugin::LLMProviderFactory;
use querymt_recipes::catalog::CatalogManager;
use querymt_recipes::document::{Recipe, Variant, parse_model_selector};
use querymt_recipes::files::{self, State};
use querymt_recipes::machine::{Fit, MachineFacts, fit};
use querymt_recipes::reference::{HttpTransport, Transport};
use querymt_recipes::resolve::RecipeSet;
use querymt_recipes::store::{Found, Source, Store};
use serde_json::{Map, Value, json};

use crate::error::AgentError;
use crate::model_registry::{ModelEntry, RecipeDownloadState, RecipeSummary, RecipeVariantRef};

/// The factory name of the provider recipes run on.
pub const LLAMA_FACTORY: &str = "llama_cpp";

/// The saved recipes and catalogs as they were last read.
pub struct RecipeSnapshot {
    pub set: RecipeSet,
    /// Files and catalogs that could not be read, as text.
    pub problems: Vec<String>,
}

/// A recipe download that is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveDownload {
    pub id: String,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
}

/// One per agent. Tests build it with a temporary folder, cache root, machine facts and
/// transport.
pub struct RecipeService {
    dir: PathBuf,
    cache_root: PathBuf,
    machine: MachineFacts,
    transport: Arc<dyn Transport>,
    store: Store,
    catalogs: CatalogManager,
    snapshot: RwLock<Arc<RecipeSnapshot>>,
    /// The download that is running, for the model list.
    pub(crate) active: Mutex<Option<ActiveDownload>>,
    /// Whether a background catalog refresh runs, and when the last one started.
    refresh_gate: Mutex<RefreshGate>,
}

#[derive(Default)]
struct RefreshGate {
    running: bool,
    last: Option<std::time::Instant>,
}

/// Listing models starts a catalog refresh at most this often (a failed fetch leaves the copy
/// stale, and must not be retried on every call).
const CATALOG_ATTEMPT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// The provider options a selected recipe gives a session.
#[derive(Debug, Clone)]
pub struct ResolvedRecipe {
    /// `<provider>/recipe:<id>[@<variant>]`.
    pub model_id: String,
    pub recipe_id: String,
    pub variant: Option<String>,
    /// The effective options: the recipe's `[config]` and variant, plus the model files.
    pub options: Map<String, Value>,
}

impl ResolvedRecipe {
    /// The session parameters of this recipe on `provider`.
    pub fn params(&self, provider: &str) -> LLMParams {
        // A typed field out of range (a `top_k` beyond `u32`) must not drop every option: the
        // options then all go to the provider as they are.
        let params: LLMParams = serde_json::from_value(Value::Object(self.options.clone()))
            .unwrap_or_else(|_| LLMParams {
                custom: Some(self.options.clone().into_iter().collect()),
                ..LLMParams::default()
            });
        let model = self
            .options
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        params.provider(provider).model(model)
    }
}

/// Why a recipe cannot be selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectError {
    Unknown(String),
    UnknownVariant {
        id: String,
        message: String,
        variants: Vec<String>,
    },
    NotDownloaded {
        id: String,
        missing_bytes: Option<u64>,
    },
    LocalOnly,
}

impl SelectError {
    pub fn into_agent_error(self) -> AgentError {
        let (message, data) = match self {
            SelectError::Unknown(id) => (
                format!("no recipe with the id `{id}`"),
                json!({"error": "recipe_unknown", "recipe": id}),
            ),
            SelectError::UnknownVariant {
                id,
                message,
                variants,
            } => (
                message,
                json!({"error": "recipe_variant_unknown", "recipe": id, "variants": variants}),
            ),
            SelectError::NotDownloaded { id, missing_bytes } => {
                let mut data = json!({"error": "recipe_not_downloaded", "recipe": id});
                if let Some(bytes) = missing_bytes {
                    data["missing_bytes"] = json!(bytes);
                }
                (
                    format!("the files of recipe `{id}` are not downloaded; download them first"),
                    data,
                )
            }
            SelectError::LocalOnly => (
                "recipes can only be used on this node".to_string(),
                json!({"error": "recipe_local_only"}),
            ),
        };
        AgentError::RecipeRejected { message, data }
    }
}

/// The configured provider that runs `llama_cpp`: one named like the factory when there is one,
/// else the first by name.
pub fn llama_provider_name(bindings: &[(String, Arc<dyn LLMProviderFactory>)]) -> Option<String> {
    let mut names: Vec<&str> = bindings
        .iter()
        .filter(|(_, factory)| factory.name() == LLAMA_FACTORY)
        .map(|(name, _)| name.as_str())
        .collect();
    names.sort_unstable();
    if names.contains(&LLAMA_FACTORY) {
        return Some(LLAMA_FACTORY.to_string());
    }
    names.first().map(|n| (*n).to_string())
}

fn origin_of(source: &Source) -> String {
    match source {
        Source::Saved => "saved".to_string(),
        Source::Catalog(name) => format!("catalog:{name}"),
    }
}

/// The model id a session reports for `binding` when it is a recipe
/// (`<provider>/recipe:<id>[@<variant>]`); `None` for every other model, which is reported as
/// `<provider>/<model>`.
pub fn reported_model_id(
    binding: &querymt_agent_core::session_control::SessionModelBinding,
) -> Option<&str> {
    let (provider, model) = binding.model_id.split_once('/')?;
    (provider == binding.provider && model.starts_with(querymt_recipes::document::MODEL_PREFIX))
        .then_some(binding.model_id.as_str())
}

/// `(repo, path)` of a canonical `hf:<repo>:<path>` model name.
pub fn split_hf_model(model: &str) -> Option<(&str, &str)> {
    model.strip_prefix("hf:")?.split_once(':')
}

impl RecipeService {
    pub fn new(
        dir: impl Into<PathBuf>,
        cache_root: impl Into<PathBuf>,
        machine: MachineFacts,
        transport: Arc<dyn Transport>,
    ) -> Self {
        let dir = dir.into();
        let service = Self {
            store: Store::new(&dir),
            catalogs: CatalogManager::new(&dir),
            dir,
            cache_root: cache_root.into(),
            machine,
            transport,
            snapshot: RwLock::new(Arc::new(RecipeSnapshot {
                set: RecipeSet::default(),
                problems: Vec::new(),
            })),
            active: Mutex::new(None),
            refresh_gate: Mutex::new(RefreshGate::default()),
        };
        service.reload();
        service
    }

    /// The service of a real agent: `<config dir>/recipes`, the Hugging Face cache, this machine
    /// and HTTPS. `None` when the folders cannot be located.
    pub fn from_environment() -> Option<Self> {
        let dir = Store::default_dir()?;
        let cache_root = querymt_provider_common::hf_cache_root()?;
        Some(Self::new(
            dir,
            cache_root,
            MachineFacts::detect(),
            Arc::new(HttpTransport),
        ))
    }

    /// Use another carried copy of the built-in catalog.
    pub fn with_catalogs(mut self, catalogs: CatalogManager) -> Self {
        self.catalogs = catalogs;
        self.reload();
        self
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn cache_root(&self) -> &Path {
        &self.cache_root
    }

    pub fn machine(&self) -> &MachineFacts {
        &self.machine
    }

    pub fn transport(&self) -> Arc<dyn Transport> {
        Arc::clone(&self.transport)
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn catalogs(&self) -> &CatalogManager {
        &self.catalogs
    }

    /// Read the saved recipes and the local copies of the catalogs again.
    pub fn reload(&self) {
        let saved = self.store.load();
        let catalogs = self.catalogs.load();
        let mut problems: Vec<String> = saved
            .problems
            .iter()
            .map(|p| format!("{}: {}", p.file, p.error))
            .collect();
        problems.extend(catalogs.problems);
        let snapshot = Arc::new(RecipeSnapshot {
            set: RecipeSet::new(saved.recipes, catalogs.catalogs),
            problems,
        });
        *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = snapshot;
    }

    /// Fetch the stale catalogs in a spawned task, without making the caller wait. When a
    /// fetched catalog changes the list, the model list is rebuilt and announced. Called by
    /// `querymt/models` (rate limited) and `querymt/refreshModels` (`user_asked`).
    pub fn spawn_catalog_refresh(
        self: &Arc<Self>,
        inventory: crate::model_inventory::ModelInventory,
        user_asked: bool,
    ) {
        {
            let mut gate = self.refresh_gate.lock().unwrap_or_else(|e| e.into_inner());
            if gate.running
                || (!user_asked
                    && gate
                        .last
                        .is_some_and(|t| t.elapsed() < CATALOG_ATTEMPT_INTERVAL))
            {
                return;
            }
            gate.running = true;
            gate.last = Some(std::time::Instant::now());
        }
        let service = Arc::clone(self);
        tokio::spawn(async move {
            let report = service
                .catalogs
                .refresh(
                    service.transport.as_ref(),
                    std::time::SystemTime::now(),
                    false,
                )
                .await;
            for problem in &report.problems {
                log::debug!("recipe catalog refresh: {problem}");
            }
            service
                .refresh_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .running = false;
            if report.changed {
                service.reload();
                inventory.invalidate_local().await;
            }
        });
    }

    pub fn snapshot(&self) -> Arc<RecipeSnapshot> {
        Arc::clone(&self.snapshot.read().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn active_download(&self) -> Option<ActiveDownload> {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn fit_of(&self, recipe: &Recipe) -> Fit {
        fit(recipe.requires.as_ref(), &self.machine)
    }

    /// `ready`, `missing` or `downloading`.
    pub fn state_text(&self, recipe: &Recipe) -> &'static str {
        if self
            .active_download()
            .is_some_and(|active| active.id == recipe.id)
        {
            return "downloading";
        }
        files::state(recipe, &self.cache_root).as_str()
    }

    /// Bytes still to download, when the recipe states its size.
    pub fn missing_bytes(&self, recipe: &Recipe) -> Option<u64> {
        let total = recipe.model.size_bytes?;
        let cached: u64 = files::needed_files(recipe)
            .iter()
            .filter_map(|file| {
                querymt_provider_common::cached_hf_file_in(&self.cache_root, &file.repo, &file.path)
            })
            .filter_map(|path| std::fs::metadata(path).ok())
            .map(|m| m.len())
            .sum();
        Some(total.saturating_sub(cached))
    }

    /// The summary of a recipe, or of one of its variants, for a model list entry.
    pub fn summary(&self, found: &Found<'_>, variant: Option<&Variant>) -> RecipeSummary {
        let recipe = found.recipe;
        let fit = self.fit_of(recipe);
        let download = self
            .active_download()
            .filter(|active| active.id == recipe.id)
            .map(|active| RecipeDownloadState {
                bytes_done: active.bytes_done,
                bytes_total: active.bytes_total,
            });
        RecipeSummary {
            id: recipe.id.clone(),
            title: recipe.title.clone(),
            status: recipe.status.as_str().to_string(),
            origin: origin_of(found.source),
            fit: fit.as_str().to_string(),
            fit_reason: fit.reason().map(str::to_string),
            state: self.state_text(recipe).to_string(),
            size_bytes: recipe.model.size_bytes,
            caveat_count: u32::try_from(recipe.caveats.len()).unwrap_or(u32::MAX),
            model_file: recipe
                .model
                .model
                .path
                .rsplit('/')
                .next()
                .unwrap_or(&recipe.model.model.path)
                .to_string(),
            model_repo: recipe.model.model.repo.clone(),
            variant: variant.map(|v| RecipeVariantRef {
                id: v.id.clone(),
                name: v.name.clone(),
            }),
            download,
        }
    }

    /// One entry per recipe and per variant, for provider `provider`.
    pub fn entries(&self, provider: &str) -> Vec<ModelEntry> {
        let snapshot = self.snapshot();
        let mut out = Vec::new();
        for found in snapshot.set.entries() {
            let recipe = found.recipe;
            let metadata = querymt_provider_common::parse_gguf_metadata(&recipe.model.model.path);
            let entry = |variant: Option<&Variant>| {
                let label = match variant {
                    Some(v) => format!("{} ({})", recipe.title, v.name),
                    None => recipe.title.clone(),
                };
                ModelEntry {
                    id: recipe.model_id(provider, variant.map(|v| v.id.as_str())),
                    label,
                    source: "recipe".to_string(),
                    provider: provider.to_string(),
                    model: querymt_recipes::document::model_selector(
                        &recipe.id,
                        variant.map(|v| v.id.as_str()),
                    ),
                    family: Some(metadata.family.clone()),
                    quant: Some(metadata.quant.clone()),
                    recipe: Some(self.summary(&found, variant)),
                    ..ModelEntry::default()
                }
            };
            out.push(entry(None));
            for variant in &recipe.variants {
                out.push(entry(Some(variant)));
            }
        }
        out
    }

    /// The model id of the default recipe of the cached file `path` of `repo`, among the
    /// covering recipes whose files are all cached.
    pub fn default_recipe_for(&self, provider: &str, repo: &str, path: &str) -> Option<String> {
        let snapshot = self.snapshot();
        snapshot
            .set
            .covering(
                repo,
                path,
                // Interim: group 15.2 passes each provider's reported type and option schema.
                &querymt_recipes::resolve::ProviderView {
                    provider_type: LLAMA_FACTORY,
                    schema: None,
                },
                &self.machine,
            )
            .into_iter()
            .find(|found| files::state(found.recipe, &self.cache_root) == State::Ready)
            .map(|found| found.recipe.model_id(provider, None))
    }

    /// Resolve recipe `id` (and `variant`) for selection on `provider`.
    pub fn resolve(
        &self,
        provider: &str,
        id: &str,
        variant: Option<&str>,
    ) -> Result<ResolvedRecipe, SelectError> {
        let snapshot = self.snapshot();
        let found = snapshot
            .set
            .find(id)
            .map_err(|_| SelectError::Unknown(id.to_string()))?;
        let recipe = found.recipe;
        let options =
            recipe
                .effective_options(variant)
                .map_err(|e| SelectError::UnknownVariant {
                    id: id.to_string(),
                    message: e.to_string(),
                    variants: recipe.variants.iter().map(|v| v.id.clone()).collect(),
                })?;
        if self.state_text(recipe) != "ready" {
            return Err(SelectError::NotDownloaded {
                id: id.to_string(),
                missing_bytes: self.missing_bytes(recipe),
            });
        }
        Ok(ResolvedRecipe {
            model_id: recipe.model_id(provider, variant),
            recipe_id: recipe.id.clone(),
            variant: variant.map(str::to_string),
            options,
        })
    }

    /// Resolve a recipe model id's model part (`recipe:<id>[@<variant>]`).
    pub fn resolve_selector(
        &self,
        provider: &str,
        model: &str,
    ) -> Option<Result<ResolvedRecipe, SelectError>> {
        let (id, variant) = parse_model_selector(model)?;
        Some(self.resolve(provider, id, variant))
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use querymt_recipes::reference::fake::FakeTransport;

    pub struct Fixture {
        #[allow(dead_code)] // keeps the folder alive
        pub dir: tempfile::TempDir,
        pub cache: tempfile::TempDir,
        pub service: Arc<RecipeService>,
    }

    pub fn machine() -> MachineFacts {
        MachineFacts {
            ram_gb: Some(64.0),
            gpus_gb: Some(vec![16.0]),
            unified: false,
        }
    }

    /// The catalogs of `recipes_dir` with an empty carried built-in catalog, so tests see only
    /// the recipes they set up, not the repository's seed catalog.
    pub fn no_builtin_recipes(recipes_dir: &Path) -> CatalogManager {
        CatalogManager::with_embedded(recipes_dir, r#"{"format":1,"name":"querymt","recipes":[]}"#)
    }

    pub fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let recipes = dir.path().join("recipes");
        let service = Arc::new(
            RecipeService::new(
                &recipes,
                cache.path(),
                machine(),
                Arc::new(FakeTransport::default()),
            )
            .with_catalogs(no_builtin_recipes(&recipes)),
        );
        Fixture {
            dir,
            cache,
            service,
        }
    }

    pub const REPO: &str = "unsloth/Qwen4-35B-A3B-GGUF";

    /// A recipe document for `id` on `file` of [`REPO`], with `extra` after `[model]`.
    pub fn document(id: &str, file: &str, extra: &str) -> String {
        format!(
            "format = 1\nid = \"{id}\"\ntitle = \"Title {id}\"\n[provider]\nfactory = \"llama_cpp\"\n[model]\nref = \"hf:{REPO}:{file}\"\n{extra}"
        )
    }

    pub fn save(f: &Fixture, id: &str, file: &str, extra: &str) {
        let recipe = Recipe::parse(&document(id, file, extra)).unwrap();
        f.service.store().save(&recipe, true).unwrap();
        f.service.reload();
    }

    pub fn cache_file(f: &Fixture, path: &str) {
        let file = f
            .cache
            .path()
            .join(format!("models--{}", REPO.replace('/', "--")))
            .join("snapshots/abc")
            .join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, b"gguf").unwrap();
    }
}

#[cfg(test)]
mod list_tests {
    use super::test_support::*;
    use super::*;

    #[test]
    fn recipe_with_one_variant() {
        let f = fixture();
        save(
            &f,
            "qwen38-27b-iq4xs",
            "m.gguf",
            "[[variant]]\nid = \"instruct\"\nname = \"Instruct\"\n[variant.config]\nenable_thinking = false\n",
        );
        let entries = f.service.entries("llama_cpp");
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "llama_cpp/recipe:qwen38-27b-iq4xs",
                "llama_cpp/recipe:qwen38-27b-iq4xs@instruct"
            ]
        );
        assert!(entries.iter().all(|e| e.source == "recipe"));
        assert_eq!(entries[0].label, "Title qwen38-27b-iq4xs");
        assert_eq!(entries[0].recipe.as_ref().unwrap().variant, None);
        assert_eq!(
            entries[1]
                .recipe
                .as_ref()
                .unwrap()
                .variant
                .as_ref()
                .unwrap()
                .id,
            "instruct"
        );
    }

    #[tokio::test]
    async fn llama_cpp_provider_not_configured() {
        use crate::agent::agent_config_builder::AgentConfigBuilder;
        assert_eq!(llama_provider_name(&[]), None);
        // Through the model list: a saved recipe, but no provider runs `llama_cpp`.
        let storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap(),
        );
        let config = AgentConfigBuilder::new(
            Arc::new(querymt::plugin::host::PluginRegistry::empty()),
            storage,
            LLMParams::new().provider("other").model("m"),
        )
        .build();
        let f = fixture();
        save(&f, "r", "m.gguf", "");
        config.provider.set_recipes(f.service.clone());
        let catalog = crate::model_registry::enumerate_local_catalog(&config).await;
        assert!(
            catalog.models.iter().all(|entry| entry.source != "recipe"),
            "{:?}",
            catalog.models
        );
    }

    #[test]
    fn recipe_that_is_not_downloaded() {
        let f = fixture();
        save(&f, "big", "m.gguf", "size_bytes = 15408000000\n");
        let summary = f.service.entries("llama_cpp").remove(0).recipe.unwrap();
        assert_eq!(summary.state, "missing");
        assert_eq!(summary.size_bytes, Some(15_408_000_000));
        assert_eq!(summary.origin, "saved");
        assert_eq!(summary.model_file, "m.gguf");
        assert_eq!(summary.model_repo, REPO);
    }

    #[test]
    fn recipe_that_does_not_fit() {
        let f = fixture();
        save(&f, "heavy", "m.gguf", "[requires]\nvram_gb = 24\n");
        let summary = f.service.entries("llama_cpp").remove(0).recipe.unwrap();
        assert_eq!(summary.fit, "no");
        assert!(summary.fit_reason.unwrap().contains("24 GB"));
    }

    #[test]
    fn covered_cached_file() {
        let f = fixture();
        save(&f, "qwen4-q4", "m.gguf", "");
        cache_file(&f, "m.gguf");
        assert_eq!(
            f.service
                .default_recipe_for("llama_cpp", REPO, "m.gguf")
                .as_deref(),
            Some("llama_cpp/recipe:qwen4-q4")
        );
        assert_eq!(
            f.service
                .default_recipe_for("llama_cpp", REPO, "other.gguf"),
            None
        );
    }

    #[test]
    fn covering_recipe_lacks_its_projector() {
        let f = fixture();
        save(
            &f,
            "vision",
            "m.gguf",
            &format!("mmproj = \"hf:{REPO}:mmproj.gguf\"\n"),
        );
        cache_file(&f, "m.gguf");
        assert_eq!(
            f.service.default_recipe_for("llama_cpp", REPO, "m.gguf"),
            None
        );
    }
}

/// Selecting recipes in a session, over real storage and a recording `llama_cpp` factory.
#[cfg(test)]
pub(crate) mod select_tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use kameo::actor::{ActorRef, Spawn};
    use kameo::error::SendError;
    use querymt::error::LLMError;
    use querymt::plugin::host::{PluginRegistry, ProviderBinding};

    use super::test_support::*;
    use super::*;
    use crate::agent::agent_config::AgentConfig;
    use crate::agent::agent_config_builder::AgentConfigBuilder;
    use crate::agent::core::{McpToolState, SessionRuntime};
    use crate::agent::messages::{GetSessionControl, SetSessionModel};
    use crate::agent::session_actor::SessionActor;
    use crate::agent::session_control::SessionModelSelection;
    use crate::session::backend::StorageBackend;

    /// A `llama_cpp` factory that records the configurations it is asked to build from.
    pub(crate) struct Recording {
        pub(crate) captured: Arc<Mutex<Vec<Value>>>,
    }

    impl LLMProviderFactory for Recording {
        fn name(&self) -> &str {
            LLAMA_FACTORY
        }
        fn config_schema(&self) -> String {
            // The options the tests look at; everything else is pruned.
            r#"{"properties":{"model":{},"n_ctx":{},"n_threads":{},"kv_cache_type_k":{},"enable_thinking":{}}}"#.into()
        }
        fn from_config(&self, cfg: &str) -> Result<Box<dyn querymt::LLMProvider>, LLMError> {
            self.captured
                .lock()
                .unwrap()
                .push(serde_json::from_str(cfg).unwrap());
            Err(LLMError::InvalidRequest("recorded".into()))
        }
        fn list_models<'a>(
            &'a self,
            _cfg: &str,
        ) -> querymt::plugin::Fut<'a, Result<Vec<String>, LLMError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn supports_custom_models(&self) -> bool {
            true
        }
    }

    pub(crate) struct Fx {
        pub config: Arc<AgentConfig>,
        pub actor: ActorRef<SessionActor>,
        pub session_id: String,
        pub fixture: Fixture,
        pub captured: Arc<Mutex<Vec<Value>>>,
    }

    impl Fx {
        pub(crate) async fn new() -> Self {
            Self::with_profile(
                LLMParams::new()
                    .provider(LLAMA_FACTORY)
                    .model("hf:owner/profile:p.gguf")
                    .parameter("n_ctx", 32_768),
            )
            .await
        }

        pub(crate) async fn with_profile(profile: LLMParams) -> Self {
            let captured = Arc::new(Mutex::new(Vec::new()));
            let registry = PluginRegistry::empty();
            registry.register_static(Arc::new(Recording {
                captured: captured.clone(),
            }));
            let storage = Arc::new(
                crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                    .await
                    .unwrap(),
            );
            let config = Arc::new(
                AgentConfigBuilder::new(Arc::new(registry), storage.clone(), profile).build(),
            );
            let fixture = fixture();
            config.provider.set_recipes(fixture.service.clone());
            let session = storage
                .session_store()
                .create_session(None, None, None, None)
                .await
                .unwrap();
            let runtime = SessionRuntime::new(None, HashMap::new(), McpToolState::empty());
            let actor = SessionActor::spawn(SessionActor::new(
                config.clone(),
                session.public_id.clone(),
                runtime,
            ));
            Self {
                config,
                actor,
                session_id: session.public_id,
                fixture,
                captured,
            }
        }

        pub(crate) async fn select(
            &self,
            model_id: &str,
            node: Option<&str>,
        ) -> Result<(), AgentError> {
            self.actor
                .ask(SetSessionModel {
                    selection: SessionModelSelection {
                        model_id: model_id.to_string(),
                        provider_node_id: node.map(str::to_string),
                    },
                })
                .await
                .map(|_| ())
                .map_err(|e| match e {
                    SendError::HandlerError(e) => e,
                    other => panic!("actor failed: {other}"),
                })
        }

        pub(crate) async fn bound(&self) -> crate::agent::session_control::SessionControlState {
            self.actor.ask(GetSessionControl).await.unwrap()
        }

        /// The stored parameters of the session's current configuration.
        pub(crate) async fn stored(&self) -> LLMParams {
            let id = self.bound().await.effective_model.llm_config_id;
            let row = self
                .config
                .provider
                .history_store()
                .get_llm_config(id)
                .await
                .unwrap()
                .unwrap();
            let params: LLMParams = row
                .params
                .map(|v| serde_json::from_value(v).unwrap())
                .unwrap_or_default();
            params.model(row.model)
        }

        /// What the factory receives when the session's provider is built.
        pub(crate) async fn received(&self) -> Value {
            let _ = self
                .config
                .provider
                .build_provider_for_session(&self.session_id)
                .await;
            self.captured
                .lock()
                .unwrap()
                .last()
                .cloned()
                .expect("a config was built")
        }
    }

    pub(super) fn ready(f: &Fx, id: &str, extra: &str) {
        save(&f.fixture, id, "m.gguf", extra);
        cache_file(&f.fixture, "m.gguf");
    }

    fn rejection(error: AgentError) -> Value {
        match error {
            AgentError::RecipeRejected { data, .. } => data,
            other => panic!("expected a recipe rejection, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn session_runs_the_recipes_options() {
        let f = Fx::new().await;
        ready(
            &f,
            "r",
            "[config]\nn_ctx = 131072\nkv_cache_type_k = \"q8_0\"\n",
        );
        f.select("llama_cpp/recipe:r", None).await.unwrap();
        let stored = f.stored().await;
        assert_eq!(
            stored.model.as_deref(),
            Some(format!("hf:{REPO}:m.gguf").as_str())
        );
        let custom = stored.custom.unwrap();
        assert_eq!(custom["n_ctx"], json!(131072));
        assert_eq!(custom["kv_cache_type_k"], json!("q8_0"));
        // And the provider is built from them.
        let received = f.received().await;
        assert_eq!(received["model"], json!(format!("hf:{REPO}:m.gguf")));
        assert_eq!(received["n_ctx"], json!(131072));
        assert_eq!(received["kv_cache_type_k"], json!("q8_0"));
    }

    #[tokio::test]
    async fn provider_options_the_recipe_does_not_set_are_kept() {
        // The recipe's parameters go over the provider's static configuration, through the same
        // merge the session's requests use.
        let f = Fx::new().await;
        ready(&f, "r", "[config]\nn_ctx = 131072\n");
        f.select("llama_cpp/recipe:r", None).await.unwrap();
        let params = serde_json::to_value(f.stored().await).unwrap();
        let binding = ProviderBinding {
            logical_name: "llama_cpp".into(),
            factory: f
                .config
                .provider
                .plugin_registry()
                .get("llama_cpp")
                .await
                .unwrap(),
            static_config: json!({"n_threads": 8, "n_ctx": 8192}),
            implementation_id: None,
        };
        let resolved = crate::session::provider_config::resolve_provider_config(
            &binding,
            f.config.provider.initial_config(),
            crate::session::provider_config::ProviderConfigMode::Runtime {
                model: &format!("hf:{REPO}:m.gguf"),
                params: Some(&params),
                api_key_override: None,
                session_id: &f.session_id,
            },
        )
        .await
        .unwrap();
        // What the factory is given: the static `n_threads`, and the recipe's `n_ctx` over the
        // static one.
        let merged: Value = serde_json::from_str(&resolved.pruned_config_str).unwrap();
        assert_eq!(merged["n_threads"], json!(8));
        assert_eq!(merged["n_ctx"], json!(131072));
    }

    #[tokio::test]
    async fn variant_is_applied() {
        let f = Fx::new().await;
        ready(
            &f,
            "r",
            "[[variant]]\nid = \"instruct\"\nname = \"I\"\n[variant.config]\nenable_thinking = false\n",
        );
        f.select("llama_cpp/recipe:r@instruct", None).await.unwrap();
        assert_eq!(
            f.stored().await.custom.unwrap()["enable_thinking"],
            json!(false)
        );
        assert_eq!(f.received().await["enable_thinking"], json!(false));
        assert_eq!(
            f.bound().await.effective_model.model_id,
            "llama_cpp/recipe:r@instruct"
        );
    }

    #[tokio::test]
    async fn reasoning_effort_is_kept() {
        let f = Fx::new().await;
        ready(&f, "r", "");
        let state = f.bound().await;
        let _ = state;
        f.actor
            .ask(crate::agent::messages::SetReasoningEffort {
                effort: Some(querymt::chat::ReasoningEffort::High),
            })
            .await
            .ok();
        f.select("llama_cpp/recipe:r", None).await.unwrap();
        assert_eq!(
            f.bound().await.reasoning_effort,
            Some(querymt::chat::ReasoningEffort::High)
        );
    }

    #[tokio::test]
    async fn recipe_removed_while_a_session_uses_it() {
        let f = Fx::new().await;
        ready(&f, "r", "[config]\nn_ctx = 65536\n");
        f.select("llama_cpp/recipe:r", None).await.unwrap();
        f.fixture.service.store().remove("r").unwrap();
        f.fixture.service.reload();
        let stored = f.stored().await;
        assert_eq!(stored.custom.unwrap()["n_ctx"], json!(65536));
        assert_eq!(
            stored.model.as_deref(),
            Some(format!("hf:{REPO}:m.gguf").as_str())
        );
    }

    #[tokio::test]
    async fn recipe_changed_and_picked_again() {
        let f = Fx::new().await;
        ready(&f, "r", "[config]\nn_ctx = 65536\n");
        f.select("llama_cpp/recipe:r", None).await.unwrap();
        save(&f.fixture, "r", "m.gguf", "[config]\nn_ctx = 131072\n");
        assert_eq!(f.stored().await.custom.unwrap()["n_ctx"], json!(65536));
        f.select("llama_cpp/recipe:r", None).await.unwrap();
        assert_eq!(f.stored().await.custom.unwrap()["n_ctx"], json!(131072));
    }

    #[tokio::test]
    async fn weights_are_missing() {
        let f = Fx::new().await;
        save(&f.fixture, "r", "m.gguf", "size_bytes = 1000\n");
        let before = f.bound().await.effective_model;
        let data = rejection(f.select("llama_cpp/recipe:r", None).await.unwrap_err());
        assert_eq!(data["error"], "recipe_not_downloaded");
        assert_eq!(data["recipe"], "r");
        assert_eq!(data["missing_bytes"], 1000);
        assert_eq!(f.bound().await.effective_model, before);
        assert!(f.fixture.service.active_download().is_none());
    }

    #[tokio::test]
    async fn unknown_recipe_id() {
        let f = Fx::new().await;
        let error = f
            .select("llama_cpp/recipe:no-such", None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no-such"));
        assert_eq!(rejection(error)["recipe"], "no-such");
    }

    #[tokio::test]
    async fn unknown_variant_lists_the_variants() {
        let f = Fx::new().await;
        ready(
            &f,
            "r",
            "[[variant]]\nid = \"instruct\"\nname = \"I\"\n[variant.config]\ntop_k = 1\n",
        );
        let data = rejection(f.select("llama_cpp/recipe:r@fast", None).await.unwrap_err());
        assert_eq!(data["variants"], json!(["instruct"]));
    }

    #[tokio::test]
    async fn recipe_on_another_node() {
        let f = Fx::new().await;
        ready(&f, "r", "");
        let data = rejection(
            f.select("llama_cpp/recipe:r", Some("some-peer"))
                .await
                .unwrap_err(),
        );
        assert_eq!(data["error"], "recipe_local_only");
    }

    #[tokio::test]
    async fn model_option_after_picking_a_recipe() {
        let f = Fx::new().await;
        ready(&f, "qwen38-27b-iq4xs", "");
        f.select("llama_cpp/recipe:qwen38-27b-iq4xs", None)
            .await
            .unwrap();
        let binding = f.bound().await.effective_model;
        let option = crate::agent::session_registry::model_config_option(
            &binding.provider,
            &binding.model,
            None,
            reported_model_id(&binding),
        );
        let json = serde_json::to_value(&option).unwrap();
        assert_eq!(json["currentValue"], "llama_cpp/recipe:qwen38-27b-iq4xs");
        assert_eq!(
            json["_meta"]["querymt"]["modelEntry"]["id"],
            "llama_cpp/recipe:qwen38-27b-iq4xs"
        );
    }

    #[tokio::test]
    async fn session_loaded_later() {
        // A reloaded session rebuilds its option from the stored binding and the replayed
        // `provider_changed` event: both carry the recipe's id.
        let f = Fx::new().await;
        ready(&f, "r", "");
        f.select("llama_cpp/recipe:r", None).await.unwrap();
        let stored = f.bound().await.effective_model;
        let event = querymt_agent_core::events::AgentEventKind::ProviderChanged {
            provider: stored.provider.clone(),
            model: stored.model.clone(),
            config_id: stored.llm_config_id,
            context_limit: None,
            provider_node_id: None,
            model_id: reported_model_id(&stored).map(str::to_string),
        };
        let mut projection = crate::session::config_projection::SessionConfigProjection::default();
        projection.observe(&event);
        let again: querymt_agent_core::events::AgentEventKind =
            serde_json::from_value(serde_json::to_value(&event).unwrap()).unwrap();
        let querymt_agent_core::events::AgentEventKind::ProviderChanged { model_id, .. } = again
        else {
            panic!("not a provider change");
        };
        assert_eq!(model_id.as_deref(), Some("llama_cpp/recipe:r"));
        let option = crate::agent::session_registry::model_config_option(
            &stored.provider,
            &stored.model,
            None,
            reported_model_id(&stored),
        );
        assert_eq!(
            serde_json::to_value(&option).unwrap()["currentValue"],
            "llama_cpp/recipe:r"
        );
    }

    /// The `provider_changed` events the session's journal holds, in order: the selection's and
    /// the ones a run sends when it announces the window its provider reports. Each carries the
    /// recipe's id, so neither a live client nor a replay turns the model back into the file.
    #[tokio::test]
    async fn window_announcement_keeps_the_recipe_id() {
        use querymt_agent_core::events::{AgentEvent, AgentEventKind};
        let f = Fx::new().await;
        ready(&f, "r", "");
        f.select("llama_cpp/recipe:r", None).await.unwrap();
        let pinned = f
            .config
            .provider
            .with_session(&f.session_id)
            .await
            .expect("pinned handle");
        let profile = crate::middleware::ModelProfile {
            capabilities: querymt::chat::ChatCapabilities::NONE
                .with_context_window(std::num::NonZeroU64::new(131_072).unwrap()),
            ..Default::default()
        };
        crate::agent::session_actor::announce_reported_window(
            &f.config,
            &f.session_id,
            &pinned,
            &profile,
        )
        .await;
        f.config
            .event_sink
            .session_stream(&f.session_id)
            .flush()
            .await;
        let announced: Vec<(Option<u64>, Option<String>)> = f
            .config
            .storage
            .event_journal()
            .load_session_stream(&f.session_id, None, None)
            .await
            .unwrap()
            .into_iter()
            .map(AgentEvent::from)
            .filter_map(|event| match event.kind {
                AgentEventKind::ProviderChanged {
                    context_limit,
                    model_id,
                    ..
                } => Some((context_limit, model_id)),
                _ => None,
            })
            .collect();
        let window = announced
            .iter()
            .find(|(limit, _)| *limit == Some(131_072))
            .expect("the window was announced");
        assert_eq!(window.1.as_deref(), Some("llama_cpp/recipe:r"));
        let mut projection = crate::session::config_projection::SessionConfigProjection::default();
        for (_, model_id) in &announced {
            projection.observe(&AgentEventKind::ProviderChanged {
                provider: "llama_cpp".into(),
                model: format!("hf:{REPO}:m.gguf"),
                config_id: 1,
                context_limit: None,
                provider_node_id: None,
                model_id: model_id.clone(),
            });
        }
        let options = serde_json::to_value(&projection.options).unwrap();
        assert!(
            options
                .to_string()
                .contains("\"currentValue\":\"llama_cpp/recipe:r\""),
            "{options}"
        );
    }
}

#[cfg(test)]
mod cached_tests {
    use super::select_tests::{Fx, ready};
    use super::test_support::*;
    use super::*;

    #[tokio::test]
    async fn cached_file_with_a_ready_recipe() {
        let f = Fx::new().await;
        ready(&f, "qwen4-q4", "[config]\nn_ctx = 65536\n");
        f.select(&format!("llama_cpp/hf:{REPO}:m.gguf"), None)
            .await
            .unwrap();
        assert_eq!(
            f.bound().await.effective_model.model_id,
            "llama_cpp/recipe:qwen4-q4"
        );
        assert_eq!(f.stored().await.custom.unwrap()["n_ctx"], json!(65536));
    }

    #[tokio::test]
    async fn cached_file_without_a_recipe() {
        let f = Fx::new().await;
        cache_file(&f.fixture, "m.gguf");
        let id = format!("llama_cpp/hf:{REPO}:m.gguf");
        f.select(&id, None).await.unwrap();
        assert_eq!(f.bound().await.effective_model.model_id, id);
        assert!(f.stored().await.custom.is_none());
    }

    #[tokio::test]
    async fn profile_model_keeps_its_parameters() {
        let profile_model = format!("hf:{REPO}:m.gguf");
        let f = Fx::with_profile(
            LLMParams::new()
                .provider(LLAMA_FACTORY)
                .model(&profile_model)
                .parameter("n_ctx", 32_768),
        )
        .await;
        ready(&f, "qwen4-q4", "[config]\nn_ctx = 65536\n");
        // Move away from the profile model, then back to it.
        f.select("llama_cpp/hf:owner/other:x.gguf", None)
            .await
            .unwrap();
        f.select(&format!("llama_cpp/{profile_model}"), None)
            .await
            .unwrap();
        let state = f.bound().await.effective_model;
        assert_eq!(state.model_id, format!("llama_cpp/{profile_model}"));
        assert_eq!(f.stored().await.custom.unwrap()["n_ctx"], json!(32_768));
    }
}
