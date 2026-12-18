//! The "Usage data" choice: whether this app, the update checks and the local
//! `qmtcode` agents it starts may report to QueryMT.
//!
//! One saved value (`Prefs::telemetry`) governs three things:
//! - update checks and downloads go through `query.mt` (counted by event,
//!   channel, version, platform and country) instead of straight to GitHub;
//! - local agent processes are started without `QMT_NO_TELEMETRY=1`;
//! - the app's own OpenTelemetry export goes to [`OTLP_ENDPOINT`].
//!
//! Opt-out, with an explicit page in setup: `None` means "not asked yet" and
//! behaves as off, so nothing is reported before the user has seen the page.
//! `QMT_NO_TELEMETRY` in the app's own environment forbids everything, whatever
//! was saved.

/// The environment variable that turns QueryMT telemetry off (any value).
#[cfg(not(target_family = "wasm"))]
pub const ENV_OFF: &str = "QMT_NO_TELEMETRY";

/// Where the app and `qmtcode` send OpenTelemetry data (the same collector as
/// `querymt_utils::telemetry::DEFAULT_OTLP_ENDPOINT`).
#[cfg(not(target_family = "wasm"))]
pub const OTLP_ENDPOINT: &str = "https://otel.query.mt";

/// Whether the environment of this process forbids reporting.
pub fn env_forbids() -> bool {
    #[cfg(not(target_family = "wasm"))]
    {
        std::env::var_os(ENV_OFF).is_some()
    }
    // The browser build has no updater, no local agents and no exporter.
    #[cfg(target_family = "wasm")]
    {
        true
    }
}

/// What a start does with the saved value. A saved state without the field
/// belongs to someone who used the app before this choice existed: on, as the
/// default says. No saved state (a fresh install) stays undecided until the
/// setup page.
pub fn after_load(state_existed: bool, saved: Option<bool>) -> Option<bool> {
    match (state_existed, saved) {
        (_, Some(choice)) => Some(choice),
        (true, None) => Some(true),
        (false, None) => None,
    }
}

/// Whether reporting is on: the saved choice, unless the environment forbids
/// it. Not asked yet is off.
pub fn effective(saved: Option<bool>, env_forbids: bool) -> bool {
    !env_forbids && saved.unwrap_or(false)
}

/// The effective choice as saved on disk, read before the app starts (the
/// exporter is built before the store exists).
#[cfg(not(target_family = "wasm"))]
pub fn persisted_effective() -> bool {
    effective(crate::store::persist::persisted_telemetry(), env_forbids())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_install_is_undecided_and_an_upgrade_is_on() {
        assert_eq!(after_load(false, None), None);
        assert_eq!(after_load(true, None), Some(true));
        assert_eq!(after_load(true, Some(false)), Some(false));
        assert_eq!(after_load(false, Some(true)), Some(true));
    }

    #[test]
    fn undecided_is_off_and_the_environment_wins() {
        assert!(!effective(None, false));
        assert!(effective(Some(true), false));
        assert!(!effective(Some(false), false));
        assert!(!effective(Some(true), true));
        assert!(!effective(None, true));
    }
}
