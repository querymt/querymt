use crate::{LLMProvider, error::LLMError};
use futures::future::BoxFuture;

#[cfg(feature = "http-client")]
pub mod adapters;

pub mod http;
pub use http::HTTPLLMProviderFactory;

#[cfg(feature = "plugin_host")]
pub mod host;

#[cfg(any(feature = "extism_host", feature = "extism_plugin"))]
pub mod extism_impl;

pub type Fut<'a, T> = BoxFuture<'a, T>;

/// Native plugin ABI version required by this QueryMT release.
///
/// Host and plugin must report exactly this version. Bump it whenever the
/// function table, an operation, status or emit code, or the meaning of a
/// payload changes so that an existing peer can no longer decode it.
pub const NATIVE_PLUGIN_ABI: u32 = 3;

#[cfg(any(feature = "native", feature = "native-plugin"))]
pub mod native_abi;

#[cfg(feature = "native-plugin")]
pub mod native_export;

pub trait LLMProviderFactory: Send + Sync {
    fn name(&self) -> &str;
    fn config_schema(&self) -> String;
    // FIXME: refactor
    #[allow(clippy::wrong_self_convention)]
    fn from_config(&self, cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError>;

    fn list_models<'a>(&'a self, cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>>;

    fn as_http(&self) -> Option<&dyn http::HTTPLLMProviderFactory> {
        None
    }

    /// Whether this provider supports user-managed custom models.
    /// Examples: llama_cpp (GGUF files), ollama (pulled models), mrs (local models)
    fn supports_custom_models(&self) -> bool {
        false
    }
}
