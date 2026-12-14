use crate::session::error::SessionError;
use querymt::LLMParams;
use querymt::error::LLMError;
use querymt::plugin::host::ProviderBinding;
use querymt::provider_config::{
    ConfigOverrideMode, ProviderConfigBuilder,
    ResolvedProviderConfig as SharedResolvedProviderConfig,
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
    #[cfg(feature = "oauth")]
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

fn active_provider_matches(initial_config: &LLMParams, provider_name: &str) -> bool {
    initial_config.provider.as_deref() == Some(provider_name)
}

fn apply_initial_overrides(
    builder: &mut ProviderConfigBuilder,
    initial_config: &LLMParams,
    provider_name: &str,
) {
    if !active_provider_matches(initial_config, provider_name) {
        return;
    }

    if let Some(base_url) = &initial_config.base_url {
        builder.set("base_url", base_url.clone().into());
    } else if let Some(base_url) = initial_config
        .custom
        .as_ref()
        .and_then(|m| m.get("base_url"))
        .and_then(Value::as_str)
    {
        builder.set("base_url", base_url.to_string().into());
    }

    if let Some(model) = &initial_config.model {
        builder.set("model", model.clone().into());
    } else if let Some(model) = initial_config
        .custom
        .as_ref()
        .and_then(|m| m.get("model"))
        .and_then(Value::as_str)
    {
        builder.set("model", model.to_string().into());
    }
}

fn api_key_from_config(cfg: &Value) -> Option<String> {
    cfg.get("api_key")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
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
    let mut builder = ProviderConfigBuilder::from_binding(binding);
    let factory = &binding.factory;
    let provider_name = binding.logical_name.as_str();
    let mut use_oauth_resolver = false;
    let mut output_caps = None;

    match mode {
        ProviderConfigMode::Runtime {
            model,
            params,
            api_key_override,
            session_id,
        } => {
            builder.set("model", model.into());

            if let Some(params_value) = params {
                builder.merge_value(params_value, ConfigOverrideMode::Overwrite);
            }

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

            if let Some(http_factory) = factory.as_http() {
                let env_var_name = http_factory.api_key_name();
                let api_key = if let Some(key) = api_key_override {
                    crate::session::provider::record_auth_source(
                        crate::session::provider::AuthSource::Override,
                    );
                    Some(key.to_string())
                } else if let Some(key) = api_key_from_config(builder.value()) {
                    crate::session::provider::record_auth_source(
                        crate::session::provider::AuthSource::Config,
                    );
                    log::debug!(
                        "Using inline API key from config for provider '{}'",
                        provider_name
                    );
                    Some(key)
                } else {
                    let preferred_method =
                        crate::session::provider::preferred_auth_method(provider_name).await;
                    log::debug!(
                        "Resolving API key for provider '{}' (preferred: {:?}, env_var: {:?})",
                        provider_name,
                        preferred_method.as_ref().ok().and_then(Option::as_ref),
                        env_var_name
                    );
                    crate::session::provider::resolve_api_key_with_preference(
                        provider_name,
                        env_var_name.as_deref(),
                        preferred_method,
                        &mut use_oauth_resolver,
                    )
                    .await?
                };

                if let Some(key) = api_key {
                    builder.set("api_key", key.into());
                } else {
                    return Err(missing_credentials_error(
                        provider_name,
                        env_var_name.as_deref(),
                    ));
                }
            }
        }
        ProviderConfigMode::CatalogListing => {
            apply_initial_overrides(&mut builder, initial_config, provider_name);

            if let Some(http_factory) = factory.as_http()
                && api_key_from_config(builder.value()).is_none()
            {
                let preferred_method =
                    crate::session::provider::preferred_auth_method(provider_name).await;
                let env_var_name = http_factory.api_key_name();
                let api_key = crate::session::provider::resolve_api_key_with_preference(
                    provider_name,
                    env_var_name.as_deref(),
                    preferred_method,
                    &mut use_oauth_resolver,
                )
                .await?;

                if let Some(key) = api_key {
                    builder.set("api_key", key.into());
                } else {
                    return Err(missing_credentials_error(
                        provider_name,
                        env_var_name.as_deref(),
                    ));
                }
            }

            if factory.as_http().is_none()
                && builder
                    .value()
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .is_none()
            {
                return Err(SessionError::InvalidOperation(format!(
                    "No configured model was found for provider '{}'",
                    provider_name
                )));
            }
        }
    }

    let SharedResolvedProviderConfig {
        #[cfg(feature = "oauth")]
        full_config,
        pruned_config,
        pruned_config_str,
        pruned_keys,
        ..
    } = builder.prune_for_factory(factory.as_ref())?;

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
        #[cfg(feature = "oauth")]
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

        #[cfg(feature = "oauth")]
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

        #[cfg(feature = "oauth")]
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
        }

        #[cfg(not(feature = "oauth"))]
        {
            let binding = binding(&registry, factory.clone());
            let _ = resolve_provider_config(&binding, &initial, ProviderConfigMode::CatalogListing)
                .await
                .expect("resolved config");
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

        #[cfg(feature = "oauth")]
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
#[allow(clippy::items_after_test_module)]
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
