mod config;
mod provider;

pub use config::IzwiConfig;

use provider::{CachedRuntime, IzwiProvider};
use querymt::LLMProvider;
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};
use schemars::schema_for;

/// Create a provider directly from a config struct (useful for testing and embedding).
pub fn create_provider(cfg: IzwiConfig) -> Result<Box<dyn querymt::LLMProvider>, LLMError> {
    Ok(Box::new(IzwiProvider::new(cfg)?))
}

struct IzwiFactory {
    /// Single-slot runtime cache. Stores the most recently constructed
    /// `Arc<RuntimeService>` keyed on engine-level config.
    ///
    /// Multiple provider instances (different models/voices) share the
    /// same runtime when their engine config is identical.  If a request
    /// arrives for a different engine config, the old runtime is evicted.
    runtime_cache: std::sync::Mutex<Option<CachedRuntime>>,
}

impl LLMProviderFactory for IzwiFactory {
    fn name(&self) -> &str {
        "izwi"
    }

    fn config_schema(&self) -> String {
        let schema = schema_for!(IzwiConfig);
        serde_json::to_string(&schema).expect("IzwiConfig schema should always serialize")
    }

    fn from_config(&self, cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        let cfg: IzwiConfig = serde_json::from_str(cfg)?;
        let provider = IzwiProvider::new_with_cache(cfg, &self.runtime_cache)?;
        Ok(Box::new(provider))
    }

    fn list_models<'a>(&'a self, _cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        Box::pin(async move { Ok(IzwiProvider::list_models()) })
    }
}

/// Native plugin exports (`querymt_native_plugin_abi`, `querymt_native_plugin`).
#[cfg(feature = "native")]
querymt::export_native_plugin!(IzwiFactory {
    runtime_cache: std::sync::Mutex::new(None),
});
