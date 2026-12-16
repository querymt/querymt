//! Test utilities for agent testing
//!
//! This module provides shared mocks, helpers, and test infrastructure
//! to reduce code duplication across test files.

pub mod drivers;
pub mod fixtures;
pub mod helpers;
pub mod history_rig;
pub mod hook_rig;
pub mod load_snapshot_rig;
pub mod mcp_harness;
pub mod mcp_resume_rig;
pub mod mcp_tool_rig;
pub mod mocks;
pub mod prompt_usage_rig;
pub mod stand_ins;
#[cfg(any(test, feature = "test-support"))]
pub use querymt_agent_services::test_helpers::warn_capture;

// Re-export commonly used items
pub use drivers::*;
pub use fixtures::*;
pub use helpers::*;
pub use hook_rig::HookRig;
pub use mocks::*;
pub use stand_ins::{
    BatchNote, CONTEXT_DRIVER, CompactionTrigger, DEDUP_DRIVER, FallbackSize, GUARD_DRIVER,
    NamedDriver, PriceCap, RECOVERY_DRIVER, StepLimit, stub_middleware_table,
};
