use crate::error::LLMError;
use crate::plugin::{
    LLMProviderFactory,
    host::{PluginRegistry, ProviderBinding},
};
use serde_json::{Map, Value};
use std::env;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigOverrideMode {
    DefaultsOnly,
    Overwrite,
}

#[derive(Debug, Clone)]
pub struct ResolvedProviderConfig {
    pub full_config: Value,
    pub pruned_config: Value,
    pub pruned_config_str: String,
    pub pruned_keys: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ProviderConfigBuilder {
    config: Value,
}

impl ProviderConfigBuilder {
    pub fn empty() -> Self {
        Self {
            config: Value::Object(Map::new()),
        }
    }

    pub fn from_registry_provider(
        registry: &PluginRegistry,
        provider_name: &str,
    ) -> Result<Self, LLMError> {
        Ok(Self {
            config: provider_static_config_json(registry, provider_name)?,
        })
    }

    pub fn from_binding(binding: &ProviderBinding) -> Self {
        Self {
            config: binding.static_config.clone(),
        }
    }

    /// An alias can replace the plugin name, but still advertises its key name.
    pub fn uses_openai_credentials(factory: &dyn LLMProviderFactory) -> bool {
        factory.name() == "openai"
            || factory
                .as_http()
                .and_then(|http| http.api_key_name())
                .as_deref()
                == Some("OPENAI_API_KEY")
    }

    /// Whether this provider explicitly omits authentication.
    pub fn no_auth(&self, factory: &dyn LLMProviderFactory) -> bool {
        Self::uses_openai_credentials(factory) && self.get_str("auth_type") == Some("none")
    }

    /// Check the logical provider and final destination before consulting shared credentials.
    pub fn allows_ambient_auth(&self, provider: &str, factory: &dyn LLMProviderFactory) -> bool {
        if Self::uses_openai_credentials(factory) {
            provider == "openai"
                && !self.no_auth(factory)
                && self.config.get("base_url").is_none_or(|base| {
                    endpoint(base)
                        .as_ref()
                        .is_some_and(crate::params::is_openai_api_url)
                })
        } else {
            true
        }
    }

    /// Keyring entry for this logical provider and configured endpoint, if it supports API keys.
    pub fn stored_api_key_name(
        &self,
        provider: &str,
        factory: &dyn LLMProviderFactory,
    ) -> Option<String> {
        let env = factory.as_http()?.api_key_name()?;
        if self.allows_ambient_auth(provider, factory) {
            return Some(env);
        }
        if self.no_auth(factory) {
            return None;
        }
        let base = match self.config.get("base_url") {
            Some(value) => endpoint(value)?,
            None => url::Url::parse("https://api.openai.com/v1/").ok()?,
        };
        use sha2::{Digest, Sha256};
        let endpoint_id = hex::encode(Sha256::digest(base.as_str()));
        Some(format!("provider_api_key:{provider}:{env}:{endpoint_id}"))
    }

    /// Apply the selected provider's profile endpoint, then any request overrides.
    pub fn merge_provider_overrides(
        &mut self,
        factory: &dyn LLMProviderFactory,
        profile: Option<(&str, &crate::LLMParams)>,
        overrides: &Value,
    ) {
        if let Some((provider, profile)) = profile
            && profile.provider.as_deref() == Some(provider)
        {
            let custom = |name: &str| profile.custom.as_ref()?.get(name)?.as_str();
            let mut selected = serde_json::json!({});
            let base = profile.base_url.as_deref().or_else(|| custom("base_url"));
            // Apply profile credentials only to the profile endpoint. Otherwise merge
            // saved parameters against the binding, including its endpoint credentials.
            if let Some(base) = base
                && let Some(saved) = overrides.get("base_url")
                && !endpoint(saved).is_some_and(|url| endpoint_url(base).as_ref() == Some(&url))
            {
                self.merge_endpoint_overrides(factory, overrides);
                return;
            }
            if let Some(base) = base {
                selected["base_url"] = base.into();
            }
            if Self::uses_openai_credentials(factory) {
                if let Some(auth) = custom("auth_type") {
                    selected["auth_type"] = auth.into();
                }
                if (base.is_some() || self.contains_non_empty_str("base_url"))
                    && let Some(key) = profile
                        .api_key
                        .as_deref()
                        .or_else(|| custom("api_key"))
                        .filter(|key| !key.trim().is_empty())
                {
                    selected["api_key"] = key.into();
                }
            }
            self.merge_endpoint_overrides(factory, &selected);
        }
        self.merge_endpoint_overrides(factory, overrides);
    }

