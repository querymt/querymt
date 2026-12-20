// Lint guardrails (see "Lint guardrails" in AGENTS.md; thresholds in clippy.toml).
// Suppress with `#[expect(.., reason = "..")]`, never `#[allow]`: an `expect` fails
// the build once the code no longer needs it, so the suppressions only shrink.
#![warn(
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::dbg_macro,
    clippy::multiple_inherent_impl,
    clippy::todo
)]
#![forbid(clippy::too_many_arguments)]
#![cfg_attr(
    not(test),
    warn(
        clippy::excessive_nesting,
        clippy::fn_params_excessive_bools,
        clippy::large_futures,
        clippy::struct_excessive_bools,
        clippy::too_many_lines
    )
)]
#![warn(unreachable_pub)]
//! The built-in middleware of the agent (design D1, task 8.8): limits, context
//! management, output-limit recovery, the duplicate-call check, the
//! parallel-edit guard and the agent modes, with their factories and the
//! [`middleware_table`] that a runtime is built with.
//!
//! The trait, the driver and the state stay in the kernel
//! (`querymt_agent_kernel::middleware`); this package only implements them.

// Test helpers take owned values for brevity, as the kernel's tests do.

mod builder_ext;
mod builtin;
mod context;
pub mod dedup_check;
mod limits;
mod modes;
pub mod output_limit;
mod parallel_edit_guard;
mod presets;

pub use builder_ext::MiddlewareBuilderExt;
pub use builtin::{member_factory, middleware_table};
pub use context::{ContextConfig, ContextMiddleware};
pub use dedup_check::{
    DedupCheckFactory, DedupCheckMiddleware, DuplicateWarning, FunctionLocation, SimilarMatch,
};
pub use limits::{LimitsConfig, LimitsMiddleware};
pub use modes::AgentModeMiddleware;
pub use output_limit::{
    OutputLimitConfig, OutputLimitRecoveryFactory, OutputLimitRecoveryMiddleware,
};
pub use parallel_edit_guard::{ParallelEditGuard, ParallelEditGuardFactory, ParallelEditMode};
pub use presets::MiddlewarePresets;

#[cfg(test)]
mod agent_config_tests;
#[cfg(test)]
mod assembly_tests;
#[cfg(test)]
mod config_example_tests;
#[cfg(test)]
mod context_warning_tests;
#[cfg(test)]
mod dedup_check_tests;
#[cfg(test)]
mod factory_tests;
#[cfg(test)]
mod guard_loop_tests;
#[cfg(test)]
mod limits_driver_tests;
#[cfg(test)]
mod mode_history_tests;
#[cfg(test)]
mod output_limit_loop_tests;

/// Log and tracing targets come from module paths. The built-in middleware's
/// paths start with `querymt_agent_middleware` since task 8.8, so a bare
/// `querymt_agent=debug` filter keeps matching them (`env_logger` and
/// `tracing_subscriber::EnvFilter` match targets by string prefix), while a
/// filter written against the old `querymt_agent_kernel::middleware::<name>`
/// path of a moved middleware no longer does.
#[cfg(test)]
mod log_target_tests {
    const MIDDLEWARE_PATH: &str = module_path!();

    fn dedup_check_target() -> String {
        // The module path of `dedup_check`, where that middleware logs.
        let parent = MIDDLEWARE_PATH
            .strip_suffix("::log_target_tests")
            .expect("test module path ends with ::log_target_tests");
        format!("{parent}::dedup_check")
    }

    fn env_logger_enables(filter: &str, target: &str) -> bool {
        use log::Log;
        let logger = env_logger::Builder::new().parse_filters(filter).build();
        let metadata = log::Metadata::builder()
            .level(log::Level::Debug)
            .target(target)
            .build();
        logger.enabled(&metadata)
    }

    #[test]
    fn agent_log_targets_keep_querymt_agent_prefix() {
        assert!(
            MIDDLEWARE_PATH.starts_with("querymt_agent"),
            "middleware log targets must keep the `querymt_agent` prefix, got {MIDDLEWARE_PATH}"
        );
        assert_eq!(
            MIDDLEWARE_PATH,
            "querymt_agent_middleware::log_target_tests"
        );
        assert_eq!(
            dedup_check_target(),
            "querymt_agent_middleware::dedup_check"
        );
    }

    #[test]
    fn env_logger_filters_match_middleware_targets() {
        let target = dedup_check_target();
        assert!(env_logger_enables("querymt_agent=debug", &target));
        assert!(env_logger_enables(
            "querymt_agent_middleware=debug",
            &target
        ));
        assert!(env_logger_enables(
            "querymt_agent_middleware::dedup_check=debug",
            &target
        ));
        // A filter written against the old runtime path no longer matches.
        assert!(!env_logger_enables(
            "querymt_agent_kernel::middleware::dedup_check=debug",
            &target
        ));
        assert!(!env_logger_enables("libp2p=debug", &target));
    }
}
