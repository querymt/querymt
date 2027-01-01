//! The recipes extension: `querymt/recipes/*` (preview, add, get, remove,
//! download and cancel a download) and the state of the running download.
//!
//! The recipe service is this extension's state ([`RecipeState`], kept with the agent's
//! provider); the kernel's provider asks the extension's `ModelSelection` port which
//! pinned artifact a host-added provider name stands for. Every method has typed `Params`; malformed parameters answer invalid-params
//! with `{"error": …}`, the router's default, as the handlers did.

use std::sync::Arc;

use querymt_recipes::document::{HfFile, Recipe, RecipeError};
use querymt_recipes::reference::{Reference, encode_link, resolve_remote};
use querymt_recipes::store::{Source, StoreError};
use serde_json::{Value, json};

use crate::recipe_downloads::DownloadContext;
use crate::recipes::{RecipeService, SelectError, TrustOutcome, confirmation_data};
use crate::{always, reply_value};
use querymt_agent_kernel::acp::protocol::Error;
use querymt_agent_kernel::agent::AgentRuntime;
use querymt_agent_kernel::error::AgentError;
use querymt_agent_kernel::extension::{
    AgentRuntimeBuilder, CallCx, Extension, ExtensionId, InstallError, Method, ModelBinding,
    ModelSelection, ModelSelectionRequest, ResolvedPeerRecipe, SelectionAnswer, SelectionRejection,
};

#[derive(serde::Deserialize)]
pub(crate) struct ReferenceParams {
    reference: String,
}

#[derive(serde::Deserialize)]
pub(crate) struct AddParams {
    reference: String,
    digest: String,
    #[serde(default)]
    replace: bool,
}

#[derive(serde::Deserialize)]
pub(crate) struct TrustParams {
    artifact: String,
    #[serde(default)]
    confirm: bool,
}

#[derive(serde::Deserialize)]
pub(crate) struct IdParams {
    id: String,
}

fn rejected(message: impl Into<String>, data: Value) -> Error {
    Error::from(AgentError::ModelSelectionRejected {
        message: message.into(),
        data,
    })
}

/// An invalid or unreadable recipe: the error names the key at fault.
fn invalid(error: &RecipeError) -> Error {
    rejected(
        error.to_string(),
        json!({"error": "recipe_invalid", "key": error.key}),
    )
}

fn hf(file: &HfFile) -> String {
    file.canonical()
}

/// The fields of a recipe a client shows: `sets` are the option names and values of `[config]`
/// and, per variant, of the variant.
fn recipe_json(recipe: &Recipe) -> Value {
    let model = &recipe.model;
    json!({
        "id": recipe.id,
        "title": recipe.title,
        "source": recipe.source,
        "author": recipe.author,
        "license": recipe.license,
        "status": recipe.status.as_str(),
        "caveats": recipe.caveats,
        "provider": {
            "factory": recipe.provider.factory,
            "pin": recipe.provider.pin.as_ref().map(|pin| json!({
                "artifact": pin.artifact,
                "kind": pin.kind,
                "features": pin.features,
                "signer": pin.signer,
            })),
        },
        "model": {
            "provider": recipe.provider.factory,
            "ref": model.model.canonical(),
            "repo": model.model.repo(),
            "file": model.model.display_name(),
            "mmproj": model.mmproj.as_ref().map(hf),
            "shards": model.shards.iter().map(hf).collect::<Vec<_>>(),
            "draft": model.draft.as_ref().map(hf),
            "revision": if model.model.file().is_none() { Some(model.revision.as_deref().unwrap_or("main")) } else { model.revision.as_deref() },
            "size_bytes": model.size_bytes,
        },
        "sets": recipe.config,
        "variants": recipe.variants.iter().map(|v| json!({
            "id": v.id,
            "name": v.name,
            "sets": v.config,
        })).collect::<Vec<_>>(),
        "requires": recipe.requires.map(|r| json!({
            "vram_gb": r.vram_gb,
            "gpus": r.gpus,
            "ram_gb": r.ram_gb,
        })),
        "measured": recipe.measured.iter().map(|m| json!({
            "hardware": m.hardware,
            "date": m.date,
            "vram_mib": m.vram_mib,
            "tokens_per_second": m.tokens_per_second,
            "note": m.note,
        })).collect::<Vec<_>>(),
    })
}

/// The state of the recipes extension: the agent's recipe service. Kept with the agent's
/// provider (`SessionProvider::extension_state`), which is built before the runtime and is
/// what the model listing reads, so the listing and the extension see one service.
#[derive(Default)]
pub(crate) struct RecipeState {
    service: arc_swap::ArcSwapOption<RecipeService>,
    /// What sends `querymt/recipes/downloadProgress`: given by the install, which registered
    /// the notification.
    progress: arc_swap::ArcSwapOption<querymt_agent_kernel::extension::Notifier<DownloadProgress>>,
}

impl RecipeState {
    pub(crate) fn of(
        provider: &querymt_agent_kernel::session::provider::SessionProvider,
    ) -> Arc<Self> {
        provider.extension_state(|| Arc::new(Self::default()))
    }

    /// What sends the download progress, once the extension is installed.
    pub(crate) fn progress(
        &self,
    ) -> Option<querymt_agent_kernel::extension::Notifier<DownloadProgress>> {
        self.progress
            .load_full()
            .map(|notifier| (*notifier).clone())
    }

    /// The recipe service, when the agent has one.
    pub(crate) fn service(&self) -> Option<Arc<RecipeService>> {
        self.service.load_full()
    }

    /// Gives the agent its recipe service (replacing an earlier one). Trusted pinned builds are
    /// providers from the start (design D15): they are registered in `registry` here.
    pub(crate) fn set(
        &self,
        service: Arc<RecipeService>,
        registry: &querymt::plugin::host::PluginRegistry,
    ) {
        service.register_pins(registry);
        self.service.store(Some(service));
    }
}

