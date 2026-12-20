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
//! SQLite implementation of the querymt agent storage contracts.
//!
//! Depends only on `querymt-agent-core` (design D1). This is the one agent
//! package, besides `querymt-agent-knowledge`'s own cache file, that talks to
//! `rusqlite`.

pub mod backend;
#[cfg(test)]
mod delegation_override_tests;
pub mod error;
pub mod knowledge;
#[cfg(test)]
mod location_tests;
pub mod repo_dotagents_automation;
pub mod repo_dotagents_tasks;
pub mod repo_schedule;
pub mod repo_workspace;
pub mod session;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
