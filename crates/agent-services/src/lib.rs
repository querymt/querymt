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
//! Services layer of the querymt agent.
//!
//! Accounting, managed worktrees, snapshots, export, the built-in tools that
//! only need the `ToolContext` contract, verification and the event plumbing.
//! Depends on `querymt-agent-core`, `-index` and `-knowledge` (design D1); the
//! SQLite implementation is a dev-dependency used by tests.

/// Contract types from core plus the repository-knowledge crate, at their old
/// paths.
pub(crate) mod knowledge {
    pub use querymt_agent_core::knowledge::*;
    pub use querymt_agent_knowledge as repository;
    #[cfg(test)]
    pub use querymt_agent_sqlite::knowledge::sqlite;
}

pub mod accounting;
pub mod control;
pub mod event_fanout;
pub mod event_sink;
pub mod export;
pub mod model_heuristics;
pub mod model_images;
pub mod model_info;
pub mod process;
pub mod session;
pub mod session_event_stream;
pub mod snapshot;
pub mod tasks;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_helpers;
pub mod tools;
pub mod verification;
pub mod workspace_query;
pub mod worktree;
