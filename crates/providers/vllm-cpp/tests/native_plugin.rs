//! Loads the built `vllm_cpp` cdylib through the host's native loader.
//!
//! Ignored: build the plugin first and point `QMT_VLLM_CPP_PLUGIN` at it:
//!
//! ```sh
//! cargo build -p qmt-vllm-cpp --no-default-features --features native
//! QMT_VLLM_CPP_PLUGIN=<target>/debug/libqmt_vllm_cpp.so \
//!   cargo nextest run -p qmt-vllm-cpp --no-default-features --features native \
//!   --test native_plugin --run-ignored only
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;

use querymt::plugin::host::native::NativeLoader;
use querymt::plugin::host::{PluginLoader, PluginType, ProviderConfig, ProviderPlugin};
use serde_json::{Value, json};

#[tokio::test]
#[ignore = "needs QMT_VLLM_CPP_PLUGIN pointing at the built plugin"]
async fn built_plugin_describes_itself() {
    let Some(path) = std::env::var_os("QMT_VLLM_CPP_PLUGIN").map(PathBuf::from) else {
        println!("skipped: QMT_VLLM_CPP_PLUGIN is not set");
        return;
    };
    let config = ProviderConfig {
        name: "vllm_cpp".to_owned(),
        path: path.display().to_string(),
        ..ProviderConfig::default()
    };
    let plugin = ProviderPlugin {
        plugin_type: PluginType::Native,
        file_path: path,
        manifest_digest: None,
        file_sha256: None,
        annotations: BTreeMap::new(),
    };
    let factory = NativeLoader
        .load_plugin(plugin, &config)
        .await
        .expect("the plugin loads");
    assert_eq!(factory.name(), "vllm_cpp");
    assert!(factory.supports_custom_models());
    let schema: Value = serde_json::from_str(&factory.config_schema()).unwrap();
    assert!(schema["properties"].get("model").is_some());
    assert!(schema["properties"].get("max_model_len").is_some());
    assert_eq!(schema["additionalProperties"], json!(false));
    let models = factory
        .list_models(&json!({"model": "Qwen/Qwen3-0.6B", "max_model_len": 2048}).to_string())
        .await
        .unwrap();
    assert_eq!(models, vec!["Qwen/Qwen3-0.6B".to_owned()]);
}
