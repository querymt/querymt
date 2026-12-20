//! ACP: the runtime's transports and protocol plus the WebSocket server.

pub use querymt_agent_acp::*;
// The glob would also export the package's `elicitation_recovery` here; its
// one façade path is `crate::control::elicitation_recovery` (task 9.3, Q9:
// the surface of this module is unchanged). The private import shadows it.
#[expect(
    unused_imports,
    hidden_glob_reexports,
    reason = "unused in some build configs"
)]
use querymt_agent_acp::elicitation_recovery;
// The ACP vocabulary the kernel keeps (`querymt_agent_kernel::acp`); the two
// hidden modules keep the attribute they have there.
#[doc(hidden)]
pub use querymt_agent_kernel::acp::{client_bridge, trace_context};
pub use querymt_agent_kernel::acp::{cwd, protocol};

pub mod websocket;
pub use websocket::serve_websocket;

#[cfg(test)]
pub(crate) mod websocket_tests;