    fn merge_endpoint_overrides(&mut self, factory: &dyn LLMProviderFactory, overrides: &Value) {
        if let Some(base) = overrides.get("base_url")
            && Self::uses_openai_credentials(factory)
        {
            let same = endpoint(base).is_some_and(|url| {
                self.config.get("base_url").map_or_else(
                    || crate::params::is_openai_api_url(&url),
                    |previous| endpoint(previous).as_ref() == Some(&url),
                )
            });
            if !same {
                let config = self.ensure_object();
                config.remove("api_key");
                config.remove("auth_type");
            }
        }
        self.merge_value(overrides, ConfigOverrideMode::Overwrite);
    }

    pub fn merge_value(&mut self, value: &Value, mode: ConfigOverrideMode) {
        let Some(src) = value.as_object() else {
            return;
        };
        let dst = self.ensure_object();
        for (key, value) in src {
            match mode {
                ConfigOverrideMode::DefaultsOnly => {
                    if dst.get(key).is_none_or(Value::is_null) {
                        dst.insert(key.clone(), value.clone());
                    }
                }
                ConfigOverrideMode::Overwrite => {
                    dst.insert(key.clone(), value.clone());
                }
            }
        }
    }

    pub fn set<K: Into<String>>(&mut self, key: K, value: Value) {
        self.ensure_object().insert(key.into(), value);
    }

    pub fn set_if_missing<K: Into<String>>(&mut self, key: K, value: Value) {
        let key = key.into();
        if self.config.get(&key).is_none_or(Value::is_null) {
            self.ensure_object().insert(key, value);
        }
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.config.get(key).and_then(Value::as_str)
    }

    pub fn contains_non_empty_str(&self, key: &str) -> bool {
        self.get_str(key).is_some_and(|s| !s.is_empty())
    }

    pub fn value(&self) -> &Value {
        &self.config
    }

    pub fn value_mut(&mut self) -> &mut Value {
        &mut self.config
    }

    pub fn into_value(self) -> Value {
        self.config
    }

    pub fn prune_for_factory(
        self,
        factory: &dyn LLMProviderFactory,
    ) -> Result<ResolvedProviderConfig, LLMError> {
        let schema: Value = serde_json::from_str(&factory.config_schema())?;
        let pruned_config = prune_config_by_schema(&self.config, &schema);
        let pruned_keys = pruned_top_level_keys(&self.config, &pruned_config);
        let pruned_config_str = serde_json::to_string(&pruned_config)?;
        Ok(ResolvedProviderConfig {
            full_config: self.config,
            pruned_config,
            pruned_config_str,
            pruned_keys,
        })
    }

    fn ensure_object(&mut self) -> &mut Map<String, Value> {
        if !self.config.is_object() {
            self.config = Value::Object(Map::new());
        }
        self.config.as_object_mut().expect("config must be object")
    }
}

// Match the OpenAI plugin's directory semantics without equating distinct paths.
fn endpoint(value: &Value) -> Option<url::Url> {
    endpoint_url(value.as_str()?)
}

fn endpoint_url(value: &str) -> Option<url::Url> {
    let mut url = url::Url::parse(value).ok()?;
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    Some(url)
}

pub fn provider_static_config_json(
    registry: &PluginRegistry,
    provider_name: &str,
) -> Result<Value, LLMError> {
    let added = registry.added_provider(provider_name).filter(|_| {
        registry
            .loaded_factory(provider_name)
            .is_some_and(|factory| ProviderConfigBuilder::uses_openai_credentials(factory.as_ref()))
    });
    Ok(registry
        .config
        .providers
        .iter()
        .find(|p| p.name == provider_name)
        .or(added.as_ref())
        .and_then(|p| p.config.as_ref())
        .map(serde_json::to_value)
        .transpose()?
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Map::new())))
}

fn apply_api_key_env_fallback(
    builder: &mut ProviderConfigBuilder,
    provider: &str,
    factory: &dyn LLMProviderFactory,
    lookup: impl FnOnce(&str) -> Option<String>,
) {
    let openai = ProviderConfigBuilder::uses_openai_credentials(factory);
    let needs_key = if openai {
        builder.value().get("api_key").is_none_or(|key| {
            key.is_null() || key.as_str().is_some_and(|key| key.trim().is_empty())
        })
    } else {
        !builder.contains_non_empty_str("api_key")
    };
    if needs_key
        && builder.allows_ambient_auth(provider, factory)
        && let Some(http_factory) = factory.as_http()
        && let Some(env_var_name) = http_factory.api_key_name()
        && let Some(api_key) = lookup(&env_var_name)
        && (!openai || !api_key.trim().is_empty())
    {
        if openai {
            builder.set("api_key", Value::String(api_key));
        } else {
            builder.set_if_missing("api_key", Value::String(api_key));
        }
    }
}

