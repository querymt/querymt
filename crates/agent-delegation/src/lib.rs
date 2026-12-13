//! Delegation of the querymt agent: the orchestrator, the roster and its
//! members, the `delegate` tool, the roster methods of `querymt/agents/*` and
//! the root builder. An extension of the runtime kernel (`querymt-agent-runtime`):
//! the composition root lists it, and the kernel does not name it.
mod core;
pub mod delegate;
pub(crate) mod ext_roster;
pub mod member;
pub mod members;
pub mod protocol_targets;
pub mod root;
pub mod roster;
pub mod roster_changes;
pub(crate) mod service;
use querymt_agent_core::delegation::model_overrides;
mod summarizer;
pub(crate) mod wait;
pub(crate) mod watchdog;

#[cfg(any(test, feature = "test-support"))]
pub use core::resolve_delegate_provider_node;
// Re-export public items from core
pub use core::*;
pub use model_overrides::{
    DelegateModelOverride, DelegateModelOverrideStore, DelegateReasoningEffort,
};
pub use querymt_agent_core::delegation::roster::AgentInfo;

pub use delegate::DelegateTool;
pub use root::{RootParts, build_root, delegation_enabled};
pub use roster_changes::RosterHandle;
pub use service::DelegationHandle;
pub use summarizer::DelegationSummarizer;

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(unused_imports, dead_code))]
pub mod delegation_loop_fixtures;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(unused_imports, dead_code))]
pub mod root_fixtures;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(unused_imports, dead_code))]
pub mod test_utils;

#[cfg(test)]
mod delegation_loop_tests;
#[cfg(test)]
mod forwarding_tests;
#[cfg(test)]
mod handoff_announcement_tests;
#[cfg(test)]
pub(crate) mod handoff_tests;
#[cfg(test)]
mod mcp_tool_tests;
#[cfg(test)]
mod member_tests;
#[cfg(test)]
mod root_tests;
#[cfg(test)]
mod roster_ext_tests;
#[cfg(test)]
mod session_host_tests;
#[cfg(test)]
mod startup_span_tests;
#[cfg(test)]
pub(crate) mod template_vars_tests;
#[cfg(test)]
mod wait_driver_tests;
#[cfg(test)]
mod wait_turn_tests;
