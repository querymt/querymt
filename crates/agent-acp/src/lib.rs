//! The ACP package of the agent (design D1, task 9.3): the ACP translator and
//! its server, the stdio transport, the delivery of events to a client, the
//! plans announcement, the elicitation-recovery methods and the extension that
//! registers them.
//!
//! The kernel keeps the ACP vocabulary it speaks (`querymt_agent_runtime::acp`:
//! `protocol`, `client_bridge`, `cwd`, `trace_context`); this package depends on
//! the kernel and on no feature package.

pub mod elicitation_recovery;
#[doc(hidden)]
pub mod delivery;
pub mod extension;
pub mod plans;
mod server;
pub mod shared;
pub mod shutdown;
mod snapshot_view;
#[doc(hidden)]
pub mod stdio;
pub mod transport;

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

pub use server::AcpServer;
pub use stdio::{AcpSessionLoadOutcome, load_session_with_replay, serve_stdio};
pub use transport::AcpTransport;
