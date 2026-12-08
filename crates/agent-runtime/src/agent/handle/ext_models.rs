use super::utils::ext_json_response;
use super::*;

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

impl LocalAgentHandle {
    pub(super) async fn handle_ext_models(&self) -> Result<ExtResponse, Error> {
        // Return local + remote models via the ModelInventory (non-blocking snapshot).
        let (models, meta) = self.model_inventory.get_snapshot().await;

        // Stale catalogs are fetched in the background; the list above uses the local copies.
        if let Some(recipes) = self.config.provider.recipes() {
            recipes.spawn_catalog_refresh(self.model_inventory.clone(), false);
        }

        if models.is_empty() && !meta.refresh_in_progress {
            self.model_inventory.trigger_refresh().await;
        }

        ext_json_response(&serde_json::json!({
            "models": models,
            "meta": snapshot_meta_json(&meta),
        }))
    }

    /// `querymt/refreshModels`: starts a catalog refresh. Without params it
    /// returns the current snapshot at once; with `wait_for_completion: true`
    /// it answers with the refreshed catalog.
    pub(super) async fn handle_ext_refresh_models(
        &self,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        #[derive(serde::Deserialize, Default)]
        struct RefreshReq {
            #[serde(default)]
            wait_for_completion: bool,
        }

        // Absent params mean "do not wait"; malformed params are rejected.
        let raw = req.params.get().trim();
        let parsed: RefreshReq = if raw.is_empty() || raw == "null" {
            RefreshReq::default()
        } else {
            serde_json::from_str(raw).map_err(|e| {
                Error::invalid_params().data(serde_json::json!({"error": e.to_string()}))
            })?
        };
        // Recipes: read the saved ones again (a file added by hand), and refresh stale
        // catalogs in the background.
        if let Some(recipes) = self.config.provider.recipes() {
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
                self.model_inventory.invalidate_local().await;
            }
            recipes.spawn_catalog_refresh(self.model_inventory.clone(), true);
        }
        let (handle, models, meta) = self
            .model_inventory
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
        ext_json_response(&serde_json::json!({
            "models": models,
            "meta": meta,
        }))
    }

    pub(super) async fn handle_ext_model_info(
        &self,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        #[derive(serde::Deserialize)]
        struct ModelInfoRequest {
            #[serde(default)]
            models: Vec<ModelKey>,
        }

        #[derive(serde::Deserialize)]
        struct ModelKey {
            provider: String,
            model: String,
        }

        let parsed: ModelInfoRequest = serde_json::from_str(req.params.get())
            .map_err(|e| Error::from(crate::error::AgentError::Serialization(e.to_string())))?;

        let registry = querymt::providers::providers_registry();
        let mut info_map = serde_json::Map::new();

        match registry {
            Ok(reg) => {
                for key in &parsed.models {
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
                for key in &parsed.models {
                    let map_key = format!("{}/{}", key.provider, key.model);
                    info_map.insert(map_key, serde_json::Value::Null);
                }
            }
        }

        ext_json_response(&serde_json::json!({ "models": info_map }))
    }
}
