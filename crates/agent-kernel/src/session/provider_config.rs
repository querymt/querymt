use crate::session::error::SessionError;
use querymt::LLMParams;
use querymt::error::{LLMError, ProviderErrorKind, ProviderFailure};
use querymt::plugin::host::ProviderBinding;
use querymt::provider_config::{
    ProviderConfigBuilder, ResolvedProviderConfig as SharedResolvedProviderConfig,
};
use querymt_agent_services::model_heuristics::{ModelDefaults, OutputCaps};
use serde_json::Value;

pub(crate) enum ProviderConfigMode<'a> {
    Runtime {
        model: &'a str,
        params: Option<&'a Value>,
        api_key_override: Option<&'a str>,
        session_id: &'a str,
    },
    CatalogListing,
}

pub(crate) struct ResolvedProviderConfig {
    pub builder_config: Value,
    pub pruned_config_str: String,
    pub generation_settings: crate::agent::utils::genai::GenerationSettings,
    /// Initial output cap and escalation ceiling; `None` when no cap is known.
    pub output_caps: Option<OutputCaps>,
    /// Reasoning effort left in the final (pruned) config, when the provider takes one.
    pub reasoning_effort: Option<querymt::chat::ReasoningEffort>,
    pub pruned_keys: Vec<String>,
    pub use_oauth_resolver: bool,
}

fn missing_credentials_error(provider_name: &str, env_var_name: Option<&str>) -> SessionError {
    let msg = if let Some(env_name) = env_var_name {
        format!(
            "No API key found for provider '{}'. Set {} or run 'qmt auth login {}'",
            provider_name, env_name, provider_name
        )
    } else {
        format!(
            "No credentials found for provider '{}'. Run 'qmt auth login {}'",
            provider_name, provider_name
        )
    };
    SessionError::ProviderError(LLMError::AuthError(msg))
}

pub(crate) async fn resolve_provider_config(
    binding: &ProviderBinding,
    initial_config: &LLMParams,
    mode: ProviderConfigMode<'_>,
) -> Result<ResolvedProviderConfig, SessionError> {
    resolve_with_credentials(
        binding,
        initial_config,
        mode,
        async |source, oauth| match source {
            CredentialLookup::Ambient { name, env } => {
                let preferred = crate::session::provider::preferred_auth_method(name).await;
                crate::session::provider::resolve_api_key_with_preference(
                    name, env, preferred, oauth,
                )
                .await
            }
            CredentialLookup::Scoped(key) => {
                let unreadable = |_| SessionError::Other("Credential store is unreadable".into());
                querymt_utils::secret_store::SecretStore::new_async()
                    .await
                    .map_err(unreadable)?
                    .run(move |store| store.try_get(&key))
                    .await
                    .map_err(unreadable)
            }
        },
    )
    .await
}

enum CredentialLookup<'a> {
    Ambient { name: &'a str, env: Option<&'a str> },
    Scoped(String),
}

