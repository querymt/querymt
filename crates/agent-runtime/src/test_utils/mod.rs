//! Test utilities for agent testing
//!
//! This module provides shared mocks, helpers, and test infrastructure
//! to reduce code duplication across test files.

pub mod drivers;
pub mod fixtures;
pub mod helpers;
pub mod hook_rig;
pub mod mcp_harness;
pub mod mocks;
pub mod stand_ins;
#[cfg(any(test, feature = "test-support"))]
pub mod warn_capture;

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
