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
//! Bottom layer of the querymt agent.
//!
//! Holds plain types, storage contracts and helpers that every other agent
//! layer depends on. This crate must not depend on any other `querymt-agent-*`
//! crate, nor on `rmcp`, `querymt-utils` or `rusqlite` (design D1 and D7).

pub mod cache_hints;
pub mod config;
pub mod delegation;
pub mod diff_paths;
pub mod dotagents;
pub mod dotagents_automation;
pub mod dotagents_tasks;
pub mod history;
pub mod hook_context;
pub mod knowledge;
pub mod meta;
pub mod model;
pub mod path;
pub mod projection;
pub mod prompt_text;
pub mod protocol;
pub mod run_lease_path;
pub mod session;
pub mod session_control;
pub mod slash;
pub mod stage;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod turn_policy;
pub mod type_map;
pub mod worktree;

// Wire types live in `querymt-agent-protocol-types`; the old paths keep resolving.
pub use querymt_agent_protocol_types::{
    accounting, agent_mode, dedup, delegation_update, elicitation, events, hash, replay,
    runtime_status, snapshot_id, stream_cursor, verification,
};

pub use diff_paths::DiffPaths;
pub use hook_context::HookContextContribution;
pub use turn_policy::{OriginId, TurnPolicy};

// The wire types come from `agent-client-protocol-schema` directly, while
// `protocol` re-exports them through `agent-client-protocol`. If the two
// resolve to different schema versions this stops compiling.
const _: fn(
    querymt_agent_protocol_types::protocol::SessionNotification,
) -> agent_client_protocol::v1::schema::SessionNotification = |n| n;
