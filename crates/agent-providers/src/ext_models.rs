//! The models extension: the model inventory and the `querymt/models`,
//! `querymt/refreshModels` and `querymt/modelInfo` methods.
//!
//! `refreshModels` takes absent or `null` parameters as "do not wait" and
//! rejects malformed ones; `modelInfo` answers malformed parameters with the
//! serialization error it always gave (`Method::invalid_params`).

use crate::ext_recipes::recipe_service_of;
use crate::{always, reply_value};
use querymt_agent_runtime::acp::protocol::Error;
use querymt_agent_runtime::agent::AgentRuntime;
use querymt_agent_runtime::extension::{
    AgentRuntimeBuilder, CallCx, Extension, ExtensionError, ExtensionId, InstallError, Method,
    Notification, WeakAgentRuntime,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use typeshare::typeshare;

// Params of the `querymt/models/changed` notification. A plain comment: a doc
// comment would change the generated TypeScript.
#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelsChangedNotification {
    pub reason: String,
}

/// `reason` of the `querymt/models/changed` notification sent after a model
/// catalog refresh cycle completed.
pub const MODELS_CHANGED_REASON_REFRESH_COMPLETED: &str = "refresh_completed";

/// The notification type of `querymt/models/changed`: the payload is open, and
/// registering the type is what lists it.
pub(crate) struct ModelsChanged;

impl Notification for ModelsChanged {
    const NAME: &'static str = querymt_agent_protocol_types::names::QMT_NOTIFICATION_MODELS_CHANGED;
    type Payload = serde_json::Value;
}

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
}

/// The models extension's answer to the [`LocalModels`] port: the inventory
/// and the account service of the node.
pub struct LocalModelsPort {
    config: Arc<querymt_agent_runtime::agent::agent_config::KernelContext>,
    inventory: crate::model_inventory::ModelInventory,
    accounts: crate::auth::service::OAuthService,
}

impl LocalModelsPort {
    pub fn new(
        config: Arc<querymt_agent_runtime::agent::agent_config::KernelContext>,
        inventory: crate::model_inventory::ModelInventory,
        accounts: crate::auth::service::OAuthService,
    ) -> Self {
        Self {
            config,
            inventory,
            accounts,
        }
    }
}

#[async_trait::async_trait]
impl querymt_agent_runtime::extension::LocalModels for LocalModelsPort {
    fn local_snapshot_entries_blocking(&self) -> Vec<crate::model_registry::ModelEntry> {
        self.inventory.local_snapshot_entries_blocking()
    }