/// The recipe service of the agent whose provider this is, when it has one.
pub(crate) fn recipe_service_of(
    provider: &querymt_agent_kernel::session::provider::SessionProvider,
) -> Option<Arc<RecipeService>> {
    RecipeState::of(provider).service()
}

/// What recipe `model` (`recipe:<id>[@<variant>]`) comes to on `provider` for a request from a
/// mesh peer, or `None` when `model` is not a recipe.
///
/// It is the check a local selection makes (the recipe is known, its variant is known, its
/// files are ready, the provider runs and supports it, a pinned build is trusted), with these
/// differences: it only reads, so nothing is downloaded, saved or trusted, a provider that is
/// not loaded here is refused rather than fetched or loaded, and the options name the files by
/// their paths in the cache.
pub(crate) fn resolve_peer_recipe(
    config: &querymt_agent_kernel::agent::agent_config::KernelContext,
    provider: &str,
    model: &str,
) -> Option<ResolvedPeerRecipe> {
    let (id, variant) = querymt_recipes::document::parse_model_selector(model)?;
    let unknown = || {
        Some(ResolvedPeerRecipe {
            model: None,
            params: Err(SelectError::Unknown(id.to_string()).into_agent_error()),
        })
    };
    let Some(recipes) = recipe_service_of(&config.provider) else {
        return unknown();
    };
    let snapshot = recipes.snapshot();
    // Before the provider is looked up: without a model to check the peer's grant against, the
    // peer must not learn the state of the provider or its pinned build.
    let Ok(found) = snapshot.set.find(id) else {
        return unknown();
    };
    if found.recipe.provider.base() == querymt_recipes::document::VLLM_PROVIDER {
        return unknown();
    }
    let params = recipes
        .provider_for_peer(&config.provider.plugin_registry(), provider, id)
        .and_then(|fact| recipes.resolve_for_peer(&snapshot, &fact, id, variant))
        .map(|resolved| resolved.params(provider))
        .map_err(SelectError::into_agent_error);
    Some(ResolvedPeerRecipe {
        model: Some(found.recipe.model.model.canonical()),
        params,
    })
}

/// The recipes extension. Owns the running recipe download, if any (one per
/// agent).
pub(crate) struct Recipes {
    downloads: Arc<crate::recipe_downloads::RecipeDownloads>,
    /// The extension's state, kept with the agent's provider.
    state: Arc<RecipeState>,
    /// The provider whose model-selection slot this extension fills at install. Weak: the
    /// slot holds this extension, so a strong reference would keep both alive after the
    /// runtime is dropped (with the provider's cached model).
    provider: std::sync::Weak<querymt_agent_kernel::session::provider::SessionProvider>,
    /// Whether the extension registers the installer that gives the members of
    /// its runtime the providers package (a member derives none).
    gives_members: bool,
}

impl Recipes {
    pub(crate) const ID: ExtensionId = ExtensionId::new("recipes");

    /// The extension of the agent whose provider this is. The agent's recipe service is read
    /// from the environment (saved recipes from `<config dir>/recipes`, the built-in catalog
    /// and the user's catalogs) unless the provider has one already; without a locatable
    /// config directory the agent has none.
    pub(crate) fn new(
        provider: &Arc<querymt_agent_kernel::session::provider::SessionProvider>,
    ) -> Self {
        let state = RecipeState::of(provider);
        if state.service().is_none()
            && let Some(service) = RecipeService::from_environment()
        {
            state.service.store(Some(Arc::new(service)));
        }
        Self {
            downloads: Arc::default(),
            state,
            provider: Arc::downgrade(provider),
            gives_members: false,
        }
    }

    /// The extension of a runtime that derives members: it registers the installer that
    /// gives a member the runtime's recipe service and the providers extensions.
    pub(crate) fn giving_members(mut self) -> Self {
        self.gives_members = true;
        self
    }

    fn service(&self) -> Option<Arc<RecipeService>> {
        self.state.service()
    }

    /// Binds a recipe that another node holds: the node decides (its catalog is asked afresh)
    /// and the session is set to `<provider>/recipe:<id>[@<variant>]` on that node, which
    /// resolves the recipe on every request. Nothing is downloaded or changed there, and no
    /// recipe is read on this node. Refuses, leaving the model unchanged, with the node named.
    /// A recipe that the asking node has checked is not checked again: this node may not be
    /// allowed to see it, and the turns run under the asking node's access.
    async fn bind_peer_recipe(&self, request: &ModelSelectionRequest) -> SelectionAnswer {
        let route = self
            .provider
            .upgrade()
            .and_then(|provider| provider.provider_route());
        let node = request.provider_node_id.as_deref().unwrap_or_default();
        let Some(route) = route else {
            return SelectionAnswer::Reject(SelectionRejection::new(AgentError::UnknownProvider {
                name: request.provider.clone(),
            }));
        };
        if !request.peer_recipe_checked
            && let Err(error) = route
                .check_peer_recipe(node, &request.provider, &request.model)
                .await
        {
            return SelectionAnswer::Reject(SelectionRejection::new(error));
        }
        SelectionAnswer::Bind(ModelBinding::new(
            format!("{}/{}", request.provider, request.model),
            querymt::LLMParams::new()
                .provider(&request.provider)
                .model(&request.model),
        ))
    }

