//! The models extension: the model inventory and the `querymt/models`,
//! `querymt/refreshModels` and `querymt/modelInfo` methods.
//!
//! `refreshModels` takes absent or `null` parameters as "do not wait" and
//! rejects malformed ones; `modelInfo` answers malformed parameters with the
//! serialization error it always gave (`Method::invalid_params`).

use super::ext_methods::always;
use super::ext_recipes::recipe_service_of;
use super::utils::reply_value;
use super::*;
use crate::extension::{AgentRuntimeBuilder, CallCx, Extension, ExtensionId, InstallError, Method};

/// The models extension. Owns the model inventory: snapshot-based reads and
/// background refresh.
pub struct Models {
    inventory: crate::model_inventory::ModelInventory,
}

impl Models {
    pub(crate) const ID: ExtensionId = ExtensionId::new("models");

    pub(crate) fn new(inventory: crate::model_inventory::ModelInventory) -> Self {
        Self { inventory }
    }

    /// The model inventory.
    pub fn inventory(&self) -> &crate::model_inventory::ModelInventory {
        &self.inventory
    }
}

/// The models extension's answer to the [`LocalModels`] port: the inventory
/// and the account service of the node.
pub struct LocalModelsPort {
    inventory: crate::model_inventory::ModelInventory,
    accounts: crate::auth::service::OAuthService,
}

impl LocalModelsPort {
    pub fn new(
        inventory: crate::model_inventory::ModelInventory,
        accounts: crate::auth::service::OAuthService,
    ) -> Self {
        Self {
            inventory,
            accounts,
        }
    }
}

#[async_trait::async_trait]
impl crate::extension::LocalModels for LocalModelsPort {
    fn local_snapshot_entries_blocking(&self) -> Vec<crate::model_registry::ModelEntry> {
        self.inventory.local_snapshot_entries_blocking()
    }

    async fn ensure_local_refresh(&self) {
        let _ = self.inventory.ensure_local_refresh().await;
    }

    fn subscribe_updates(&self) -> tokio::sync::broadcast::Receiver<u64> {
        self.inventory.subscribe_updates()
    }

    async fn invalidate_remote(&self) {
        self.inventory.invalidate_remote().await;
    }

    async fn provider_accounts(
        &self,
        provider: Option<&str>,
        refresh: bool,
    ) -> Result<Vec<crate::auth::service::ProviderAccountStatus>, String> {
        self.accounts.provider_accounts(provider, refresh).await
    }
}

pub(crate) struct ModelsList;

impl Method for ModelsList {
    const NAME: &'static str = "querymt/models";
    type Params = serde::de::IgnoredAny;
    type Reply = serde_json::Value;
}

#[derive(serde::Deserialize, Default)]
pub(crate) struct RefreshReq {
    #[serde(default)]
    wait_for_completion: bool,
}

pub(crate) struct RefreshModels;

impl Method for RefreshModels {
    const NAME: &'static str = "querymt/refreshModels";
    // Absent params mean "do not wait"; malformed params are rejected.
    type Params = Option<RefreshReq>;
    type Reply = serde_json::Value;
}

#[derive(serde::Deserialize)]
pub(crate) struct ModelInfoRequest {
    #[serde(default)]
    models: Vec<ModelKey>,
}

#[derive(serde::Deserialize)]
struct ModelKey {
    provider: String,
    model: String,
}

pub(crate) struct ModelInfo;

impl Method for ModelInfo {
    const NAME: &'static str = "querymt/modelInfo";
    type Params = ModelInfoRequest;
    type Reply = serde_json::Value;

    fn invalid_params(error: serde_json::Error) -> Error {
        Error::from(crate::error::AgentError::Serialization(error.to_string()))
    }
}

/// The `meta` object shared by `querymt/models` and `querymt/refreshModels`.
fn snapshot_meta_json(
    meta: &crate::model_inventory::SnapshotMeta,
) -> serde_json::Map<String, serde_json::Value> {
    let serde_json::Value::Object(map) = serde_json::json!({
        "stale": meta.is_stale,
        "refresh_in_progress": meta.refresh_in_progress,
        "remote_timeout_count": meta.remote_timeout_count,
        "remote_node_count": meta.remote_node_count,
        "remote_node_availability": meta.remote_node_availability,
        "provider_errors": meta.provider_errors,
    }) else {
        unreachable!("a JSON object literal")
    };
    map
}

