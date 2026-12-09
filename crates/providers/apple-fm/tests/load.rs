//! Loads the built plugin library through the querymt native plugin loader.

use std::path::PathBuf;
use std::process::Command;

use querymt::plugin::host::native::NativeLoader;
use querymt::plugin::host::{PluginRegistry, ProviderConfig};

/// Builds the cdylib (a no-op when current) and returns its path, read from cargo's
/// JSON build messages.
fn plugin_library() -> PathBuf {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args([
            "build",
            "-p",
            "qmt-apple-fm",
            "--no-default-features",
            "--features",
            "native",
            "--message-format=json-render-diagnostics",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stderr(std::process::Stdio::inherit())
        .output()
        .expect("run cargo build");
    assert!(out.status.success(), "building the plugin failed");
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if msg["reason"] == "compiler-artifact"
            && msg["target"]["name"] == "qmt_apple_fm"
            && msg["target"]["crate_types"]
                .as_array()
                .is_some_and(|t| t.iter().any(|c| c == "cdylib"))
        {
            // Hard links in target/<profile>/ are listed in `filenames`.
            let files = msg["filenames"].as_array().unwrap();
            let lib = files
                .iter()
                .filter_map(|f| f.as_str())
                .filter(|f| f.ends_with(".dylib") || f.ends_with(".so") || f.ends_with(".dll"))
                .map(PathBuf::from)
                .next();
            if let Some(path) = lib {
                return path;
            }
        }
    }
    panic!("cargo reported no cdylib artifact for qmt-apple-fm");
}

fn macos_major() -> Option<u32> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .split('.')
        .next()?
        .parse()
        .ok()
}

/// The library loads through the host loader on every platform. Where the framework is
/// missing (not macOS, or macOS before 26) listing returns an empty list and creation fails
/// with the "macOS 26 or later" message; the CI `macos-15` job runs this case.
#[tokio::test]
async fn plugin_loads_on_older_macos() {
    let path = plugin_library();
    let config: ProviderConfig = serde_json::from_value(serde_json::json!({
        "name": "apple_fm",
        "path": path.to_string_lossy(),
    }))
    .unwrap();
    let mut registry = PluginRegistry::empty();
    registry.register_loader(Box::new(NativeLoader));
    let factory = registry
        .load_and_process_plugin(&config)
        .await
        .unwrap_or_else(|e| panic!("the plugin must load: {e}"));
    assert_eq!(factory.name(), "apple_fm");
    assert!(!factory.supports_custom_models());

    let models = factory
        .list_models("{}")
        .await
        .expect("listing never fails");
    let old_or_foreign = macos_major().is_none_or(|major| major < 26);
    if old_or_foreign || option_env!("QMT_APPLE_FM_SKIP_SWIFT").is_some() {
        assert!(models.is_empty(), "{models:?}");
        let err = factory.from_config("{}").err().expect("creation must fail");
        assert!(err.to_string().contains("macOS 26 or later"), "{err}");
    }
}
