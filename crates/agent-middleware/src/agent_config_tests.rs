//! The step-limit driver of a config with `max_steps`, through the package's table (moved
//! with `LimitsMiddleware` from the kernel's `agent/agent_config.rs` tests, task 8.8).

mod tests {
    use std::sync::Arc;

    use querymt::LLMParams;
    use querymt_agent_runtime::agent::agent_config_builder::AgentConfigBuilder;
    use querymt_agent_runtime::session::sqlite_storage::SqliteStorage;
    use querymt_agent_runtime::test_utils::helpers::empty_plugin_registry;

    use crate::middleware_table;

    #[tokio::test]
    async fn create_driver_with_max_steps() {
        let (registry, _temp_dir) = empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm = LLMParams::new().provider("mock").model("mock");
        let config = Arc::new(
            AgentConfigBuilder::new(Arc::new(registry), storage, llm)
                .with_max_steps(100)
                .build()
                .with_step_limit(&middleware_table()),
        );
        let _driver = config.create_driver();
        let limits = config.get_session_limits();
        assert!(limits.is_some());
    }
}
