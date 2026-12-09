//! `querymt/recipes/*`: preview, add, get, remove, download and cancel a download.

use std::sync::Arc;

use querymt_recipes::document::{HfFile, Recipe, RecipeError};
use querymt_recipes::reference::{Reference, encode_link, resolve_remote};
use querymt_recipes::store::{Source, StoreError};
use serde_json::{Value, json};

use super::utils::ext_json_response;
use super::*;
use crate::agent::recipe_downloads::DownloadContext;
use crate::error::AgentError;
use crate::session::recipes::{RecipeService, SelectError, TrustOutcome, confirmation_data};

#[derive(serde::Deserialize)]
struct ReferenceParams {
    reference: String,
}

#[derive(serde::Deserialize)]
struct AddParams {
    reference: String,
    digest: String,
    #[serde(default)]
    replace: bool,
}

#[derive(serde::Deserialize)]
struct TrustParams {
    artifact: String,
    #[serde(default)]
    confirm: bool,
}

#[derive(serde::Deserialize)]
struct IdParams {
    id: String,
}

fn params<T: serde::de::DeserializeOwned>(req: &ExtRequest) -> Result<T, Error> {
    serde_json::from_str(req.params.get())
        .map_err(|e| Error::invalid_params().data(json!({"error": e.to_string()})))
}

fn rejected(message: impl Into<String>, data: Value) -> Error {
    Error::from(AgentError::RecipeRejected {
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
            "ref": hf(&model.model),
            "repo": model.model.repo,
            "file": model.model.path,
            "mmproj": model.mmproj.as_ref().map(hf),
            "shards": model.shards.iter().map(hf).collect::<Vec<_>>(),
            "draft": model.draft.as_ref().map(hf),
            "revision": model.revision,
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

impl LocalAgentHandle {
    fn recipe_service(&self) -> Result<Arc<RecipeService>, Error> {
        self.config.provider.recipes().ok_or_else(|| {
            rejected(
                "recipes are not available on this agent",
                json!({"error": "recipes_unavailable"}),
            )
        })
    }

    fn download_context(&self, service: Arc<RecipeService>) -> DownloadContext {
        DownloadContext {
            service,
            plugins: self.config.provider.plugin_registry(),
            notifier: self.client_notifier(),
            inventory: self.model_inventory.clone(),
        }
    }

    /// The recipe a reference names, and where it comes from.
    async fn resolve_recipe_reference(
        &self,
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
    fn recipe_targets(&self, service: &RecipeService, recipe: &Recipe) -> (Value, Option<String>) {
        let registry = self.config.provider.plugin_registry();
        let providers = service.providers(&registry);
        let targets = service.targets_of(recipe, &providers);
        let list: Vec<Value> = targets
            .iter()
            .map(|target| {
                let support =
                    querymt_recipes::provider::support(recipe, None, target.fact.schema.as_ref());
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
    fn recipe_detail(&self, service: &RecipeService, recipe: &Recipe, origin: &str) -> Value {
        let fit = service.fit_of(recipe);
        let saved = service.store().get(&recipe.id);
        let (targets, problem) = self.recipe_targets(service, recipe);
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

    pub(super) async fn handle_ext_recipes_preview(
        &self,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let params: ReferenceParams = params(&req)?;
        let service = self.recipe_service()?;
        let (recipe, origin) = self
            .resolve_recipe_reference(&service, &params.reference)
            .await?;
        ext_json_response(&self.recipe_detail(&service, &recipe, &origin))
    }

    pub(super) async fn handle_ext_recipes_add(
        &self,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let params: AddParams = params(&req)?;
        let service = self.recipe_service()?;
        let (recipe, _origin) = self
            .resolve_recipe_reference(&service, &params.reference)
            .await?;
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
        self.model_inventory.invalidate_local().await;
        let (targets, problem) = self.recipe_targets(&service, &recipe);
        let mut out = json!({
            "id": recipe.id,
            "targets": targets,
            "state": service.state_text(&recipe),
        });
        if let Some(problem) = problem {
            out["problem"] = json!(problem);
        }
        ext_json_response(&out)
    }

    pub(super) async fn handle_ext_recipes_trust_provider(
        &self,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let params: TrustParams = params(&req)?;
        let service = self.recipe_service()?;
        let registry = self.config.provider.plugin_registry();
        match service
            .trust_pin(&registry, &params.artifact, params.confirm)
            .await
        {
            TrustOutcome::Trusted(trust) => {
                self.model_inventory.invalidate_local().await;
                ext_json_response(&json!({"artifact": params.artifact, "trust": trust.as_str()}))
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

    pub(super) async fn handle_ext_recipes_get(
        &self,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let params: IdParams = params(&req)?;
        let service = self.recipe_service()?;
        let (recipe, origin) = {
            let snapshot = service.snapshot();
            let found = snapshot.set.find(&params.id).map_err(|_| {
                Error::from(SelectError::Unknown(params.id.clone()).into_agent_error())
            })?;
            let origin = match found.source {
                Source::Saved => "saved".to_string(),
                Source::Catalog(name) => format!("catalog:{name}"),
            };
            (found.recipe.clone(), origin)
        };
        let mut out = self.recipe_detail(&service, &recipe, &origin);
        let object = out.as_object_mut().expect("an object");
        object.insert("toml".into(), json!(recipe.raw));
        object.insert("link".into(), json!(encode_link(&recipe.raw)));
        ext_json_response(&out)
    }

    pub(super) async fn handle_ext_recipes_remove(
        &self,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let params: IdParams = params(&req)?;
        let service = self.recipe_service()?;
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
        self.model_inventory.invalidate_local().await;
        ext_json_response(&json!({"id": params.id}))
    }

    pub(super) async fn handle_ext_recipes_download(
        &self,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let params: IdParams = params(&req)?;
        let service = self.recipe_service()?;
        let recipe = {
            let snapshot = service.snapshot();
            snapshot
                .set
                .find(&params.id)
                .map(|found| found.recipe.clone())
                .map_err(|_| {
                    Error::from(SelectError::Unknown(params.id.clone()).into_agent_error())
                })?
        };
        let state = self
            .recipe_downloads
            .start(&self.download_context(service), &recipe)
            .map_err(Error::from)?;
        ext_json_response(&json!({"id": recipe.id, "state": state.as_str()}))
    }

    pub(super) async fn handle_ext_recipes_cancel_download(
        &self,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let params: IdParams = params(&req)?;
        let service = self.recipe_service()?;
        let cancelled = self
            .recipe_downloads
            .cancel(&self.download_context(service), &params.id)
            .await;
        ext_json_response(&json!({"id": params.id, "cancelled": cancelled}))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use querymt_recipes::reference::fake::FakeTransport;
    use tokio::sync::broadcast;

    use crate::acp::protocol::{Error, ExtNotification, ExtRequest};
    use crate::send_agent::SendAgent;
    use crate::session::recipes::RecipeService;
    use crate::session::recipes::select_tests::Recording;
    use crate::session::recipes::test_support::{self, REPO, document, llama};
    use crate::test_utils::TestAgent;

    const URL: &str = "https://example.com/qwen4.toml";

    struct Rig {
        agent: TestAgent,
        transport: Arc<FakeTransport>,
        service: Arc<RecipeService>,
        _dir: tempfile::TempDir,
        rx: broadcast::Receiver<ExtNotification>,
    }

    async fn rig(with_provider: bool) -> Rig {
        let agent = TestAgent::new().await;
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
        agent.config.provider.set_recipes(service.clone());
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
}
