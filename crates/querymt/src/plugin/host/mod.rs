use crate::{LLMBuilder, builder::BoundRegistry, error::LLMError, plugin::LLMProviderFactory};
use async_trait::async_trait;
use futures::lock::Mutex;
use futures::stream::{FuturesUnordered, StreamExt};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::sync::RwLock;
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
};
#[cfg(feature = "tracing")]
use tracing::instrument;

pub mod config;
pub use config::{
    PinnedOciReference, PinnedReferenceError, PluginConfig, ProviderConfig, SignatureCheck,
    SignaturePolicy,
};

#[derive(Debug, PartialEq, Eq, Hash, Clone, Copy)]
pub enum PluginType {
    Wasm,
    Native,
}

fn expected_scalar_feature(features: &[String]) -> Result<Option<&str>, String> {
    match features {
        [] => Ok(None),
        [feature] => Ok(Some(feature.as_str())),
        features => Err(format!(
            "declares multiple features {features:?}, but OCI artifacts expose one scalar feature tag"
        )),
    }
}

#[derive(Debug, Clone)]
pub struct ProviderPlugin {
    pub plugin_type: PluginType,
    pub file_path: PathBuf,
    /// Immutable OCI manifest digest when the plugin came from an OCI artifact.
    pub manifest_digest: Option<String>,
    /// SHA-256 of the extracted plugin file, used to detect cache tampering.
    pub file_sha256: Option<String>,
    /// OCI annotations from the selected platform manifest.
    pub annotations: BTreeMap<String, String>,
}

#[derive(Clone)]
pub struct ProviderBinding {
    pub logical_name: String,
    pub factory: Arc<dyn LLMProviderFactory>,
    pub static_config: Value,
    /// Reproducible implementation identity for profile-pinned providers.
    pub implementation_id: Option<String>,
}

#[async_trait]
pub trait ProviderResolver: Send + Sync {
    async fn resolve(&self, logical_name: &str) -> Result<ProviderBinding, LLMError>;

    fn allows_remote_fallback(&self) -> bool {
        true
    }
}

#[async_trait]
pub trait PluginLoader: Send + Sync {
    fn supported_type(&self) -> PluginType;
    async fn load_plugin(
        &self,
        plugin: ProviderPlugin,
        plugin_cfg: &ProviderConfig,
    ) -> Result<Arc<dyn LLMProviderFactory>, LLMError>;
}

#[cfg(feature = "extism_host")]
mod oci;
#[cfg(feature = "extism_host")]
pub use oci::{OciDownloadPhase, OciDownloadProgress, OciProgressCallback};

#[cfg(feature = "native")]
pub mod native;

pub struct PluginRegistry {
    loaders: HashMap<PluginType, Box<dyn PluginLoader>>,
    factories: RwLock<HashMap<String, Arc<dyn LLMProviderFactory>>>,
    /// Providers added at run time with [`add_provider`](Self::add_provider). Held apart from
    /// `config.providers`, so static configuration and profile locks (built from the
    /// configuration) do not see them.
    added: RwLock<HashMap<String, ProviderConfig>>,
    /// Serialises concurrent calls to [`load_all_plugins`](Self::load_all_plugins)
    /// so the idempotency check actually works.  Without this guard, fast concurrent
    /// callers all see an empty registry and redundantly load the same providers.
    load_all_plugins_lock: Mutex<()>,
    #[cfg(feature = "extism_host")]
    pub oci_downloader: Arc<oci::OciDownloader>,
    pub config: config::PluginConfig,
    pub cache_path: PathBuf,
    allow_remote_fallback: bool,
}

impl PluginRegistry {
    fn static_config(&self, provider: &str) -> Result<Value, LLMError> {
        crate::provider_config::provider_static_config_json(self, provider)
    }

    pub fn from_path<P: AsRef<Path>>(path: P) -> Result<Self, LLMError> {
        let config =
            PluginConfig::from_path(path).map_err(|e| LLMError::PluginError(e.to_string()))?;
        Self::from_config(config)
    }

    /// Creates a registry from the default QueryMT provider config location.
    pub fn from_default_config() -> Result<Self, LLMError> {
        let config =
            PluginConfig::from_default_path().map_err(|e| LLMError::PluginError(e.to_string()))?;
        Self::from_config(config)
    }