pub fn resolve_registry_provider_config(
    registry: &PluginRegistry,
    provider_name: &str,
    factory: &dyn LLMProviderFactory,
) -> Result<ResolvedProviderConfig, LLMError> {
    let mut builder = ProviderConfigBuilder::from_registry_provider(registry, provider_name)?;
    apply_api_key_env_fallback(&mut builder, provider_name, factory, |name| {
        env::var(name).ok()
    });
    builder.prune_for_factory(factory)
}

pub fn resolve_binding_provider_config(
    binding: &ProviderBinding,
) -> Result<ResolvedProviderConfig, LLMError> {
    resolve_binding_with_overrides(binding, &Value::Null)
}

pub(crate) fn resolve_binding_with_overrides(
    binding: &ProviderBinding,
    overrides: &Value,
) -> Result<ResolvedProviderConfig, LLMError> {
    let mut builder = ProviderConfigBuilder::from_binding(binding);
    let factory = binding.factory.as_ref();
    let openai = ProviderConfigBuilder::uses_openai_credentials(factory);
    if openai {
        builder.merge_provider_overrides(factory, None, overrides);
    }
    apply_api_key_env_fallback(&mut builder, &binding.logical_name, factory, |name| {
        env::var(name).ok()
    });
    if !openai {
        builder.merge_value(overrides, ConfigOverrideMode::Overwrite);
    }
    builder.prune_for_factory(factory)
}

pub fn prune_config_by_schema(cfg: &Value, schema: &Value) -> Value {
    match (cfg, schema.get("properties")) {
        (Value::Object(cfg_map), Some(Value::Object(props))) => {
            let mut out = Map::with_capacity(cfg_map.len());
            for (k, v) in cfg_map {
                if let Some(prop_schema) = props.get(k) {
                    let pruned_val = if prop_schema.get("properties").is_some() {
                        prune_config_by_schema(v, prop_schema)
                    } else {
                        v.clone()
                    };
                    out.insert(k.clone(), pruned_val);
                }
            }
            Value::Object(out)
        }
        _ => cfg.clone(),
    }
}

