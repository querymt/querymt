//! The built-in middleware of the agent (design D1, task 8.8): limits, context
//! management, output-limit recovery, the duplicate-call check, the
//! parallel-edit guard and the agent modes, with their factories and the
//! [`middleware_table`] that a runtime is built with.
//!
//! The trait, the driver and the state stay in the kernel
//! (`querymt_agent_runtime::middleware`); this package only implements them.

// Test helpers take owned values for brevity, as the kernel's tests do.
#![cfg_attr(test, allow(clippy::needless_pass_by_value))]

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
