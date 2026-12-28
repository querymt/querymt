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
//! Deterministic session view reducer.
//!
//! Turns the agent's session output (load snapshot, ACP `session/update`
//! notifications, older-history pages) and client observations into one
//! conversation view with change reports. It has no async runtime and builds
//! for `wasm32-unknown-unknown`.

pub mod bounded;
pub mod entry;
pub mod input;
pub mod view;

#[cfg(feature = "test-support")]
pub mod testing;

mod client;
mod core;
mod cursors;
mod decode;
mod history;
mod project;
mod snapshot;
mod store;
mod subagents;
mod updates;
mod usage;

pub use crate::core::SessionCore;
pub use crate::store::{MessageTimes, RunTimes, TakenInput, TurnRef};
pub use querymt_agent_protocol_types::session::reference;

/// Version of the input and output shapes. Bumped whenever a shape changes in a
/// way old clients cannot read.
///
/// 2: subagents replace delegations (`header.subagents`, no `delegation_update` input).
pub const SCHEMA_VERSION: u32 = 2;
