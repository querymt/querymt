use crate::worktree::domain::BaselineMode;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Managed Git worktree workspace settings (`[agent.workspace]` /
/// `[quorum.workspace]`).
///
/// Settings only *enable the capability* and tune how a requested worktree is
/// built. Isolation itself stays an explicit per-request decision: an option-less
/// session is local whether or not the service is enabled.
///
/// ```toml
/// [agent.workspace]
/// enabled = true
/// # storage_root = "~/.qmt/worktrees"   # relative paths resolve against the config file
/// # baseline = "commit"                 # "commit" | "current_working_tree"
/// # after_accept = "keep"              # "keep" | "archive" | "remove"
///
/// [agent.workspace.gc]
/// # after_integration = false           # collect worktrees after each integration
/// # retain_refs_days = 30               # 0..=3650
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceSettings {
    /// Build a workspace service. Default `false`: no service, behavior unchanged.
    pub enabled: bool,

    /// Durable storage root for managed checkouts. Defaults to
    /// `<qmt config dir>/worktrees` (`~/.qmt/worktrees`). A leading `~/` is
    /// expanded; relative paths resolve against the config file.
    pub storage_root: Option<PathBuf>,

    /// Default baseline for explicitly requested top-level isolation that does
    /// not choose one itself. It never decides *whether* to isolate. Delegates
    /// always start from the parent's working contents.
    pub baseline: BaselineMode,

    /// What happens to a delegate's worktree after `accept_delegation_result`
    /// integrated its result. Default `keep`.
    pub after_accept: AfterAccept,

    /// Garbage collection of worktrees (`/worktree gc`).
    pub gc: WorkspaceGcSettings,
}

/// Largest accepted `[agent.workspace.gc] retain_refs_days` (about ten years).
pub const MAX_RETAIN_REFS_DAYS: u32 = 3650;

/// Default `[agent.workspace.gc] retain_refs_days`.
pub const DEFAULT_RETAIN_REFS_DAYS: u32 = 30;

/// Parse `retain_refs_days` so a wrong type, a negative number or a value above
/// [`MAX_RETAIN_REFS_DAYS`] names the key, which serde's own messages do not.
fn deserialize_retain_refs_days<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let named = |detail: String| {
        serde::de::Error::custom(format!(
            "gc.retain_refs_days must be an integer in 0..={MAX_RETAIN_REFS_DAYS}: {detail}"
        ))
    };
    let days = u64::deserialize(deserializer).map_err(|error| named(error.to_string()))?;
    u32::try_from(days)
        .ok()
        .filter(|days| *days <= MAX_RETAIN_REFS_DAYS)
        .ok_or_else(|| named(format!("got {days}")))
}

/// Parse `after_integration` so a wrong type names the key.
fn deserialize_after_integration<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    bool::deserialize(deserializer).map_err(|error| {
        serde::de::Error::custom(format!("gc.after_integration must be a boolean: {error}"))
    })
}

/// Worktree garbage collection settings (`[agent.workspace.gc]` /
/// `[quorum.workspace.gc]`).
///
/// ```toml
/// [agent.workspace.gc]
/// after_integration = true
/// retain_refs_days = 30
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceGcSettings {
    /// Run a collection of the repository after every successful acceptance or
    /// merge. Default `false`.
    #[serde(default)]
    pub after_integration: bool,

    /// Days a removed worktree's result, baseline and integration refs and its
    /// branch are kept once every result of it is integrated. `0` deletes them
    /// at the first collection after removal. Default 30, range `0..=3650`.
    #[serde(default = "default_retain_refs_days")]
    #[schemars(range(min = 0, max = 3650))]
    pub retain_refs_days: u32,
}

fn default_retain_refs_days() -> u32 {
    DEFAULT_RETAIN_REFS_DAYS
}

impl Default for WorkspaceGcSettings {
    fn default() -> Self {
        Self {
            after_integration: false,
            retain_refs_days: DEFAULT_RETAIN_REFS_DAYS,
        }
    }
}

impl<'de> Deserialize<'de> for WorkspaceGcSettings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            #[serde(default, deserialize_with = "deserialize_after_integration")]
            after_integration: bool,
            #[serde(
                default = "default_retain_refs_days",
                deserialize_with = "deserialize_retain_refs_days"
            )]
            retain_refs_days: u32,
        }

        let raw = Raw::deserialize(deserializer)?;
        Ok(Self {
            after_integration: raw.after_integration,
            retain_refs_days: raw.retain_refs_days,
        })
    }
}

/// Retirement of a delegate's worktree once its result is integrated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AfterAccept {
    /// Leave the worktree as it is.
    #[default]
    Keep,
    /// Archive it: it stays on disk, but no session can run in it.
    Archive,
    /// Archive it and remove the checkout. Removal is conservative: anything
    /// not preserved by a result ref or commit keeps the checkout in place.
    Remove,
}

impl WorkspaceSettings {
    /// Settings with the service enabled and every other value defaulted.
    pub fn enabled() -> Self {
        Self {
            enabled: true,
            ..Self::default()
        }
    }

    /// Resolve a relative `storage_root` against the directory of the config
    /// file it was written in.
    #[doc(hidden)]
    pub fn anchored_at(mut self, config_dir: &Path) -> Self {
        if let Some(root) = self.storage_root.take() {
            self.storage_root = Some(
                if root.is_relative() && !starts_with_tilde(root.as_path()) {
                    config_dir.join(root)
                } else {
                    root
                },
            );
        }
        self
    }
}

fn starts_with_tilde(path: &Path) -> bool {
    path.components()
        .next()
        .is_some_and(|c| c.as_os_str() == "~")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let settings: WorkspaceSettings = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(
            settings.gc,
            WorkspaceGcSettings {
                after_integration: false,
                retain_refs_days: 30
            }
        );
        assert_eq!(settings, WorkspaceSettings::default());
    }

    #[test]
    fn out_of_range_retention_is_rejected() {
        for bad in [
            serde_json::json!(3651),
            serde_json::json!(-1),
            serde_json::json!("30"),
        ] {
            let err = serde_json::from_value::<WorkspaceSettings>(
                serde_json::json!({"gc": {"retain_refs_days": bad}}),
            )
            .unwrap_err()
            .to_string();
            assert!(
                err.contains("retain_refs_days") && err.contains("0..=3650"),
                "{err}"
            );
        }
    }

    #[test]
    fn gc_accepts_valid_values() {
        for days in [0, 1, 3650] {
            let settings: WorkspaceSettings = serde_json::from_value(
                serde_json::json!({"gc": {"after_integration": true, "retain_refs_days": days}}),
            )
            .unwrap();
            assert!(settings.gc.after_integration);
            assert_eq!(settings.gc.retain_refs_days, days);
            let back: WorkspaceSettings =
                serde_json::from_value(serde_json::to_value(&settings).unwrap()).unwrap();
            assert_eq!(back, settings);
        }
        let err = serde_json::from_value::<WorkspaceSettings>(
            serde_json::json!({"gc": {"retention": 3}}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("retention"), "{err}");
    }
}