    /// Binds recipe `id` (and `variant`) on `request.provider`: the session runs the recipe's
    /// model files with its effective options and reports the recipe as its model. Refuses,
    /// leaving the model unchanged, when the recipe is unknown or not downloaded; a recipe on
    /// another node is the node's to decide ([`Self::bind_peer_recipe`]).
    async fn bind_recipe(
        &self,
        request: &ModelSelectionRequest,
        id: &str,
        variant: Option<&str>,
    ) -> SelectionAnswer {
        let reject = |error: SelectError| {
            SelectionAnswer::Reject(SelectionRejection::new(error.into_agent_error()))
        };
        if !request.is_local_node {
            return self.bind_peer_recipe(request).await;
        }
        let Some(recipes) = self.service() else {
            return reject(SelectError::Unknown(id.to_string()));
        };
        // The provider named in the id runs the recipe, supports it and, for a pinned build, is
        // trusted; a pinned build is fetched and loaded here (never an untrusted one).
        let fact = match recipes
            .provider_for_selection(&request.plugin_registry, &request.provider, id)
            .await
        {
            Ok(fact) => fact,
            Err(error) => return reject(error),
        };
        match recipes.resolve(&fact, id, variant) {
            Ok(resolved) => SelectionAnswer::Bind(ModelBinding::new(
                resolved.model_id.clone(),
                resolved.params(&request.provider),
            )),
            Err(error) => reject(error),
        }
    }
}

#[async_trait::async_trait]
impl ModelSelection for Recipes {
    async fn select(&self, request: &ModelSelectionRequest) -> SelectionAnswer {
        // A recipe is resolved on every selection, whatever the current binding is.
        if let Some((id, variant)) = querymt_recipes::document::parse_model_selector(&request.model)
        {
            return self.bind_recipe(request, id, variant).await;
        }
        // A cached file that a ready recipe covers runs with that recipe, unless it is the
        // session's current model or the agent's own configured one.
        if !request.is_current_or_profile_model
            && request.is_local_node
            && let Some(recipes) = self.service()
            && let Some((repo, path)) = crate::recipes::split_hf_model(&request.model)
            && let Some(factory) = request.plugin_registry.get(&request.provider).await
            && let fact = crate::recipes::ProviderFact::from_factory(
                &request.provider,
                factory.as_ref(),
                false,
            )
            && let Some(recipe_model_id) = recipes.default_recipe_for(&fact, repo, path)
            && let Some((_, selector)) = recipe_model_id.split_once('/')
            && let Some((id, variant)) = querymt_recipes::document::parse_model_selector(selector)
        {
            return self.bind_recipe(request, id, variant).await;
        }
        SelectionAnswer::NotMine
    }

    fn owns(&self, model: &str) -> bool {
        model.starts_with(querymt_recipes::document::MODEL_PREFIX)
    }

    fn pinned_artifact_of(&self, provider: &str) -> Option<String> {
        self.service()?.artifact_of_provider(provider)
    }
}

/// `querymt/recipes/downloadProgress`: the state of the running download.
pub(crate) struct DownloadProgress;

impl querymt_agent_kernel::extension::Notification for DownloadProgress {
    const NAME: &'static str = crate::recipe_downloads::DOWNLOAD_PROGRESS_METHOD;
    type Payload = crate::recipe_downloads::RecipeDownloadProgress;
}

macro_rules! recipe_method {
    ($method:ident, $name:literal, $params:ty) => {
        pub(crate) struct $method;

        impl Method for $method {
            const NAME: &'static str = $name;
            type Params = $params;
            type Reply = Value;
        }
    };
}

recipe_method!(RecipesPreview, "querymt/recipes/preview", ReferenceParams);
recipe_method!(RecipesAdd, "querymt/recipes/add", AddParams);
recipe_method!(
    RecipesTrustProvider,
    "querymt/recipes/trustProvider",
    TrustParams
);
recipe_method!(RecipesGet, "querymt/recipes/get", IdParams);
recipe_method!(RecipesRemove, "querymt/recipes/remove", IdParams);
recipe_method!(RecipesDownload, "querymt/recipes/download", IdParams);
recipe_method!(
    RecipesCancelDownload,
    "querymt/recipes/cancelDownload",
    IdParams
);

/// The model inventory of the runtime: the models extension is installed with this one.
fn inventory_of(h: &AgentRuntime) -> crate::model_inventory::ModelInventory {
    crate::model_inventory::ModelInventory::of(h)
        .expect("the models extension is installed with the recipes extension")
}

fn recipe_service(h: &AgentRuntime) -> Result<Arc<RecipeService>, Error> {
    recipe_service_of(&h.config.provider).ok_or_else(|| {
        rejected(
            "recipes are not available on this agent",
            json!({"error": "recipes_unavailable"}),
        )
    })
}

fn download_context(h: &AgentRuntime, service: Arc<RecipeService>) -> DownloadContext {
    DownloadContext {
        service,
        plugins: h.config.provider.plugin_registry(),
        notifier: RecipeState::of(&h.config.provider)
            .progress()
            .expect("the recipes extension is installed before it serves a method"),
        inventory: inventory_of(h),
    }
}

/// The recipe a reference names, and where it comes from.
async fn resolve_recipe_reference(
    service: &RecipeService,
    reference: &str,
) -> Result<(Recipe, String), Error> {
    let reference = Reference::parse(reference).map_err(|e| invalid(&e))?;
    match resolve_remote(service.transport().as_ref(), &reference)
        .await
        .map_err(|e| invalid(&e))?
    {
        Some(fetched) => Ok((fetched.recipe, fetched.origin)),
        None => {
            let Reference::Id(id) = reference else {
                unreachable!("only an id is not remote")
            };
            let snapshot = service.snapshot();
            let found = snapshot.set.find(&id).map_err(|e| invalid(&e))?;
            let origin = match found.source {
                Source::Saved => "saved".to_string(),
                Source::Catalog(name) => format!("catalog:{name}"),
            };
            Ok((found.recipe.clone(), origin))
        }
    }
}

