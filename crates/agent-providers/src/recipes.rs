//! Recipes in the agent: the recipe service (saved recipes, catalogs, machine facts, files in the
//! Hugging Face cache), recipes as model list entries, and resolving a recipe model id when a
//! session selects it (design D4-D6).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use querymt::LLMParams;
use querymt_recipes::catalog::CatalogManager;
use querymt_recipes::document::{Recipe, VLLM_PROVIDER, Variant};
use querymt_recipes::files;
use querymt_recipes::machine::{Fit, MachineFacts, fit};
use querymt_recipes::provider::{
    Pins, SignatureChecker, Support, fetch_revision, provider_options, support,
};
use querymt_recipes::reference::{HttpTransport, Transport};
use querymt_recipes::resolve::RecipeSet;
use querymt_recipes::store::{Found, Source, Store};
use serde_json::{Map, Value, json};

use crate::model_registry::{
    ModelEntry, RecipeDownloadState, RecipeOffer, RecipeOfferVariant, RecipeSummary,
    RecipeVariantRef,
};
use querymt_agent_kernel::error::AgentError;

#[cfg(test)]
mod peer_tests;
#[cfg(test)]
mod pin_tests;
mod pins;
pub use pins::{
    PinLoader, ProviderFact, ProviderMap, RecipeTarget, RegistryChecker, RegistryLoader,
    TrustOutcome, confirmation_data,
};

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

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
    /// The trusted pinned artifacts (`providers.toml`), as last read.
    pins: RwLock<Pins>,
    /// Names of the host-added providers this service put into the registry.
    registered: Mutex<std::collections::HashSet<String>>,
    /// Host-added providers whose artifact reported another type than its entry: not added again.
    mismatched: Mutex<std::collections::HashSet<String>>,
    /// The signature check; the registry's when `None`.
    checker: RwLock<Option<Arc<dyn SignatureChecker>>>,
    /// Fetches and loads pinned artifacts.
    loader: RwLock<Arc<dyn PinLoader>>,
    /// Serialises writes of the pins file from this process.
    pins_writer: tokio::sync::Mutex<()>,
    /// Serialises `reload`, so an older read of the files never replaces a newer one (a
    /// withdrawn trust is not restored by a slower concurrent reload).
    reloading: Mutex<()>,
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
    /// No provider of that name.
    UnknownProvider(String),
    /// The provider named in the id does not run the recipe's type.
    ProviderMismatch {
        recipe: String,
        recipe_type: String,
        provider: String,
        provider_type: String,
    },
    /// The provider's build does not accept an option of the recipe.
    NotSupported {
        id: String,
        option: String,
        reason: String,
    },
    /// The provider is a host-added one whose artifact is not trusted.
    NotTrusted {
        artifact: String,
    },
    /// The pinned artifact could not be fetched or loaded, or reports another type.
    PinUnavailable {
        artifact: String,
        message: String,
    },
    /// A configured provider that is not loaded here, asked for by a peer.
    ProviderNotLoaded(String),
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
            SelectError::UnknownProvider(name) => {
                return AgentError::UnknownProvider { name };
            }
            SelectError::ProviderMismatch {
                recipe,
                recipe_type,
                provider,
                provider_type,
            } => (
                format!(
                    "recipe `{recipe}` is for `{recipe_type}`, but provider `{provider}` reports `{provider_type}`"
                ),
                json!({
                    "error": "recipe_provider_mismatch",
                    "recipe": recipe,
                    "recipe_type": recipe_type,
                    "provider_type": provider_type,
                }),
            ),
            SelectError::NotSupported { id, option, reason } => (
                format!("this provider build does not support recipe `{id}`: {reason}"),
                json!({"error": "recipe_not_supported", "recipe": id, "option": option}),
            ),
            SelectError::NotTrusted { artifact } => (
                format!("the pinned provider build `{artifact}` is not trusted"),
                json!({"error": "provider_not_trusted", "artifact": artifact}),
            ),
            SelectError::PinUnavailable { artifact, message } => (
                format!("the pinned provider build `{artifact}` cannot be used: {message}"),
                json!({"error": "provider_unavailable", "artifact": artifact}),
            ),
            SelectError::ProviderNotLoaded(name) => (
                format!("provider `{name}` is not loaded on this node"),
                json!({"error": "provider_unavailable", "provider": name}),
            ),
        };
        AgentError::ModelSelectionRejected { message, data }
    }
}

