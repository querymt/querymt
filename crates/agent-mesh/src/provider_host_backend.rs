use crate::mesh_provider::ProviderQuotaInputs;
use crate::mesh_provider::ProviderSnapshotMeshInternalExt as _;
use async_trait::async_trait;
use querymt::LLMProvider;
use querymt::chat::ChatCall;
use querymt_agent_kernel::agent::agent_config::KernelContext;
use querymt_agent_kernel::error::AgentError;
use querymt_agent_kernel::extension::LocalModels;
use querymt_agent_kernel::session::provider::{ProviderRequest, ProviderSnapshot};
#[cfg(any(test, feature = "test-support"))]
use querymt_remote::ProviderHostActor;
use querymt_remote::peer_access::quota::{QuotaEstimate, QuotaStore};
use querymt_remote::{
    ModelNotResolved, ProviderBuildRequest, RemoteProviderBackend, RemoteProviderHostError,
    ResolvedModel, params_for_remote_provider,
};
use std::sync::Arc;

/// Map a session error to the host error sent to the peer.
///
/// A failed credential refresh keeps its classification: a rejected login
/// arrives as a non-retryable `AuthError`, a temporary failure as a retryable
/// `Transport` error. Everything else is an opaque internal error.
fn host_error(
    operation: &str,
    context: Option<String>,
    error: querymt_agent_kernel::session::error::SessionError,
) -> RemoteProviderHostError {
    use querymt_agent_kernel::session::error::SessionError;
    match error {
        error @ SessionError::CredentialRefresh { .. } => RemoteProviderHostError::provider_chat(
            operation,
            &querymt::error::LLMError::from(error),
        ),
        error => RemoteProviderHostError::Internal(match context {
            Some(context) => format!("{context}: {error}"),
            None => error.to_string(),
        }),
    }
}

/// The failure a peer is told when a recipe of this node cannot be used: the error a local
/// selection of the recipe gives, with its code and detail.
fn recipe_host_error(error: AgentError) -> RemoteProviderHostError {
    match error {
        AgentError::ModelSelectionRejected { message, data } => {
            match data.get("error").and_then(serde_json::Value::as_str) {
                Some(code) => RemoteProviderHostError::recipe(code, message, &data),
                None => RemoteProviderHostError::provider_chat_message("resolve_model", message),
            }
        }
        error => RemoteProviderHostError::provider_chat_message("resolve_model", error.to_string()),
    }
}

struct AgentConfigProviderBackend {
    config: Arc<KernelContext>,
    /// Where the recipes of this node are resolved. A node without it knows no recipes: a
    /// `recipe:` model is then a model name like another, which no provider has.
    models: Option<Arc<dyn LocalModels>>,
}

#[async_trait]
impl RemoteProviderBackend for AgentConfigProviderBackend {
    type Error = RemoteProviderHostError;

    /// A `recipe:<id>[@<variant>]` model is the node's own recipe, with its model and options
    /// as a local selection gives them; the request's own options go over them. Its files are
    /// named by path in the options, `model` included, so building it fetches nothing. Any other
    /// model is returned as it is. Nothing is downloaded, fetched or loaded here.
    async fn resolve_model(
        &self,
        provider_name: &str,
        model: &str,
        params: Option<&serde_json::Value>,
    ) -> Result<ResolvedModel, ModelNotResolved<Self::Error>> {
        let recipe = match &self.models {
            Some(models) => models.resolve_peer_recipe(provider_name, model).await,
            None => None,
        };
        let Some(recipe) = recipe else {
            return Ok(ResolvedModel {
                model: model.to_owned(),
                params: params.cloned(),
                recipe: false,
            });
        };
        let own = match recipe.params {
            Ok(own) => own,
            Err(error) => {
                return Err(ModelNotResolved {
                    model: recipe.model,
                    error: recipe_host_error(error),
                });
            }
        };
        let mut options = params_for_remote_provider(&own)
            .unwrap_or_else(|| serde_json::Value::Object(Default::default()));
        if let Some(options) = options.as_object_mut() {
            for (key, value) in params.and_then(|p| p.as_object()).into_iter().flatten() {
                options.insert(key.clone(), value.clone());
            }
            if let Some(file) = own.model {
                options.insert("model".into(), file.into());
            }
        }
        Ok(ResolvedModel {
            model: recipe.model.unwrap_or_default(),
            params: Some(options),
            recipe: true,
        })
    }

    /// The profile's options, for the profile's own provider and model only: another model
    /// would run with files and settings that are not its own.
    fn host_default_params(&self, provider_name: &str, model: &str) -> Option<serde_json::Value> {
        let provider = &self.config.provider;
        provider
            .is_profile_model(provider_name, model)
            .then(|| params_for_remote_provider(provider.initial_params()))
            .flatten()
    }

    async fn prepare_chat(
        &self,
        request: ProviderBuildRequest,
        call: &ChatCall<'_>,
    ) -> Result<(Arc<dyn LLMProvider>, QuotaEstimate), Self::Error> {
        let snapshot = self.build(&request, "prepare_chat", None).await?;
        let estimate = snapshot
            .quota_inputs(self.config.fallback_context_tokens())
            .estimate(&request.provider_name, &request.model, call);
        Ok((snapshot.provider, estimate))
    }

    async fn contract_info(
        &self,
        request: ProviderBuildRequest,
    ) -> Result<querymt_remote::ProviderContractInfo, Self::Error> {
        self.build(&request, "contract_info", None)
            .await
            .map(|snapshot| snapshot.contract_info())
    }

    async fn build_provider(
        &self,
        request: ProviderBuildRequest,
    ) -> Result<Arc<dyn LLMProvider>, Self::Error> {
        let context = format!(
            "ProviderHostActor: failed to build provider '{}' model '{}'",
            request.provider_name, request.model
        );
        self.build(&request, "build_provider", Some(context))
            .await
            .map(|built| built.provider)
    }
}

