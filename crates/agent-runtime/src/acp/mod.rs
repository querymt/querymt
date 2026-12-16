// Core ACP infrastructure
pub mod shutdown;
pub mod transport;

// Internal modules
#[doc(hidden)]
pub mod client_bridge;
pub mod cwd;
#[doc(hidden)]
pub mod delivery;
pub mod extension;
pub mod plans;
pub use querymt_agent_core::protocol;
pub mod shared;
mod snapshot_view;
#[doc(hidden)]
pub mod stdio;
#[doc(hidden)]
pub mod trace_context;

#[cfg(test)]
mod cursor_updates_tests;
#[cfg(test)]
mod extension_tests;
#[cfg(test)]
mod recorded_replay_tests;
#[cfg(test)]
mod relocated_tests;
#[cfg(test)]
mod session_core_conformance;
#[cfg(test)]
mod session_load_snapshot_tests;
#[cfg(test)]
mod subagent_updates_tests;

// Public re-exports
pub use transport::AcpTransport;

pub use stdio::{AcpSessionLoadOutcome, load_session_with_replay, serve_stdio};

mod server;
pub use server::AcpServer;
