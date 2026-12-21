mod backend;
mod chat_format;
mod common_chat;
mod config;
mod context;
mod gbnf;
mod generation;
#[cfg(test)]
mod live_tests;
mod lora;
mod memory;
mod messages;
mod multimodal;
mod pair;
mod placement;
mod provider;
mod response;
mod reuse;
mod slot;
mod speculative;
mod template;
#[cfg(all(test, feature = "common"))]
mod test_vocab;
mod text_context;
mod tools;
mod worker;

#[doc(hidden)]
pub use config::FittedContext;
pub use config::{
    GrammarBackend, LazyMode, LlamaCppConfig, LoadMode, LoraAdapterConfig, LoraScale,
    LoraScaleError, SpeculativeConfig, SpeculativeType, SplitMode,
};
use provider::LlamaCppProvider;

/// Create a provider directly from a config struct (useful for testing and embedding).
pub fn create_provider(
    cfg: LlamaCppConfig,
) -> Result<Box<dyn querymt::LLMProvider>, querymt::error::LLMError> {
    Ok(Box::new(LlamaCppProvider::new(cfg)?))
}

use provider::CachedModel;
use querymt::LLMProvider;
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};
use schemars::schema_for;

/// Create a factory that can be statically registered in a `PluginRegistry`.
///
/// This is the preferred entry-point for embedding targets that link provider
/// crates directly instead of loading them as runtime plugins.
pub fn create_factory() -> std::sync::Arc<dyn LLMProviderFactory> {
    std::sync::Arc::new(LlamaCppFactory {
        model_cache: std::sync::Mutex::new(None),
    })
}

struct LlamaCppFactory {
    /// Single-slot model cache. Stores the most recently loaded model
    /// (`Arc<LlamaModel>` + `Arc<MultimodalContext>`) keyed on hardware
    /// params (model path, n_gpu_layers, device placement).
    ///
    /// Capacity = 1 matches the common case: one model on the peer,
    /// multiple delegates sharing it with different system prompts.
    /// If a request arrives for a different model, the old one is evicted.
    model_cache: std::sync::Mutex<Option<CachedModel>>,
}

impl LLMProviderFactory for LlamaCppFactory {
    fn name(&self) -> &str {
        "llama_cpp"
    }

    fn config_schema(&self) -> String {
        schema_for!(LlamaCppConfig).to_value().to_string()
    }

    fn from_config(&self, cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        let cfg = LlamaCppConfig::from_json(cfg)?;
        let provider = LlamaCppProvider::new_with_cache(cfg, &self.model_cache)?;
        Ok(Box::new(provider))
    }

    fn list_models<'a>(&'a self, cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        let cfg = cfg.to_string();
        Box::pin(async move {
            let cfg = LlamaCppConfig::from_json(&cfg).map_err(|err| {
                LLMError::InvalidRequest(format!(
                    "Invalid llama_cpp config for list_models: {}. Expected JSON with at least a 'model' field.",
                    err
                ))
            })?;
            Ok(vec![cfg.model])
        })
    }

    fn supports_custom_models(&self) -> bool {
        true
    }
}

// Native plugin exports (`querymt_native_plugin_abi`, `querymt_native_plugin`).
#[cfg(feature = "native")]
querymt::export_native_plugin!(LlamaCppFactory {
    model_cache: std::sync::Mutex::new(None),
});