async fn resolve_with_credentials(
    binding: &ProviderBinding,
    initial_config: &LLMParams,
    mode: ProviderConfigMode<'_>,
    lookup: impl AsyncFnOnce(CredentialLookup<'_>, &mut bool) -> Result<Option<String>, SessionError>,
) -> Result<ResolvedProviderConfig, SessionError> {
    let mut builder = ProviderConfigBuilder::from_binding(binding);
    let factory = binding.factory.as_ref();
    let provider_name = binding.logical_name.as_str();
    let profile = Some((provider_name, initial_config));
    let openai = ProviderConfigBuilder::uses_openai_credentials(factory);
    let mut use_oauth_resolver = false;
    let mut output_caps = None;
    let mut explicit_key = None;

    match mode {
        ProviderConfigMode::Runtime {
            model,
            params,
            api_key_override,
            session_id,
        } => {
            builder.set("model", model.into());
            explicit_key = api_key_override;
            builder.merge_provider_overrides(
                factory,
                if openai { profile } else { None },
                params.unwrap_or(&Value::Null),
            );

            // Only parse the models.dev cache when it can change the caps.
            let model_info = ModelDefaults::wants_model_info(provider_name, builder.value())
                .then(|| querymt_agent_services::model_info::get_model_info(provider_name, model))
                .flatten();
            // The configured effort picks the starting output cap (`high` and
            // `max` start higher), so it is read from the merged config before
            // schema pruning can drop it.
            let effort = builder
                .value()
                .get("reasoning_effort")
                .and_then(|value| serde_json::from_value(value.clone()).ok());
            let defaults =
                ModelDefaults::for_model(provider_name, factory.name(), model, model_info.as_ref())
                    .with_reasoning_effort(effort);
            // Resolve caps before applying defaults so an explicit `max_tokens`
            // is recognised as its own ceiling.
            output_caps = defaults.output_caps(builder.value());
            defaults.apply_to(builder.value_mut(), session_id);
        }
        ProviderConfigMode::CatalogListing => {
            builder.merge_provider_overrides(factory, profile, &Value::Null);
            if initial_config.provider.as_deref() == Some(provider_name)
                && let Some(model) = initial_config
                    .model
                    .as_deref()
                    .or_else(|| initial_config.custom.as_ref()?.get("model")?.as_str())
            {
                builder.set("model", model.into());
            }
            if factory.as_http().is_none() && !builder.contains_non_empty_str("model") {
                return Err(SessionError::InvalidOperation(format!(
                    "No configured model was found for provider '{}'",
                    provider_name
                )));
            }
        }
    }

    if let Some(http) = factory.as_http() {
        use crate::session::provider::{AuthSource, record_auth_source};
        if builder.no_auth(factory) {
            if let Some(config) = builder.value_mut().as_object_mut() {
                config.remove("api_key");
            }
        } else if let Some(key) = explicit_key {
            record_auth_source(AuthSource::Override);
            builder.set("api_key", key.into());
        } else if builder
            .get_str("api_key")
            .is_some_and(|key| !(if openai { key.trim() } else { key }).is_empty())
        {
            record_auth_source(AuthSource::Config);
        } else if builder.allows_ambient_auth(provider_name, factory) {
            let env = http.api_key_name();
            let source = CredentialLookup::Ambient {
                name: provider_name,
                env: env.as_deref(),
            };
            let key = lookup(source, &mut use_oauth_resolver)
                .await?
                .ok_or_else(|| missing_credentials_error(provider_name, env.as_deref()))?;
            builder.set("api_key", key.into());
        } else if let Some(name) = builder.stored_api_key_name(provider_name, factory) {
            let required = builder.get_str("auth_type") == Some("api_key")
                || builder.allows_ambient_auth("openai", factory);
            match lookup(CredentialLookup::Scoped(name), &mut use_oauth_resolver).await {
                Ok(Some(key)) if !key.trim().is_empty() => {
                    record_auth_source(AuthSource::ApiKey);
                    builder.set("api_key", key.into());
                }
                result if required => {
                    let reason = if result.is_err() {
                        "Could not read the credential store"
                    } else {
                        "No API key found"
                    };
                    let message = format!(
                        "{reason} for provider '{provider_name}'. Set `api_key` for this provider in its configuration."
                    );
                    let error = if matches!(mode, ProviderConfigMode::CatalogListing) {
                        LLMError::ProviderResponseError(Box::new(ProviderFailure::new(
                            ProviderErrorKind::Authentication,
                            message,
                        )))
                    } else {
                        LLMError::AuthError(message)
                    };
                    return Err(error.into());
                }
                _ => {}
            }
        }
    }

    let SharedResolvedProviderConfig {
        full_config,
        pruned_config,
        pruned_config_str,
        pruned_keys,
        ..
    } = builder.prune_for_factory(factory)?;

    // Trust implementation identity, not a logical alias or a custom factory's name.
    // Derive only scalar metadata while the final pruned Value is already available.
    let generation_settings = binding
        .implementation_id
        .as_deref()
        .and_then(|id| id.strip_prefix("oci://ghcr.io/querymt/"))
        .filter(|id| {
            id.strip_prefix(factory.name()).is_some_and(|suffix| {
                suffix.starts_with(':') || suffix.starts_with('@') || suffix.is_empty()
            })
        })
        .map(|_| {
            crate::agent::utils::genai::GenerationSettings::from_config(
                factory.name(),
                &pruned_config,
            )
        })
        .unwrap_or_default();

    let reasoning_effort = pruned_config
        .get("reasoning_effort")
        .and_then(|value| serde_json::from_value(value.clone()).ok());

    Ok(ResolvedProviderConfig {
        builder_config: full_config,
        pruned_config_str,
        generation_settings,
        output_caps,
        reasoning_effort,
        pruned_keys,
        use_oauth_resolver,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt::HTTPLLMProvider;
    use querymt::chat::{ChatOutput, Tool};
    use querymt::completion::{CompletionRequest, CompletionResponse};
    use querymt::error::LLMError;
    use querymt::plugin::host::{PluginRegistry, ProviderBinding};
    use querymt::plugin::{HTTPLLMProviderFactory, LLMProviderFactory};
    #[cfg(test)]
    use std::sync::Arc;

    struct DummyHttpProvider;

    impl querymt::chat::http::HTTPChatProvider for DummyHttpProvider {
        fn prepare_chat_request(
            &self,
            _call: &querymt::chat::ChatCall<'_>,
            _stream: bool,
        ) -> Result<querymt::chat::http::PreparedChatRequest, LLMError> {
            unimplemented!()
        }

        fn parse_chat(
            &self,
            _resp: http::Response<Vec<u8>>,
            _context: serde_json::Value,
        ) -> Result<ChatOutput, LLMError> {
            unimplemented!()
        }
    }

    impl querymt::completion::http::HTTPCompletionProvider for DummyHttpProvider {
        fn complete_request(
            &self,
            _req: &CompletionRequest,
        ) -> Result<http::Request<Vec<u8>>, LLMError> {
            unimplemented!()
        }

        fn parse_complete(
            &self,
            _resp: http::Response<Vec<u8>>,
        ) -> Result<CompletionResponse, LLMError> {
            unimplemented!()
        }
    }

    impl querymt::embedding::http::HTTPEmbeddingProvider for DummyHttpProvider {
        fn embed_request(&self, _inputs: &[String]) -> Result<http::Request<Vec<u8>>, LLMError> {
            unimplemented!()
        }

        fn parse_embed(&self, _resp: http::Response<Vec<u8>>) -> Result<Vec<Vec<f32>>, LLMError> {
            unimplemented!()
        }
    }

    impl HTTPLLMProvider for DummyHttpProvider {
        fn tools(&self) -> Option<&[Tool]> {
            None
        }
    }

    struct DummyFactory {
        name: &'static str,
        api_key_name: Option<String>,
        schema: &'static str,
    }

    impl HTTPLLMProviderFactory for DummyFactory {
        fn name(&self) -> &str {
            self.name
        }

        fn api_key_name(&self) -> Option<String> {
            self.api_key_name.clone()
        }

        fn config_schema(&self) -> String {
            self.schema.to_string()
        }

        fn list_models_request(&self, _cfg: &str) -> Result<http::Request<Vec<u8>>, LLMError> {
            unimplemented!()
        }

        fn parse_list_models(
            &self,
            _resp: http::Response<Vec<u8>>,
        ) -> Result<Vec<String>, LLMError> {
            unimplemented!()
        }

        fn from_config(&self, _cfg: &str) -> Result<Box<dyn HTTPLLMProvider>, LLMError> {
            Ok(Box::new(DummyHttpProvider))
        }
    }

    fn registry_with_provider(config_body: &str) -> PluginRegistry {
        let temp = tempfile::tempdir().expect("tempdir");
        let config_path = temp.path().join("providers.toml");
        std::fs::write(&config_path, config_body).expect("write config");
        let registry = PluginRegistry::from_path(&config_path).expect("registry");
        std::mem::forget(temp);
        registry
    }

    fn binding(registry: &PluginRegistry, factory: Arc<dyn LLMProviderFactory>) -> ProviderBinding {
        ProviderBinding {
            logical_name: "xiaomi".to_string(),
            factory,
            static_config: querymt::provider_config::provider_static_config_json(
                registry, "xiaomi",
            )
            .expect("static config"),
            implementation_id: None,
        }
    }

    fn adapted_factory(
        api_key_name: Option<&str>,
        schema: &'static str,
    ) -> Arc<dyn LLMProviderFactory> {
        Arc::new(querymt::plugin::adapters::HTTPFactoryAdapter::new(
            Arc::new(DummyFactory {
                name: "openai",
                api_key_name: api_key_name.map(str::to_string),
                schema,
            }),
        ))
    }

    fn named_factory(name: &'static str, schema: &'static str) -> Arc<dyn LLMProviderFactory> {
        Arc::new(querymt::plugin::adapters::HTTPFactoryAdapter::new(
            Arc::new(DummyFactory {
                name,
                api_key_name: None,
                schema,
            }),
        ))
    }

    #[tokio::test]
    async fn catalog_listing_merges_static_config_and_preserves_inline_api_key() {
        let registry = registry_with_provider(
            "[[providers]]\nname = \"xiaomi\"\npath = \"dummy\"\n\n[providers.config]\nbase_url = \"https://example.invalid/v1\"\napi_key = \"bogus\"\n",
        );
        let initial = LLMParams::default();
        let factory = adapted_factory(
            Some("OPENAI_API_KEY"),
            r#"{"properties":{"base_url":{},"api_key":{}}}"#,
        );

        let binding = binding(&registry, factory.clone());
        let resolved =
            resolve_provider_config(&binding, &initial, ProviderConfigMode::CatalogListing)
                .await
                .expect("resolved config");

        {
            assert_eq!(
                resolved.builder_config["base_url"],
                "https://example.invalid/v1"
            );
            assert_eq!(resolved.builder_config["api_key"], "bogus");
        }
        assert_eq!(resolved.pruned_keys, Vec::<String>::new());
    }

    #[tokio::test]
    async fn credential_sources_follow_the_selected_endpoint() {
        let factory = adapted_factory(
            Some("OPENAI_API_KEY"),
            r#"{"properties":{"api_key":{},"base_url":{},"model":{}}}"#,
        );
        let mut binding = ProviderBinding {
            logical_name: "openai".into(),
            factory,
            implementation_id: None,
            static_config: serde_json::json!({}),
        };
        let initial = LLMParams::new();
        for custom in [false, true] {
            if custom {
                binding.static_config = serde_json::json!({"base_url":"http://127.0.0.1:8080/v1"});
            }
            for mode in [
                ProviderConfigMode::CatalogListing,
                ProviderConfigMode::Runtime {
                    model: "test",
                    params: None,
                    api_key_override: None,
                    session_id: "test",
                },
            ] {
                let resolved =
                    resolve_with_credentials(&binding, &initial, mode, async |source, oauth| {
                        fixture_credentials(&source, oauth, custom)
                    })
                    .await
                    .unwrap();
                assert_eq!(resolved.use_oauth_resolver, !custom);
                let cfg: Value = serde_json::from_str(&resolved.pruned_config_str).unwrap();
                assert_eq!(
                    cfg.get("api_key").and_then(Value::as_str),
                    (!custom).then_some("oauth-sentinel")
                );
            }
        }
    }

    fn fixture_credentials(
        source: &CredentialLookup<'_>,
        oauth: &mut bool,
        custom: bool,
    ) -> Result<Option<String>, SessionError> {
        match source {
            CredentialLookup::Ambient { env, .. } => {
                assert!(!custom);
                assert_eq!(*env, Some("OPENAI_API_KEY"));
                *oauth = true;
                Ok(Some("oauth-sentinel".into()))
            }
            CredentialLookup::Scoped(_) => {
                assert!(custom);
                Ok(None)
            }
        }
    }

    #[tokio::test]
    async fn scoped_key_diagnostics_follow_the_auth_requirement() {
        for (base, auth, unavailable, expected) in [
            (
                "https://example.invalid/v1",
                "api_key",
                true,
                Some("Could not read the credential store"),
            ),
            (
                "https://example.invalid/v1",
                "api_key",
                false,
                Some("No API key found"),
            ),
            (
                "https://api.openai.com/v1",
                "",
                false,
                Some("No API key found"),
            ),
            ("https://example.invalid/v1", "", true, None),
            ("https://example.invalid/v1", "", false, None),
        ] {
            let binding = ProviderBinding {
                logical_name: "regional".into(),
                factory: adapted_factory(
                    Some("OPENAI_API_KEY"),
                    r#"{"properties":{"api_key":{}}}"#,
                ),
                implementation_id: None,
                static_config: serde_json::json!({"base_url": base, "auth_type": auth}),
            };
            for mode in [
                ProviderConfigMode::CatalogListing,
                ProviderConfigMode::Runtime {
                    model: "test",
                    params: None,
                    api_key_override: None,
                    session_id: "test",
                },
            ] {
                check_scoped_key_diagnostic(&binding, mode, unavailable, expected).await;
            }
        }
    }

    async fn check_scoped_key_diagnostic(
        binding: &ProviderBinding,
        mode: ProviderConfigMode<'_>,
        unavailable: bool,
        expected: Option<&str>,
    ) {
        let fake_store = if unavailable {
            Err(SessionError::Other("fixture error".into()))
        } else {
            Ok(None)
        };
        let catalog = matches!(mode, ProviderConfigMode::CatalogListing);
        let result =
            resolve_with_credentials(binding, &LLMParams::new(), mode, async |source, _| {
                assert!(matches!(source, CredentialLookup::Scoped(_)));
                fake_store
            })
            .await;
        let Some(expected) = expected else {
            assert!(result.unwrap().builder_config.get("api_key").is_none());
            return;
        };
        let message = match result {
            Err(SessionError::ProviderError(LLMError::ProviderResponseError(failure)))
                if catalog =>
            {
                assert_eq!(failure.kind(), ProviderErrorKind::Authentication);
                failure.message().to_owned()
            }
            Err(SessionError::ProviderError(LLMError::AuthError(message))) if !catalog => message,
            _ => panic!("expected a scoped credential diagnostic"),
        };
        assert!(message.contains(expected));
        assert!(message.contains("'regional'") && message.contains("`api_key`"));
        assert!(!message.contains("OPENAI_API_KEY") && !message.contains("fixture error"));
    }

    #[tokio::test]
    async fn request_credentials_follow_the_selected_endpoint() {
        let mut binding = ProviderBinding {
            logical_name: "local".into(),
            factory: adapted_factory(
                Some("OPENAI_API_KEY"),
                r#"{"properties":{"base_url":{},"api_key":{},"model":{},"auth_type":{}}}"#,
            ),
            implementation_id: None,
            static_config: Value::Null,
        };
        let initial = LLMParams::new()
            .provider("local")
            .model("test")
            .base_url("https://example.invalid/a")
            .api_key("profile-only");
        let (_, _, saved) = crate::session::store::extract_llm_config_values(&initial).unwrap();
        assert!(saved.as_ref().unwrap().get("api_key").is_none());
        let custom = "https://example.invalid/b";
        let canonical = "https://api.openai.com/v1/";
        for (base, key, params, override_key, expected) in [
            (
                canonical,
                "binding-key",
                saved.unwrap(),
                None,
                Some("profile-only"),
            ),
            (
                canonical,
                "binding-key",
                serde_json::json!({"base_url": canonical}),
                None,
                Some("binding-key"),
            ),
            (
                custom,
                "binding-key",
                serde_json::json!({"base_url": custom}),
                None,
                Some("binding-key"),
            ),
            (
                custom,
                "binding-key",
                serde_json::json!({"base_url": custom, "api_key":"session-only"}),
                None,
                Some("session-only"),
            ),
            (
                custom,
                "binding-key",
                serde_json::json!({"base_url": custom}),
                Some("override-key"),
                Some("override-key"),
            ),
            (
                custom,
                "binding-key",
                serde_json::json!({"base_url": custom, "auth_type":"none"}),
                None,
                None,
            ),
            (
                custom,
                "binding-key",
                serde_json::json!({"base_url":"https://example.invalid/another"}),
                None,
                None,
            ),
            (
                custom,
                " \t",
                serde_json::json!({"base_url": custom}),
                None,
                Some("stored-key"),
            ),
        ] {
            binding.static_config = serde_json::json!({"base_url": base, "api_key":key});
            let mode = ProviderConfigMode::Runtime {
                model: "alternate",
                params: Some(&params),
                api_key_override: override_key,
                session_id: "test",
            };
            let resolved = resolve_with_credentials(&binding, &initial, mode, async |source, _| {
                assert!(matches!(source, CredentialLookup::Scoped(_)));
                Ok(key.trim().is_empty().then(|| "stored-key".into()))
            })
            .await
            .unwrap();
            let cfg: Value = serde_json::from_str(&resolved.pruned_config_str).unwrap();
            assert_eq!(
                cfg["base_url"].as_str(),
                params["base_url"].as_str().or(initial.base_url.as_deref())
            );
            assert_eq!(cfg.get("api_key").and_then(Value::as_str), expected);
        }
    }

    #[tokio::test]
    async fn catalog_listing_applies_active_base_url_override() {
        let registry = registry_with_provider(
            "[[providers]]\nname = \"xiaomi\"\npath = \"dummy\"\n\n[providers.config]\nbase_url = \"https://example.invalid/v1\"\napi_key = \"bogus\"\n",
        );
        let initial = LLMParams::default()
            .provider("xiaomi")
            .base_url("https://override.invalid/v1");
        let factory = adapted_factory(
            Some("OPENAI_API_KEY"),
            r#"{"properties":{"base_url":{},"api_key":{}}}"#,
        );

        {
            let binding = binding(&registry, factory.clone());
            let resolved =
                resolve_provider_config(&binding, &initial, ProviderConfigMode::CatalogListing)
                    .await
                    .expect("resolved config");

            assert_eq!(
                resolved.builder_config["base_url"],
                "https://override.invalid/v1"
            );
            assert_eq!(resolved.builder_config.get("api_key"), None);
            assert!(!resolved.use_oauth_resolver);
        }
    }

    #[tokio::test]
    async fn genai_settings_follow_binding_session_defaults_and_schema_pruning() {
        use opentelemetry::Value;
        use querymt_agent_services::tools::trace_support::genai_trace::{
            assert_private, attr, capture,
        };
        let registry = registry_with_provider("providers = []");
        let factory = adapted_factory(
            Some("UNUSED_TEST_KEY"),
            r#"{"type":"object","properties":{"model":{"type":"string"},"api_key":{"type":"string"},"max_tokens":{"type":"integer"},"temperature":{"type":"number"},"reasoning_effort":{"type":"string"}},"additionalProperties":false}"#,
        );
        for binding_max in [None, Some(1234)] {
            let mut binding = binding(&registry, factory.clone());
            binding.logical_name = "anthropic".into();
            binding.implementation_id = Some("oci://ghcr.io/querymt/openai:latest".into());
            binding.static_config =
                serde_json::json!({"api_key":"SECRET_ARGUMENT", "temperature":0.25});
            if let Some(max) = binding_max {
                binding.static_config["max_tokens"] = max.into();
            }
            let params =
                serde_json::json!({"temperature":0.5, "top_p":0.75, "reasoning_effort":"high"});
            let resolved = resolve_provider_config(
                &binding,
                &LLMParams::new(),
                ProviderConfigMode::Runtime {
                    model: "claude-test",
                    params: Some(&params),
                    api_key_override: None,
                    session_id: "test",
                },
            )
            .await
            .unwrap();
            let config: serde_json::Value =
                serde_json::from_str(&resolved.pruned_config_str).unwrap();
            assert_eq!(config["temperature"], 0.5);
            assert!(config.get("top_p").is_none());
            let max = binding_max.unwrap_or(32_000);
            assert_eq!(config["max_tokens"], max);
            // Unknown model: 32k default for both; explicit config is its own ceiling.
            let expected = u32::try_from(max).unwrap();
            assert_eq!(
                resolved.output_caps,
                Some(OutputCaps {
                    initial: expected,
                    ceiling: expected,
                })
            );
            let (_, spans) = capture(async {
                let span = tracing::info_span!("resolved-settings");
                resolved.generation_settings.record(&span);
            })
            .await;
            assert_eq!(
                attr(&spans[0], "gen_ai.request.max_tokens"),
                Some(&Value::I64(max))
            );
            assert_eq!(
                attr(&spans[0], "gen_ai.request.temperature"),
                Some(&Value::F64(0.5))
            );
            assert!(attr(&spans[0], "gen_ai.request.top_p").is_none());
            assert_eq!(
                attr(&spans[0], "gen_ai.request.reasoning.level"),
                Some(&Value::from("high"))
            );
            assert_private(&spans);
        }
    }

    #[tokio::test]
    async fn genai_reasoning_effort_is_omitted_after_schema_pruning() {
        use querymt_agent_services::tools::trace_support::genai_trace::{
            assert_private, attr, capture,
        };
        let registry = registry_with_provider("providers = []");
        let factory = adapted_factory(None, r#"{"properties":{"model":{},"api_key":{}}}"#);
        let mut binding = binding(&registry, factory);
        binding.implementation_id = Some("oci://ghcr.io/querymt/openai:latest".into());
        binding.static_config =
            serde_json::json!({"api_key":"SECRET_ARGUMENT", "reasoning_effort":"high"});
        let resolved = resolve_provider_config(
            &binding,
            &LLMParams::new(),
            ProviderConfigMode::Runtime {
                model: "test",
                params: None,
                api_key_override: None,
                session_id: "test",
            },
        )
        .await
        .unwrap();
        let config: serde_json::Value = serde_json::from_str(&resolved.pruned_config_str).unwrap();
        assert!(config.get("reasoning_effort").is_none());
        // No max_tokens source for a non-Anthropic provider: nothing to escalate.
        assert_eq!(resolved.output_caps, None);
        let (_, spans) = capture(async {
            let span = tracing::info_span!("resolved-settings");
            resolved.generation_settings.record(&span);
        })
        .await;
        assert!(attr(&spans[0], "gen_ai.request.reasoning.level").is_none());
        assert_private(&spans);
    }

    #[tokio::test]
    async fn provider_with_another_configured_name() {
        let registry = registry_with_provider("providers = []");
        let schema = r#"{"type":"object","properties":{"model":{},"api_key":{},"temperature":{},"top_p":{},"top_k":{}}}"#;
        for (factory_name, expect_temperature) in [("llama_cpp", false), ("openai", true)] {
            let mut binding = binding(&registry, named_factory(factory_name, schema));
            binding.logical_name = "local".into();
            binding.static_config = serde_json::json!({});
            let resolved = resolve_provider_config(
                &binding,
                &LLMParams::new(),
                ProviderConfigMode::Runtime {
                    model: "qwen-2.5-coder",
                    params: None,
                    api_key_override: Some("unused"),
                    session_id: "test",
                },
            )
            .await
            .unwrap();
            let config: serde_json::Value =
                serde_json::from_str(&resolved.pruned_config_str).unwrap();
            assert_eq!(
                config.get("temperature").is_some(),
                expect_temperature,
                "{factory_name}: {config}"
            );
            if !expect_temperature {
                assert!(config.get("top_p").is_none());
                assert!(config.get("top_k").is_none());
            }
        }
    }

    #[tokio::test]
    async fn non_openai_runtime_keeps_binding_address_and_whitespace_key() {
        let binding = ProviderBinding {
            logical_name: "fixture".into(),
            factory: Arc::new(querymt::plugin::adapters::HTTPFactoryAdapter::new(
                Arc::new(DummyFactory {
                    name: "fixture",
                    api_key_name: Some("FIXTURE_API_KEY".into()),
                    schema: r#"{"properties":{"api_key":{},"base_url":{},"model":{}}}"#,
                }),
            )),
            implementation_id: None,
            static_config: serde_json::json!({"base_url":"https://binding.invalid/v1", "api_key":" \t"}),
        };
        let initial = LLMParams::new()
            .provider("fixture")
            .base_url("https://profile.invalid/v1");
        for (mode, expected) in [
            (
                ProviderConfigMode::Runtime {
                    model: "fixture-model",
                    params: None,
                    api_key_override: None,
                    session_id: "fixture-session",
                },
                "https://binding.invalid/v1",
            ),
            (
                ProviderConfigMode::CatalogListing,
                "https://profile.invalid/v1",
            ),
        ] {
            let resolved = resolve_with_credentials(&binding, &initial, mode, async |_, _| {
                panic!("a configured whitespace key must not access the credential store");
            })
            .await
            .unwrap();
            assert_eq!(resolved.builder_config["base_url"], expected);
            assert_eq!(resolved.builder_config["api_key"], " \t");
        }
    }

    #[tokio::test]
    async fn runtime_mode_uses_api_key_override_before_static_key() {
        let registry = registry_with_provider(
            "[[providers]]\nname = \"xiaomi\"\npath = \"dummy\"\n\n[providers.config]\napi_key = \"bogus\"\n",
        );
        let initial = LLMParams::default();
        let factory = adapted_factory(
            Some("OPENAI_API_KEY"),
            r#"{"properties":{"api_key":{},"model":{}}}"#,
        );

        let binding = binding(&registry, factory);
        let resolved = resolve_provider_config(
            &binding,
            &initial,
            ProviderConfigMode::Runtime {
                model: "gpt-4o-mini",
                params: None,
                api_key_override: Some("override-key"),
                session_id: "session-1",
            },
        )
        .await
        .expect("resolved config");

        {
            assert_eq!(resolved.builder_config["api_key"], "override-key");
            assert_eq!(resolved.builder_config["model"], "gpt-4o-mini");
        }
        assert!(!resolved.use_oauth_resolver);
    }
}

/// The pruned config a session of `model` with `params` runs with (`resolve_provider_config`
/// in its runtime mode), for the tests of `querymt-agent-providers`; the mode and the
/// resolved type stay crate-private. Forwarding only; fixed value: `api_key_override` is `None`.
///
/// # Errors
/// As `resolve_provider_config`.
#[cfg(any(test, feature = "test-support"))]
// Reason: a test-support wrapper after the test module, so the kernel check counts no line of it (DEV-140).
#[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
#[allow(
    clippy::items_after_test_module,
    reason = "test-support item after the test mod"
)]
pub async fn runtime_config_for_tests(
    binding: &ProviderBinding,
    initial_config: &LLMParams,
    model: &str,
    params: Option<&Value>,
    session_id: &str,
) -> crate::session::error::SessionResult<String> {
    let mode = ProviderConfigMode::Runtime {
        model,
        params,
        api_key_override: None,
        session_id,
    };
    let resolved = resolve_provider_config(binding, initial_config, mode).await?;
    Ok(resolved.pruned_config_str)
}