async fn serve_models(
    ext: &Models,
    cx: CallCx<'_>,
    _: serde::de::IgnoredAny,
) -> Result<serde_json::Value, Error> {
    // Return local + remote models via the ModelInventory (non-blocking snapshot).
    let (models, meta) = ext.inventory.get_snapshot().await;

    // Stale catalogs are fetched in the background; the list above uses the local copies.
    if let Some(recipes) = recipe_service_of(&cx.runtime().config.provider) {
        recipes.spawn_catalog_refresh(ext.inventory.clone(), false);
    }

    if models.is_empty() && !meta.refresh_in_progress {
        ext.inventory.trigger_refresh().await;
    }

    reply_value(&serde_json::json!({
        "models": models,
        "meta": snapshot_meta_json(&meta),
    }))
}

/// `querymt/refreshModels`: starts a catalog refresh. Without params it
/// returns the current snapshot at once; with `wait_for_completion: true`
/// it answers with the refreshed catalog.
async fn serve_refresh_models(
    ext: &Models,
    cx: CallCx<'_>,
    params: Option<RefreshReq>,
) -> Result<serde_json::Value, Error> {
    let parsed = params.unwrap_or_default();
    // Recipes: read the saved ones again (a file added by hand), and refresh stale
    // catalogs in the background.
    if let Some(recipes) = recipe_service_of(&cx.runtime().config.provider) {
        let ids = |recipes: &crate::session::recipes::RecipeService| {
            recipes
                .snapshot()
                .set
                .entries()
                .iter()
                .map(|found| found.recipe.digest.clone())
                .collect::<Vec<_>>()
        };
        let before = ids(&recipes);
        recipes.reload();
        if ids(&recipes) != before {
            ext.inventory.invalidate_local().await;
        }
        recipes.spawn_catalog_refresh(ext.inventory.clone(), true);
    }
    let (handle, models, meta) = ext
        .inventory
        .refresh_snapshot(parsed.wait_for_completion)
        .await;

    let mut meta = snapshot_meta_json(&meta);
    meta.insert(
        "refresh_trigger".into(),
        handle.disposition().as_str().into(),
    );
    meta.insert(
        "started_new_refresh".into(),
        handle.started_new_refresh().into(),
    );
    // Whether the handle had a refresh to wait for, kept for older
    // clients; `waited` says whether this answer comes after it.
    meta.insert(
        "wait_for_completion".into(),
        handle.waits_for_completion().into(),
    );
    meta.insert("waited".into(), parsed.wait_for_completion.into());
    reply_value(&serde_json::json!({
        "models": models,
        "meta": meta,
    }))
}

async fn serve_model_info(
    _: &Models,
    _: CallCx<'_>,
    params: ModelInfoRequest,
) -> Result<serde_json::Value, Error> {
    let registry = querymt::providers::providers_registry();
    let mut info_map = serde_json::Map::new();

    match registry {
        Ok(reg) => {
            for key in &params.models {
                let lookup = reg.get_model(&key.provider, &key.model);
                let map_key = format!("{}/{}", key.provider, key.model);
                match lookup {
                    Some(model_info) => {
                        let val =
                            serde_json::to_value(model_info).unwrap_or(serde_json::Value::Null);
                        info_map.insert(map_key, val);
                    }
                    None => {
                        info_map.insert(map_key, serde_json::Value::Null);
                    }
                }
            }
        }
        Err(e) => {
            log::warn!("Failed to load providers registry for modelInfo: {}", e);
            for key in &params.models {
                let map_key = format!("{}/{}", key.provider, key.model);
                info_map.insert(map_key, serde_json::Value::Null);
            }
        }
    }

    reply_value(&serde_json::json!({ "models": info_map }))
}

impl Extension for Models {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.method::<ModelsList, _, _>(&self, serve_models)
            .when(always);
        b.method::<RefreshModels, _, _>(&self, serve_refresh_models)
            .when(always);
        b.method::<ModelInfo, _, _>(&self, serve_model_info)
            .when(always);
        let _ = b.notification::<super::ext_methods::ModelsChanged>();
        b.report(|parts, _| parts.features.models = true);
        Ok(())
    }
}