pub fn pruned_top_level_keys(before: &Value, after: &Value) -> Vec<String> {
    let Some(before_obj) = before.as_object() else {
        return Vec::new();
    };
    let Some(after_obj) = after.as_object() else {
        return Vec::new();
    };

    let mut removed: Vec<String> = before_obj
        .keys()
        .filter(|k| !after_obj.contains_key(*k))
        .cloned()
        .collect();
    removed.sort();
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::host::PluginRegistry;
    use crate::plugin::{HTTPLLMProviderFactory, LLMProviderFactory};
    use std::sync::Arc;

    struct DummyFactory {
        schema: &'static str,
        key_name: &'static str,
    }

    impl HTTPLLMProviderFactory for DummyFactory {
        fn name(&self) -> &str {
            "dummy"
        }

        fn api_key_name(&self) -> Option<String> {
            Some(self.key_name.into())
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

        fn from_config(&self, _cfg: &str) -> Result<Box<dyn crate::HTTPLLMProvider>, LLMError> {
            unimplemented!()
        }
    }

    fn adapted_factory(schema: &'static str) -> Arc<dyn LLMProviderFactory> {
        Arc::new(crate::plugin::adapters::HTTPFactoryAdapter::new(Arc::new(
            DummyFactory {
                schema,
                key_name: "OPENAI_API_KEY",
            },
        )))
    }

    fn registry_with_provider(config_body: &str) -> PluginRegistry {
        let temp = tempfile::tempdir().expect("tempdir");
        let config_path = temp.path().join("providers.toml");
        std::fs::write(&config_path, config_body).expect("write config");
        let registry = PluginRegistry::from_path(&config_path).expect("registry");
        std::mem::forget(temp);
        registry
    }

    #[test]
    fn provider_static_config_json_serializes_provider_section() {
        let registry = registry_with_provider(
            "[[providers]]\nname = \"xiaomi\"\npath = \"dummy\"\n\n[providers.config]\nbase_url = \"https://example.invalid/v1\"\napi_key = \"bogus\"\n",
        );

        let cfg = provider_static_config_json(&registry, "xiaomi").expect("config");
        assert_eq!(cfg["base_url"], "https://example.invalid/v1");
        assert_eq!(cfg["api_key"], "bogus");
    }

    #[tokio::test]
    async fn static_provider_alias_uses_its_factory_key() {
        let registry = PluginRegistry::empty();
        let factory = Arc::new(crate::plugin::adapters::HTTPFactoryAdapter::new(Arc::new(
            DummyFactory {
                schema: r#"{"properties":{"api_key":{}}}"#,
                key_name: "EXAMPLE_API_KEY",
            },
        )));
        registry.register_static_as("regional", factory);
        let factory = registry.get("regional").await.unwrap();
        assert_eq!(factory.name(), "dummy");
        let mut cfg = ProviderConfigBuilder::from_registry_provider(&registry, "regional").unwrap();
        apply_api_key_env_fallback(&mut cfg, "regional", factory.as_ref(), |name| {
            assert_eq!(name, "EXAMPLE_API_KEY");
            Some("env-sentinel".into())
        });
        assert_eq!(cfg.get_str("api_key"), Some("env-sentinel"));
        assert_eq!(
            cfg.stored_api_key_name("regional", factory.as_ref())
                .as_deref(),
            Some("EXAMPLE_API_KEY")
        );
    }

    #[test]
    fn non_openai_explicit_empty_key_is_not_replaced_by_environment() {
        let factory = crate::plugin::adapters::HTTPFactoryAdapter::new(Arc::new(DummyFactory {
            schema: r#"{"properties":{"api_key":{}}}"#,
            key_name: "FIXTURE_API_KEY",
        }));
        let mut cfg = ProviderConfigBuilder::empty();
        cfg.set("api_key", "".into());

        apply_api_key_env_fallback(&mut cfg, "dummy", &factory, |name| {
            assert_eq!(name, "FIXTURE_API_KEY");
            Some("synthetic-fallback".into())
        });

        assert_eq!(cfg.get_str("api_key"), Some(""));
    }

    #[test]
    fn openai_environment_lookup_uses_the_canonical_endpoint() {
        let factory = adapted_factory("{}");
        for (base, official) in [
            (None, true),
            (Some("https://API.OPENAI.COM:443/v1"), true),
            (Some("http://api.openai.com/v1"), false),
            (Some("https://api.openai.com:8443/v1"), false),
            (Some("https://api.openai.com/other"), false),
            (Some("https://api.openai.com.example.invalid/v1"), false),
            (Some("not a url"), false),
        ] {
            let mut cfg = ProviderConfigBuilder::empty();
            if let Some(base) = base {
                cfg.set("base_url", base.into());
            }
            if official {
                cfg.set("api_key", " \t".into());
            }
            apply_api_key_env_fallback(&mut cfg, "openai", factory.as_ref(), |name| {
                assert!(official, "unexpected lookup for {base:?}");
                assert_eq!(name, "OPENAI_API_KEY");
                Some("env-sentinel".into())
            });
            assert_eq!(cfg.get_str("api_key"), official.then_some("env-sentinel"));
        }
    }

    #[test]
    fn builder_uses_credentials_for_the_selected_endpoint() {
        let binding = ProviderBinding {
            logical_name: "local".into(),
            implementation_id: None,
            factory: adapted_factory(
                r#"{"properties":{"api_key":{},"base_url":{},"auth_type":{}}}"#,
            ),
            static_config: serde_json::json!({"base_url":"https://example.invalid/a", "api_key":"key-a", "auth_type":"api_key"}),
        };
        let resolve = |builder| {
            resolve_binding_with_overrides(&binding, &serde_json::to_value(builder).unwrap())
                .unwrap()
                .pruned_config
        };
        let same = crate::builder::LLMBuilder::new().base_url("https://example.invalid/a/");
        assert_eq!(resolve(same)["api_key"], "key-a");
        let other = || {
            crate::builder::LLMBuilder::new()
                .parameter("base_url", "https://example.invalid/b".into())
        };
        let keyless = resolve(other());
        assert!(keyless.get("api_key").is_none());
        assert!(keyless.get("auth_type").is_none());
        assert_eq!(resolve(other().api_key("key-b"))["api_key"], "key-b");
    }

    #[test]
    fn profile_credentials_follow_the_selected_provider_and_endpoint() {
        let factory = adapted_factory("{}");
        let static_config = serde_json::json!({"base_url": "https://example.invalid/team/v1"});
        let resolve = |provider, profile, overrides| {
            let mut cfg = ProviderConfigBuilder::empty();
            cfg.merge_value(&static_config, ConfigOverrideMode::Overwrite);
            cfg.merge_provider_overrides(factory.as_ref(), Some((provider, profile)), overrides);
            cfg.into_value()
        };
        let profile = crate::LLMParams::new()
            .provider("regional")
            .parameter("api_key", "profile-key")
            .parameter("auth_type", "api_key");
        let inherited = resolve("regional", &profile, &Value::Null);
        assert_eq!(inherited["base_url"], static_config["base_url"]);
        assert_eq!(inherited["api_key"], "profile-key");
        assert_eq!(inherited["auth_type"], "api_key");

        let relocated = profile
            .clone()
            .base_url("https://example.invalid/project/v1")
            .api_key("project-key");
        let selected = resolve("regional", &relocated, &Value::Null);
        assert_eq!(selected["base_url"], "https://example.invalid/project/v1");
        assert_eq!(selected["api_key"], "project-key");
        assert_eq!(
            resolve("reporting", &relocated, &Value::Null),
            static_config
        );
    }

    #[test]
    fn stored_openai_keys_are_scoped_to_the_alias_and_endpoint() {
        let factory = adapted_factory("{}");
        let factory = factory.as_ref();
        let mut cfg = ProviderConfigBuilder::empty();
        assert_eq!(
            cfg.stored_api_key_name("openai", factory).as_deref(),
            Some("OPENAI_API_KEY")
        );
        let canonical_alias = cfg.stored_api_key_name("regional", factory).unwrap();
        assert_ne!(canonical_alias, "OPENAI_API_KEY");
        cfg.set("base_url", "https://api.openai.com/v1".into());
        assert_eq!(
            cfg.stored_api_key_name("regional", factory).as_deref(),
            Some(canonical_alias.as_str())
        );

        cfg.set("base_url", "https://example.invalid/team/v1".into());
        let regional = cfg.stored_api_key_name("regional", factory).unwrap();
        let reporting = cfg.stored_api_key_name("reporting", factory).unwrap();
        assert_ne!(regional, reporting);
        assert_ne!(regional, canonical_alias);
        cfg.set("base_url", "https://example.invalid/team/v1/".into());
        assert_eq!(
            cfg.stored_api_key_name("regional", factory).as_deref(),
            Some(regional.as_str())
        );
        cfg.set("auth_type", "none".into());
        assert!(cfg.stored_api_key_name("regional", factory).is_none());
        cfg.set("base_url", "https://api.openai.com/v1".into());
        apply_api_key_env_fallback(&mut cfg, "openai", factory, |_| {
            panic!("a no-auth provider does not read shared credentials")
        });
        assert!(cfg.get_str("api_key").is_none());
    }

    #[test]
    fn merge_value_honors_defaults_only_and_overwrite_modes() {
        let mut builder = ProviderConfigBuilder::empty();
        builder.set("base_url", Value::String("https://one.invalid".into()));
        builder.merge_value(
            &serde_json::json!({"base_url": "https://two.invalid", "model": "x"}),
            ConfigOverrideMode::DefaultsOnly,
        );
        assert_eq!(builder.value()["base_url"], "https://one.invalid");
        assert_eq!(builder.value()["model"], "x");

        builder.merge_value(
            &serde_json::json!({"base_url": "https://two.invalid"}),
            ConfigOverrideMode::Overwrite,
        );
        assert_eq!(builder.value()["base_url"], "https://two.invalid");
    }

    #[test]
    fn prune_for_factory_reports_pruned_keys() {
        let mut builder = ProviderConfigBuilder::empty();
        builder.set("model", Value::String("gpt-4o-mini".into()));
        builder.set("base_url", Value::String("https://example.invalid".into()));
        builder.set("extra", serde_json::json!(1));
        let factory = adapted_factory(r#"{"properties":{"model":{},"base_url":{}}}"#);

        let resolved = builder
            .prune_for_factory(factory.as_ref())
            .expect("resolved");
        assert_eq!(
            resolved.pruned_config,
            serde_json::json!({
                "model": "gpt-4o-mini",
                "base_url": "https://example.invalid"
            })
        );
        assert_eq!(resolved.pruned_keys, vec!["extra".to_string()]);
    }
}
