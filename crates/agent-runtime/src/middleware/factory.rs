//! Middleware factory registry for config-based middleware creation
//!
//! This module provides a factory pattern for creating middleware from configuration files.
//! Each middleware type can register a factory that knows how to create instances from
//! a raw JSON/TOML config value.
//!
//! # Example
//!
//! ```toml
//! [[middleware]]
//! type = "dedup_check"
//! threshold = 0.8
//! min_lines = 5
//! ```
//!
//! The registry will look up the "dedup_check" factory and pass the config to it.

use crate::agent::agent_config::KernelContext;
use crate::middleware::Middleware;
use anyhow::Result;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

/// What a middleware factory reads of the agent it builds for: the event
/// sink, the tool registry and the execution policy, as they are when the
/// middleware is assembled (design D5). The closure of
/// `AgentBuilder::middleware` takes one, so that no handle has to exist
/// before the runtime is built.
pub struct FactoryCx<'a> {
    config: &'a KernelContext,
}

impl<'a> FactoryCx<'a> {
    /// The context of the configuration built so far.
    pub fn of(config: &'a KernelContext) -> Self {
        Self { config }
    }

    /// The sink the agent's events go to.
    #[must_use]
    pub fn event_sink(&self) -> Arc<querymt_agent_services::event_sink::EventSink> {
        self.config.event_sink.clone()
    }

    /// The tools registered so far.
    #[must_use]
    pub fn tool_registry(&self) -> Arc<crate::tools::ToolRegistry> {
        self.config.tool_registry.clone()
    }

    /// The execution policy.
    #[must_use]
    pub fn execution_policy(&self) -> &crate::config::RuntimeExecutionPolicy {
        &self.config.execution_policy
    }
}

/// Reads the optional `enabled` key of a middleware config.
///
/// A missing key means enabled; a present value must be a boolean, so a typo
/// such as `enabled = "false"` fails the load instead of silently enabling.
pub fn enabled_flag(config: &Value) -> Result<bool> {
    match config.get("enabled") {
        None => Ok(true),
        Some(Value::Bool(enabled)) => Ok(*enabled),
        Some(other) => Err(anyhow::anyhow!(
            "middleware `enabled` must be a boolean, got {other}"
        )),
    }
}

/// Factory trait for creating middleware from config
///
/// Implement this trait for each middleware type that should be configurable
/// via TOML/JSON config files.
pub trait MiddlewareFactory: Send + Sync {
    /// Type name used in config files (e.g., "dedup_check")
    fn type_name(&self) -> &'static str;

    /// Create middleware instance from raw JSON config
    ///
    /// The config value contains all fields from the TOML section except "type".
    /// `cx` provides the event sink, the tool registry and the execution policy.
    ///
    /// # Errors
    ///
    /// Returns an error when the config is invalid. `Ok(None)` means the
    /// middleware is turned off by its own config (e.g. `enabled = false`) and
    /// must be skipped without error.
    fn create(&self, config: &Value, cx: &FactoryCx<'_>) -> Result<Option<Arc<dyn Middleware>>>;
}

type DefaultBuild = Box<dyn Fn(&KernelContext) -> Arc<dyn Middleware> + Send + Sync>;
type StepLimitBuild = Box<dyn Fn(usize) -> Arc<dyn Middleware> + Send + Sync>;
pub(crate) struct DefaultDriver {
    pub(crate) entry_type: &'static str,
    pub(crate) driver_name: &'static str,
    pub(crate) condition: Box<dyn Fn(&KernelContext) -> bool + Send + Sync>,
    pub(crate) build: DefaultBuild,
}

/// What the assembly can build: the named factories of the `[[middleware]]`
/// entries, the default drivers and the step limit. A package builds one
/// table; the root and the members receive it. An empty table has none, so
/// every entry fails with `unknown middleware type`.
#[derive(Default)]
pub struct MiddlewareRegistry {
    factories: HashMap<&'static str, Arc<dyn MiddlewareFactory>>,
    pub(crate) defaults: Vec<DefaultDriver>,
    step_limit: Option<StepLimitBuild>,
}

impl MiddlewareRegistry {
    /// A table with no factory and no default driver.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Adds a named factory; a later one of the same type name replaces it.
    pub fn register(&mut self, factory: Arc<dyn MiddlewareFactory>) {
        self.factories.insert(factory.type_name(), factory);
    }

    /// Adds a default driver, built when `condition` holds and neither an
    /// entry of `entry_type` nor a driver named `driver_name` exists.
    pub fn register_default(
        &mut self,
        entry_type: &'static str,
        driver_name: &'static str,
        condition: impl Fn(&KernelContext) -> bool + Send + Sync + 'static,
        build: impl Fn(&KernelContext) -> Arc<dyn Middleware> + Send + Sync + 'static,
    ) {
        self.defaults.push(DefaultDriver {
            entry_type,
            driver_name,
            condition: Box::new(condition),
            build: Box::new(build),
        });
    }

    /// Sets how the `max_steps` driver is built.
    pub fn register_step_limit(
        &mut self,
        build: impl Fn(usize) -> Arc<dyn Middleware> + Send + Sync + 'static,
    ) {
        self.step_limit = Some(Box::new(build));
    }

    /// The driver for `config.max_steps`, if both are set.
    pub(crate) fn step_limit(&self, config: &KernelContext) -> Option<Arc<dyn Middleware>> {
        Some(self.step_limit.as_ref()?(config.max_steps?))
    }

    /// Get a factory by type name
    pub fn get(&self, type_name: &str) -> Option<&Arc<dyn MiddlewareFactory>> {
        self.factories.get(type_name)
    }

    /// Create middleware from type name and config
    ///
    /// Returns `Ok(None)` when the middleware is turned off by its own config.
    ///
    /// # Errors
    ///
    /// Returns an error if the middleware type is unknown or the config is
    /// invalid for this middleware type.
    pub fn create(
        &self,
        type_name: &str,
        config: &Value,
        cx: &FactoryCx<'_>,
    ) -> Result<Option<Arc<dyn Middleware>>> {
        let factory = self
            .factories
            .get(type_name)
            .ok_or_else(|| anyhow::anyhow!("unknown middleware type: {type_name}"))?;
        factory.create(config, cx)
    }

    /// List all registered middleware type names
    pub fn type_names(&self) -> Vec<&'static str> {
        self.factories.keys().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_registry_has_dedup_check() {
        let types = crate::middleware::builtin::middleware_table().type_names();
        assert!(types.contains(&"dedup_check"));
    }

    #[test]
    fn test_unknown_middleware_type() {
        // Create a minimal agent for testing - this will fail but we're testing the error path
        let table = crate::middleware::builtin::middleware_table();
        let result = table.get("unknown_type");
        assert!(result.is_none());
    }
}
