//! The `limits` factory's config error through the assembly (moved with `LimitsFactory`
//! from the kernel's `middleware/assembly.rs` tests, task 8.8).

mod tests {
    use std::sync::Arc;

    use querymt_agent_runtime::agent::agent_config::KernelContext;
    use querymt_agent_runtime::config::MiddlewareEntry;
    use querymt_agent_runtime::middleware::{Middleware, MiddlewareRegistry};
    use serde_json::json;

    use crate::middleware_table;

    /// The assembly over the package's own table.
    fn build_from_entries(
        entries: &[MiddlewareEntry],
        existing: &[Arc<dyn Middleware>],
        config: &KernelContext,
    ) -> anyhow::Result<Vec<Arc<dyn Middleware>>> {
        let table: MiddlewareRegistry = middleware_table();
        querymt_agent_runtime::middleware::build_from_entries(entries, existing, config, &table)
    }

    fn entry(kind: &str, config: serde_json::Value) -> MiddlewareEntry {
        MiddlewareEntry {
            middleware_type: kind.into(),
            config,
        }
    }

    async fn config() -> (KernelContext, tempfile::TempDir) {
        use querymt_agent_runtime::agent::agent_config_builder::AgentConfigBuilder;
        use querymt_agent_runtime::session::sqlite_storage::SqliteStorage;
        use querymt_agent_runtime::test_utils::helpers::empty_plugin_registry;
        let (registry, dir) = empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm = querymt::LLMParams::new().provider("mock").model("mock");
        (
            AgentConfigBuilder::new(Arc::new(registry), storage, llm).build(),
            dir,
        )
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
}
