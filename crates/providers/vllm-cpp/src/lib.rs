//! `vllm_cpp`: a native QueryMT provider on vllm.cpp through the `vllm-cpp` bindings.

use std::sync::Arc;

use querymt::LLMProvider;
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};

/// The provider name the plugin describes itself with.
pub const PROVIDER_NAME: &str = "vllm_cpp";

/// Create a factory that can be statically registered in a `PluginRegistry`.
pub fn create_factory() -> Arc<dyn LLMProviderFactory> {
    Arc::new(VllmCppFactory::new())
}

struct VllmCppFactory;

impl VllmCppFactory {
    const fn new() -> Self {
        Self
    }
}

impl LLMProviderFactory for VllmCppFactory {
    fn name(&self) -> &str {
        PROVIDER_NAME
    }

    fn config_schema(&self) -> String {
        "{}".to_owned()
    }

    fn from_config(&self, _cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        Err(LLMError::NotImplemented(format!(
            "vllm_cpp: provider skeleton (native ABI {})",
            vllm_cpp::abi_version()
        )))
    }

    fn list_models<'a>(&'a self, _cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn supports_custom_models(&self) -> bool {
        true
    }
}

// Native plugin exports (`querymt_native_plugin_abi`, `querymt_native_plugin`).
#[cfg(feature = "native")]
querymt::export_native_plugin!(VllmCppFactory::new());
