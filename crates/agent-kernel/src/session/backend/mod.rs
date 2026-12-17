//! Unified storage backend abstraction.
//!
//! the `StorageBackend` trait lives in `querymt-agent-core`; `db_path` holds
//! the default database location helpers (runtime layer).

pub mod db_path;

pub use db_path::*;
// Kernel contract: gives session::backend::StorageBackend, the type of
// KernelContext::storage; the feature packages and querymt_agent::session::backend name it here.
pub use querymt_agent_core::session::backend::*;
