//! Shared middleware assembly for single agents and quorum members.
//!
//! Both build paths turn `[[middleware]]` entries into drivers through
//! [`build_from_entries`], so an invalid entry fails identically everywhere and
//! "turned off" is the factory's `Ok(None)`, never an error message.

use std::sync::Arc;

use anyhow::{Context, Result};

use crate::agent::agent_config::KernelContext;
use crate::config::MiddlewareEntry;
use crate::middleware::{Middleware, MiddlewareRegistry};

/// Builds the drivers for `entries` plus the default drivers of `table`.
///
/// `existing` are drivers the caller already installed; they only influence
/// which defaults are added. `config` is the agent config built so far. The
/// drivers come in installation order: entries first, then the defaults in
/// registration order. A default is skipped when its condition does not hold,
/// a driver of its name exists, or an entry of its type exists (also one
/// turned off by its own config).
///
/// # Errors
///
/// Fails on the first entry with an unknown type (every entry, for an empty
/// `table`) or invalid configuration, naming the middleware type.
pub fn build_from_entries(
    entries: &[MiddlewareEntry],
    existing: &[Arc<dyn Middleware>],
    config: &KernelContext,
    table: &MiddlewareRegistry,
) -> Result<Vec<Arc<dyn Middleware>>> {
    let mut built = Vec::with_capacity(entries.len() + table.defaults.len());
    let cx = super::factory::FactoryCx::of(config);

    for entry in entries {
        let driver = table
            .create(&entry.middleware_type, &entry.config, &cx)
            .with_context(|| format!("middleware '{}'", entry.middleware_type))?;
        built.extend(driver);
    }

    for d in &table.defaults {
        let skipped = !(d.condition)(config)
            || entries.iter().any(|e| e.middleware_type == d.entry_type)
            || existing
                .iter()
                .chain(&built)
                .any(|x| x.name() == d.driver_name);
        if !skipped {
            built.push((d.build)(config));
        }
    }

    Ok(built)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{NamedDriver, stub_middleware_table};
    use serde_json::json;

    const CONTEXT_DRIVER: &str = "ContextMiddleware";
    const RECOVERY_DRIVER: &str = "OutputLimitRecoveryMiddleware";
    const GUARD_DRIVER: &str = "ParallelEditGuard";

    /// The assembly over a stub table of the built-in shape (drivers that
    /// decide nothing), plus the real `limits` factory for the test of its
    /// config error, which moves with that factory.
    fn build_from_entries(
        entries: &[MiddlewareEntry],
        existing: &[Arc<dyn Middleware>],
        config: &KernelContext,
    ) -> Result<Vec<Arc<dyn Middleware>>> {
        let mut table = stub_middleware_table();
        table.register(Arc::new(crate::middleware::limits::LimitsFactory));
        super::build_from_entries(entries, existing, config, &table)
    }

    fn entry(kind: &str, config: serde_json::Value) -> MiddlewareEntry {
        MiddlewareEntry {
            middleware_type: kind.into(),
            config,
        }
    }

    async fn config() -> (KernelContext, tempfile::TempDir) {
        use crate::agent::agent_config_builder::AgentConfigBuilder;
        use crate::session::sqlite_storage::SqliteStorage;
        use crate::test_utils::helpers::empty_plugin_registry;
        let (registry, dir) = empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm = querymt::LLMParams::new().provider("mock").model("mock");
        (
            AgentConfigBuilder::new(Arc::new(registry), storage, llm).build(),
            dir,
        )
    }

    fn names(drivers: &[Arc<dyn Middleware>]) -> Vec<&'static str> {
        drivers.iter().map(|d| d.name()).collect()
    }

    #[tokio::test]
    async fn defaults_are_added_without_entries() {
        let (config, _dir) = config().await;
        let built = build_from_entries(&[], &[], &config).unwrap();
        assert_eq!(
            names(&built),
            [CONTEXT_DRIVER, RECOVERY_DRIVER, GUARD_DRIVER],
            "compaction is auto by default, so context is added first"
        );
    }

    #[tokio::test]
    async fn turned_off_entry_is_skipped_and_suppresses_its_default() {
        let (config, _dir) = config().await;
        let entries = [
            entry("context", json!({"enabled": false})),
            entry("output_limit_recovery", json!({"enabled": false})),
            entry("parallel_edit_guard", json!({"enabled": false})),
        ];
        let built = build_from_entries(&entries, &[], &config).unwrap();
        assert!(built.is_empty(), "{:?}", names(&built));
    }

    #[tokio::test]
    async fn existing_driver_suppresses_the_matching_default() {
        let (config, _dir) = config().await;
        let existing: Vec<Arc<dyn Middleware>> = vec![Arc::new(NamedDriver(RECOVERY_DRIVER))];
        let built = build_from_entries(&[], &existing, &config).unwrap();
        assert_eq!(names(&built), [CONTEXT_DRIVER, GUARD_DRIVER]);
    }

    // Pins of 8.8 (DEV-128 point 2): the rest of the skip rules and the order.

    #[tokio::test]
    async fn entries_come_first_then_the_defaults_in_order() {
        let (config, _dir) = config().await;
        let built = build_from_entries(&[entry("dedup_check", json!({}))], &[], &config).unwrap();
        assert_eq!(
            names(&built),
            [
                "DedupCheckMiddleware",
                CONTEXT_DRIVER,
                RECOVERY_DRIVER,
                GUARD_DRIVER
            ]
        );
    }

    #[tokio::test]
    async fn an_enabled_entry_of_the_type_takes_the_place_of_its_default() {
        let (config, _dir) = config().await;
        let entries = [
            entry("parallel_edit_guard", json!({})),
            entry("output_limit_recovery", json!({})),
        ];
        let built = build_from_entries(&entries, &[], &config).unwrap();
        assert_eq!(
            names(&built),
            [GUARD_DRIVER, RECOVERY_DRIVER, CONTEXT_DRIVER],
            "each entry builds its driver once; only the context default is added"
        );
    }

    #[tokio::test]
    async fn existing_context_and_guard_suppress_their_defaults() {
        let (config, _dir) = config().await;
        let existing: Vec<Arc<dyn Middleware>> = vec![
            Arc::new(NamedDriver(CONTEXT_DRIVER)),
            Arc::new(NamedDriver(GUARD_DRIVER)),
        ];
        let built = build_from_entries(&[], &existing, &config).unwrap();
        assert_eq!(names(&built), [RECOVERY_DRIVER]);
    }

    #[tokio::test]
    async fn no_context_default_without_automatic_compaction() {
        use crate::agent::agent_config_builder::AgentConfigBuilder;
        use crate::config::RuntimeExecutionPolicy;
        use crate::session::sqlite_storage::SqliteStorage;
        use crate::test_utils::helpers::empty_plugin_registry;
        let (registry, _dir) = empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm = querymt::LLMParams::new().provider("mock").model("mock");
        let mut policy = RuntimeExecutionPolicy::default();
        policy.compaction.auto = false;
        let config = AgentConfigBuilder::new(Arc::new(registry), storage, llm)
            .with_execution_policy(policy)
            .build();
        let built = build_from_entries(&[], &[], &config).unwrap();
        assert_eq!(names(&built), [RECOVERY_DRIVER, GUARD_DRIVER]);
    }

    #[tokio::test]
    async fn invalid_entry_error_names_the_middleware() {
        let (config, _dir) = config().await;
        let err = build_from_entries(
            &[entry(
                "limits",
                json!({"cache_write_cost_per_million": -2.0}),
            )],
            &[],
            &config,
        )
        .err()
        .expect("invalid entry must fail");
        let text = format!("{err:#}");
        assert!(text.contains("middleware 'limits'"), "{text}");
        assert!(text.contains("cache_write_cost_per_million"), "{text}");
    }

    #[tokio::test]
    async fn unknown_type_fails() {
        let (config, _dir) = config().await;
        let err = build_from_entries(&[entry("nope", json!({}))], &[], &config)
            .err()
            .expect("unknown type must fail");
        assert!(format!("{err:#}").contains("unknown middleware type: nope"));
    }
}