    async fn models_or_refresh(&self) -> Vec<crate::model_registry::ModelEntry> {
        let models = self.inventory.models_or_refresh().await;
        if models.is_empty() {
            return crate::model_registry::enumerate_local_models(&self.config).await;
        }
        models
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
        Error::from(querymt_agent_runtime::error::AgentError::Serialization(
            error.to_string(),
        ))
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
        let ids = |recipes: &crate::recipes::RecipeService| {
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

/// Announces every completed model catalog refresh to all clients as
/// `querymt/models/changed`.
///
/// One announcer runs per runtime, whatever the transport: WebSocket
/// connections forward the agent's extension broadcast, the stdio client
/// gets it through the bridge (`notify_all_clients`). Updates that queued up
/// while a notification was being sent are coalesced into one, and a lag is
/// announced too, since the catalog changed in any case. Returns when the
/// inventory or the runtime is dropped.
async fn announce_model_catalog_updates(
    mut updates: tokio::sync::broadcast::Receiver<u64>,
    runtime: WeakAgentRuntime,
) {
    use tokio::sync::broadcast::error::{RecvError, TryRecvError};

    let params = ModelsChangedNotification {
        reason: MODELS_CHANGED_REASON_REFRESH_COMPLETED.to_string(),
    };
    let announce = |runtime: WeakAgentRuntime| {
        let params = &params;
        async move {
            let Some(runtime) = runtime.upgrade() else {
                return false;
            };
            runtime
                .notify_all_clients(
                    querymt_agent_protocol_types::names::QMT_NOTIFICATION_MODELS_CHANGED,
                    params,
                )
                .await;
            true
        }
    };
    loop {
        match updates.recv().await {
            Ok(_) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => break,
        }
        // Clients re-read the whole catalog: one notification per burst.
        loop {
            match updates.try_recv() {
                Ok(_) | Err(TryRecvError::Lagged(_)) => continue,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Closed) => {
                    announce(runtime.clone()).await;
                    return;
                }
            }
        }
        if !announce(runtime.clone()).await {
            return;
        }
    }
}

/// What the models extension does when its runtime starts (a derived member,
/// which is not started, does it once built): the inventory lists the models
/// of the model sources after the local ones, in list order (design D2, D6:
/// the list port is the one way a source is registered), and every client
/// hears when the catalog was rebuilt (credential change, plugin update, mesh
/// change).
pub(super) fn start_models(
    inventory: &crate::model_inventory::ModelInventory,
    runtime: &Arc<AgentRuntime>,
) {
    for source in runtime.ports().model_sources() {
        inventory.add_source(source.clone());
    }
    // A member built outside a Tokio runtime (some tests) has no announcer.
    if let Ok(tokio) = tokio::runtime::Handle::try_current() {
        tokio.spawn(announce_model_catalog_updates(
            inventory.subscribe_updates(),
            Arc::downgrade(runtime),
        ));
    }
}

#[async_trait::async_trait]
impl Extension for Models {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    /// See [`start_models`]; it runs once per runtime.
    async fn start(&self, runtime: &WeakAgentRuntime) -> Result<(), ExtensionError> {
        let Some(runtime) = runtime.upgrade() else {
            return Ok(());
        };
        if let Some(state) = runtime.runtime_state().get::<crate::ProvidersState>() {
            state.start_models(&runtime);
        }
        Ok(())
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.method::<ModelsList, _, _>(&self, serve_models)
            .when(always);
        b.method::<RefreshModels, _, _>(&self, serve_refresh_models)
            .when(always);
        b.method::<ModelInfo, _, _>(&self, serve_model_info)
            .when(always);
        let _ = b.notification::<ModelsChanged>();
        b.report(|parts, _| parts.features.models = true);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use querymt_agent_runtime::acp::client_bridge::{ClientBridgeMessage, ClientBridgeSender};
    use querymt_agent_runtime::test_utils::TestAgent;
    use tokio::sync::broadcast::error::TryRecvError;

    /// A completed model catalog refresh reaches the stdio client (bridge)
    /// and the WebSocket connections (broadcast) once each.
    #[tokio::test]
    async fn model_catalog_refresh_is_announced_to_every_transport_once() {
        let fixture = TestAgent::new().await.with_extensions(crate::extensions());
        fixture.handle.start_extensions().await.unwrap();
        let mut broadcast = fixture.handle.subscribe_ext_notifications();
        let (tx, mut bridge) = tokio::sync::mpsc::channel(8);
        fixture.handle.set_bridge(ClientBridgeSender::new(tx)).await;

        crate::model_inventory::ModelInventory::of(&fixture.handle)
            .unwrap()
            .refresh_snapshot(true)
            .await;

        let timeout = std::time::Duration::from_secs(5);
        let global = tokio::time::timeout(timeout, broadcast.recv())
            .await
            .expect("broadcast announcement")
            .expect("broadcast open");
        assert_eq!(
            global.method.as_ref(),
            querymt_agent_protocol_types::names::QMT_NOTIFICATION_MODELS_CHANGED
        );
        assert_eq!(global.params.get(), r#"{"reason":"refresh_completed"}"#);
        match tokio::time::timeout(timeout, bridge.recv())
            .await
            .expect("bridge announcement")
            .expect("bridge open")
        {
            ClientBridgeMessage::ExtNotification(notification) => assert_eq!(
                notification.method.as_ref(),
                querymt_agent_protocol_types::names::QMT_NOTIFICATION_MODELS_CHANGED
            ),
            other => panic!("expected an extension notification, got {other:?}"),
        }
        assert!(matches!(broadcast.try_recv(), Err(TryRecvError::Empty)));
        assert!(bridge.try_recv().is_err(), "the bridge got it once");
    }

    /// DEV-133 point 2: when the inventory has no models even after its
    /// waited refresh, `models_or_refresh` enumerates the local models of the
    /// port's configuration. The inventory here lists over a provider with
    /// an empty catalog, so only the enumeration finds `fixture/listed`.
    #[tokio::test]
    async fn models_or_refresh_enumerates_the_local_models_when_the_inventory_is_empty() {
        use crate::model_inventory::{ModelInventory, catalog_fixture::CatalogFixture};
        use querymt_agent_runtime::extension::LocalModels;

        let (empty, empty_catalog, _empty_dir) = CatalogFixture::config().await;
        empty_catalog.set_models(&[]);
        let (config, catalog, _dir) = CatalogFixture::config().await;
        catalog.set_models(&["listed"]);
        let inventory = ModelInventory::new(empty);
        let port = super::LocalModelsPort::new(
            config.clone(),
            inventory.clone(),
            crate::auth::service::OAuthService::new(
                config,
                inventory.clone(),
                Default::default(),
                Default::default(),
            ),
        );

        let models = port.models_or_refresh().await;

        assert!(
            inventory.get_all_models().await.is_empty(),
            "the inventory lists nothing"
        );
        assert_eq!(
            models
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            ["fixture/listed"]
        );
    }
}
