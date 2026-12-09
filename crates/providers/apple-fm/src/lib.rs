//! `qmt-apple-fm`: QueryMT provider for Apple's on-device Foundation Models.
//!
//! Rust owns policy (config, history mapping, schema conversion, error mapping); a small
//! Swift shim (`swift/`) calls FoundationModels through a JSON-in, JSON-out C interface.
//! See `docs/docs/plugins/apple_fm.md`.

pub mod bridge;
#[cfg(feature = "api")]
pub mod config;
#[cfg(feature = "api")]
mod events;
#[cfg(feature = "api")]
mod provider;
#[cfg(feature = "api")]
mod request;
pub mod schema;
#[cfg(test)]
mod testing;

#[cfg(apple_fm_shim)]
mod ffi;
#[cfg(not(apple_fm_shim))]
mod unavailable;

#[cfg(feature = "api")]
pub use config::AppleFmConfig;
#[cfg(feature = "api")]
pub use factory::{AppleFmFactory, create_provider};

use std::sync::Arc;

use bridge::Shim;

/// Loads the platform shim: the Swift library on macOS/aarch64, a stub elsewhere.
pub(crate) fn load_shim() -> Result<Arc<dyn Shim>, String> {
    #[cfg(apple_fm_shim)]
    {
        ffi::load()
    }
    #[cfg(not(apple_fm_shim))]
    {
        unavailable::load()
    }
}

#[cfg(feature = "api")]
mod factory {
    use std::sync::Arc;

    use querymt::LLMProvider;
    use querymt::error::LLMError;
    use querymt::plugin::{Fut, LLMProviderFactory};
    use schemars::schema_for;

    use crate::bridge::{Availability, Shim};
    use crate::config::{AppleFmConfig, MODEL_SYSTEM, MODELS};
    use crate::provider::{AppleFmProvider, availability_request};

    /// Creates a provider directly from a config (static registration and tests).
    pub fn create_provider(cfg: AppleFmConfig) -> Result<Box<dyn LLMProvider>, LLMError> {
        AppleFmFactory::default().create(cfg)
    }

    pub struct AppleFmFactory {
        shim: Result<Arc<dyn Shim>, String>,
    }

    impl Default for AppleFmFactory {
        fn default() -> Self {
            Self {
                shim: crate::load_shim(),
            }
        }
    }

    impl AppleFmFactory {
        #[cfg(test)]
        pub(crate) fn with_shim(shim: Arc<dyn Shim>) -> Self {
            Self { shim: Ok(shim) }
        }

        fn shim(&self) -> Result<&Arc<dyn Shim>, LLMError> {
            self.shim
                .as_ref()
                .map_err(|e| LLMError::PluginError(e.clone()))
        }

        fn create(&self, cfg: AppleFmConfig) -> Result<Box<dyn LLMProvider>, LLMError> {
            Ok(Box::new(AppleFmProvider::new(
                cfg,
                Arc::clone(self.shim()?),
            )?))
        }
    }

    impl LLMProviderFactory for AppleFmFactory {
        fn name(&self) -> &str {
            "apple_fm"
        }

        fn config_schema(&self) -> String {
            serde_json::to_string(&schema_for!(AppleFmConfig))
                .expect("AppleFmConfig schema should always serialize")
        }

        fn from_config(&self, cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
            self.create(serde_json::from_str(cfg)?)
        }

        fn list_models<'a>(&'a self, _cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
            Box::pin(async move {
                // Listing never fails: an unavailable model is an empty list.
                let Ok(shim) = self.shim() else {
                    return Ok(Vec::new());
                };
                let report = Availability::parse(
                    &shim.availability(&availability_request(MODEL_SYSTEM, None)),
                );
                if report.is_ready() {
                    Ok(MODELS.iter().map(|m| (*m).to_owned()).collect())
                } else {
                    Ok(Vec::new())
                }
            })
        }

        fn supports_custom_models(&self) -> bool {
            false
        }
    }
}

// Native plugin exports (`querymt_native_plugin_abi`, `querymt_native_plugin`).
#[cfg(feature = "native")]
querymt::export_native_plugin!(AppleFmFactory::default());

#[cfg(all(test, feature = "api"))]
mod tests;
