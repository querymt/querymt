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
//! The scheduler extension of the querymt agent (design D14): the scheduler
//! actor, the `querymt/schedules/*` methods, the schedule management API and
//! the provider of the kernel's `ScheduleControl` port.
//!
//! The composition root lists [`factory`] among the extensions of a runtime.

mod api;
mod ext;
pub mod schedules;

pub mod scheduler;

pub use ext::{Schedules, SchedulesCell, factory};

/// Log and tracing targets come from module paths. The scheduler's paths start
/// with `querymt_agent_scheduler` since task 3.11, so a bare `querymt_agent=debug`
/// filter keeps matching them (`env_logger` and `tracing_subscriber::EnvFilter`
/// match targets by string prefix), while a filter written against the old
/// `querymt_agent_kernel::scheduler` path no longer does.
#[cfg(test)]
mod log_target_tests {
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::layer::SubscriberExt;

    const SCHEDULER_PATH: &str = module_path!();

    fn scheduler_actor_target() -> String {
        // The module path of `scheduler`, where the actor logs.
        let parent = SCHEDULER_PATH
            .strip_suffix("::log_target_tests")
            .expect("test module path ends with ::log_target_tests");
        format!("{parent}::scheduler")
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

    /// Evaluates `tracing::enabled!` at a fresh call site (tracing caches
    /// interest per call site) under an `EnvFilter` built from `$filter`.
    macro_rules! tracing_enables {
        ($filter:expr) => {{
            let subscriber = tracing_subscriber::registry().with(EnvFilter::new($filter));
            tracing::subscriber::with_default(subscriber, || {
                tracing::enabled!(target: SCHEDULER_PATH, tracing::Level::DEBUG)
            })
        }};
    }

    #[test]
    fn agent_log_targets_keep_querymt_agent_prefix() {
        assert!(
            SCHEDULER_PATH.starts_with("querymt_agent"),
            "scheduler log targets must keep the `querymt_agent` prefix, got {SCHEDULER_PATH}"
        );
        assert_eq!(SCHEDULER_PATH, "querymt_agent_scheduler::log_target_tests");
        assert_eq!(
            scheduler_actor_target(),
            "querymt_agent_scheduler::scheduler"
        );
    }

    #[test]
    fn env_logger_filters_match_scheduler_targets() {
        let target = scheduler_actor_target();
        assert!(env_logger_enables("querymt_agent=debug", &target));
        assert!(env_logger_enables("querymt_agent_scheduler=debug", &target));
        assert!(env_logger_enables(
            "querymt_agent_scheduler::scheduler=debug",
            &target
        ));
        // A filter written against the old runtime path no longer matches.
        assert!(!env_logger_enables(
            "querymt_agent_kernel::scheduler=debug",
            &target
        ));
        assert!(!env_logger_enables("libp2p=debug", &target));
    }

    #[test]
    fn tracing_env_filters_match_scheduler_targets() {
        assert!(tracing_enables!("querymt_agent=debug"));
        assert!(tracing_enables!("querymt_agent_scheduler=debug"));
        assert!(!tracing_enables!("querymt_agent_kernel::scheduler=debug"));
        assert!(!tracing_enables!("libp2p=debug"));
    }
}