/// The providers `recipe` runs on, as `targets`, and the `problem` when there are none.
fn recipe_targets(
    h: &AgentRuntime,
    service: &RecipeService,
    recipe: &Recipe,
) -> (Value, Option<String>) {
    let registry = h.config.provider.plugin_registry();
    let providers = service.providers(&registry);
    let targets = service.targets_of(recipe, &providers);
    let list: Vec<Value> = targets
        .iter()
        .map(|target| {
            let support = querymt_recipes::provider::support(
                recipe,
                None,
                target.fact.schema.as_ref(),
                &target.fact.name,
            );
            let mut entry = json!({
                "provider": target.fact.name,
                "model_id": recipe.model_id(&target.fact.name, None),
                "support": support.as_str(),
            });
            let object = entry.as_object_mut().expect("an object");
            if let Some(reason) = support.reason() {
                object.insert("support_reason".into(), json!(reason));
            }
            if let Some(pin) = &target.pin {
                object.insert("pin".into(), json!(pin));
            }
            entry
        })
        .collect();
    let problem = targets.is_empty().then(|| {
        format!(
            "no provider of type `{}` is set up; add a provider whose plugin reports it",
            recipe.provider.factory
        )
    });
    (Value::Array(list), problem)
}

/// What a preview and a get return about `recipe`.
fn recipe_detail(
    h: &AgentRuntime,
    service: &RecipeService,
    recipe: &Recipe,
    origin: &str,
) -> Value {
    let fit = service.fit_of(recipe);
    let saved = service.store().get(&recipe.id);
    let (targets, problem) = recipe_targets(h, service, recipe);
    let mut out = json!({
        "recipe": recipe_json(recipe),
        "digest": recipe.digest,
        "origin": origin,
        "fit": fit.as_str(),
        "state": service.state_text(recipe),
        "saved": saved.as_ref().is_some_and(|s| s.digest == recipe.digest),
        "saved_conflict": saved.as_ref().is_some_and(|s| s.digest != recipe.digest),
        "targets": targets,
    });
    let object = out.as_object_mut().expect("an object");
    if let Some(reason) = fit.reason() {
        object.insert("fit_reason".into(), json!(reason));
    }
    if let Some(bytes) = service.missing_bytes(recipe) {
        object.insert("missing_bytes".into(), json!(bytes));
    }
    if let Some(problem) = problem {
        object.insert("problem".into(), json!(problem));
    }
    out
}

async fn serve_preview(
    ext: &Recipes,
    cx: CallCx<'_>,
    params: ReferenceParams,
) -> Result<Value, Error> {
    let _ = ext;
    let h = cx.runtime();
    let service = recipe_service(h)?;
    let (recipe, origin) = resolve_recipe_reference(&service, &params.reference).await?;
    reply_value(&recipe_detail(h, &service, &recipe, &origin))
}

async fn serve_add(ext: &Recipes, cx: CallCx<'_>, params: AddParams) -> Result<Value, Error> {
    let _ = ext;
    let h = cx.runtime();
    let service = recipe_service(h)?;
    let (recipe, _origin) = resolve_recipe_reference(&service, &params.reference).await?;
    if recipe.digest != params.digest {
        return Err(rejected(
            "the recipe changed since it was previewed; preview it again",
            json!({"error": "recipe_changed", "digest": recipe.digest}),
        ));
    }
    match service.store().save(&recipe, params.replace) {
        Ok(_) => {}
        Err(StoreError::Exists(id)) => {
            return Err(rejected(
                format!("a different recipe with the id `{id}` is already saved"),
                json!({"error": "recipe_exists", "recipe": id}),
            ));
        }
        Err(StoreError::Io(cause)) => {
            return Err(Error::from(AgentError::Provider(format!(
                "could not save the recipe: {cause}"
            ))));
        }
    }
    service.reload();
    inventory_of(h).invalidate_local().await;
    let (targets, problem) = recipe_targets(h, &service, &recipe);
    let mut out = json!({
        "id": recipe.id,
        "targets": targets,
        "state": service.state_text(&recipe),
    });
    if let Some(problem) = problem {
        out["problem"] = json!(problem);
    }
    reply_value(&out)
}

async fn serve_trust_provider(
    ext: &Recipes,
    cx: CallCx<'_>,
    params: TrustParams,
) -> Result<Value, Error> {
    let _ = ext;
    let h = cx.runtime();
    let service = recipe_service(h)?;
    let registry = h.config.provider.plugin_registry();
    match service
        .trust_pin(&registry, &params.artifact, params.confirm)
        .await
    {
        TrustOutcome::Trusted(trust) => {
            inventory_of(h).invalidate_local().await;
            reply_value(&json!({"artifact": params.artifact, "trust": trust.as_str()}))
        }
        TrustOutcome::NeedsConfirmation(confirmation) => Err(rejected(
            confirmation.describe(),
            confirmation_data(&confirmation),
        )),
        TrustOutcome::UnknownArtifact => Err(rejected(
            format!(
                "no saved or catalog recipe pins `{}`; add the recipe first",
                params.artifact
            ),
            json!({"error": "unknown_artifact", "artifact": params.artifact}),
        )),
        TrustOutcome::NotSaved(cause) => Err(Error::from(AgentError::Provider(format!(
            "could not record the trust: {cause}"
        )))),
    }
}

async fn serve_get(ext: &Recipes, cx: CallCx<'_>, params: IdParams) -> Result<Value, Error> {
    let _ = ext;
    let h = cx.runtime();
    let service = recipe_service(h)?;
    let (recipe, origin) = {
        let snapshot = service.snapshot();
        let found = snapshot
            .set
            .find(&params.id)
            .map_err(|_| Error::from(SelectError::Unknown(params.id.clone()).into_agent_error()))?;
        let origin = match found.source {
            Source::Saved => "saved".to_string(),
            Source::Catalog(name) => format!("catalog:{name}"),
        };
        (found.recipe.clone(), origin)
    };
    let mut out = recipe_detail(h, &service, &recipe, &origin);
    let object = out.as_object_mut().expect("an object");
    object.insert("toml".into(), json!(recipe.raw));
    object.insert("link".into(), json!(encode_link(&recipe.raw)));
    reply_value(&out)
}