    /// Creates a registry from an already-parsed config.
    ///
    /// This uses the default cache directory (and creates it if missing).
    pub fn from_config(config: PluginConfig) -> Result<Self, LLMError> {
        let cache_dir = dirs::cache_dir()
            .map(|mut path| {
                path.push("querymt");
                path
            })
            .unwrap();
        Self::from_config_with_cache_path(config, cache_dir)
    }

    /// Creates a registry from an already-parsed config using a caller-supplied cache path.
    ///
    /// The cache directory is created if it does not exist.
    pub fn from_config_with_cache_path(
        config: PluginConfig,
        cache_path: PathBuf,
    ) -> Result<Self, LLMError> {
        std::fs::create_dir_all(&cache_path)
            .map_err(|e| LLMError::InvalidRequest(format!("{:#}", e)))?;

        let allow_remote_fallback = !config.providers.iter().any(|provider| provider.locked);
        Ok(PluginRegistry {
            loaders: HashMap::new(),
            factories: RwLock::new(HashMap::new()),
            added: RwLock::new(HashMap::new()),
            load_all_plugins_lock: Mutex::new(()),
            #[cfg(feature = "extism_host")]
            oci_downloader: Arc::new(oci::OciDownloader::new(config.oci.clone())),
            config,
            cache_path,
            allow_remote_fallback,
        })
    }

    /// Create a minimal empty registry for static-only registration.
    ///
    /// No config file, no cache directory, no OCI downloader.
    /// Factories are added exclusively via [`register_static`](Self::register_static).
    pub fn empty() -> Self {
        PluginRegistry {
            loaders: HashMap::new(),
            factories: RwLock::new(HashMap::new()),
            added: RwLock::new(HashMap::new()),
            load_all_plugins_lock: Mutex::new(()),
            #[cfg(feature = "extism_host")]
            oci_downloader: Arc::new(oci::OciDownloader::new(None)),
            config: config::PluginConfig {
                providers: Vec::new(),
                #[cfg(feature = "extism_host")]
                oci: None,
            },
            cache_path: PathBuf::new(),
            allow_remote_fallback: true,
        }
    }

    pub fn register_loader(&mut self, loader: Box<dyn PluginLoader>) {
        self.loaders.insert(loader.supported_type(), loader);
    }

    /// Register a pre-built factory for direct embedding.
    ///
    /// This is the primary API for binaries that link provider crates
    /// statically instead of loading them as runtime plugins. It replaces any factory of the
    /// same name, including the loaded factory of a provider added with
    /// [`add_provider`](Self::add_provider); register static factories before adding providers.
    pub fn register_static(&self, factory: Arc<dyn LLMProviderFactory>) {
        let name = factory.name().to_string();
        self.factories.write().unwrap().insert(name, factory);
    }

    /// Register a pre-built factory under a logical name of the caller's choosing, for example
    /// the loaded factory of a provider added with [`add_provider`](Self::add_provider) when the
    /// embedding application loaded the artifact itself (and tests that stand in for a pulled
    /// artifact). The name is not checked against `factory.name()`, and a factory already held
    /// under that name is replaced.
    pub fn register_static_as(&self, name: &str, factory: Arc<dyn LLMProviderFactory>) {
        self.factories
            .write()
            .unwrap()
            .insert(name.to_string(), factory);
    }

    /// Register an HTTP provider factory, wrapping it in the adapter that
    /// provides the full [`LLMProviderFactory`] interface.
    ///
    /// This is a convenience method for HTTP-based providers that implement
    /// [`HTTPLLMProviderFactory`](super::HTTPLLMProviderFactory) rather than
    /// the full [`LLMProviderFactory`] trait.
    #[cfg(feature = "http-client")]
    pub fn register_static_http(&self, factory: Arc<dyn super::HTTPLLMProviderFactory>) {
        let name = factory.name().to_string();
        let adapted: Arc<dyn LLMProviderFactory> =
            Arc::new(super::adapters::HTTPFactoryAdapter::new(factory));
        self.factories.write().unwrap().insert(name, adapted);
    }

