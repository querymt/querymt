//! Load options of the serializable `.agents` Protocol settings.
//!
//! The settings are data of the configuration (`querymt_agent_runtime::config`, below this
//! package, design D1); turning them into load options is this package's.

use super::DotagentsLoadOptions;
use querymt_agent_runtime::config::DotagentsSettings;
#[cfg(test)]
use querymt_agent_runtime::config::{DotagentsStrictness, DotagentsTaskTrustPolicy};

/// Convert serializable settings to runtime load options.
pub fn load_options(settings: &DotagentsSettings) -> DotagentsLoadOptions {
    let mut options = DotagentsLoadOptions::disabled()
        .with_enabled(settings.enabled)
        .with_global_enabled(settings.global_enabled)
        .with_workspace_enabled(settings.workspace_enabled)
        .with_strictness(settings.strictness)
        .with_workspace_task_trust(settings.workspace_task_trust);
    if let Some(workspace) = &settings.workspace {
        options = options.with_workspace(workspace);
    }
    if let Some(root) = &settings.global_root {
        options = options.with_global_root(root);
    }
    if let Some(root) = &settings.workspace_root {
        options = options.with_workspace_root(root);
    }
    if let Some(preset) = &settings.selected_model_preset {
        options = options.with_selected_model_preset(preset);
    }
    for root in &settings.trusted_roots {
        options = options.with_trusted_root(root);
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_disabled_with_both_layers_available_when_enabled() {
        let settings = DotagentsSettings::default();
        assert!(!settings.enabled);
        assert!(settings.global_enabled);
        assert!(settings.workspace_enabled);
        assert_eq!(settings.strictness, DotagentsStrictness::Compatibility);
        assert_eq!(
            settings.workspace_task_trust,
            DotagentsTaskTrustPolicy::Prompt
        );
        assert!(!load_options(&settings).is_enabled());
    }

    #[test]
    fn toml_round_trip_preserves_all_settings() {
        let input = r#"
enabled = true
workspace = "/workspace"
global_root = "/global"
workspace_root = "/workspace/.agents"
global_enabled = false
workspace_enabled = true
selected_model_preset = "fast"
trusted_roots = ["/shared"]
strictness = "strict"
workspace_task_trust = "deny"
"#;
        let settings: DotagentsSettings = toml::from_str(input).unwrap();
        let encoded = toml::to_string(&settings).unwrap();
        let decoded: DotagentsSettings = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded, settings);

        let options = load_options(&settings);
        assert!(options.is_enabled());
        assert!(!options.is_global_enabled());
        assert_eq!(options.selected_model_preset(), Some("fast"));
        assert_eq!(options.strictness(), DotagentsStrictness::Strict);
        assert_eq!(
            settings.workspace_task_trust,
            DotagentsTaskTrustPolicy::Deny
        );
        assert_eq!(
            options.workspace_task_trust(),
            DotagentsTaskTrustPolicy::Deny
        );
    }
}
