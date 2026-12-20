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
//! Plain wire types that QueryMT agents and clients exchange.
//!
//! Agent events, the load-snapshot payload and its parts, and session
//! input-state notifications. This crate is serde and typeshare only: it has no
//! async runtime and builds for `wasm32-unknown-unknown`, so a browser client and
//! the agent depend on the same definitions.

pub mod accounting;
pub mod agent_mode;
pub mod capabilities;
pub mod dedup;
pub mod delegation_update;
pub mod elicitation;
pub mod events;
pub mod hash;
pub mod mesh_notifications;
pub mod models;
pub mod names;
pub mod protocol;
pub mod replay;
pub mod runtime_status;
pub mod session;
pub mod snapshot_id;
pub mod stream_cursor;
pub mod verification;
pub mod worktree;