async fn serve_remove(ext: &Recipes, cx: CallCx<'_>, params: IdParams) -> Result<Value, Error> {
    let _ = ext;
    let h = cx.runtime();
    let service = recipe_service(h)?;
    let removed = service.store().remove(&params.id).map_err(|e| {
        Error::from(AgentError::Provider(format!(
            "could not remove the recipe: {e}"
        )))
    })?;
    if !removed {
        return Err(rejected(
            format!(
                "`{}` is not a saved recipe; only saved recipes can be removed",
                params.id
            ),
            json!({"error": "recipe_not_saved", "recipe": params.id}),
        ));
    }
    service.reload();
    inventory_of(h).invalidate_local().await;
    reply_value(&json!({"id": params.id}))
}

async fn serve_download(ext: &Recipes, cx: CallCx<'_>, params: IdParams) -> Result<Value, Error> {
    let _ = ext;
    let h = cx.runtime();
    let service = recipe_service(h)?;
    let recipe = {
        let snapshot = service.snapshot();
        snapshot
            .set
            .find(&params.id)
            .map(|found| found.recipe.clone())
            .map_err(|_| Error::from(SelectError::Unknown(params.id.clone()).into_agent_error()))?
    };
    let state = ext
        .downloads
        .start(&download_context(h, service), &recipe)
        .map_err(Error::from)?;
    reply_value(&json!({"id": recipe.id, "state": state.as_str()}))
}

async fn serve_cancel_download(
    ext: &Recipes,
    cx: CallCx<'_>,
    params: IdParams,
) -> Result<Value, Error> {
    let _ = ext;
    let h = cx.runtime();
    let service = recipe_service(h)?;
    let cancelled = ext
        .downloads
        .cancel(&download_context(h, service), &params.id)
        .await;
    reply_value(&json!({"id": params.id, "cancelled": cancelled}))
}

impl Extension for Recipes {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        // The seven methods and the `querymt/recipes/downloadProgress`
        // notification are always available, as `get_capabilities` lists them.
        // The download sends its progress through the notifier the registration
        // returns, which is also what lists the notification.
        let progress = b.notification::<DownloadProgress>();
        self.state.progress.store(Some(Arc::new(progress)));
        b.ports().model_selection(self.clone())?;
        // The kernel's provider asks this port which pinned artifact a host-added provider
        // stands for. Trusted pinned builds are registered as providers here, at install:
        // before any session of this runtime resolves a provider (the runtime is installed
        // in `from_config_with`, before its first session).
        if let Some(provider) = self.provider.upgrade() {
            if let Some(service) = self.service() {
                service.register_pins(&provider.plugin_registry());
            }
            provider.set_model_selection(self.clone());
        }
        if self.gives_members {
            b.ports().member_installer(Arc::new(crate::ProvidersMember {
                parent: Arc::clone(&self.state),
            }));
        }
        b.method::<RecipesPreview, _, _>(&self, serve_preview)
            .when(always);
        b.method::<RecipesAdd, _, _>(&self, serve_add).when(always);
        b.method::<RecipesRemove, _, _>(&self, serve_remove)
            .when(always);
        b.method::<RecipesGet, _, _>(&self, serve_get).when(always);
        b.method::<RecipesTrustProvider, _, _>(&self, serve_trust_provider)
            .when(always);
        b.method::<RecipesDownload, _, _>(&self, serve_download)
            .when(always);
        b.method::<RecipesCancelDownload, _, _>(&self, serve_cancel_download)
            .when(always);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use querymt_recipes::reference::fake::FakeTransport;
    use tokio::sync::broadcast;

    use crate::recipes::RecipeService;
    use crate::recipes::select_tests::Recording;
    use crate::recipes::test_support::{self, REPO, document, llama};
    use querymt_agent_kernel::acp::protocol::{Error, ExtNotification, ExtRequest};
    use querymt_agent_kernel::send_agent::SendAgent;
    use querymt_agent_kernel::test_utils::TestAgent;

    const URL: &str = "https://example.com/qwen4.toml";

    #[test]
    fn snapshot_preview_identifies_the_repository() {
        let recipe = querymt_recipes::document::Recipe::parse("format = 1\nid = 'v'\ntitle = 'V'\n[provider]\nfactory = 'vllm_cpp'\n[model]\nref = 'hf:o/r'\nrevision = 'release/test'").unwrap();
        let preview = super::recipe_json(&recipe);
        assert_eq!(preview["provider"]["factory"], "vllm_cpp");
        assert_eq!(preview["model"]["ref"], "hf:o/r");
        assert_eq!(preview["model"]["repo"], "o/r");
        assert_eq!(preview["model"]["file"], "o/r");
        assert_eq!(preview["model"]["revision"], "release/test");
        assert!(preview["model"]["mmproj"].is_null());
    }

    struct Rig {
        agent: TestAgent,
        transport: Arc<FakeTransport>,
        service: Arc<RecipeService>,
        _dir: tempfile::TempDir,
        rx: broadcast::Receiver<ExtNotification>,
    }

