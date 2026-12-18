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
mod mtp;
mod multimodal;
mod pair;
mod placement;
mod provider;
mod response;
mod reuse;
mod slot;
mod template;
#[cfg(all(test, feature = "common"))]
mod test_vocab;
mod text_context;
mod tools;
mod worker;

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
            // The catalog is the configured model. With none configured there is
            // nothing to list; cached and custom models are added by the host.
            let names_model = serde_json::from_str::<serde_json::Value>(&cfg)
                .ok()
                .and_then(|value| {
                    value
                        .get("model")
                        .and_then(serde_json::Value::as_str)
                        .map(|model| !model.is_empty())
                })
                .unwrap_or(false);
            if !names_model {
                return Ok(Vec::new());
            }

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

#[cfg(test)]
mod list_models_tests {
    use super::*;

    fn list(cfg: &str) -> Result<Vec<String>, LLMError> {
        let factory = LlamaCppFactory {
            model_cache: std::sync::Mutex::new(None),
        };
        futures::executor::block_on(factory.list_models(cfg))
    }

    #[test]
    fn lists_nothing_without_a_configured_model() {
        assert!(list("{}").unwrap().is_empty());
        assert!(list(r#"{"model":""}"#).unwrap().is_empty());
        assert!(list("not json").unwrap().is_empty());
    }

    #[test]
    fn lists_the_configured_model() {
        assert_eq!(list(r#"{"model":"hf:a/b:q4"}"#).unwrap(), vec!["hf:a/b:q4"]);
    }
}

// Native plugin exports (`querymt_native_plugin_abi`, `querymt_native_plugin`).
#[cfg(feature = "native")]
querymt::export_native_plugin!(LlamaCppFactory {
    model_cache: std::sync::Mutex::new(None),
});
