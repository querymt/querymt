//! The serializable `.agents` Protocol settings of a configuration file, in the
//! configuration package below the dotagents extension (design D1, task 8.5).
//! Turning them into load options is `dotagents::load_options`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// How strictly the loader treats error diagnostics during resolution.
///
/// This controls whether an error diagnostic is fatal for the resolved
/// configuration as a whole, or whether unaffected valid entries remain
/// available. Runtime activation (see the runtime adapters) additionally uses
/// this to decide whether construction fails or continues with warnings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DotagentsStrictness {
    /// Activate valid entries, return structured warnings, and fail only when
    /// the selected root configuration cannot be applied safely.
    #[default]
    Compatibility,
    /// Fail resolution when any error diagnostic is present.
    Strict,
}

impl DotagentsStrictness {
    /// Whether this policy treats error diagnostics as fatal.
    pub fn is_strict(self) -> bool {
        matches!(self, DotagentsStrictness::Strict)
    }
}

/// Host policy for workspace protocol tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DotagentsTaskTrustPolicy {
    /// Ask the host and remain pending when no approval mechanism exists.
    #[default]
    Prompt,
    /// Never activate workspace protocol tasks.
    Deny,
    /// Activate without approval. This is intentionally and explicitly unsafe.
    Allow,
}

/// Opt-in protocol configuration.
///
/// The default is disabled, preserving all existing TOML-only and programmatic
/// behavior. Roots and workspace are only consulted when `enabled = true`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DotagentsSettings {
    /// Enable `.agents` discovery and loading.
    pub enabled: bool,
    /// Workspace used to derive `<workspace>/.agents`.
    pub workspace: Option<PathBuf>,
    /// Explicit global protocol root override.
    pub global_root: Option<PathBuf>,
    /// Explicit workspace protocol root override.
    pub workspace_root: Option<PathBuf>,
    /// Whether the global layer is enabled.
    #[serde(default = "default_true")]
    pub global_enabled: bool,
    /// Whether the workspace layer is enabled.
    #[serde(default = "default_true")]
    pub workspace_enabled: bool,
    /// Selected `models.json` preset.
    pub selected_model_preset: Option<String>,
    /// Additional roots trusted by confined resolution.
    pub trusted_roots: Vec<PathBuf>,
    /// Error handling policy.
    pub strictness: DotagentsStrictness,
    /// Trust policy for repository-controlled workspace repeat tasks.
    pub workspace_task_trust: DotagentsTaskTrustPolicy,
}

fn default_true() -> bool {
    true
}

impl Default for DotagentsSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            workspace: None,
            global_root: None,
            workspace_root: None,
            global_enabled: true,
            workspace_enabled: true,
            selected_model_preset: None,
            trusted_roots: Vec::new(),
            strictness: DotagentsStrictness::Compatibility,
            workspace_task_trust: DotagentsTaskTrustPolicy::Prompt,
        }
    }
}