    #[cfg_attr(
        feature = "tracing",
        instrument(name = "plugin_registry.load_all_plugins", skip_all)
    )]
    pub async fn load_all_plugins(&self) {
        // Serialise concurrent callers so the idempotency check is correct.
        // Without this guard, fast concurrent callers all see an empty registry
        // and redundantly load the same providers (especially expensive for WASM).
        let _guard = self.load_all_plugins_lock.lock().await;

        // Re-check after acquiring the guard — the first caller may have just
        // loaded everything.
        let loaded_names: std::collections::HashSet<String> = {
            let already_loaded = self.factories.read().unwrap();
            already_loaded.keys().cloned().collect()
        };

        let to_load: Vec<_> = self
            .config
            .providers
            .iter()
            .filter(|cfg| !loaded_names.contains(&cfg.name))
            .collect();

        if to_load.is_empty() {
            log::debug!(
                "All {} configured plugins already loaded, skipping",
                self.config.providers.len()
            );
            return;
        }

        log::debug!(
            "Loading {} of {} configured plugins in parallel...",
            to_load.len(),
            self.config.providers.len()
        );

        let mut futures: FuturesUnordered<_> = to_load
            .into_iter()
            .map(|cfg| async move {
                let result = self.load_and_process_plugin(cfg).await;
                (cfg, result)
            })
            .collect();

        while let Some((provider_cfg, result)) = futures.next().await {
            match result {
                Ok(provider) => {
                    log::info!("Adding '{}' provider to registry", provider_cfg.name);
                    self.factories
                        .write()
                        .unwrap()
                        .insert(provider_cfg.name.clone(), provider);
                }
                Err(e) => log::error!("Failed to process provider '{}': {}", provider_cfg.name, e),
            }
        }
    }

    #[cfg_attr(feature = "tracing", instrument(name = "plugin_registry.load_and_process_plugin", skip_all, fields(provider = %provider_cfg.name)))]
    pub async fn load_and_process_plugin(
        &self,
        provider_cfg: &ProviderConfig,
    ) -> Result<Arc<dyn LLMProviderFactory>, LLMError> {
        log::debug!("Processing plugin: {:?}", provider_cfg);

        let provider_plugin;
        if provider_cfg.path.starts_with("oci://") {
            #[cfg(feature = "extism_host")]
            {
                let image_reference = provider_cfg.path.strip_prefix("oci://").unwrap();
                // An added provider (a trusted pin) is verified by its policy at every load, not
                // only when first fetched: the pull checks the signature before the cache stands
                // in (specs/model-recipes "How a trusted artifact is verified when loaded").
                let verify_at_load = provider_cfg.signature_policy != SignaturePolicy::DigestOnly
                    && self.added.read().unwrap().contains_key(&provider_cfg.name);
                provider_plugin = self
                    .oci_downloader
                    .pull_and_extract_with_policy(
                        image_reference,
                        None,
                        &self.cache_path,
                        verify_at_load,
                        None,
                        &provider_cfg.signature_policy,
                    )
                    .await
                    .map_err(|e| {
                        LLMError::PluginError(format!(
                            "Failed to fetch OCI plugin for provider '{}' from '{}': {}",
                            provider_cfg.name, provider_cfg.path, e
                        ))
                    })?;
                log::debug!(
                    "Discovered type '{:?}' via OCI annotation.",
                    provider_plugin.plugin_type
                );
            }
            #[cfg(not(feature = "extism_host"))]
            {
                return Err(LLMError::PluginError(format!(
                    "OCI plugins require feature 'extism_host' for provider '{}'",
                    provider_cfg.name
                )));
            }
        } else {
            let file_path = Path::new(&provider_cfg.path);
            if !file_path.exists() {
                return Err(LLMError::PluginError(format!(
                    "Local file not found at path: {}",
                    provider_cfg.path
                )));
            }

            let plugin_type = if provider_cfg.path.ends_with("wasm") {
                PluginType::Wasm
            } else if provider_cfg.path.ends_with(std::env::consts::DLL_EXTENSION) {
                PluginType::Native
            } else {
                return Err(LLMError::PluginError(format!(
                    "Unable to load local provider plugin: {}",
                    provider_cfg.path
                )));
            };

            provider_plugin = ProviderPlugin {
                plugin_type,
                file_path: file_path.to_path_buf(),
                manifest_digest: None,
                file_sha256: None,
                annotations: BTreeMap::new(),
            }
        }

        if provider_cfg.locked {
            #[cfg(feature = "extism_host")]
            if let Some(expected_signer) = provider_cfg.signer.as_deref()
                && self.oci_downloader.trusted_github_repository() != Some(expected_signer)
                && provider_cfg.signature_policy != SignaturePolicy::Signer(expected_signer.into())
            {
                return Err(LLMError::PluginError(format!(
                    "Locked provider '{}' requires signer '{}', but the host trust policy allows {:?}",
                    provider_cfg.name,
                    expected_signer,
                    self.oci_downloader.trusted_github_repository()
                )));
            }
            let expected_digest = provider_cfg
                .path
                .rsplit_once("@sha256:")
                .map(|(_, digest)| format!("sha256:{digest}"))
                .ok_or_else(|| {
                    LLMError::PluginError(format!(
                        "Locked provider '{}' must use an immutable @sha256 OCI reference",
                        provider_cfg.name
                    ))
                })?;
            if provider_plugin.manifest_digest.as_deref() != Some(expected_digest.as_str()) {
                return Err(LLMError::PluginError(format!(
                    "Locked provider '{}' resolved digest {:?}, expected '{}'",
                    provider_cfg.name, provider_plugin.manifest_digest, expected_digest
                )));
            }
            let expected_kind = provider_cfg.kind.as_deref().ok_or_else(|| {
                LLMError::PluginError(format!(
                    "Locked provider '{}' is missing an expected plugin kind",
                    provider_cfg.name
                ))
            })?;
            let actual_kind = match provider_plugin.plugin_type {
                PluginType::Native => "native",
                PluginType::Wasm => "wasm",
            };
            if expected_kind != actual_kind {
                return Err(LLMError::PluginError(format!(
                    "Locked provider '{}' expected kind '{}', but artifact contains '{}'",
                    provider_cfg.name, expected_kind, actual_kind
                )));
            }
            let expected_feature =
                expected_scalar_feature(&provider_cfg.features).map_err(|error| {
                    LLMError::PluginError(format!(
                        "Locked provider '{}' {error}",
                        provider_cfg.name
                    ))
                })?;
            if let Some(expected_feature) = expected_feature {
                let actual = provider_plugin
                    .annotations
                    .get("mt.query.plugin.feature")
                    .map(String::as_str);
                if actual != Some(expected_feature) {
                    return Err(LLMError::PluginError(format!(
                        "Locked provider '{}' requires feature '{}', but artifact reports {:?}",
                        provider_cfg.name, expected_feature, actual
                    )));
                }
            }
        }

        if let Some(loader) = self.loaders.get(&provider_plugin.plugin_type) {
            loader.load_plugin(provider_plugin, provider_cfg).await
        } else {
            Err(LLMError::PluginError(format!(
                "No registered loader for plugin type '{:?}'",
                provider_plugin.plugin_type
            )))
        }
    }

    /// Get a provider factory, loading it lazily if not already loaded.
    ///
    /// This method will first check if the provider is already loaded in the registry.
    /// If not, it will attempt to load it from the configuration and cache it.
    pub async fn get(&self, provider: &str) -> Option<Arc<dyn LLMProviderFactory>> {
        // First check if already loaded
        if let Some(factory) = self.factories.read().unwrap().get(provider).cloned() {
            return Some(factory);
        }

        // Not loaded yet, find the provider config: configured first, then added at run time.
        let (provider_cfg, added) = match self.config.providers.iter().find(|p| p.name == provider)
        {
            Some(cfg) => (cfg.clone(), false),
            None => (self.added.read().unwrap().get(provider)?.clone(), true),
        };
        let provider_cfg = &provider_cfg;

        // Try to load it
        match self.load_and_process_plugin(provider_cfg).await {
            Ok(factory) => {
                // An added provider removed (or replaced) while it loaded is not registered:
                // the check holds the entries' lock so `remove_provider` cannot interleave.
                let entries = self.added.read().unwrap();
                if added && entries.get(provider).map(|cfg| &cfg.path) != Some(&provider_cfg.path) {
                    log::info!("Provider '{}' was removed while it loaded", provider);
                    return None;
                }
                log::info!("Lazy loaded provider '{}'", provider);
                self.factories
                    .write()
                    .unwrap()
                    .insert(provider.to_string(), factory.clone());
                drop(entries);
                Some(factory)
            }
            Err(e) => {
                log::error!("Failed to lazy load provider '{}': {}", provider, e);
                None
            }
        }
    }

    pub fn builder(&self, provider: impl Into<String>) -> LLMBuilder<BoundRegistry<'_>> {
        LLMBuilder::new().provider(provider).bind(self)
    }

    /// Names of the providers of the configuration. Providers added at run time are listed by
    /// [`list_added_provider_names`](Self::list_added_provider_names) and
    /// [`all_provider_names`](Self::all_provider_names).
    pub fn list_provider_names(&self) -> Vec<&str> {
        self.config
            .providers
            .iter()
            .map(|cfg| cfg.name.as_str())
            .collect()
    }

    /// Adds a provider to the running registry, for example a pinned build the user trusted.
    ///
    /// The entry is held apart from `config.providers` and is always treated as locked, so the
    /// registry's digest, kind and feature checks apply when it loads. Adding a name that is
    /// configured, already added or held by a statically registered factory is refused, so the
    /// name never resolves to anything but the added artifact.
    pub fn add_provider(&self, mut provider: ProviderConfig) -> Result<(), LLMError> {
        if self
            .config
            .providers
            .iter()
            .any(|p| p.name == provider.name)
            || self.factories.read().unwrap().contains_key(&provider.name)
        {
            return Err(LLMError::InvalidRequest(format!(
                "Provider '{}' is already configured",
                provider.name
            )));
        }
        provider.locked = true;
        let mut added = self.added.write().unwrap();
        if added.contains_key(&provider.name) {
            return Err(LLMError::InvalidRequest(format!(
                "Provider '{}' is already added",
                provider.name
            )));
        }
        added.insert(provider.name.clone(), provider);
        Ok(())
    }

    /// Removes a provider added with [`add_provider`](Self::add_provider), and its loaded
    /// factory. Returns whether there was one. Configured providers are never removed.
    pub fn remove_provider(&self, name: &str) -> bool {
        let removed = self.added.write().unwrap().remove(name).is_some();
        if removed {
            self.factories.write().unwrap().remove(name);
        }
        removed
    }

    /// The entry of a provider added at run time.
    pub fn added_provider(&self, name: &str) -> Option<ProviderConfig> {
        self.added.read().unwrap().get(name).cloned()
    }

    /// Names of the providers added at run time, sorted.
    pub fn list_added_provider_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.added.read().unwrap().keys().cloned().collect();
        names.sort();
        names
    }

    /// Names of every provider: configured, then added at run time.
    pub fn all_provider_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .config
            .providers
            .iter()
            .map(|cfg| cfg.name.clone())
            .collect();
        names.extend(self.list_added_provider_names());
        names
    }

    pub async fn list_models(&self, provider: &str) -> Result<Vec<String>, LLMError> {
        let factory = self
            .get(provider)
            .await
            .ok_or_else(|| LLMError::InvalidRequest(format!("Unknown provider: {}", provider)))?;
        let cfg = crate::provider_config::resolve_registry_provider_config(
            self,
            provider,
            factory.as_ref(),
        )?;
        factory.list_models(&cfg.pruned_config_str).await
    }

    pub fn list(&self) -> Vec<Arc<dyn LLMProviderFactory>> {
        self.factories.read().unwrap().values().cloned().collect()
    }

    /// Loaded factories keyed by their configured logical names, including aliases.
    pub fn list_bindings(&self) -> Vec<(String, Arc<dyn LLMProviderFactory>)> {
        self.factories
            .read()
            .unwrap()
            .iter()
            .map(|(name, factory)| (name.clone(), factory.clone()))
            .collect()
    }

    /// Force-update all OCI-based provider plugins, reporting progress via callback.
    ///
    /// Returns a vec of `(provider_name, result)` pairs, one per OCI provider found
    /// in the registry configuration.
    #[cfg(feature = "extism_host")]
    pub async fn update_oci_plugins(
        &self,
        progress: Option<OciProgressCallback>,
    ) -> Vec<(
        String,
        Result<ProviderPlugin, Box<dyn std::error::Error + Send + Sync>>,
    )> {
        let mut results = Vec::new();
        for provider_cfg in &self.config.providers {
            if let Some(image_ref) = provider_cfg.path.strip_prefix("oci://") {
                let result = self
                    .oci_downloader
                    .pull_and_extract(image_ref, None, &self.cache_path, true, progress.clone())
                    .await
                    .map_err(|e| {
                        // Convert the untyped error into a Send + Sync error
                        let msg = e.to_string();
                        let boxed: Box<dyn std::error::Error + Send + Sync> = msg.into();
                        boxed
                    });
                results.push((provider_cfg.name.clone(), result));
            }
        }
        results
    }
}

