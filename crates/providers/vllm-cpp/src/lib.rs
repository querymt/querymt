//! `vllm_cpp`: a native QueryMT provider on vllm.cpp through the `vllm-cpp` bindings.
//!
//! Text chat, streaming, tool calls, cancellation, usage and a reported context
//! window. Completion, embeddings and media input are not supported.

mod config;
mod context;
mod decode;
mod error;
mod generation;
mod hub;
#[cfg(test)]
mod live_tests;
mod model;
mod provider;
mod request;

#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub use config::{Device, VllmCppConfig};
use generation::{GenerationTracker, Spawn, ThreadSpawner};
use model::{EngineKey, EngineLoader, NativeLoader, SharedEngine};
use provider::VllmCppProvider;
use querymt::LLMProvider;
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};

/// The provider name the plugin describes itself with.
pub const PROVIDER_NAME: &str = "vllm_cpp";

/// How long a factory release waits for running generations (design D17).
const RELEASE_WAIT: Duration = Duration::from_secs(10);

/// Create a factory that can be statically registered in a `PluginRegistry`.
pub fn create_factory() -> Arc<dyn LLMProviderFactory> {
    Arc::new(VllmCppFactory::new())
}

struct CachedEngine {
    key: EngineKey,
    engine: Arc<SharedEngine>,
}

/// The factory: one engine slot, the generation tracker of its engines.
struct VllmCppFactory {
    cache: Mutex<Option<CachedEngine>>,
    tracker: Arc<GenerationTracker>,
    loader: Arc<dyn EngineLoader>,
    spawner: Arc<dyn Spawn>,
    #[cfg(test)]
    loads: AtomicUsize,
    release_wait: Duration,
}

impl VllmCppFactory {
    fn new() -> Self {
        Self::with_parts(
            Arc::new(NativeLoader),
            Arc::new(ThreadSpawner),
            RELEASE_WAIT,
        )
    }

    fn with_parts(
        loader: Arc<dyn EngineLoader>,
        spawner: Arc<dyn Spawn>,
        release_wait: Duration,
    ) -> Self {
        Self {
            cache: Mutex::new(None),
            tracker: Arc::default(),
            loader,
            spawner,
            #[cfg(test)]
            loads: AtomicUsize::new(0),
            release_wait,
        }
    }

    /// The engine for a configuration: the cached one when the identity matches
    /// (no resolution, no load), otherwise a new one that replaces it. The lock is
    /// held across resolve and load, so a second open of the same model waits and
    /// then finds the engine.
    fn engine_for(
        &self,
        cfg: &VllmCppConfig,
        key: EngineKey,
    ) -> Result<Arc<SharedEngine>, LLMError> {
        let mut slot = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = slot.as_ref()
            && cached.key == key
        {
            log::info!("vllm_cpp: reusing the loaded engine for {:?}", key.model());
            return Ok(Arc::clone(&cached.engine));
        }
        let path = self.loader.resolve(cfg)?;
        // Preflight must not count an idle engine against its replacement.
        if slot
            .as_ref()
            .is_some_and(|old| Arc::strong_count(&old.engine) == 1)
        {
            *slot = None;
        }
        let (driver, max_model_len) = self.loader.load(cfg, &path)?;
        #[cfg(test)]
        self.loads.fetch_add(1, Ordering::SeqCst);
        let engine = Arc::new(SharedEngine::new(
            driver,
            cfg.max_num_seqs,
            max_model_len,
            Arc::clone(&self.tracker),
            Arc::clone(&self.spawner),
        ));
        if let Some(old) = slot.replace(CachedEngine {
            key,
            engine: Arc::clone(&engine),
        }) && Arc::strong_count(&old.engine) > 1
        {
            log::warn!(
                "vllm_cpp: replaced the engine for {:?}, which is still in use; it stays loaded until its providers and generations are gone",
                old.key.model()
            );
        }
        Ok(engine)
    }
}

impl LLMProviderFactory for VllmCppFactory {
    fn name(&self) -> &str {
        PROVIDER_NAME
    }

    fn config_schema(&self) -> String {
        schemars::schema_for!(VllmCppConfig).to_value().to_string()
    }

    fn from_config(&self, cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        let cfg = VllmCppConfig::from_json(cfg)?;
        let key = EngineKey::new(&cfg)?;
        model::init_settings(cfg.n_threads)?;
        let engine = self.engine_for(&cfg, key)?;
        Ok(Box::new(VllmCppProvider::new(cfg, engine)))
    }

    fn list_models<'a>(&'a self, cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        let model = serde_json::from_str::<serde_json::Value>(cfg)
            .ok()
            .and_then(|value| value.get("model")?.as_str().map(str::to_owned));
        Box::pin(async move {
            model.map(|model| vec![model]).ok_or_else(|| {
                LLMError::InvalidRequest(
                    "vllm_cpp: listing models needs a configuration with a `model`".to_owned(),
                )
            })
        })
    }

    fn supports_custom_models(&self) -> bool {
        true
    }
}

impl Drop for VllmCppFactory {
    fn drop(&mut self) {
        let remaining = self.tracker.stop_running_and_wait(self.release_wait);
        if remaining > 0 {
            log::warn!(
                "vllm_cpp: {remaining} generation(s) still running {:?} after the factory release",
                self.release_wait
            );
        }
    }
}

// Native plugin exports (`querymt_native_plugin_abi`, `querymt_native_plugin`).
#[cfg(feature = "native")]
querymt::export_native_plugin!(VllmCppFactory::new());

#[cfg(test)]
mod tests;
