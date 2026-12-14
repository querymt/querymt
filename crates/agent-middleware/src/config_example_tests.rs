//! The shipped middleware example (moved with `OutputLimitConfig` from the kernel's
//! `config/tests.rs`, task 8.8; the example path is relative to this file).

use querymt_agent_runtime::config::{Config, ConfigSource, load_config};

/// The shipped `output_limit_recovery` example loads, and its middleware entry
/// decodes into the middleware's own config with the documented defaults.
#[tokio::test]
async fn output_limit_recovery_example_loads_with_the_documented_defaults() {
    use crate::OutputLimitConfig;

    let config = load_config(ConfigSource::Toml(
        include_str!("../../agent/examples/confs/output_limit_recovery.toml").into(),
    ))
    .await
    .unwrap();
    let Config::Single(config) = config else {
        panic!("single config");
    };
    let entry = config
        .middleware
        .iter()
        .find(|entry| entry.middleware_type == "output_limit_recovery")
        .expect("example declares the middleware");

    let cfg: OutputLimitConfig = serde_json::from_value(entry.config.clone()).unwrap();
    // The example spells out every default, so it must equal them.
    assert_eq!(cfg, OutputLimitConfig::default());
}