fn origin_of(source: &Source) -> String {
    match source {
        Source::Saved => "saved".to_string(),
        Source::Catalog(name) => format!("catalog:{name}"),
    }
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
            pins: RwLock::new(Pins::default()),
            registered: Mutex::default(),
            mismatched: Mutex::default(),
            checker: RwLock::new(None),
            loader: RwLock::new(Arc::new(RegistryLoader)),
            pins_writer: tokio::sync::Mutex::new(()),
            reloading: Mutex::new(()),
        };
        service.reload();
        service
    }

    /// The service of a real agent: `<config dir>/recipes`, the Hugging Face cache, this machine
    /// and HTTPS. `None` when the folders cannot be located.
    pub fn from_environment() -> Option<Self> {
        let dir = Store::default_dir()?;
        let cache_root = querymt_provider_common::hf_cache_root();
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
        let _reloading = lock(&self.reloading);
        let saved = self.store.load();
        let catalogs = self.catalogs.load();
        let mut problems: Vec<String> = saved
            .problems
            .iter()
            .map(|p| format!("{}: {}", p.file, p.error))
            .collect();
        problems.extend(catalogs.problems);
        match Pins::load(&self.dir) {
            Ok(pins) => *self.pins.write().unwrap_or_else(|e| e.into_inner()) = pins,
            Err(error) => {
                // An invalid pins file trusts nothing.
                *self.pins.write().unwrap_or_else(|e| e.into_inner()) = Pins::default();
                problems.push(error.to_string());
            }
        }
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

    /// `ready`, `missing` or `downloading`, for the recipe on a provider that needs no fetch.
    pub fn state_text(&self, recipe: &Recipe) -> &'static str {
        self.state_on(recipe, None)
    }

    /// The state of `recipe` on `fact`: a recipe on a host-added provider is not ready until
    /// the pinned artifact is on this machine too. On a provider the files are looked for at
    /// the revision it fetches them at ([`fetch_revision`]), without one at the recipe's.
    pub fn state_on(&self, recipe: &Recipe, fact: Option<&ProviderFact>) -> &'static str {
        if self
            .active_download()
            .is_some_and(|active| active.id == recipe.id)
        {
            return "downloading";
        }
        let pin_fetched = fact.filter(|f| f.host_added).map(ProviderFact::fetched);
        let revision = Self::revision_on(recipe, fact);
        files::state_with_pin(recipe, &self.cache_root, pin_fetched, revision).as_str()
    }

    /// The revision `fact` fetches the files of `recipe` at; without a provider, the recipe's.
    fn revision_on<'r>(recipe: &'r Recipe, fact: Option<&ProviderFact>) -> Option<&'r str> {
        match fact {
            Some(fact) => fetch_revision(recipe, fact.schema.as_ref(), &fact.name),
            None => recipe.model.revision.as_deref(),
        }
    }

    /// Bytes still to download, when the recipe states its size.
    pub fn missing_bytes(&self, recipe: &Recipe) -> Option<u64> {
        self.missing_bytes_on(recipe, None)
    }

    /// [`Self::missing_bytes`] for the files `fact` fetches (see [`Self::state_on`]).
    pub fn missing_bytes_on(&self, recipe: &Recipe, fact: Option<&ProviderFact>) -> Option<u64> {
        let total = recipe.model.size_bytes?;
        let revision = Self::revision_on(recipe, fact);
        let cached = files::cached_bytes_at(recipe, &self.cache_root, revision);
        Some(total.saturating_sub(cached))
    }

    /// The summary of a recipe, or of one of its variants, on one of the providers it is listed
    /// under, for a model list entry.
    pub fn summary(
        &self,
        found: &Found<'_>,
        variant: Option<&Variant>,
        target: &RecipeTarget,
    ) -> RecipeSummary {
        let recipe = found.recipe;
        let fit = self.fit_of(recipe);
        let download = self
            .active_download()
            .filter(|active| active.id == recipe.id)
            .map(|active| RecipeDownloadState {
                bytes_done: active.bytes_done,
                bytes_total: active.bytes_total,
            });
        let support = support(
            recipe,
            variant.map(|v| v.id.as_str()),
            target.fact.schema.as_ref(),
            &target.fact.name,
        );
        RecipeSummary {
            id: recipe.id.clone(),
            title: recipe.title.clone(),
            status: recipe.status.as_str().to_string(),
            origin: origin_of(found.source),
            fit: fit.as_str().to_string(),
            fit_reason: fit.reason().map(str::to_string),
            state: self.state_on(recipe, Some(&target.fact)).to_string(),
            size_bytes: recipe.model.size_bytes,
            caveat_count: u32::try_from(recipe.caveats.len()).unwrap_or(u32::MAX),
            provider_type: recipe.provider.factory.clone(),
            support: support.as_str().to_string(),
            support_reason: support.reason().map(str::to_string),
            pin: target.pin.clone(),
            model_file: recipe
                .model
                .model
                .file()
                .map_or_else(
                    || recipe.model.model.repo(),
                    |file| file.path.rsplit('/').next().unwrap_or(&file.path),
                )
                .to_owned(),
            model_repo: recipe.model.model.repo().to_owned(),
            variant: variant.map(|v| RecipeVariantRef {
                id: v.id.clone(),
                name: v.name.clone(),
            }),
            download,
        }
    }

    /// One entry per recipe and per variant, under every provider that runs the recipe.
    pub fn entries(&self, providers: &ProviderMap) -> Vec<ModelEntry> {
        let snapshot = self.snapshot();
        let mut out = Vec::new();
        for found in snapshot.set.entries() {
            let recipe = found.recipe;
            let metadata = recipe
                .model
                .model
                .file()
                .map(|file| querymt_provider_common::parse_gguf_metadata(&file.path));
            for target in self.targets_of(recipe, providers) {
                let provider = target.fact.name.as_str();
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
                        family: metadata.as_ref().map(|m| m.family.clone()),
                        quant: metadata.as_ref().map(|m| m.quant.clone()),
                        recipe: Some(self.summary(&found, variant, &target)),
                        ..ModelEntry::default()
                    }
                };
                out.push(entry(None));
                for variant in &recipe.variants {
                    out.push(entry(Some(variant)));
                }
            }
        }
        out
    }

    /// The recipes this node offers its mesh peers: one per recipe and provider that runs it,
    /// with the variants listed on it. State, fit and support are this node's own.
    ///
    /// A recipe on a host-added provider is offered only while the node trusts its pinned
    /// artifact and has the build loaded: a request from a peer never fetches or loads one.
    pub fn offers(&self, providers: &ProviderMap) -> Vec<RecipeOffer> {
        let snapshot = self.snapshot();
        let mut out = Vec::new();
        for found in snapshot.set.entries() {
            let recipe = found.recipe;
            if recipe.provider.base() == VLLM_PROVIDER {
                continue;
            }
            let Some(file) = recipe.model.model.file() else {
                continue;
            };
            let metadata = querymt_provider_common::parse_gguf_metadata(&file.path);
            for target in self.targets_of(recipe, providers) {
                if target.fact.host_added
                    && (!target.fact.loaded || !target.pin.as_ref().is_some_and(|pin| pin.trusted))
                {
                    continue;
                }
                let Ok(options) =
                    provider_options(recipe, None, target.fact.schema.as_ref(), &target.fact.name)
                else {
                    continue;
                };
                let Some(resolves_to) = options.get("model").and_then(Value::as_str) else {
                    continue;
                };
                out.push(RecipeOffer {
                    provider: target.fact.name.clone(),
                    summary: self.summary(&found, None, &target),
                    variants: recipe
                        .variants
                        .iter()
                        .map(|v| {
                            let support = support(
                                recipe,
                                Some(&v.id),
                                target.fact.schema.as_ref(),
                                &target.fact.name,
                            );
                            RecipeOfferVariant {
                                id: v.id.clone(),
                                name: v.name.clone(),
                                support: support.as_str().to_string(),
                                support_reason: support.reason().map(str::to_string),
                                unsupported_option: support.option().map(str::to_string),
                            }
                        })
                        .collect(),
                    unsupported_option: support(
                        recipe,
                        None,
                        target.fact.schema.as_ref(),
                        &target.fact.name,
                    )
                    .option()
                    .map(str::to_string),
                    resolves_to: resolves_to.to_string(),
                    context_tokens: options
                        .get("n_ctx")
                        .and_then(Value::as_u64)
                        .and_then(|tokens| u32::try_from(tokens).ok()),
                    family: Some(metadata.family.clone()),
                    quant: Some(metadata.quant.clone()),
                });
            }
        }
        out
    }

    /// The model id of the default recipe of the cached file `path` of `repo` under `fact`,
    /// among the covering recipes whose files are all cached. A host-added provider lists no
    /// cached file, so it has none.
    pub fn default_recipe_for(
        &self,
        fact: &ProviderFact,
        repo: &str,
        path: &str,
    ) -> Option<String> {
        if fact.host_added {
            return None;
        }
        let snapshot = self.snapshot();
        snapshot
            .set
            .covering_ready(repo, path, &fact.view(), &self.machine, &self.cache_root)
            .map(|found| found.recipe.model_id(&fact.name, None))
    }

    /// Resolve recipe `id` (and `variant`) for selection on the provider `fact`.
    pub fn resolve(
        &self,
        fact: &ProviderFact,
        id: &str,
        variant: Option<&str>,
    ) -> Result<ResolvedRecipe, SelectError> {
        self.resolve_in(&self.snapshot(), fact, id, variant)
    }

    /// [`Self::resolve`] for a request from another node, in the recipes of `snapshot`: every
    /// file is named by its path in the cache, so that the provider fetches nothing, also when
    /// a file goes away before it is opened.
    pub(crate) fn resolve_for_peer(
        &self,
        snapshot: &RecipeSnapshot,
        fact: &ProviderFact,
        id: &str,
        variant: Option<&str>,
    ) -> Result<ResolvedRecipe, SelectError> {
        let recipe = snapshot
            .set
            .find(id)
            .map_err(|_| SelectError::Unknown(id.to_string()))?
            .recipe;
        if recipe.provider.base() == VLLM_PROVIDER {
            return Err(SelectError::Unknown(id.to_string()));
        }
        let mut resolved = self.resolve_in(snapshot, fact, id, variant)?;
        self.name_cached_files(recipe, fact, &mut resolved.options)
            .ok_or_else(|| SelectError::NotDownloaded {
                id: id.to_string(),
                missing_bytes: self.missing_bytes_on(recipe, Some(fact)),
            })?;
        Ok(resolved)
    }

    /// Replaces the file references in `options` by paths in the cache. `None` when a file is
    /// not there. A recipe that names no projector gets the cached one the provider would
    /// find; without one it runs as text only, which keeps this load apart from one of the
    /// node's own user that may still fetch the projector.
    fn name_cached_files(
        &self,
        recipe: &Recipe,
        fact: &ProviderFact,
        options: &mut Map<String, Value>,
    ) -> Option<()> {
        let revision = Self::revision_on(recipe, Some(fact));
        let cached = |repo: &str, files: &[String]| {
            querymt_provider_common::cached_hf_files_together(
                &self.cache_root,
                repo,
                files,
                revision,
            )
        };
        let path = |path: &Path| path.to_str().map(|path| Value::String(path.to_string()));
        let file = |file: &querymt_recipes::document::HfFile| {
            path(&cached(&file.repo, std::slice::from_ref(&file.path))?.files[0])
        };
        let model = &recipe.model;
        let weights = cached(model.model.repo(), &files::model_parts(recipe))?;
        options.insert("model".into(), path(weights.files.first()?)?);
        if !model.shards.is_empty() {
            let shards = model.shards.iter().map(file).collect::<Option<_>>()?;
            options.insert("shards".into(), Value::Array(shards));
        }
        if let Some(draft) = &model.draft
            && let Some(Value::Object(speculative)) = options.get_mut("speculative")
        {
            speculative.insert("model".into(), file(draft)?);
        }
        if let Some(mmproj) = &model.mmproj {
            options.insert("mmproj_path".into(), file(mmproj)?);
        } else if options.get("text_only") != Some(&Value::Bool(true)) {
            if let Some(mmproj) = &weights.mmproj {
                options.insert("mmproj_path".into(), path(mmproj)?);
            } else {
                let previous = options.insert("text_only".into(), Value::Bool(true));
                // A build without the option looks for no projector beside a local file.
                if querymt_recipes::provider::rejects(fact.schema.as_ref(), options, "text_only") {
                    match previous {
                        Some(value) => options.insert("text_only".into(), value),
                        None => options.remove("text_only"),
                    };
                }
            }
        }
        Some(())
    }

    fn resolve_in(
        &self,
        snapshot: &RecipeSnapshot,
        fact: &ProviderFact,
        id: &str,
        variant: Option<&str>,
    ) -> Result<ResolvedRecipe, SelectError> {
        let found = snapshot
            .set
            .find(id)
            .map_err(|_| SelectError::Unknown(id.to_string()))?;
        let recipe = found.recipe;
        // The options this provider gets: without `revision` on a build that has no such
        // option (see `provider_options`).
        let mut options = provider_options(recipe, variant, fact.schema.as_ref(), &fact.name)
            .map_err(|e| SelectError::UnknownVariant {
                id: id.to_string(),
                message: e.to_string(),
                variants: recipe.variants.iter().map(|v| v.id.clone()).collect(),
            })?;
        let mismatch = || SelectError::ProviderMismatch {
            recipe: id.to_string(),
            recipe_type: recipe.provider.factory.clone(),
            provider: fact.name.clone(),
            provider_type: fact.provider_type.clone(),
        };
        if !querymt_recipes::provider::runs(&recipe.provider.factory, &fact.provider_type) {
            return Err(mismatch());
        }
        if fact.host_added {
            // The one host-added provider of this recipe's pin, and only while it is trusted.
            let Some(pin) = recipe.provider.pin.as_ref() else {
                return Err(mismatch());
            };
            if querymt_recipes::provider::host_added_name(&recipe.provider.factory, pin)
                != fact.name
            {
                return Err(mismatch());
            }
            if !self.pin_trusted(recipe) {
                return Err(SelectError::NotTrusted {
                    artifact: pin.artifact.clone(),
                });
            }
        }
        if let Support::Unsupported { option, reason } =
            support(recipe, variant, fact.schema.as_ref(), &fact.name)
        {
            return Err(SelectError::NotSupported {
                id: id.to_string(),
                option,
                reason,
            });
        }
        if self.state_on(recipe, Some(fact)) != "ready"
            || (recipe.provider.base() == VLLM_PROVIDER
                && files::bind_vllm_cached_model(recipe, &self.cache_root, &mut options).is_none())
        {
            return Err(SelectError::NotDownloaded {
                id: id.to_string(),
                missing_bytes: self.missing_bytes_on(recipe, Some(fact)),
            });
        }
        Ok(ResolvedRecipe {
            model_id: recipe.model_id(&fact.name, variant),
            recipe_id: recipe.id.clone(),
            variant: variant.map(str::to_string),
            options,
        })
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use querymt_recipes::reference::fake::FakeTransport;

    pub(crate) struct Fixture {
        #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
        #[allow(dead_code, reason = "unused in some build configs")]
        // keeps the folder alive
        pub dir: tempfile::TempDir,
        pub cache: tempfile::TempDir,
        pub service: Arc<RecipeService>,
    }

    pub(crate) fn machine() -> MachineFacts {
        MachineFacts {
            ram_gb: Some(64.0),
            gpus_gb: Some(vec![16.0]),
            unified: false,
        }
    }

    /// The catalogs of `recipes_dir` with an empty carried built-in catalog, so tests see only
    /// the recipes they set up, not the repository's seed catalog.
    pub(crate) fn no_builtin_recipes(recipes_dir: &Path) -> CatalogManager {
        CatalogManager::with_embedded(recipes_dir, r#"{"format":1,"name":"querymt","recipes":[]}"#)
    }

    /// One configured provider `llama_cpp` reporting `llama_cpp`.
    pub(crate) fn llama() -> ProviderMap {
        ProviderMap::single("llama_cpp", "llama_cpp")
    }

    pub(crate) fn fixture() -> Fixture {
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

    pub(crate) const REPO: &str = "unsloth/Qwen4-35B-A3B-GGUF";
    pub(crate) const VLLM_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    pub(crate) fn save_vllm(f: &Fixture, id: &str, file: Option<&str>) -> PathBuf {
        let selector = file.map_or(String::new(), |file| format!(":{file}"));
        let text = format!(
            "format = 1\nid = '{id}'\ntitle = 'V'\n[provider]\nfactory = 'vllm_cpp'\n[model]\nref = 'hf:o/r{selector}'\nrevision = '{VLLM_SHA}'\n[config]\nmax_model_len = 4096\ntemperature = 0.6\n[[variant]]\nid = 'fast'\nname = 'Fast'\n[variant.config]\ntemperature = 0.2"
        );
        f.service
            .store()
            .save(&Recipe::parse(&text).unwrap(), false)
            .unwrap();
        f.service.reload();
        let path = f.cache.path().join("models--o--r/snapshots").join(VLLM_SHA);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    /// A recipe document for `id` on `file` of [`REPO`], with `extra` after `[model]`.
    pub(crate) fn document(id: &str, file: &str, extra: &str) -> String {
        format!(
            "format = 1\nid = \"{id}\"\ntitle = \"Title {id}\"\n[provider]\nfactory = \"llama_cpp\"\n[model]\nref = \"hf:{REPO}:{file}\"\n{extra}"
        )
    }

    pub(crate) fn save(f: &Fixture, id: &str, file: &str, extra: &str) {
        let recipe = Recipe::parse(&document(id, file, extra)).unwrap();
        f.service.store().save(&recipe, true).unwrap();
        f.service.reload();
    }

    /// A factory of any reported type and option schema that builds nothing.
    pub(crate) struct Typed {
        pub kind: String,
        pub schema: String,
        /// The configurations it was asked to build from.
        pub captured: Arc<Mutex<Vec<Value>>>,
    }

    impl Typed {
        pub(crate) fn new(kind: &str, schema: &str) -> Self {
            Self {
                kind: kind.to_string(),
                schema: schema.to_string(),
                captured: Default::default(),
            }
        }
    }

    impl querymt::plugin::LLMProviderFactory for Typed {
        fn name(&self) -> &str {
            &self.kind
        }
        fn config_schema(&self) -> String {
            self.schema.clone()
        }
        fn from_config(
            &self,
            cfg: &str,
        ) -> Result<Box<dyn querymt::LLMProvider>, querymt::error::LLMError> {
            self.captured
                .lock()
                .unwrap()
                .push(serde_json::from_str(cfg).unwrap());
            Err(querymt::error::LLMError::InvalidRequest("typed".into()))
        }
        fn list_models<'a>(
            &'a self,
            _cfg: &str,
        ) -> querymt::plugin::Fut<'a, Result<Vec<String>, querymt::error::LLMError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn supports_custom_models(&self) -> bool {
            true
        }
    }

    /// A schema that accepts every option the tests set.
    pub(crate) const OPEN_SCHEMA: &str = r#"{"properties":{"model":{},"n_ctx":{},"n_threads":{}}}"#;
    /// A schema that accepts the options of the recipes in the tests, and no `dspark_window`.
    pub(crate) const CLOSED_SCHEMA: &str =
        r#"{"properties":{"model":{},"n_ctx":{}},"additionalProperties":false}"#;

    pub(crate) const ARTIFACT: &str = "oci://ghcr.io/querymt/llama-cpp@sha256:3f2a9c1e77b0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    pub(crate) const BUILD: &str = "llama_cpp+club3090";
    pub(crate) const PINNED_PROVIDER: &str = "llama_cpp+club3090-3f2a9c1e77b0";

    /// A recipe for the type `factory`, pinned to [`ARTIFACT`] when `pinned`.
    pub(crate) fn typed_document(
        id: &str,
        factory: &str,
        pin: Option<&str>,
        config: &str,
    ) -> String {
        let pin = pin.map_or(String::new(), |extra| {
            format!("artifact = \"{ARTIFACT}\"\nkind = \"native\"\n{extra}")
        });
        format!(
            "format = 1\nid = \"{id}\"\ntitle = \"Title {id}\"\n[provider]\nfactory = \"{factory}\"\n{pin}[model]\nref = \"hf:{REPO}:m.gguf\"\n{config}"
        )
    }

    pub(crate) fn save_typed(
        f: &Fixture,
        id: &str,
        factory: &str,
        pin: Option<&str>,
        config: &str,
    ) {
        let recipe = Recipe::parse(&typed_document(id, factory, pin, config)).unwrap();
        f.service.store().save(&recipe, true).unwrap();
        f.service.reload();
    }

    /// Record trust in the artifact [`ARTIFACT`] as the type `factory`.
    pub(crate) fn trust_artifact(
        f: &Fixture,
        factory: &str,
        trust: querymt_recipes::provider::Trust,
    ) {
        let mut pins = Pins::load(f.service.dir()).unwrap();
        pins.trust(querymt_recipes::provider::TrustedPin {
            artifact: ARTIFACT.to_string(),
            factory: factory.to_string(),
            kind: "native".to_string(),
            features: Vec::new(),
            signer: None,
            trust,
        });
        pins.save(f.service.dir()).unwrap();
        f.service.reload();
    }

    /// Stands in for the registry's pull: loads a [`Typed`] factory of the type it is told, and
    /// remembers which artifacts it fetched.
    pub(crate) struct FakeLoader {
        pub kind: String,
        pub cached: std::sync::Mutex<std::collections::HashSet<String>>,
        pub loads: std::sync::atomic::AtomicUsize,
        /// When set, every load fails with this text.
        pub fail: std::sync::Mutex<Option<String>>,
        /// What the factories it loaded were asked to build from.
        pub captured: Arc<Mutex<Vec<Value>>>,
    }

    impl FakeLoader {
        pub(crate) fn new(kind: &str) -> Arc<Self> {
            Arc::new(Self {
                kind: kind.to_string(),
                cached: Default::default(),
                loads: Default::default(),
                fail: Default::default(),
                captured: Default::default(),
            })
        }

        pub(crate) fn loads(&self) -> usize {
            self.loads.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl PinLoader for FakeLoader {
        fn cached(
            &self,
            _registry: &querymt::plugin::host::PluginRegistry,
            entry: &querymt_recipes::provider::TrustedPin,
        ) -> bool {
            self.cached.lock().unwrap().contains(&entry.provider_name())
        }

        async fn load(
            &self,
            registry: &querymt::plugin::host::PluginRegistry,
            name: &str,
        ) -> Result<Arc<dyn querymt::plugin::LLMProviderFactory>, String> {
            self.loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(error) = self.fail.lock().unwrap().clone() {
                return Err(error);
            }
            let mut typed = Typed::new(&self.kind, OPEN_SCHEMA);
            typed.captured = self.captured.clone();
            let factory: Arc<dyn querymt::plugin::LLMProviderFactory> = Arc::new(typed);
            registry.register_static_as(name, factory.clone());
            self.cached.lock().unwrap().insert(name.to_string());
            Ok(factory)
        }
    }

    /// A signature check with fixed answers for the host's signer and for a named one.
    pub(crate) struct FakeChecker {
        pub host: querymt_recipes::provider::SignatureResult,
        pub named: querymt_recipes::provider::SignatureResult,
        pub calls: std::sync::atomic::AtomicUsize,
    }

    impl FakeChecker {
        pub(crate) fn new(
            host: querymt_recipes::provider::SignatureResult,
            named: querymt_recipes::provider::SignatureResult,
        ) -> Arc<Self> {
            Arc::new(Self {
                host,
                named,
                calls: Default::default(),
            })
        }
    }

    #[async_trait::async_trait]
    impl SignatureChecker for FakeChecker {
        async fn check(
            &self,
            _artifact: &str,
            signer: Option<&str>,
        ) -> querymt_recipes::provider::SignatureResult {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if signer.is_some() {
                self.named
            } else {
                self.host
            }
        }
    }

    /// An agent configuration over a registry with the given `(name, type, schema)` providers,
    /// and a recipe fixture, for listing models.
    pub(crate) struct Listing {
        pub config: Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
        pub registry: Arc<querymt::plugin::host::PluginRegistry>,
        pub f: Fixture,
    }

    pub(crate) async fn listing(providers: &[(&str, &str, &str)]) -> Listing {
        let registry = Arc::new(querymt::plugin::host::PluginRegistry::empty());
        for (name, kind, schema) in providers {
            registry.register_static_as(name, Arc::new(Typed::new(kind, schema)));
        }
        let storage = Arc::new(
            querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect(
                ":memory:".into(),
            )
            .await
            .unwrap(),
        );
        let config = Arc::new(
            querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder::new(
                registry.clone(),
                storage,
                LLMParams::new().provider("other").model("m"),
            )
            .build(),
        );
        let f = fixture();
        crate::ext_recipes::RecipeState::of(&config.provider).set(f.service.clone(), &registry);
        Listing {
            config,
            registry,
            f,
        }
    }

    impl Listing {
        pub(crate) async fn models(&self) -> Vec<ModelEntry> {
            crate::model_registry::enumerate_local_catalog(&self.config)
                .await
                .models
        }

        pub(crate) async fn recipe_ids(&self) -> Vec<String> {
            self.models()
                .await
                .into_iter()
                .filter(|m| m.source == "recipe")
                .map(|m| m.id)
                .collect()
        }
    }

    pub(crate) fn cache_file(f: &Fixture, path: &str) {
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
        let entries = f.service.entries(&llama());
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
        // A saved recipe, a provider of another type, and no recipe with a pin.
        let l = listing(&[("other", "mistralrs", OPEN_SCHEMA)]).await;
        save(&l.f, "r", "m.gguf", "");
        let models = l.models().await;
        assert!(
            models.iter().all(|entry| entry.source != "recipe"),
            "{models:?}"
        );
    }

    #[tokio::test]
    async fn recipe_under_two_providers() {
        let l = listing(&[
            ("llama_cpp", "llama_cpp", OPEN_SCHEMA),
            ("fubar", "llama_cpp", OPEN_SCHEMA),
        ])
        .await;
        save(&l.f, "qwen4-q4", "m.gguf", "");
        assert_eq!(
            l.recipe_ids().await,
            ["fubar/recipe:qwen4-q4", "llama_cpp/recipe:qwen4-q4"]
        );
    }

    #[tokio::test]
    async fn build_recipe_listed_only_under_its_build() {
        let l = listing(&[
            ("llama_cpp", "llama_cpp", OPEN_SCHEMA),
            ("fubar", BUILD, OPEN_SCHEMA),
        ])
        .await;
        save_typed(&l.f, "qwen4-dspark", BUILD, None, "");
        assert_eq!(l.recipe_ids().await, ["fubar/recipe:qwen4-dspark"]);
    }

    #[tokio::test]
    async fn pinned_recipe_under_a_host_added_provider() {
        let l = listing(&[("llama_cpp", "mistralrs", OPEN_SCHEMA)]).await;
        save_typed(&l.f, "qwen4-dspark", BUILD, Some(""), "");
        assert_eq!(
            l.recipe_ids().await,
            [format!("{PINNED_PROVIDER}/recipe:qwen4-dspark")]
        );
    }

    #[tokio::test]
    async fn recipe_a_build_does_not_support() {
        let l = listing(&[("fubar", BUILD, CLOSED_SCHEMA)]).await;
        // A recipe for a build may set options the host's table does not know.
        save_typed(&l.f, "r", BUILD, None, "[config]\ndspark_window = 4\n");
        let models = l.models().await;
        let summary = models
            .iter()
            .find_map(|m| m.recipe.clone())
            .expect("the recipe is listed");
        assert_eq!(summary.support, "unsupported");
        assert!(summary.support_reason.unwrap().contains("dspark_window"));
        assert_eq!(summary.provider_type, BUILD);
    }

    #[tokio::test]
    async fn pinned_recipe_not_yet_trusted() {
        let l = listing(&[]).await;
        save_typed(&l.f, "r", BUILD, Some(""), "");
        let models = l.models().await;
        let summary = models[0].recipe.clone().unwrap();
        let pin = summary.pin.expect("a pin");
        assert_eq!(pin.artifact, ARTIFACT);
        assert!(!pin.trusted);
        assert_eq!(summary.support, "unknown");
        assert_eq!(summary.state, "missing");
    }

    #[tokio::test]
    async fn recipe_on_a_configured_provider() {
        let l = listing(&[("fubar", BUILD, OPEN_SCHEMA)]).await;
        save_typed(&l.f, "r", BUILD, Some(""), "");
        let models = l.models().await;
        let summary = models[0].recipe.clone().unwrap();
        assert_eq!(models[0].provider, "fubar");
        assert_eq!(summary.provider_type, BUILD);
        assert!(summary.pin.is_none());
        assert_eq!(summary.support, "supported");
    }

    #[tokio::test]
    async fn no_cached_files_under_a_host_added_provider() {
        use querymt_recipes::provider::Trust;
        let l = listing(&[]).await;
        save_typed(&l.f, "r", BUILD, Some(""), "");
        trust_artifact(&l.f, BUILD, Trust::Digest);
        cache_file(&l.f, "m.gguf");
        // The trusted pin is registered as a provider, whose artifact the fake loads.
        let loader = FakeLoader::new(BUILD);
        l.f.service.set_pin_loader(loader.clone());
        l.f.service.register_pins(&l.registry);
        l.f.service
            .load_pinned(&l.registry, &l.f.service.pins().entries()[0].clone())
            .await
            .unwrap();
        let models = l.models().await;
        assert!(
            models
                .iter()
                .any(|m| m.source == "recipe" && m.provider == PINNED_PROVIDER)
        );
        assert!(
            models
                .iter()
                .all(|m| m.source == "recipe" || m.provider != PINNED_PROVIDER),
            "{models:?}"
        );
    }

    #[tokio::test]
    async fn build_configured_after_a_pin_was_trusted() {
        use querymt_recipes::provider::Trust;
        let l = listing(&[]).await;
        save_typed(&l.f, "r", BUILD, Some(""), "");
        trust_artifact(&l.f, BUILD, Trust::Digest);
        l.f.service.register_pins(&l.registry);
        assert_eq!(
            l.recipe_ids().await,
            [format!("{PINNED_PROVIDER}/recipe:r")]
        );
        // The user configures a provider that reports the recipe's type.
        l.registry
            .register_static_as("mine", Arc::new(Typed::new(BUILD, OPEN_SCHEMA)));
        assert_eq!(l.recipe_ids().await, ["mine/recipe:r"]);
    }

    #[tokio::test]
    async fn cached_file_under_llama_cpp() {
        let l = listing(&[("fubar", BUILD, OPEN_SCHEMA)]).await;
        cache_file(&l.f, "m.gguf");
        let models = l.models().await;
        let cached = models
            .iter()
            .find(|m| m.source == "cached" && m.provider == "fubar")
            .expect("the cached file is listed");
        assert!(cached.takes_recipes);
    }

    #[tokio::test]
    async fn cached_file_under_another_engine() {
        let l = listing(&[("mrs", "mistralrs", OPEN_SCHEMA)]).await;
        save(&l.f, "qwen4-q4", "m.gguf", "");
        cache_file(&l.f, "m.gguf");
        let models = l.models().await;
        let cached = models
            .iter()
            .find(|m| m.source == "cached" && m.provider == "mrs")
            .expect("the cached file is listed");
        assert!(!cached.takes_recipes);
        assert_eq!(cached.default_recipe, None);
    }

    #[test]
    fn recipe_that_is_not_downloaded() {
        let f = fixture();
        save(&f, "big", "m.gguf", "size_bytes = 15408000000\n");
        let summary = f.service.entries(&llama()).remove(0).recipe.unwrap();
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
        let summary = f.service.entries(&llama()).remove(0).recipe.unwrap();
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
                .default_recipe_for(
                    &ProviderFact::configured("llama_cpp", "llama_cpp"),
                    REPO,
                    "m.gguf"
                )
                .as_deref(),
            Some("llama_cpp/recipe:qwen4-q4")
        );
        assert_eq!(
            f.service.default_recipe_for(
                &ProviderFact::configured("llama_cpp", "llama_cpp"),
                REPO,
                "other.gguf"
            ),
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
            f.service.default_recipe_for(
                &ProviderFact::configured("llama_cpp", "llama_cpp"),
                REPO,
                "m.gguf"
            ),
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
    use querymt::plugin::LLMProviderFactory;
    use querymt::plugin::host::{PluginRegistry, ProviderBinding};

    use super::test_support::*;
    use super::*;
    use querymt_agent_kernel::agent::agent_config::KernelContext;
    use querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder;
    use querymt_agent_kernel::agent::core::{McpToolState, SessionRuntime};
    use querymt_agent_kernel::agent::messages::{GetSessionControl, SetSessionModel};
    use querymt_agent_kernel::agent::session_actor::SessionActor;
    use querymt_agent_kernel::agent::session_control::SessionModelSelection;
    use querymt_agent_kernel::session::backend::StorageBackend;

    /// A `llama_cpp` factory that records the configurations it is asked to build from.
    pub(crate) struct Recording {
        pub(crate) captured: Arc<Mutex<Vec<Value>>>,
    }

    impl LLMProviderFactory for Recording {
        fn name(&self) -> &str {
            "llama_cpp"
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
        pub config: Arc<KernelContext>,
        /// The runtime that installed the recipes extension on `config`.
        pub runtime: querymt_agent_kernel::agent::AgentRuntime,
        pub actor: ActorRef<SessionActor>,
        pub session_id: String,
        pub fixture: Fixture,
        pub captured: Arc<Mutex<Vec<Value>>>,
    }

    impl Fx {
        pub(crate) async fn new() -> Self {
            Self::with_profile(
                LLMParams::new()
                    .provider("llama_cpp")
                    .model("hf:owner/profile:p.gguf")
                    .parameter("n_ctx", 32_768),
            )
            .await
        }

        pub(crate) async fn with_profile(profile: LLMParams) -> Self {
            Self::with_storage(profile, ":memory:".into()).await
        }

        async fn with_storage(profile: LLMParams, path: PathBuf) -> Self {
            let captured = Arc::new(Mutex::new(Vec::new()));
            let registry = PluginRegistry::empty();
            registry.register_static(Arc::new(Recording {
                captured: captured.clone(),
            }));
            let storage = Arc::new(
                querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect_without_maintenance_task(path)
                .await
                .unwrap(),
            );
            let config = Arc::new(
                AgentConfigBuilder::new(Arc::new(registry), storage.clone(), profile).build(),
            );
            let fixture = fixture();
            crate::ext_recipes::RecipeState::of(&config.provider)
                .set(fixture.service.clone(), &config.provider.plugin_registry());
            // The selection port the recipes extension provides in a runtime: the runtime
            // installs it on `config` (the turn ports and the provider's slot).
            let recipes_runtime = querymt_agent_kernel::agent::AgentRuntime::from_config_with(
                config.clone(),
                vec![crate::recipes_factory(false)],
            );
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
                runtime: recipes_runtime,
                actor,
                session_id: session.public_id,
                fixture,
                captured,
            }
        }

        /// The model id the session reports for `binding`, asked of the port.
        pub(crate) fn reported<'a>(
            &self,
            binding: &'a querymt_agent_core::session_control::SessionModelBinding,
        ) -> Option<&'a str> {
            querymt_agent_kernel::extension::scripted_commands_tests::reported_model_id_for_tests(
                self.runtime.ports().model_selection(),
                binding,
            )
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
                    recipe_checked: false,
                })
                .await
                .map(|_| ())
                .map_err(|e| match e {
                    SendError::HandlerError(e) => e,
                    other => panic!("actor failed: {other}"),
                })
        }

        pub(crate) async fn bound(
            &self,
        ) -> querymt_agent_kernel::agent::session_control::SessionControlState {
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

        /// The provider the session's next prompt would run on.
        pub(crate) async fn session_provider(
            &self,
        ) -> querymt_agent_kernel::session::error::SessionResult<Arc<dyn querymt::LLMProvider>>
        {
            let provider = &self.config.provider;
            provider
                .with_session(&self.session_id)
                .await?
                .provider()
                .await
        }

        /// What the factory receives when the session's provider is built.
        pub(crate) async fn received(&self) -> Value {
            let _ = self.session_provider().await;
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
            AgentError::ModelSelectionRejected { data, .. } => data,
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

    /// An extension that only carries the id `members`, which makes a runtime register the
    /// installers of its extensions on the member-installer port (as a root with a roster does).
    struct MembersMarker;

    #[async_trait::async_trait]
    impl querymt_agent_kernel::extension::Extension for MembersMarker {
        fn id(&self) -> querymt_agent_kernel::extension::ExtensionId {
            querymt_agent_kernel::extension::ExtensionId::new("members")
        }
        fn install(
            self: Arc<Self>,
            _: &mut querymt_agent_kernel::extension::AgentRuntimeBuilder,
        ) -> Result<(), querymt_agent_kernel::extension::InstallError> {
            Ok(())
        }
    }

    /// Covers agent-extensions / Delegate whose model is a recipe: the member derived from a
    /// runtime shares its recipe service, so a delegate whose model is a recipe runs the same
    /// model files with the same options as the parent's session on that recipe.
    #[tokio::test]
    async fn delegate_whose_model_is_a_recipe() {
        use querymt_agent_config::config::MemberBuildSpec;
        use querymt_agent_kernel::agent::derive_member::{MemberBase, derive_member};
        use querymt_agent_kernel::extension::{ModelSelectionRequest, SelectionAnswer};

        let f = Fx::new().await;
        ready(
            &f,
            "r",
            "[config]\nn_ctx = 131072\nkv_cache_type_k = \"q8_0\"\n",
        );
        let mut extensions = crate::extensions();
        extensions.push(Box::new(|_| Arc::new(MembersMarker)));
        let parent = querymt_agent_kernel::agent::AgentRuntime::from_config_with(
            f.config.clone(),
            extensions,
        );
        let storage = Arc::new(
            querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect(
                ":memory:".into(),
            )
            .await
            .unwrap(),
        );
        let base = MemberBase {
            plugin_registry: f.config.provider.plugin_registry(),
            storage,
            event_fanout: Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
            snapshot_policy: querymt_agent_core::config::execution::SnapshotPolicy::None,
        };
        let mut spec = MemberBuildSpec::new("coder".try_into().unwrap());
        spec.llm_config = Some(LLMParams::new().provider("llama_cpp").model("recipe:r"));
        let member = derive_member(&spec, &base, parent.ports().member_installers()).unwrap();

        // One recipe service: the member lists, resolves and trusts what its parent does.
        let parent_service = crate::ext_recipes::recipe_service_of(&parent.config.provider)
            .expect("the parent has the service");
        let member_service = crate::ext_recipes::recipe_service_of(&member.config.provider)
            .expect("the member has the service");
        assert!(Arc::ptr_eq(&parent_service, &member_service));
        assert!(Arc::ptr_eq(&parent_service, &f.fixture.service));

        // Selecting the delegate's model on its own runtime binds what the parent binds.
        let answer = |runtime: &querymt_agent_kernel::agent::AgentRuntime| {
            let port = runtime.ports().model_selection().cloned().expect("a port");
            let request = ModelSelectionRequest::new(
                "llama_cpp",
                "recipe:r",
                None,
                true,
                runtime.config.provider.plugin_registry(),
            );
            async move { port.select(&request).await }
        };
        let (SelectionAnswer::Bind(parent_binding), SelectionAnswer::Bind(member_binding)) =
            (answer(&parent).await, answer(&member).await)
        else {
            panic!("both runtimes bind the recipe");
        };
        assert_eq!(member_binding.model_id, "llama_cpp/recipe:r");
        assert_eq!(member_binding.model_id, parent_binding.model_id);
        assert_eq!(member_binding.params, parent_binding.params);
        let custom = member_binding.params.custom.expect("the recipe's options");
        assert_eq!(custom["n_ctx"], json!(131072));
        assert_eq!(custom["kv_cache_type_k"], json!("q8_0"));
        assert_eq!(
            member_binding.params.model.as_deref(),
            Some(format!("hf:{REPO}:m.gguf").as_str())
        );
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
        let pruned = querymt_agent_kernel::session::provider_config::runtime_config_for_tests(
            &binding,
            f.config.provider.initial_config(),
            &format!("hf:{REPO}:m.gguf"),
            Some(&params),
            &f.session_id,
        )
        .await
        .unwrap();
        // What the factory is given: the static `n_threads`, and the recipe's `n_ctx` over the
        // static one.
        let merged: Value = serde_json::from_str(&pruned).unwrap();
        assert_eq!(merged["n_threads"], json!(8));
        assert_eq!(merged["n_ctx"], json!(131072));
    }

    #[tokio::test]
    async fn local_variant_uses_cached_weights() {
        const KEYS: &[&str] = &["revision", "hf_revision", "hf_file", "hf_cache_dir"];
        let db = tempfile::tempdir().unwrap();
        for (id, file) in [("snapshot", None), ("gguf", Some("small.gguf"))] {
            let path = db.path().join(format!("{id}.db"));
            let profile = LLMParams::new()
                .provider("local")
                .model("hf:o/old")
                .system("Be brief.");
            let f = Fx::with_storage(profile.clone(), path.clone()).await;
            let plugin = Arc::new(Typed::new(
                "vllm_cpp",
                r#"{"properties":{"model":{},"temperature":{},"max_model_len":{},"revision":{},"hf_revision":{},"hf_file":{},"hf_cache_dir":{},"system":{},"device":{}}}"#,
            ));
            f.config
                .provider
                .plugin_registry()
                .register_static_as("local", plugin.clone());
            let snapshot = save_vllm(&f.fixture, id, file);
            let model = if let Some(file) = file {
                // The cache normally links the named GGUF to a blob with no extension.
                let blob = snapshot.join("blob");
                std::fs::write(&blob, b"GGUF fixture").unwrap();
                let weights = snapshot.join(file);
                #[cfg(unix)]
                std::os::unix::fs::symlink(&blob, &weights).unwrap();
                #[cfg(not(unix))]
                std::fs::copy(&blob, &weights).unwrap();
                weights
            } else {
                for name in ["config.json", "tokenizer.json", "model.safetensors"] {
                    std::fs::write(snapshot.join(name), "fixture").unwrap();
                }
                snapshot
            };
            let model_id = format!("local/recipe:{id}@fast");
            f.select(&model_id, None).await.unwrap();
            let stored = f.bound().await.effective_model;
            assert_eq!(f.reported(&stored), Some(model_id.as_str()));
            let config_id = stored.llm_config_id;
            let session_id = f.session_id.clone();
            let service = f.fixture.service.clone();
            // Keep the cache alive, not the database or the session runtime.
            let fixture = f.fixture.cache.path().to_owned();
            assert!(model.starts_with(&fixture));
            let cache_guard = f.fixture;
            f.actor.stop_gracefully().await.unwrap();
            f.actor.wait_for_shutdown().await;
            drop(f.actor);
            drop(f.runtime);
            drop(f.config);

            let storage = Arc::new(querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect_without_maintenance_task(path).await.unwrap());
            let registry = PluginRegistry::empty();
            registry.register_static_as("local", plugin.clone());
            let config =
                AgentConfigBuilder::new(Arc::new(registry), storage.clone(), profile).build();
            crate::ext_recipes::RecipeState::of(&config.provider)
                .set(service, &config.provider.plugin_registry());
            let row = config
                .provider
                .history_store()
                .get_llm_config(config_id)
                .await
                .unwrap()
                .unwrap();
            let raw = row.params.expect("persisted recipe parameters");
            let restored: LLMParams = serde_json::from_value(raw.clone()).unwrap();
            let custom = restored.custom.expect("flattened options");
            for key in KEYS {
                assert_eq!(raw.get(key), Some(&Value::Null));
                assert_eq!(custom.get(*key), Some(&Value::Null));
            }
            assert_eq!(row.model, model.to_string_lossy());
            let binding = ProviderBinding {
                logical_name: "local".into(),
                factory: plugin.clone(),
                implementation_id: None,
                static_config: json!({"revision":"bad/revision","hf_revision":"bad/hf-revision","hf_file":"bad.gguf","hf_cache_dir":"bad-cache","device":"cpu"}),
            };
            let merged = querymt_agent_kernel::session::provider_config::runtime_config_for_tests(
                &binding,
                config.provider.initial_config(),
                &row.model,
                Some(&raw),
                &session_id,
            )
            .await
            .unwrap();
            let _ = binding.factory.from_config(&merged);
            let received = plugin.captured.lock().unwrap();
            let received = received.last().unwrap();
            assert_eq!(received["model"], json!(model));
            assert_eq!(received["temperature"].as_f64().unwrap() as f32, 0.2);
            assert_eq!(received["max_model_len"], 4096);
            assert_eq!(received["device"], "cpu");
            assert_eq!(received["system"], json!(["Be brief."]));
            for key in KEYS {
                assert_eq!(received.get(key), Some(&Value::Null));
            }
            drop(cache_guard);
        }
    }

    #[tokio::test]
    async fn missing_snapshot_cannot_replace_a_session_model() {
        let f = Fx::new().await;
        let plugin = Arc::new(Typed::new("vllm_cpp", OPEN_SCHEMA));
        f.config
            .provider
            .plugin_registry()
            .register_static_as("local", plugin.clone());
        let snapshot = save_vllm(&f.fixture, "v", None);
        for (file, bytes) in [
            ("config.json", "{}"),
            ("tokenizer.json", "{}"),
            (
                "model.safetensors.index.json",
                r#"{"weight_map":{"a":"part.safetensors"}}"#,
            ),
        ] {
            std::fs::write(snapshot.join(file), bytes).unwrap();
        }
        let before = f.bound().await.effective_model;
        let error = rejection(f.select("local/recipe:v@fast", None).await.unwrap_err());
        assert_eq!(error["error"], "recipe_not_downloaded");
        assert_eq!(f.bound().await.effective_model, before);
        assert!(plugin.captured.lock().unwrap().is_empty());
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
            .ask(querymt_agent_kernel::agent::messages::SetReasoningEffort {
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
    async fn recipe_the_build_does_not_support_is_refused() {
        let f = Fx::new().await;
        f.config
            .provider
            .plugin_registry()
            .register_static_as("fubar", Arc::new(Typed::new(BUILD, CLOSED_SCHEMA)));
        save_typed(
            &f.fixture,
            "qwen4-dspark",
            BUILD,
            None,
            "[config]\ndspark_window = 4\n",
        );
        cache_file(&f.fixture, "m.gguf");
        let before = f.bound().await.effective_model;
        let data = rejection(
            f.select("fubar/recipe:qwen4-dspark", None)
                .await
                .unwrap_err(),
        );
        assert_eq!(data["error"], "recipe_not_supported");
        assert_eq!(data["option"], "dspark_window");
        assert_eq!(f.bound().await.effective_model, before);
    }

    const PINNED_REVISION: &str = "29b3d2c34632b7d5f2df1a915c00cba1657d00b2";

    /// A llama_cpp build without the option `revision` (1.2.0, which denies unknown options)
    /// runs a pinned recipe at the repository default: selection succeeds, the session's
    /// options have no `revision`, and its files count where that build fetches them.
    #[tokio::test]
    async fn pinned_recipe_on_a_build_without_revision_runs_unpinned() {
        let f = Fx::new().await;
        f.config
            .provider
            .plugin_registry()
            .register_static_as("old", Arc::new(Typed::new("llama_cpp", CLOSED_SCHEMA)));
        save_typed(
            &f.fixture,
            "pinned",
            "llama_cpp",
            None,
            &format!("revision = \"{PINNED_REVISION}\"\n[config]\nn_ctx = 4096\n"),
        );
        // Downloaded by that build: into the snapshot of the default branch, not the pin.
        cache_file(&f.fixture, "m.gguf");
        f.select("old/recipe:pinned", None).await.unwrap();
        let custom = f.stored().await.custom.unwrap();
        assert_eq!(custom["n_ctx"], json!(4096));
        assert!(!custom.contains_key("revision"), "{custom:?}");
    }

    /// A build whose schema has `revision` gets it, and its files count only at the pin.
    #[tokio::test]
    async fn pinned_recipe_on_a_build_with_revision_is_pinned() {
        let f = Fx::new().await;
        f.config.provider.plugin_registry().register_static_as(
            "new",
            Arc::new(Typed::new(
                "llama_cpp",
                r#"{"properties":{"model":{},"n_ctx":{},"revision":{"type":"string"}},"additionalProperties":false}"#,
            )),
        );
        save_typed(
            &f.fixture,
            "pinned",
            "llama_cpp",
            None,
            &format!("revision = \"{PINNED_REVISION}\"\nsize_bytes = 4\n[config]\nn_ctx = 4096\n"),
        );
        cache_file(&f.fixture, "m.gguf");
        let data = rejection(f.select("new/recipe:pinned", None).await.unwrap_err());
        assert_eq!(data["error"], "recipe_not_downloaded");
        assert_eq!(
            data["missing_bytes"], 4,
            "the file of another snapshot does not count"
        );

        let snapshot = f
            .fixture
            .cache
            .path()
            .join(format!("models--{}", REPO.replace('/', "--")))
            .join("snapshots")
            .join(PINNED_REVISION);
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::write(snapshot.join("m.gguf"), b"gguf").unwrap();
        f.select("new/recipe:pinned", None).await.unwrap();
        assert_eq!(
            f.stored().await.custom.unwrap()["revision"],
            json!(PINNED_REVISION)
        );
    }

    #[tokio::test]
    async fn untrusted_pin_is_refused() {
        let f = Fx::new().await;
        let loader = FakeLoader::new(BUILD);
        f.fixture.service.set_pin_loader(loader.clone());
        save_typed(&f.fixture, "r", BUILD, Some(""), "");
        cache_file(&f.fixture, "m.gguf");
        let before = f.bound().await.effective_model;
        let data = rejection(
            f.select(&format!("{PINNED_PROVIDER}/recipe:r"), None)
                .await
                .unwrap_err(),
        );
        assert_eq!(data["error"], "provider_not_trusted");
        assert_eq!(data["artifact"], ARTIFACT);
        assert_eq!(loader.loads(), 0, "nothing is fetched or loaded");
        assert_eq!(f.bound().await.effective_model, before);
    }

    #[tokio::test]
    async fn provider_of_another_type_is_refused() {
        let f = Fx::new().await;
        f.config
            .provider
            .plugin_registry()
            .register_static_as("mrs", Arc::new(Typed::new("mistralrs", OPEN_SCHEMA)));
        ready(&f, "qwen4-q4", "");
        let before = f.bound().await.effective_model;
        let AgentError::ModelSelectionRejected { message, data } =
            f.select("mrs/recipe:qwen4-q4", None).await.unwrap_err()
        else {
            panic!("expected a recipe rejection")
        };
        assert!(message.contains("llama_cpp") && message.contains("mistralrs"));
        assert_eq!(data["error"], "recipe_provider_mismatch");
        assert_eq!(f.bound().await.effective_model, before);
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

    /// A route to a peer that answers the check of a recipe as told, and records what it was
    /// asked.
    struct StubPeerRoute {
        answer: Result<(), AgentError>,
        asked: Mutex<Vec<(String, String, String)>>,
    }

    #[async_trait::async_trait]
    impl querymt_agent_kernel::extension::ProviderRoute for StubPeerRoute {
        fn is_local_node(&self, node: Option<&str>) -> bool {
            node == Some("local")
        }
        fn has_mesh(&self) -> bool {
            true
        }
        async fn build_on_node(
            &self,
            _: &querymt_agent_kernel::session::provider::ProviderRequest<'_>,
        ) -> Option<
            querymt_agent_kernel::session::error::SessionResult<
                querymt_agent_kernel::session::provider::ProviderSnapshot,
            >,
        > {
            None
        }
        async fn fallback(
            &self,
            _: &querymt_agent_kernel::session::provider::ProviderRequest<'_>,
            _: &LLMError,
        ) -> Option<
            querymt_agent_kernel::session::error::SessionResult<
                querymt_agent_kernel::session::provider::ProviderSnapshot,
            >,
        > {
            None
        }
        async fn stored_principal(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Arc<dyn querymt_agent_kernel::extension::TurnPrincipal>, AgentError> {
            Err(AgentError::Internal("not used".into()))
        }
        async fn check_peer_recipe(
            &self,
            node: &str,
            provider: &str,
            model: &str,
        ) -> Result<(), AgentError> {
            self.asked
                .lock()
                .unwrap()
                .push((node.into(), provider.into(), model.into()));
            self.answer.clone()
        }
    }

    fn peer_route(f: &Fx, answer: Result<(), AgentError>) -> Arc<StubPeerRoute> {
        let route = Arc::new(StubPeerRoute {
            answer,
            asked: Mutex::default(),
        });
        f.config.provider.set_provider_route(route.clone());
        route
    }

    #[tokio::test]
    async fn recipe_on_another_node_that_offers_it() {
        let f = Fx::new().await;
        // The recipe is not on this node: the peer decides.
        let route = peer_route(&f, Ok(()));
        f.select("llama_cpp/recipe:r@fast", Some("some-peer"))
            .await
            .unwrap();
        let binding = f.bound().await.effective_model;
        assert_eq!(binding.provider, "llama_cpp");
        assert_eq!(binding.model, "recipe:r@fast");
        assert_eq!(binding.provider_node_id.as_deref(), Some("some-peer"));
        assert_eq!(
            *route.asked.lock().unwrap(),
            [(
                "some-peer".into(),
                "llama_cpp".into(),
                "recipe:r@fast".into()
            )]
        );
        // The session reports the recipe as its model, as a local one does.
        assert_eq!(f.reported(&binding), Some("llama_cpp/recipe:r@fast"));
    }

    #[tokio::test]
    async fn recipe_on_another_node_that_is_not_ready_there() {
        let f = Fx::new().await;
        let before = f.bound().await.effective_model;
        peer_route(
            &f,
            Err(AgentError::ModelSelectionRejected {
                message: "not downloaded on workstation".into(),
                data: json!({"error": "recipe_not_downloaded", "recipe": "r", "node": "some-peer"}),
            }),
        );
        let data = rejection(
            f.select("llama_cpp/recipe:r", Some("some-peer"))
                .await
                .unwrap_err(),
        );
        assert_eq!(data["error"], "recipe_not_downloaded");
        assert_eq!(data["node"], "some-peer");
        assert_eq!(
            f.bound().await.effective_model,
            before,
            "the model is unchanged"
        );
        assert!(f.fixture.service.active_download().is_none());
    }

    #[tokio::test]
    async fn recipe_on_another_node_without_a_route_to_peers() {
        // A node that is not in a mesh has no route: the node is not reachable, not "local only".
        let f = Fx::new().await;
        let error = f
            .select("llama_cpp/recipe:r", Some("some-peer"))
            .await
            .unwrap_err();
        assert!(
            matches!(error, AgentError::UnknownProvider { .. }),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn model_option_after_picking_a_recipe() {
        let f = Fx::new().await;
        ready(&f, "qwen38-27b-iq4xs", "");
        f.select("llama_cpp/recipe:qwen38-27b-iq4xs", None)
            .await
            .unwrap();
        let binding = f.bound().await.effective_model;
        let option = querymt_agent_kernel::agent::session_registry::model_config_option_for_tests(
            &binding.provider,
            &binding.model,
            None,
            f.reported(&binding),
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
            model_id: f.reported(&stored).map(str::to_string),
        };
        let mut projection =
            querymt_agent_kernel::session::config_projection::SessionConfigProjection::default();
        projection.observe(&event);
        let again: querymt_agent_core::events::AgentEventKind =
            serde_json::from_value(serde_json::to_value(&event).unwrap()).unwrap();
        let querymt_agent_core::events::AgentEventKind::ProviderChanged { model_id, .. } = again
        else {
            panic!("not a provider change");
        };
        assert_eq!(model_id.as_deref(), Some("llama_cpp/recipe:r"));
        let option = querymt_agent_kernel::agent::session_registry::model_config_option_for_tests(
            &stored.provider,
            &stored.model,
            None,
            f.reported(&stored),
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
        let profile = querymt_agent_kernel::middleware::ModelProfile {
            capabilities: querymt::chat::ChatCapabilities::NONE
                .with_context_window(std::num::NonZeroU64::new(131_072).unwrap()),
            ..Default::default()
        };
        querymt_agent_kernel::agent::session_actor::announce_reported_window_for_tests(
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
        let mut projection =
            querymt_agent_kernel::session::config_projection::SessionConfigProjection::default();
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
        let options = serde_json::to_value(projection.options()).unwrap();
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
                .provider("llama_cpp")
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

/// The two selector assertions of the kernel's
/// `model_id_with_build_type_round_trips` (`agent/session_actor.rs`), which moved with
/// `parse_model_selector` (deviations.md DEV-131 point 6). The model ids are what
/// `parse_transport_model_id` gives for `fubar/recipe:x@v` and
/// `llama_cpp+probe-3f2a9c1e77b0/recipe:x`.
#[cfg(test)]
mod selector_tests {
    #[test]
    fn model_id_with_build_type_selects_the_recipe() {
        let model = String::from("recipe:x@v");
        assert_eq!(
            querymt_recipes::document::parse_model_selector(&model),
            Some(("x", Some("v")))
        );

        let model = String::from("recipe:x");
        assert_eq!(
            querymt_recipes::document::parse_model_selector(&model),
            Some(("x", None))
        );
    }
}