    async fn rig(with_provider: bool) -> Rig {
        let agent = TestAgent::new().await.with_extensions(crate::extensions());
        agent.handle.start_extensions().await.unwrap();
        if with_provider {
            agent
                .config
                .provider
                .plugin_registry()
                .register_static(Arc::new(Recording {
                    captured: Default::default(),
                }));
        }
        let dir = tempfile::tempdir().unwrap();
        let transport = Arc::new(FakeTransport::default());
        let recipes = dir.path().join("recipes");
        let service = Arc::new(
            RecipeService::new(
                &recipes,
                dir.path().join("cache"),
                test_support::machine(),
                transport.clone(),
            )
            .with_catalogs(test_support::no_builtin_recipes(&recipes)),
        );
        super::RecipeState::of(&agent.config.provider)
            .set(service.clone(), &agent.config.provider.plugin_registry());
        let rx = agent.handle.subscribe_ext_notifications();
        Rig {
            agent,
            transport,
            service,
            _dir: dir,
            rx,
        }
    }

    impl Rig {
        async fn call(
            &self,
            method: &'static str,
            params: serde_json::Value,
        ) -> Result<serde_json::Value, Error> {
            let raw = serde_json::value::RawValue::from_string(params.to_string()).unwrap();
            self.agent
                .handle
                .ext_method(ExtRequest::new(method, Arc::from(raw)))
                .await
                .map(|r| serde_json::from_str(r.0.get()).unwrap())
        }

        fn serve(&self, id: &str, extra: &str) {
            self.transport
                .set(URL, Ok(document(id, "m.gguf", extra).into_bytes()));
        }

