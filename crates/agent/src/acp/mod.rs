//! ACP: the runtime's transports and protocol plus the WebSocket server.

pub use querymt_agent_acp::*;
// The ACP vocabulary the kernel keeps (`querymt_agent_runtime::acp`); the two
// hidden modules keep the attribute they have there.
#[doc(hidden)]
pub use querymt_agent_runtime::acp::{client_bridge, trace_context};
pub use querymt_agent_runtime::acp::{cwd, protocol};

pub mod websocket;
pub use websocket::serve_websocket;

#[cfg(test)]
pub(crate) mod websocket_tests;
