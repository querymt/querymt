//! The built-in middleware of the agent (design D1, task 8.8): limits, context
//! management, output-limit recovery, the duplicate-call check, the
//! parallel-edit guard and the agent modes, with their factories and the
//! [`middleware_table`] that a runtime is built with.
//!
//! The trait, the driver and the state stay in the kernel
//! (`querymt_agent_runtime::middleware`); this package only implements them.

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
mod context_warning_tests;
#[cfg(test)]
mod dedup_check_tests;