        async fn models_changed(&mut self) {
            let deadline = tokio::time::sleep(std::time::Duration::from_secs(5));
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    () = &mut deadline => panic!("no querymt/models/changed"),
                    n = self.rx.recv() => {
                        if n.unwrap().method.as_ref() == "querymt/models/changed" {
                            return;
                        }
                    }
                }
            }
        }
    }

    fn error_data(error: &Error) -> &serde_json::Value {
        error.data.as_ref().expect("error data")
    }

    #[tokio::test]
    async fn preview_of_a_recipe_url() {
        let rig = rig(true).await;
        rig.serve("qwen4", "[config]\nn_ctx = 131072\n");
        let result = rig
            .call(
                "querymt/recipes/preview",
                serde_json::json!({"reference": URL}),
            )
            .await
            .unwrap();
        assert_eq!(result["recipe"]["title"], "Title qwen4");
        assert_eq!(
            result["recipe"]["model"]["ref"],
            format!("hf:{REPO}:m.gguf")
        );
        assert_eq!(result["recipe"]["sets"]["n_ctx"], 131072);
        assert_eq!(result["origin"], "example.com");
        assert_eq!(result["saved"], false);
        assert_eq!(result["targets"][0]["provider"], "llama_cpp");
        assert_eq!(result["targets"][0]["model_id"], "llama_cpp/recipe:qwen4");
        assert!(result["digest"].as_str().is_some_and(|d| !d.is_empty()));
        assert!(!rig.service.dir().join("qwen4.toml").exists());
    }

    #[tokio::test]
    async fn preview_of_an_invalid_recipe() {
        let rig = rig(true).await;
        rig.serve("qwen4", "[config]\nsystem = \"be brief\"\n");
        let error = rig
            .call(
                "querymt/recipes/preview",
                serde_json::json!({"reference": URL}),
            )
            .await
            .unwrap_err();
        let data = error_data(&error);
        assert_eq!(data["key"], "config.system");
        assert!(data["message"].as_str().unwrap().contains("config.system"));
    }

    #[tokio::test]
    async fn preview_without_the_provider() {
        let rig = rig(false).await;
        rig.serve("qwen4", "");
        let result = rig
            .call(
                "querymt/recipes/preview",
                serde_json::json!({"reference": URL}),
            )
            .await
            .unwrap();
        assert_eq!(result["targets"], serde_json::json!([]));
        assert!(
            result["problem"]
                .as_str()
                .unwrap()
                .contains("no provider of type `llama_cpp` is set up")
        );
    }

    #[tokio::test]
    async fn add_after_preview() {
        let mut rig = rig(true).await;
        rig.serve("qwen4", "");
        let preview = rig
            .call(
                "querymt/recipes/preview",
                serde_json::json!({"reference": URL}),
            )
            .await
            .unwrap();
        let result = rig
            .call(
                "querymt/recipes/add",
                serde_json::json!({"reference": URL, "digest": preview["digest"]}),
            )
            .await
            .unwrap();
        assert_eq!(result["targets"][0]["model_id"], "llama_cpp/recipe:qwen4");
        assert!(result.get("model_id").is_none());
        assert!(rig.service.store().get("qwen4").is_some());
        rig.models_changed().await;
    }

    #[tokio::test]
    async fn targets_of_a_recipe_two_providers_run() {
        let rig = rig(true).await;
        rig.agent
            .config
            .provider
            .plugin_registry()
            .register_static_as(
                "fubar",
                Arc::new(test_support::Typed::new(
                    "llama_cpp",
                    test_support::OPEN_SCHEMA,
                )),
            );
        rig.serve("qwen4-q4", "");
        let result = rig
            .call(
                "querymt/recipes/preview",
                serde_json::json!({"reference": URL}),
            )
            .await
            .unwrap();
        let ids: Vec<&str> = result["targets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["model_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["fubar/recipe:qwen4-q4", "llama_cpp/recipe:qwen4-q4"]);
        assert!(result.get("problem").is_none());
    }

    fn pinned(rig: &Rig, extra: &str) {
        let recipe = querymt_recipes::document::Recipe::parse(&test_support::typed_document(
            "qwen4-dspark",
            test_support::BUILD,
            Some(extra),
            "",
        ))
        .unwrap();
        rig.service.store().save(&recipe, true).unwrap();
        rig.service.reload();
    }

    #[tokio::test]
    async fn targets_of_a_pinned_recipe() {
        let rig = rig(false).await;
        pinned(&rig, "");
        let result = rig
            .call(
                "querymt/recipes/get",
                serde_json::json!({"id": "qwen4-dspark"}),
            )
            .await
            .unwrap();
        let targets = result["targets"].as_array().unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(
            targets[0]["model_id"],
            format!("{}/recipe:qwen4-dspark", test_support::PINNED_PROVIDER)
        );
        assert_eq!(targets[0]["pin"]["artifact"], test_support::ARTIFACT);
        assert_eq!(targets[0]["pin"]["trusted"], false);
    }

    fn checker(
        rig: &Rig,
        host: querymt_recipes::provider::SignatureResult,
        named: querymt_recipes::provider::SignatureResult,
    ) {
        rig.service
            .set_signature_checker(test_support::FakeChecker::new(host, named));
    }

    #[tokio::test]
    async fn trust_without_confirmation() {
        use querymt_recipes::provider::SignatureResult::*;
        let mut rig = rig(false).await;
        pinned(&rig, "");
        checker(&rig, Verified, NotVerified);
        let result = rig
            .call(
                "querymt/recipes/trustProvider",
                serde_json::json!({"artifact": test_support::ARTIFACT}),
            )
            .await
            .unwrap();
        assert_eq!(result["trust"], "host-signer");
        assert!(rig.service.pins().is_trusted(test_support::ARTIFACT));
        rig.models_changed().await;
    }

    #[tokio::test]
    async fn confirmation_required() {
        use querymt_recipes::provider::SignatureResult::*;
        let rig = rig(false).await;
        pinned(&rig, "signer = \"acme/llama-build\"\n");
        checker(&rig, NotVerified, Verified);
        let error = rig
            .call(
                "querymt/recipes/trustProvider",
                serde_json::json!({"artifact": test_support::ARTIFACT}),
            )
            .await
            .unwrap_err();
        let data = error_data(&error);
        assert_eq!(data["error"], "provider_confirmation_required");
        assert_eq!(data["signature"], "verified");
        assert_eq!(data["signed_by"], "acme/llama-build");
        assert_eq!(data["artifact"], test_support::ARTIFACT);
        assert!(!rig.service.pins().is_trusted(test_support::ARTIFACT));
    }

    #[tokio::test]
    async fn trust_after_confirmation() {
        use querymt_recipes::provider::SignatureResult::*;
        let rig = rig(false).await;
        pinned(&rig, "");
        checker(&rig, NotVerified, NotVerified);
        let result = rig
            .call(
                "querymt/recipes/trustProvider",
                serde_json::json!({"artifact": test_support::ARTIFACT, "confirm": true}),
            )
            .await
            .unwrap();
        assert_eq!(result["trust"], "digest");
        assert!(rig.service.pins().is_trusted(test_support::ARTIFACT));
        // The trusted artifact is a provider now.
        assert_eq!(
            rig.agent
                .config
                .provider
                .plugin_registry()
                .list_added_provider_names(),
            [test_support::PINNED_PROVIDER]
        );
    }

    #[tokio::test]
    async fn artifact_no_recipe_pins() {
        use querymt_recipes::provider::SignatureResult::*;
        let rig = rig(false).await;
        checker(&rig, Verified, Verified);
        let error = rig
            .call(
                "querymt/recipes/trustProvider",
                serde_json::json!({"artifact": test_support::ARTIFACT, "confirm": true}),
            )
            .await
            .unwrap_err();
        assert_eq!(error_data(&error)["error"], "unknown_artifact");
        assert!(rig.service.pins().entries().is_empty());
    }

    #[tokio::test]
    async fn document_changed_since_the_preview() {
        let rig = rig(true).await;
        rig.serve("qwen4", "");
        let preview = rig
            .call(
                "querymt/recipes/preview",
                serde_json::json!({"reference": URL}),
            )
            .await
            .unwrap();
        rig.serve("qwen4", "[config]\nn_ctx = 4096\n");
        let error = rig
            .call(
                "querymt/recipes/add",
                serde_json::json!({"reference": URL, "digest": preview["digest"]}),
            )
            .await
            .unwrap_err();
        assert_eq!(error_data(&error)["error"], "recipe_changed");
        assert!(rig.service.store().get("qwen4").is_none());
    }

    #[tokio::test]
    async fn id_already_saved() {
        let rig = rig(true).await;
        let saved =
            querymt_recipes::document::Recipe::parse(&document("qwen4", "other.gguf", "")).unwrap();
        rig.service.store().save(&saved, false).unwrap();
        rig.serve("qwen4", "");
        let preview = rig
            .call(
                "querymt/recipes/preview",
                serde_json::json!({"reference": URL}),
            )
            .await
            .unwrap();
        assert_eq!(preview["saved_conflict"], true);
        let error = rig
            .call(
                "querymt/recipes/add",
                serde_json::json!({"reference": URL, "digest": preview["digest"]}),
            )
            .await
            .unwrap_err();
        assert_eq!(error_data(&error)["error"], "recipe_exists");
        assert_eq!(rig.service.store().get("qwen4").unwrap().raw, saved.raw);
        // With `replace` it is replaced.
        rig.call(
            "querymt/recipes/add",
            serde_json::json!({"reference": URL, "digest": preview["digest"], "replace": true}),
        )
        .await
        .unwrap();
        assert_ne!(rig.service.store().get("qwen4").unwrap().raw, saved.raw);
    }

    #[tokio::test]
    async fn link_of_a_saved_recipe() {
        let rig = rig(true).await;
        let saved =
            querymt_recipes::document::Recipe::parse(&document("qwen4", "m.gguf", "")).unwrap();
        rig.service.store().save(&saved, false).unwrap();
        rig.service.reload();
        let result = rig
            .call("querymt/recipes/get", serde_json::json!({"id": "qwen4"}))
            .await
            .unwrap();
        let from_link =
            querymt_recipes::reference::decode_link(result["link"].as_str().unwrap()).unwrap();
        assert_eq!(from_link.raw, result["toml"].as_str().unwrap());
        assert_eq!(result["saved"], true);
    }

    #[tokio::test]
    async fn remove_a_saved_recipe() {
        let mut rig = rig(true).await;
        let saved =
            querymt_recipes::document::Recipe::parse(&document("qwen4", "m.gguf", "")).unwrap();
        rig.service.store().save(&saved, false).unwrap();
        rig.service.reload();
        // A cached model file stays.
        let cached = rig.service.cache_root().join("kept.gguf");
        std::fs::create_dir_all(rig.service.cache_root()).unwrap();
        std::fs::write(&cached, b"x").unwrap();
        rig.call("querymt/recipes/remove", serde_json::json!({"id": "qwen4"}))
            .await
            .unwrap();
        let left: Vec<String> = rig
            .service
            .entries(&llama())
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert!(left.is_empty(), "{left:?}");
        assert!(cached.exists());
        rig.models_changed().await;
    }

    fn recipe_ids(models: &serde_json::Value) -> Vec<String> {
        models["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["source"] == "recipe")
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect()
    }

    /// Covers model-recipe-sessions / Recipe file added by hand.
    #[tokio::test]
    async fn recipe_file_added_by_hand() {
        let rig = rig(true).await;
        // Warm the model list, so the new file is not picked up by chance.
        rig.call(
            "querymt/refreshModels",
            serde_json::json!({"wait_for_completion": true}),
        )
        .await
        .unwrap();
        std::fs::create_dir_all(rig.service.dir()).unwrap();
        std::fs::write(
            rig.service.dir().join("byhand.toml"),
            document("byhand", "m.gguf", ""),
        )
        .unwrap();
        rig.call(
            "querymt/refreshModels",
            serde_json::json!({"wait_for_completion": true}),
        )
        .await
        .unwrap();
        let models = rig
            .call("querymt/models", serde_json::json!({}))
            .await
            .unwrap();
        assert!(recipe_ids(&models).contains(&"llama_cpp/recipe:byhand".to_string()));
    }

    /// Covers model-recipe-sessions / Catalog fetched in the background.
    #[tokio::test]
    async fn catalog_fetched_in_the_background() {
        let mut rig = rig(true).await;
        const CATALOG_URL: &str = "https://example.com/catalog.json";
        std::fs::create_dir_all(rig.service.dir()).unwrap();
        std::fs::write(
            rig.service.dir().join("sources.toml"),
            format!("builtin = false\n[[source]]\nname = \"club\"\nurl = \"{CATALOG_URL}\"\n"),
        )
        .unwrap();
        rig.service.reload();
        rig.transport.set(
            CATALOG_URL,
            Ok(serde_json::to_vec(&serde_json::json!({
                "format": 1,
                "name": "club",
                "recipes": [{
                    "format": 1, "id": "fresh", "title": "Fresh",
                    "provider": {"factory": "llama_cpp"}, "model": {"ref": format!("hf:{REPO}:m.gguf")},
                }],
            }))
            .unwrap()),
        );
        // The call answers from the local copies: the recipe is not in this answer.
        let models = rig
            .call("querymt/models", serde_json::json!({}))
            .await
            .unwrap();
        assert!(recipe_ids(&models).is_empty());
        // After the fetch a change is announced and the recipe is listed.
        rig.models_changed().await;
        let mut ids = Vec::new();
        for _ in 0..100 {
            let models = rig
                .call("querymt/models", serde_json::json!({}))
                .await
                .unwrap();
            ids = recipe_ids(&models);
            if !ids.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(ids, ["llama_cpp/recipe:fresh"]);
    }

    #[tokio::test]
    async fn remove_a_catalog_recipe() {
        let rig = rig(true).await;
        // The catalog copy of the recipe is on disk under the recipes folder.
        let catalog = serde_json::json!({
            "format": 1,
            "name": "querymt",
            "recipes": [{
                "format": 1, "id": "cat", "title": "Cat",
                "provider": {"factory": "llama_cpp"}, "model": {"ref": format!("hf:{REPO}:m.gguf")},
            }],
        });
        let folder = rig.service.dir().join("catalogs");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("querymt.json"), catalog.to_string()).unwrap();
        rig.service.reload();
        assert!(
            rig.call("querymt/recipes/get", serde_json::json!({"id": "cat"}))
                .await
                .is_ok()
        );
        let error = rig
            .call("querymt/recipes/remove", serde_json::json!({"id": "cat"}))
            .await
            .unwrap_err();
        assert_eq!(error_data(&error)["error"], "recipe_not_saved");
    }

    /// The provider holds the installed extension in its model-selection slot, so the
    /// extension must not hold the provider: dropping both releases the provider (and the
    /// model it caches).
    #[tokio::test]
    async fn installed_extension_does_not_keep_its_provider_alive() {
        let (registry, _dir) =
            querymt_agent_kernel::test_utils::helpers::empty_plugin_registry().unwrap();
        let storage = querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect(
            ":memory:".into(),
        )
        .await
        .unwrap();
        let provider = Arc::new(
            querymt_agent_kernel::session::provider::SessionProvider::new(
                Arc::new(registry),
                querymt_agent_kernel::session::backend::StorageBackend::session_store(&storage),
                querymt::LLMParams::new().provider("mock").model("mock"),
            ),
        );
        let weak = Arc::downgrade(&provider);
        let mut builder = querymt_agent_kernel::extension::AgentRuntimeBuilder::new();
        builder
            .extension(Arc::new(super::Recipes::new(&provider)))
            .unwrap();
        let installed = builder.build().unwrap();
        drop(installed);
        drop(provider);
        assert!(weak.upgrade().is_none());
    }
}