#[async_trait]
impl ProviderResolver for PluginRegistry {
    async fn resolve(&self, logical_name: &str) -> Result<ProviderBinding, LLMError> {
        let factory = self
            .get(logical_name)
            .await
            .ok_or_else(|| LLMError::InvalidRequest(format!("Unknown provider: {logical_name}")))?;
        let implementation_id = Some(
            self.config
                .providers
                .iter()
                .find(|provider| provider.name == logical_name)
                .map(|provider| provider.path.clone())
                .or_else(|| self.added_provider(logical_name).map(|p| p.path))
                .unwrap_or_else(|| format!("static:{}", factory.name())),
        );
        Ok(ProviderBinding {
            logical_name: logical_name.to_string(),
            factory,
            static_config: self.static_config(logical_name)?,
            implementation_id,
        })
    }

    fn allows_remote_fallback(&self) -> bool {
        self.allow_remote_fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "extism_host")]
    use std::fs;
    #[cfg(feature = "extism_host")]
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn scalar_feature_contract_rejects_multiple_configured_features() {
        assert_eq!(expected_scalar_feature(&[]).expect("empty features"), None);
        assert_eq!(
            expected_scalar_feature(&["cuda12.9".to_string()]).expect("single feature"),
            Some("cuda12.9")
        );
        let error = expected_scalar_feature(&["cuda12.9".to_string(), "dflash2".to_string()])
            .expect_err("multiple features must be rejected");
        assert!(error.contains("one scalar feature tag"));
    }

    #[cfg(feature = "extism_host")]
    fn unique_tmp_path(suffix: &str) -> PathBuf {
        let pid = std::process::id();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        std::env::temp_dir().join(format!("querymt-test-{pid}-{now_ms}-{suffix}"))
    }

    #[cfg(feature = "extism_host")]
    #[test]
    fn from_config_with_cache_path_creates_dir() {
        let cache_path = unique_tmp_path("cache-dir").join("nested");
        if cache_path.exists() {
            fs::remove_dir_all(&cache_path).unwrap();
        }

        let cfg = PluginConfig {
            providers: Vec::new(),
            oci: None,
        };

        let registry = PluginRegistry::from_config_with_cache_path(cfg, cache_path.clone())
            .expect("from_config_with_cache_path should succeed");

        assert!(cache_path.is_dir(), "cache dir should be created");
        assert_eq!(registry.cache_path, cache_path);
        assert!(registry.config.providers.is_empty());
    }

    #[cfg(feature = "extism_host")]
    #[test]
    fn from_path_parses_config_and_builds_registry() {
        let cfg_path = unique_tmp_path("providers").with_extension("toml");
        fs::write(&cfg_path, "providers = []\n").unwrap();

        // The default cache directory, under a scratch XDG cache home (Linux):
        // never the user's ~/.cache.
        let previous = std::env::var_os("XDG_CACHE_HOME");
        // SAFETY: the variable is restored below; other tests of this process
        // would at most resolve the scratch cache home.
        unsafe { std::env::set_var("XDG_CACHE_HOME", unique_tmp_path("cache-home")) };
        let expected = dirs::cache_dir().map(|dir| dir.join("querymt"));
        let registry = PluginRegistry::from_path(&cfg_path);
        // SAFETY: as above.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("XDG_CACHE_HOME", value),
                None => std::env::remove_var("XDG_CACHE_HOME"),
            }
        }
        let registry = registry.expect("from_path should succeed");

        assert_eq!(Some(&registry.cache_path), expected.as_ref());
        assert!(
            registry.cache_path.is_dir(),
            "default cache dir should exist"
        );
        assert!(registry.config.providers.is_empty());
    }

    struct ProbeFactory(&'static str);

    impl LLMProviderFactory for ProbeFactory {
        fn name(&self) -> &str {
            self.0
        }
        fn config_schema(&self) -> String {
            "{}".into()
        }
        fn from_config(&self, _cfg: &str) -> Result<Box<dyn crate::LLMProvider>, LLMError> {
            Err(LLMError::InvalidRequest("probe".into()))
        }
        fn list_models<'a>(
            &'a self,
            _cfg: &str,
        ) -> crate::plugin::Fut<'a, Result<Vec<String>, LLMError>> {
            Box::pin(async { Ok(vec![]) })
        }
    }

    /// Provider types are `<base>+<build>`: the `+` must survive static registration,
    /// resolution through the registry and the `factory` key of `providers.toml`.
    #[tokio::test]
    async fn provider_type_with_build_resolves() {
        let registry = PluginRegistry::empty();
        registry.register_static(Arc::new(ProbeFactory("llama_cpp+probe")));
        let binding = registry
            .resolve("llama_cpp+probe")
            .await
            .expect("a type with a build resolves");
        assert_eq!(binding.factory.name(), "llama_cpp+probe");
        assert_eq!(
            binding.implementation_id.as_deref(),
            Some("static:llama_cpp+probe")
        );
        assert!(registry.get("llama_cpp+probe-3f2a9c1e77b0").await.is_none());
        assert!(
            registry
                .list_bindings()
                .iter()
                .any(|(name, _)| name == "llama_cpp+probe")
        );

        let parsed: PluginConfig = toml::from_str(
            "[[providers]]\nname = \"fubar\"\npath = \"/tmp/libx.so\"\nfactory = \"llama_cpp+probe\"\n",
        )
        .expect("providers.toml with a build type parses");
        assert_eq!(
            parsed.providers[0].factory.as_deref(),
            Some("llama_cpp+probe")
        );
    }

    // ── Progress type re-export tests ─────────────────────────────────────────

    #[cfg(feature = "extism_host")]
    #[test]
    fn oci_progress_types_are_reexported() {
        // Compile-time check: these types must be accessible from the host module.
        let _phase: OciDownloadPhase = OciDownloadPhase::Downloading;
        let _progress = OciDownloadProgress {
            phase: OciDownloadPhase::Resolving,
            bytes_downloaded: 0,
            bytes_total: None,
            percent: None,
        };
        let _cb: OciProgressCallback = std::sync::Arc::new(|_| {});
    }

    // ── update_oci_plugins tests ──────────────────────────────────────────────

    #[cfg(feature = "extism_host")]
    #[tokio::test]
    async fn update_oci_plugins_returns_empty_for_no_oci_providers() {
        let cache_path = unique_tmp_path("update-oci-empty");
        let cfg = config::PluginConfig {
            providers: Vec::new(),
            oci: None,
        };
        let registry =
            PluginRegistry::from_config_with_cache_path(cfg, cache_path).expect("registry");
        let results = registry.update_oci_plugins(None).await;
        assert!(results.is_empty());
    }

    #[cfg(feature = "extism_host")]
    #[tokio::test]
    async fn update_oci_plugins_skips_non_oci_providers() {
        let cache_path = unique_tmp_path("update-oci-skip");
        let cfg = config::PluginConfig {
            providers: vec![config::ProviderConfig {
                name: "local-plugin".to_string(),
                path: "/some/local/plugin.wasm".to_string(),
                config: None,
                locked: false,
                factory: None,
                plugin_api: None,
                kind: None,
                features: Vec::new(),
                signer: None,
                signature_policy: SignaturePolicy::default(),
            }],
            oci: None,
        };
        let registry =
            PluginRegistry::from_config_with_cache_path(cfg, cache_path).expect("registry");
        let results = registry.update_oci_plugins(None).await;
        // Local providers are skipped; only oci:// ones are processed.
        assert!(results.is_empty());
    }

    #[cfg(feature = "extism_host")]
    #[tokio::test]
    async fn update_oci_plugins_invokes_progress_callback_for_oci_providers() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache_path = unique_tmp_path("update-oci-cb");
        // Use a non-resolvable fake OCI reference so pull fails quickly.
        let cfg = config::PluginConfig {
            providers: vec![config::ProviderConfig {
                name: "fake-plugin".to_string(),
                path: "oci://localhost:9999/fake/image:latest".to_string(),
                config: None,
                locked: false,
                factory: None,
                plugin_api: None,
                kind: None,
                features: Vec::new(),
                signer: None,
                signature_policy: SignaturePolicy::default(),
            }],
            oci: None,
        };
        let registry =
            PluginRegistry::from_config_with_cache_path(cfg, cache_path).expect("registry");

        let call_count = Arc::new(AtomicUsize::new(0));
        let cc = call_count.clone();
        let cb: OciProgressCallback = Arc::new(move |_p| {
            cc.fetch_add(1, Ordering::SeqCst);
        });

        let results = registry.update_oci_plugins(Some(cb)).await;
        // Should have exactly one result (the fake provider).
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "fake-plugin");
        // The call must have failed (no real registry), but that's expected.
        assert!(results[0].1.is_err());
        // At minimum the Resolving callback was invoked.
        assert!(call_count.load(Ordering::SeqCst) >= 1);
    }

    fn added_entry(name: &str) -> ProviderConfig {
        ProviderConfig {
            name: name.into(),
            path: format!("oci://ghcr.io/acme/llama-cpp@sha256:{}", "a".repeat(64)),
            kind: Some("native".into()),
            factory: Some("llama_cpp+probe".into()),
            ..ProviderConfig::default()
        }
    }

    #[tokio::test]
    async fn added_provider_resolves() {
        let registry = PluginRegistry::empty();
        // A factory loaded under the added name stands for the artifact having been fetched.
        registry
            .add_provider(added_entry("llama_cpp+probe-aaaaaaaaaaaa"))
            .unwrap();
        registry.factories.write().unwrap().insert(
            "llama_cpp+probe-aaaaaaaaaaaa".into(),
            Arc::new(ProbeFactory("llama_cpp+probe")),
        );
        let binding = registry
            .resolve("llama_cpp+probe-aaaaaaaaaaaa")
            .await
            .expect("resolves");
        assert_eq!(binding.factory.name(), "llama_cpp+probe");
        assert_eq!(
            binding.implementation_id.as_deref(),
            Some(&*added_entry("x").path)
        );
        assert!(registry.get("llama_cpp+probe-aaaaaaaaaaaa").await.is_some());
        assert_eq!(
            registry.list_added_provider_names(),
            ["llama_cpp+probe-aaaaaaaaaaaa"]
        );
        assert_eq!(
            registry.all_provider_names(),
            ["llama_cpp+probe-aaaaaaaaaaaa"]
        );
        assert!(
            registry
                .added_provider("llama_cpp+probe-aaaaaaaaaaaa")
                .unwrap()
                .locked
        );
        // The same name twice is refused.
        assert!(
            registry
                .add_provider(added_entry("llama_cpp+probe-aaaaaaaaaaaa"))
                .is_err()
        );
    }

    #[tokio::test]
    async fn added_provider_leaves_config_providers_unchanged() {
        let registry = PluginRegistry::empty();
        registry.add_provider(added_entry("p-1")).unwrap();
        assert!(registry.config.providers.is_empty());
        assert!(registry.list_provider_names().is_empty());
        assert_eq!(
            crate::provider_config::provider_static_config_json(&registry, "p-1").unwrap(),
            serde_json::json!({})
        );
        // A configured name cannot be shadowed.
        let configured = PluginRegistry::from_config_with_cache_path(
            PluginConfig {
                providers: vec![ProviderConfig {
                    name: "fubar".into(),
                    path: "/tmp/libx.so".into(),
                    ..ProviderConfig::default()
                }],
                #[cfg(feature = "extism_host")]
                oci: None,
            },
            std::env::temp_dir().join("querymt-added-provider-test"),
        )
        .unwrap();
        assert!(configured.add_provider(added_entry("fubar")).is_err());
        assert_eq!(configured.all_provider_names(), ["fubar"]);
    }

    #[tokio::test]
    async fn removed_provider_no_longer_resolves() {
        let registry = PluginRegistry::empty();
        registry.add_provider(added_entry("p-1")).unwrap();
        registry
            .factories
            .write()
            .unwrap()
            .insert("p-1".into(), Arc::new(ProbeFactory("llama_cpp+probe")));
        assert!(registry.resolve("p-1").await.is_ok());
        assert!(registry.remove_provider("p-1"));
        assert!(registry.resolve("p-1").await.is_err());
        assert!(registry.get("p-1").await.is_none());
        assert!(!registry.remove_provider("p-1"));
        // A statically registered factory is not an added provider, and its name cannot be
        // taken by one.
        registry.register_static(Arc::new(ProbeFactory("static_one")));
        assert!(!registry.remove_provider("static_one"));
        assert!(registry.resolve("static_one").await.is_ok());
        assert!(registry.add_provider(added_entry("static_one")).is_err());
        assert!(registry.added_provider("static_one").is_none());
    }
}