impl AgentConfigProviderBackend {
    async fn build(
        &self,
        request: &ProviderBuildRequest,
        operation: &str,
        context: Option<String>,
    ) -> Result<ProviderSnapshot, RemoteProviderHostError> {
        self.config
            .provider
            .build_local_provider_snapshot(
                ProviderRequest::new(&request.provider_name, &request.model)
                    .with_params(request.params.as_ref()),
            )
            .await
            .map_err(|error| {
                if request.recipe && request.params.as_ref().is_some_and(names_missing_file) {
                    log::warn!("a file of a recipe went away before a peer's request: {error}");
                    return RemoteProviderHostError::recipe(
                        "recipe_not_downloaded",
                        "the files of the recipe are no longer on the node",
                        &serde_json::json!({"error": "recipe_not_downloaded"}),
                    );
                }
                host_error(operation, context, error)
            })
    }
}

/// Whether a file of the recipe that `options` came from is gone. These are the options that
/// name a recipe's files, as paths in the cache; other texts, such as the system prompt, can
/// look like a path too. A split model is named by its first part; the others count too, unless
/// the recipe has shards, which replace them.
fn names_missing_file(options: &serde_json::Value) -> bool {
    let gone = |file: &str| {
        let file = std::path::Path::new(file);
        file.is_absolute() && !file.exists()
    };
    let shards = options.get("shards").and_then(|shards| shards.as_array());
    let model = options.get("model").and_then(|model| model.as_str());
    let parts = match model {
        Some(model) if shards.is_none() => querymt_provider_common::split_parts(model),
        model => model.map(str::to_owned).into_iter().collect(),
    };
    parts.iter().any(|part| gone(part))
        || [
            options.get("mmproj_path"),
            options.pointer("/speculative/model"),
        ]
        .into_iter()
        .flatten()
        .chain(shards.into_iter().flatten())
        .filter_map(|file| file.as_str())
        .any(gone)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn provider_backend_from_config(
    config: Arc<KernelContext>,
) -> Arc<dyn RemoteProviderBackend<Error = RemoteProviderHostError>> {
    Arc::new(AgentConfigProviderBackend {
        config,
        models: None,
    })
}

/// [`provider_backend_from_config`] that also runs the recipes of the node for a peer,
/// resolved through `models`.
pub(crate) fn provider_backend_with_models(
    config: Arc<KernelContext>,
    models: Arc<dyn LocalModels>,
) -> Arc<dyn RemoteProviderBackend<Error = RemoteProviderHostError>> {
    Arc::new(AgentConfigProviderBackend {
        config,
        models: Some(models),
    })
}

/// Wraps a single pinned host binding.
pub(crate) fn hosted_provider(
    inner: Arc<dyn LLMProvider>,
    peer: &super::peer_turn::PeerTurn,
    store: Arc<dyn QuotaStore>,
    binding: (String, String),
    quota_inputs: ProviderQuotaInputs,
) -> querymt_remote::MeteredProvider {
    let (provider, model) = binding.clone();
    querymt_remote::MeteredProvider::hosted(inner, store, peer.key.clone(), binding, move |call| {
        quota_inputs.estimate(&provider, &model, call)
    })
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn provider_host_from_config(config: Arc<KernelContext>) -> ProviderHostActor {
    ProviderHostActor::new(provider_backend_from_config(config))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peer_turn::PeerTurn;
    use futures_util::StreamExt;
    use querymt::chat::{ChatOutput, ChatProvider, ChatStream, FinishReason, StreamChunk};
    use querymt::error::LLMError;
    use querymt_agent_kernel::extension::ResolvedPeerRecipe;
    use querymt_remote::{
        NodeId,
        peer_access::{
            GrantStore, ModelSelection, PeerGrant, PeerGrantKey, ProviderGrant,
            quota::{QuotaEdit, QuotaLimit, QuotaScope, QuotaWindow},
        },
    };
    use uuid::Uuid;

    /// A models extension whose recipes are fixed: `recipe:r` resolves, and `recipe:<code>`
    /// fails the way the node's own selection of a recipe fails with that code.
    struct StubRecipes;

    #[async_trait]
    impl LocalModels for StubRecipes {
        fn local_snapshot_entries_blocking(
            &self,
        ) -> Vec<querymt_agent_protocol_types::models::ModelEntry> {
            Vec::new()
        }
        async fn ensure_local_refresh(&self) {}
        fn subscribe_updates(&self) -> tokio::sync::broadcast::Receiver<u64> {
            tokio::sync::broadcast::channel(1).1
        }
        async fn invalidate_remote(&self) {}
        async fn provider_accounts(
            &self,
            _: Option<&str>,
            _: bool,
        ) -> Result<Vec<querymt_agent_protocol_types::models::ProviderAccountStatus>, String>
        {
            Ok(Vec::new())
        }
        async fn resolve_peer_recipe(
            &self,
            provider: &str,
            model: &str,
        ) -> Option<ResolvedPeerRecipe> {
            let id = model.strip_prefix("recipe:")?;
            if id == "r" {
                let params = querymt::LLMParams::new()
                    .provider(provider)
                    .model("/cache/o/r/m.gguf")
                    .temperature(0.5)
                    .parameter("n_ctx", 65536);
                return Some(ResolvedPeerRecipe {
                    model: Some("hf:o/r:m.gguf".into()),
                    params: Ok(params),
                });
            }
            let data = match id {
                "recipe_unknown" => serde_json::json!({"error": id, "recipe": "gone"}),
                "recipe_variant_unknown" => {
                    serde_json::json!({"error": id, "recipe": "r", "variants": ["fast", "slow"]})
                }
                "recipe_not_downloaded" => {
                    serde_json::json!({"error": id, "recipe": "r", "missing_bytes": 1000})
                }
                "recipe_not_supported" => {
                    serde_json::json!({"error": id, "recipe": "r", "option": "dspark_window"})
                }
                _ => serde_json::json!({"error": id, "artifact": "oci://x"}),
            };
            Some(ResolvedPeerRecipe {
                model: (id != "recipe_unknown").then(|| "hf:o/r:m.gguf".into()),
                params: Err(AgentError::ModelSelectionRejected {
                    message: format!("refused: {id}"),
                    data,
                }),
            })
        }
    }

    async fn recipe_backend() -> (AgentConfigProviderBackend, tempfile::TempDir) {
        let (config, dir) = crate::test_helpers::fixtures::test_agent_config().await;
        (
            AgentConfigProviderBackend {
                config,
                models: Some(Arc::new(StubRecipes)),
            },
            dir,
        )
    }

    #[tokio::test]
    async fn a_recipe_resolves_to_its_model_with_the_requests_options_over_its_own() {
        let (backend, _dir) = recipe_backend().await;
        let request = serde_json::json!({"temperature": 0.25, "max_tokens": 64});
        let resolved = backend
            .resolve_model("llama_cpp", "recipe:r", Some(&request))
            .await
            .unwrap();
        assert_eq!(resolved.model, "hf:o/r:m.gguf");
        let params = resolved.params.unwrap();
        assert_eq!(params["n_ctx"], 65536, "the recipe's option");
        assert_eq!(params["temperature"], 0.25, "the request's own wins");
        assert_eq!(params["max_tokens"], 64);
        assert_eq!(params["model"], "/cache/o/r/m.gguf", "the file to open");
        assert!(params.get("provider").is_none());
    }

    /// A file that went away after the recipe was checked is reported as such, without the
    /// node's paths.
    #[tokio::test]
    async fn a_recipe_file_that_went_away_is_reported_without_its_path() {
        let (backend, _dir) = recipe_backend().await;
        let resolved = backend
            .resolve_model("llama_cpp", "recipe:r", None)
            .await
            .unwrap();
        let mut request =
            ProviderBuildRequest::new("llama_cpp", resolved.model).with_params(resolved.params);
        request.recipe = resolved.recipe;
        let error = backend.contract_info(request).await.unwrap_err();
        let failure =
            querymt_remote::peer_recipe_failure(&LLMError::from_payload(error.to_payload()))
                .expect("a recipe failure");
        assert_eq!(failure.code, "recipe_not_downloaded");
        assert!(!failure.message.contains("/cache"), "{}", failure.message);
    }

    /// Only the files of a recipe count: another text that looks like a path, such as a system
    /// prompt, does not hide why the build failed.
    #[tokio::test]
    async fn only_a_missing_file_of_the_recipe_is_reported_as_not_downloaded() {
        let (backend, dir) = recipe_backend().await;
        let present = dir.path().join("m.gguf");
        std::fs::write(&present, b"").unwrap();
        // The first part of a split model whose second part is gone.
        let split = dir.path().join("s-00001-of-00002.gguf");
        std::fs::write(&split, b"").unwrap();
        for (options, missing) in [
            (serde_json::json!({"model": &split}), true),
            (
                serde_json::json!({"model": &split, "shards": [&present]}),
                false,
            ),
            (serde_json::json!({"system": "/no_think"}), false),
            (serde_json::json!({"system": ["/no_think"]}), false),
            (serde_json::json!({"model": "/cache/m.gguf"}), true),
            (serde_json::json!({"mmproj_path": "/cache/p.gguf"}), true),
            (
                serde_json::json!({"shards": [&present, "/cache/s.gguf"]}),
                true,
            ),
            (
                serde_json::json!({"speculative": {"type": "dflash", "model": "/cache/d.gguf"}}),
                true,
            ),
        ] {
            let mut params = serde_json::json!({"model": &present});
            params
                .as_object_mut()
                .unwrap()
                .extend(options.as_object().unwrap().clone());
            // No provider is registered, so every build fails.
            let mut request =
                ProviderBuildRequest::new("llama_cpp", "hf:o/r:m.gguf").with_params(Some(params));
            request.recipe = true;
            let error = backend.contract_info(request).await.unwrap_err();
            let failure =
                querymt_remote::peer_recipe_failure(&LLMError::from_payload(error.to_payload()));
            assert_eq!(
                failure.map(|failure| failure.code),
                missing.then(|| "recipe_not_downloaded".into()),
                "{options}"
            );
        }
    }

    /// The options of the node's profile are for the profile's own model: another model, another
    /// provider and a recipe (also of the profile's own weights) run without them.
    #[tokio::test]
    async fn profile_options_reach_only_the_profiles_own_model() {
        let (fixture, _dir) = crate::test_helpers::fixtures::test_agent_config().await;
        let profile = querymt::LLMParams::new()
            .provider("llama_cpp")
            .model("hf:o/r:m.gguf")
            .parameter("shards", serde_json::json!(["hf:o/r:engram.gguf_file"]))
            .parameter("mmproj_path", "hf:o/r:mmproj.gguf")
            .parameter("mmproj_use_gpu", false);
        let config = querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder::new(
            fixture.provider.plugin_registry(),
            Arc::new(
                querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect(
                    ":memory:".into(),
                )
                .await
                .unwrap(),
            ),
            profile,
        )
        .build();
        let backend = AgentConfigProviderBackend {
            config: Arc::new(config),
            models: Some(Arc::new(StubRecipes)),
        };
        let own = backend
            .host_default_params("llama_cpp", "hf:o/r:m.gguf")
            .expect("the profile's own model keeps its options");
        assert_eq!(own["shards"][0], "hf:o/r:engram.gguf_file");
        assert_eq!(own["mmproj_use_gpu"], false);
        assert_eq!(
            backend.host_default_params("llama_cpp", "hf:o/q:m.gguf"),
            None
        );
        assert_eq!(backend.host_default_params("openai", "hf:o/r:m.gguf"), None);
        let resolved = backend
            .resolve_model("llama_cpp", "recipe:r", None)
            .await
            .unwrap();
        assert_eq!(resolved.model, "hf:o/r:m.gguf");
        assert!(resolved.recipe, "no host defaults come under a recipe");
    }

    #[tokio::test]
    async fn a_model_that_is_not_a_recipe_is_untouched() {
        let (backend, _dir) = recipe_backend().await;
        let request = serde_json::json!({"temperature": 0.25});
        let resolved = backend
            .resolve_model("llama_cpp", "hf:o/r:m.gguf", Some(&request))
            .await
            .unwrap();
        assert_eq!(resolved.model, "hf:o/r:m.gguf");
        assert_eq!(resolved.params, Some(request));
        // A node without recipe resolution runs the name as it is, which no provider has.
        let (config, _dir) = crate::test_helpers::fixtures::test_agent_config().await;
        let plain = AgentConfigProviderBackend {
            config,
            models: None,
        };
        let resolved = plain
            .resolve_model("llama_cpp", "recipe:r", None)
            .await
            .unwrap();
        assert_eq!(resolved.model, "recipe:r");
        assert_eq!(resolved.params, None);
    }

    #[tokio::test]
    async fn each_recipe_failure_keeps_its_code_and_detail_for_the_peer() {
        let (backend, _dir) = recipe_backend().await;
        for (code, key, detail) in [
            ("recipe_unknown", "recipe", serde_json::json!("gone")),
            (
                "recipe_variant_unknown",
                "variants",
                serde_json::json!(["fast", "slow"]),
            ),
            (
                "recipe_not_downloaded",
                "missing_bytes",
                serde_json::json!(1000),
            ),
            (
                "recipe_not_supported",
                "option",
                serde_json::json!("dspark_window"),
            ),
            (
                "provider_not_trusted",
                "artifact",
                serde_json::json!("oci://x"),
            ),
        ] {
            let error = backend
                .resolve_model("llama_cpp", &format!("recipe:{code}"), None)
                .await
                .unwrap_err();
            let known = (code != "recipe_unknown").then_some("hf:o/r:m.gguf");
            assert_eq!(error.model.as_deref(), known, "what the grant is judged by");
            let error = error.error;
            // Across the wire, as the requesting node reads it.
            let wire = rmp_serde::to_vec_named(&error).unwrap();
            let error: RemoteProviderHostError = rmp_serde::from_slice(&wire).unwrap();
            let failure =
                querymt_remote::peer_recipe_failure(&LLMError::from_payload(error.to_payload()))
                    .unwrap_or_else(|| panic!("{code} is a recipe failure"));
            assert_eq!(failure.code, code);
            assert_eq!(failure.detail[key], detail, "{code}");
            assert_eq!(failure.message, format!("refused: {code}"));
        }
    }

    async fn scope_status(
        store: &dyn QuotaStore,
        key: &PeerGrantKey,
        scope: &QuotaScope,
        now: i64,
    ) -> querymt_remote::peer_access::quota::QuotaStatus {
        store
            .access_snapshot(key, now)
            .await
            .unwrap()
            .1
            .into_iter()
            .find(|status| &status.scope == scope)
            .unwrap()
    }

    async fn finite_quota_fixture(
        tokens: i64,
    ) -> (
        tempfile::TempDir,
        Arc<querymt_remote::MeshAccessStore>,
        PeerGrantKey,
        QuotaScope,
        Uuid,
        i64,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(querymt_remote::MeshAccessStore::new(
            querymt_remote::MeshStateStore::shared(&dir.path().join("mesh_state.json")).unwrap(),
        ));
        let key = PeerGrantKey {
            host: NodeId::from_peer_id(libp2p::PeerId::random()),
            peer: NodeId::from_peer_id(libp2p::PeerId::random()),
        };
        let grant = store
            .replace_grant(
                &key,
                Uuid::nil(),
                PeerGrant::Custom {
                    sessions: true,
                    filesystem: false,
                    shell: false,
                    providers: vec![ProviderGrant {
                        provider_id: "fixture".into(),
                        models: ModelSelection::All,
                    }],
                },
            )
            .await
            .unwrap();
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let scope = QuotaScope {
            provider_id: "fixture".into(),
            model_id: None,
        };
        let revision = store
            .edit_quota(
                &key,
                grant.revision,
                &scope,
                QuotaEdit::Reconfigure(QuotaLimit::Finite {
                    tokens,
                    window: QuotaWindow::Manual,
                }),
                now,
            )
            .await
            .unwrap();
        (dir, store, key, scope, revision, now)
    }

    struct HttpFixture {
        url: String,
        supports_max_tokens: bool,
        key_resolver: Arc<dyn querymt::auth::ApiKeyResolver>,
    }

    impl querymt::plugin::LLMProviderFactory for HttpFixture {
        fn name(&self) -> &str {
            "fixture"
        }

        fn config_schema(&self) -> String {
            r#"{"type":"object","properties":{"model":{},"max_tokens":{},"system":{}}}"#.into()
        }

        fn from_config(&self, config: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
            let config: serde_json::Value = serde_json::from_str(config)?;
            Ok(Box::new(Self {
                url: self.url.clone(),
                supports_max_tokens: config["model"] == "known",
                key_resolver: self.key_resolver.clone(),
            }))
        }

        fn list_models<'a>(
            &'a self,
            _: &str,
        ) -> querymt::plugin::Fut<'a, Result<Vec<String>, LLMError>> {
            Box::pin(async { Ok(vec!["known".into(), "missing".into()]) })
        }
    }

    #[async_trait]
    impl ChatProvider for HttpFixture {
        fn capabilities(&self) -> querymt::chat::ChatCapabilities {
            let mut caps = querymt::chat::ChatCapabilities::default();
            caps.options.max_tokens = self.supports_max_tokens;
            caps
        }

        async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
            let body =
                serde_json::to_vec(&self.capabilities().options.retain_supported(call.options))?;
            let response = reqwest::Client::builder()
                .no_proxy()
                .build()?
                .post(&self.url)
                .header("content-type", "application/json")
                .timeout(std::time::Duration::from_secs(5))
                .body(body)
                .send()
                .await?
                .error_for_status()?;
            Ok(serde_json::from_slice(&response.bytes().await?)?)
        }
    }

    #[async_trait]
    impl querymt::completion::CompletionProvider for HttpFixture {
        async fn complete(
            &self,
            _: &querymt::completion::CompletionRequest,
        ) -> Result<querymt::completion::CompletionResponse, LLMError> {
            unreachable!("chat-only fixture")
        }
    }

    #[async_trait]
    impl querymt::embedding::EmbeddingProvider for HttpFixture {
        async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
            unreachable!("chat-only fixture")
        }
    }

    impl LLMProvider for HttpFixture {
        fn key_resolver(&self) -> Option<&Arc<dyn querymt::auth::ApiKeyResolver>> {
            Some(&self.key_resolver)
        }
    }

    #[tokio::test]
    #[expect(
        clippy::excessive_nesting,
        reason = "baseline debt; split, do not copy"
    )]
    async fn finite_http_chat_reserves_with_known_and_missing_model_metadata() {
        use axum::{Json, Router, routing::post};
        use querymt::chat::{ChatMessage, GenerationOptions};
        use querymt::plugin::host::PluginRegistry;
        use querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder;
        use querymt_agent_kernel::session::sqlite_storage::SqliteStorage;

        // Configure the on-disk models.dev lookup in a dedicated process; changing
        // the environment in this test process would race unrelated tests.
        const CHILD: &str = "QMT_RUNTIME_QUOTA_HTTP_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("models.dev.json"),
                r#"{"providers":{"fixture":{"models":{"known":{"limit":{"context":64}}}}}}"#,
            )
            .unwrap();
            let (_, module) = module_path!().split_once("::").unwrap();
            let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
            command
                .arg("--exact")
                .arg(format!(
                    "{module}::finite_http_chat_reserves_with_known_and_missing_model_metadata"
                ))
                .arg("--nocapture")
                .env(CHILD, "1")
                .env("QMT_PROVIDER_CACHE_DIR", dir.path())
                .kill_on_drop(true);
            let result = tokio::time::timeout(std::time::Duration::from_secs(20), command.output())
                .await
                .unwrap()
                .unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/chat", listener.local_addr().unwrap());
        let (reservations, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let (_dir, store, key, scope, mut revision, now) = finite_quota_fixture(5).await;
        let server = tokio::spawn({
            let (store, key, scope) = (store.clone(), key.clone(), scope.clone());
            async move {
                let router = Router::new().route(
                    "/chat",
                    post(move |Json(options): Json<GenerationOptions>| {
                        let (store, key, scope, reservations) = (
                            store.clone(),
                            key.clone(),
                            scope.clone(),
                            reservations.clone(),
                        );
                        async move {
                            let status = scope_status(store.as_ref(), &key, &scope, now).await;
                            reservations
                                .send((options.max_tokens, status.reserved_tokens))
                                .unwrap();
                            Json(ChatOutput::from_projections(
                                None,
                                Some("hello".into()),
                                None,
                                Some(querymt::Usage {
                                    input_tokens: 125,
                                    output_tokens: 37,
                                    ..Default::default()
                                }),
                                Some(FinishReason::Stop),
                            ))
                        }
                    }),
                );
                axum::serve(listener, router).await.unwrap();
            }
        });

        let registry = Arc::new(PluginRegistry::empty());
        registry.register_static(Arc::new(HttpFixture {
            url,
            supports_max_tokens: false,
            key_resolver: Arc::new(querymt::auth::StaticKeyResolver::new("fixture")),
        }));
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let peer = PeerTurn::test_peer(
            key.clone(),
            store.grant(&key).await.unwrap().grant,
            store.clone(),
        );
        let messages = [ChatMessage::user().text("Count this prompt").build()];
        let call =
            |cap| ChatCall::new(&messages).options(GenerationOptions::NONE.with_max_tokens(cap));

        for (model, fallback, expected_ceiling) in [
            ("known", Some(17), Some(64)),
            ("missing", Some(17), Some(17)),
            ("missing", None, None),
        ] {
            let supports_override = model == "known";
            let call = call(if supports_override { 56 } else { 1 });
            let builder = AgentConfigBuilder::new(
                registry.clone(),
                storage.clone(),
                querymt::LLMParams::new(),
            );
            let builder = if let Some(fallback) = fallback {
                builder
                    .with_middleware(querymt_agent_kernel::test_utils::FallbackSize::of(fallback))
            } else {
                builder
            };
            let config = Arc::new(builder.build());
            assert_eq!(config.fallback_context_tokens(), fallback);
            let backend = provider_backend_from_config(config.clone());
            let params = serde_json::json!({"max_tokens": 32, "system": "Be brief"});
            let request = ProviderBuildRequest {
                provider_name: "fixture".into(),
                model: model.into(),
                params: Some(params.clone()),
                recipe: false,
            };
            let (_, direct) = backend.prepare_chat(request.clone(), &call).await.unwrap();
            let prompt = 11; // 5 user text tokens, 4 message framing, 2 configured system.
            let cap = if supports_override { 56 } else { 32 };
            assert_eq!(direct.prompt_tokens, prompt);
            assert_eq!(
                direct.reserved_tokens,
                expected_ceiling.map_or(prompt + cap, |limit| limit.min(prompt + cap))
            );
            if fallback.is_none() {
                let (_, default_cap) = backend
                    .prepare_chat(request, &ChatCall::new(&messages))
                    .await
                    .unwrap();
                assert_eq!(default_cap.reserved_tokens, default_cap.prompt_tokens + 32);
            }

            let snapshot = config
                .provider
                .build_local_provider_snapshot(
                    ProviderRequest::new("fixture", model).with_params(Some(&params)),
                )
                .await
                .unwrap();
            let inputs = snapshot.quota_inputs(config.fallback_context_tokens());
            let hosted = hosted_provider(
                snapshot.provider,
                &peer,
                store.clone(),
                ("fixture".into(), model.into()),
                inputs,
            );
            let basis = querymt_agent_services::accounting::resolve_billing_basis(
                "fixture",
                model,
                hosted.key_resolver().is_some(),
            );
            assert_eq!(basis.billing, querymt::providers::BillingClass::Excluded);
            assert!(basis.pricing.is_none());
            let output = hosted.chat(&call).await.unwrap();
            assert_eq!(output.text().as_deref(), Some("hello"));
            assert_eq!(output.finish_reason, Some(FinishReason::Stop));
            assert_eq!(
                seen.try_recv().unwrap(),
                (supports_override.then_some(56), direct.reserved_tokens)
            );
            let status = scope_status(store.as_ref(), &key, &scope, now).await;
            assert_eq!(
                (
                    status.known_tokens,
                    status.estimated_tokens,
                    status.reserved_tokens
                ),
                (162, 0, 0)
            );
            assert!(matches!(hosted.chat(&call).await,
                Err(LLMError::ProviderResponseError(error)) if error.code() == Some("mesh_quota_exhausted")));
            assert!(seen.try_recv().is_err());
            revision = store
                .edit_quota(&key, revision, &scope, QuotaEdit::Reset, now)
                .await
                .unwrap();
        }
        server.abort();
    }

    type ImageObservation = ((u32, u32), usize, Option<u32>);

    #[derive(Clone)]
    struct ImageProbe {
        implementation: &'static str,
        observation: Arc<std::sync::Mutex<Vec<ImageObservation>>>,
    }

    impl querymt::plugin::LLMProviderFactory for ImageProbe {
        fn name(&self) -> &str {
            self.implementation
        }
        fn config_schema(&self) -> String {
            "{}".into()
        }
        fn from_config(&self, _: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
            Ok(Box::new(self.clone()))
        }
        fn list_models<'a>(
            &'a self,
            _: &str,
        ) -> querymt::plugin::Fut<'a, Result<Vec<String>, LLMError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    #[async_trait]
    impl ChatProvider for ImageProbe {
        async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
            use querymt::chat::MediaSource;
            let parts = call.messages[0].input().unwrap();
            let images: Vec<_> = parts
                .iter()
                .filter_map(|part| part.as_attachment())
                .collect();
            assert_eq!(images.len(), 1);
            let MediaSource::Inline { data } = images[0].source() else {
                panic!("expected inline PNG");
            };
            let dimensions = querymt_agent_services::test_helpers::image_dimensions(data);
            let labels = parts
                .iter()
                .filter_map(|part| part.as_text())
                .filter(|text| text.starts_with("[Image shown at "))
                .count();
            self.observation
                .lock()
                .unwrap()
                .push((dimensions, labels, call.options.max_tokens));
            Ok(ChatOutput::default())
        }
        async fn chat_stream(&self, call: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
            self.chat(call).await?;
            Ok(terminal_stream(3, 1))
        }
    }

    #[async_trait]
    impl querymt::completion::CompletionProvider for ImageProbe {
        async fn complete(
            &self,
            _: &querymt::completion::CompletionRequest,
        ) -> Result<querymt::completion::CompletionResponse, LLMError> {
            unreachable!("chat-only fixture")
        }
    }

    #[async_trait]
    impl querymt::embedding::EmbeddingProvider for ImageProbe {
        async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
            unreachable!("chat-only fixture")
        }
    }

    impl LLMProvider for ImageProbe {}

    #[tokio::test]
    async fn hosted_chat_projects_images_using_the_resolved_factory() {
        use querymt::chat::{
            ChatInputPart, ChatMessage, GenerationOptions, MediaKind, MediaPart, MediaSource,
        };
        use querymt::plugin::host::PluginRegistry;
        use querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder;
        use querymt_agent_kernel::session::sqlite_storage::SqliteStorage;
        let registry = Arc::new(PluginRegistry::empty());
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let config = Arc::new(
            AgentConfigBuilder::new(registry.clone(), storage, querymt::LLMParams::new()).build(),
        );
        let backend = provider_backend_from_config(config);
        let mut message = ChatMessage::user()
            .text("Summarize the synthetic picture")
            .build();
        message.push_input_part(ChatInputPart::attachment(
            MediaPart::new(
                MediaKind::Image,
                Some("image/png".parse().unwrap()),
                MediaSource::Inline {
                    data: querymt_agent_services::test_helpers::synthetic_png(3886, 900),
                },
            )
            .unwrap(),
        ));
        let messages = [message];
        let call = ChatCall::new(&messages).options(GenerationOptions::NONE.with_max_tokens(67));
        for (alias, implementation, expected) in [
            ("anthropic", "anthropic", ((2576, 597), 1)),
            ("claude-fixture", "anthropic", ((2576, 597), 1)),
            ("unrelated-fixture", "openai", ((3886, 900), 0)),
        ] {
            let observation = Arc::new(std::sync::Mutex::new(Vec::new()));
            registry.register_static_as(
                alias,
                Arc::new(ImageProbe {
                    implementation,
                    observation: observation.clone(),
                }),
            );
            let request = ProviderBuildRequest::new(alias, "claude-opus-5-6");
            let (provider, _) = backend.prepare_chat(request.clone(), &call).await.unwrap();
            provider.chat(&call).await.unwrap();
            let provider = backend.build_provider(request).await.unwrap();
            let mut stream = provider.chat_stream(&call).await.unwrap();
            assert!(stream.next().await.is_some());
            assert_eq!(
                *observation.lock().unwrap(),
                [(expected.0, expected.1, Some(67)); 2],
                "{alias} via {implementation}"
            );
        }
    }

    struct ScriptedStream(std::sync::Mutex<Option<Result<ChatStream, LLMError>>>);

    #[async_trait]
    impl ChatProvider for ScriptedStream {
        async fn chat(&self, _: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
            panic!("only streaming calls are expected")
        }

        async fn chat_stream(&self, _: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
            self.0.lock().unwrap().take().expect("one upstream call")
        }
    }

    #[async_trait]
    impl querymt::completion::CompletionProvider for ScriptedStream {
        async fn complete(
            &self,
            _: &querymt::completion::CompletionRequest,
        ) -> Result<querymt::completion::CompletionResponse, LLMError> {
            panic!("only streaming calls are expected")
        }
    }

    #[async_trait]
    impl querymt::embedding::EmbeddingProvider for ScriptedStream {
        async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
            panic!("only streaming calls are expected")
        }
    }

    impl LLMProvider for ScriptedStream {}

    fn hosted_stream(
        stream: Result<ChatStream, LLMError>,
        key: &PeerGrantKey,
        store: Arc<dyn QuotaStore>,
    ) -> querymt_remote::MeteredProvider {
        querymt_remote::MeteredProvider::hosted(
            Arc::new(ScriptedStream(std::sync::Mutex::new(Some(stream)))),
            store,
            key.clone(),
            ("fixture".into(), "model".into()),
            |_| QuotaEstimate {
                reserved_tokens: 10,
                prompt_tokens: 2,
            },
        )
    }

    fn terminal_stream(input_tokens: u32, output_tokens: u32) -> ChatStream {
        Box::pin(futures_util::stream::iter([
            Ok(StreamChunk::Usage(querymt::Usage {
                input_tokens,
                output_tokens,
                ..Default::default()
            })),
            Ok(StreamChunk::Done {
                finish_reason: FinishReason::Stop,
            }),
        ]))
    }

    async fn assert_done(stream: &mut ChatStream) {
        let terminal = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
            .await
            .expect("terminal chunk");
        assert!(matches!(
            terminal,
            Some(Ok(StreamChunk::Done {
                finish_reason: FinishReason::Stop
            }))
        ));
        assert!(stream.next().await.is_none());
    }

    async fn assert_exhausted(provider: &querymt_remote::MeteredProvider) {
        assert!(matches!(provider.chat_stream(&ChatCall::new(&[])).await,
            Err(LLMError::ProviderResponseError(failure)) if failure.code() == Some("mesh_quota_exhausted")));
    }

    #[tokio::test]
    async fn hosted_stream_settles_usage_only_after_terminal_chunk() {
        let (_dir, store, key, scope, _, now) = finite_quota_fixture(16).await;
        let usage = querymt::Usage {
            input_tokens: 4,
            output_tokens: 3,
            ..Default::default()
        };
        let provider = hosted_stream(Ok(terminal_stream(4, 3)), &key, store.clone());
        let mut stream = provider.chat_stream(&ChatCall::new(&[])).await.unwrap();

        assert!(
            matches!(stream.next().await, Some(Ok(StreamChunk::Usage(actual))) if actual == usage)
        );
        let ongoing = scope_status(store.as_ref(), &key, &scope, now).await;
        assert_eq!((ongoing.known_tokens, ongoing.reserved_tokens), (0, 10));
        assert!(matches!(
            stream.next().await,
            Some(Ok(StreamChunk::Done {
                finish_reason: FinishReason::Stop
            }))
        ));
        let settled = scope_status(store.as_ref(), &key, &scope, now).await;
        assert_eq!(
            (
                settled.known_tokens,
                settled.estimated_tokens,
                settled.reserved_tokens
            ),
            (7, 0, 0)
        );
        assert!(stream.next().await.is_none());
        assert_eq!(
            scope_status(store.as_ref(), &key, &scope, now).await,
            settled,
            "EOF must not settle a second time"
        );
    }

    #[tokio::test]
    async fn hosted_stream_charges_estimate_when_upstream_does_not_report_terminal_usage() {
        let (_dir, store, key, scope, _, now) = finite_quota_fixture(32).await;
        let provider_error = || LLMError::NotImplemented("fixture upstream error".into());
        let partial_usage = || {
            Ok(StreamChunk::Usage(querymt::Usage {
                input_tokens: 2,
                ..Default::default()
            }))
        };
        let eof = hosted_stream(
            Ok(Box::pin(futures_util::stream::iter([partial_usage()]))),
            &key,
            store.clone(),
        );
        let mut stream = eof.chat_stream(&ChatCall::new(&[])).await.unwrap();
        assert!(matches!(
            stream.next().await,
            Some(Ok(StreamChunk::Usage(_)))
        ));
        assert!(stream.next().await.is_none());
        let after_eof = scope_status(store.as_ref(), &key, &scope, now).await;
        assert_eq!(
            (
                after_eof.known_tokens,
                after_eof.estimated_tokens,
                after_eof.reserved_tokens
            ),
            (0, 10, 0)
        );

        let midstream = hosted_stream(
            Ok(Box::pin(futures_util::stream::iter([
                partial_usage(),
                Err(provider_error()),
            ]))),
            &key,
            store.clone(),
        );
        let mut stream = midstream.chat_stream(&ChatCall::new(&[])).await.unwrap();
        assert!(matches!(
            stream.next().await,
            Some(Ok(StreamChunk::Usage(_)))
        ));
        assert!(
            matches!(stream.next().await, Some(Err(LLMError::NotImplemented(message))) if message == "fixture upstream error")
        );
        let after_error = scope_status(store.as_ref(), &key, &scope, now).await;
        assert_eq!(
            (
                after_error.known_tokens,
                after_error.estimated_tokens,
                after_error.reserved_tokens
            ),
            (0, 20, 0)
        );

        let startup = hosted_stream(Err(provider_error()), &key, store.clone());
        assert!(
            matches!(startup.chat_stream(&ChatCall::new(&[])).await, Err(LLMError::NotImplemented(message)) if message == "fixture upstream error")
        );
        let after_startup = scope_status(store.as_ref(), &key, &scope, now).await;
        assert_eq!(
            (
                after_startup.known_tokens,
                after_startup.estimated_tokens,
                after_startup.reserved_tokens
            ),
            (0, 30, 0)
        );
    }

    #[tokio::test]
    async fn hosted_overshoot_delivers_terminal_and_only_blocks_new_attempts_until_raised() {
        let (_dir, store, key, scope, revision, now) = finite_quota_fixture(16).await;
        let call = ChatCall::new(&[]);
        let first = hosted_stream(Ok(terminal_stream(12, 6)), &key, store.clone());
        let held = hosted_stream(Ok(terminal_stream(4, 3)), &key, store.clone());
        let next = hosted_stream(Ok(terminal_stream(1, 1)), &key, store.clone());
        let mut first = first.chat_stream(&call).await.unwrap();
        // Six tokens remain, so the second estimate of ten can still be reserved.
        let mut held = held.chat_stream(&call).await.unwrap();
        assert!(matches!(
            first.next().await,
            Some(Ok(StreamChunk::Usage(_)))
        ));
        assert_done(&mut first).await;
        let charged = scope_status(store.as_ref(), &key, &scope, now).await;
        assert_eq!((charged.known_tokens, charged.reserved_tokens), (18, 10));
        assert_exhausted(&next).await;

        assert!(matches!(held.next().await, Some(Ok(StreamChunk::Usage(_)))));
        assert_done(&mut held).await;
        let settled = scope_status(store.as_ref(), &key, &scope, now).await;
        assert_eq!((settled.known_tokens, settled.reserved_tokens), (25, 0));
        assert_exhausted(&next).await;

        store
            .edit_quota(
                &key,
                revision,
                &scope,
                QuotaEdit::Update(QuotaLimit::Finite {
                    tokens: 26,
                    window: QuotaWindow::Manual,
                }),
                now,
            )
            .await
            .unwrap();
        let mut next = next.chat_stream(&call).await.unwrap();
        assert!(matches!(next.next().await, Some(Ok(StreamChunk::Usage(_)))));
        assert_done(&mut next).await;
        assert_eq!(
            scope_status(store.as_ref(), &key, &scope, now)
                .await
                .known_tokens,
            27
        );
    }

    #[tokio::test]
    async fn hosted_stream_drop_cancels_upstream_and_charges_estimate() {
        let (_dir, store, key, scope, _, now) = finite_quota_fixture(16).await;
        let (upstream, dropped) = tokio::sync::oneshot::channel::<()>();
        let stream = futures_util::stream::once(async move {
            let _upstream = upstream;
            std::future::pending().await
        });
        let provider = hosted_stream(Ok(Box::pin(stream)), &key, store.clone());
        let mut stream = provider.chat_stream(&ChatCall::new(&[])).await.unwrap();
        assert!(futures_util::poll!(stream.next()).is_pending());
        assert_eq!(
            scope_status(store.as_ref(), &key, &scope, now)
                .await
                .reserved_tokens,
            10
        );
        drop(stream);
        tokio::time::timeout(std::time::Duration::from_secs(5), dropped)
            .await
            .unwrap()
            .unwrap_err();
        let status = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let status = scope_status(store.as_ref(), &key, &scope, now).await;
                if status.reserved_tokens == 0 {
                    break status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!((status.known_tokens, status.estimated_tokens), (0, 10));
    }

    #[tokio::test]
    async fn held_stream_survives_lowered_cap_and_reset_readmits_new_work() {
        let (_dir, store, key, scope, revision, now) = finite_quota_fixture(16).await;
        let call = ChatCall::new(&[]);
        let (finish, wait) = tokio::sync::oneshot::channel();
        let upstream = futures_util::stream::once(async {
            wait.await.unwrap();
            Ok(StreamChunk::Done {
                finish_reason: FinishReason::Stop,
            })
        });
        let provider = hosted_stream(Ok(Box::pin(upstream)), &key, store.clone());
        let next = hosted_stream(Ok(terminal_stream(1, 1)), &key, store.clone());
        let mut stream = provider.chat_stream(&call).await.unwrap();
        let mut pending = stream.next();
        assert!(futures_util::poll!(&mut pending).is_pending());
        let revision = store
            .edit_quota(
                &key,
                revision,
                &scope,
                QuotaEdit::Update(QuotaLimit::Finite {
                    tokens: 5,
                    window: QuotaWindow::Manual,
                }),
                now,
            )
            .await
            .unwrap();
        assert_exhausted(&next).await;

        finish.send(()).unwrap();
        assert!(matches!(
            tokio::time::timeout(std::time::Duration::from_secs(5), pending)
                .await
                .unwrap(),
            Some(Ok(StreamChunk::Done {
                finish_reason: FinishReason::Stop
            }))
        ));
        let status = scope_status(store.as_ref(), &key, &scope, now).await;
        assert_eq!((status.reserved_tokens, status.estimated_tokens), (0, 10));
        assert_exhausted(&next).await;

        store
            .edit_quota(&key, revision, &scope, QuotaEdit::Reset, now)
            .await
            .unwrap();
        let mut next = next.chat_stream(&call).await.unwrap();
        assert!(matches!(next.next().await, Some(Ok(StreamChunk::Usage(_)))));
        assert_done(&mut next).await;
        let status = scope_status(store.as_ref(), &key, &scope, now).await;
        assert_eq!((status.known_tokens, status.estimated_tokens), (2, 0));
    }

    #[tokio::test]
    async fn hosted_stream_revocation_wakes_a_pending_read_and_charges_estimate() {
        use std::time::Duration;

        let (_dir, store, key, scope, revision, now) = finite_quota_fixture(16).await;
        let upstream = futures_util::stream::iter([Ok(StreamChunk::Text("fixture".into()))])
            .chain(futures_util::stream::pending());
        let provider = hosted_stream(Ok(Box::pin(upstream)), &key, store.clone());
        let mut stream = provider.chat_stream(&ChatCall::new(&[])).await.unwrap();
        assert!(
            matches!(stream.next().await, Some(Ok(StreamChunk::Text(text))) if text == "fixture")
        );
        assert_eq!(
            scope_status(store.as_ref(), &key, &scope, now)
                .await
                .reserved_tokens,
            10
        );
        let mut pending = stream.next();
        assert!(futures_util::poll!(&mut pending).is_pending());

        store
            .replace_grant(&key, revision, PeerGrant::None)
            .await
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .unwrap();
        assert!(
            matches!(result, Some(Err(LLMError::ProviderResponseError(failure))) if failure.code() == Some("mesh_access_denied"))
        );
        assert!(
            matches!(provider.chat_stream(&ChatCall::new(&[])).await, Err(LLMError::ProviderResponseError(failure)) if failure.code() == Some("mesh_access_denied"))
        );

        let settled = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let status = scope_status(store.as_ref(), &key, &scope, now).await;
                if status.reserved_tokens == 0 {
                    break status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("revocation must release the reservation");
        assert_eq!((settled.known_tokens, settled.estimated_tokens), (0, 10));
    }
}
