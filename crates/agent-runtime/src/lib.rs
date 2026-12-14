#![recursion_limit = "256"]
// Test helpers take owned arguments for ergonomic call sites.
#![cfg_attr(test, allow(clippy::needless_pass_by_value))]
//! Runtime layer of the querymt agent.
//!
//! The agent handle and session actors, ACP (except the WebSocket server),
//! mesh and remote sessions, auth, configuration, hooks, middleware and the
//! profile host contract. Depends on the services, knowledge, index and core
//! crates (design D1); the SQLite implementation is a dev-dependency used by
//! tests and by the `test-support` feature.

/// An item that is `pub(crate)` in production and `pub` under `test-support`, for the
/// tests of the packages that use the runtime (DEV-108, DEV-139). The first arms take the
/// attributes of a struct, enum or function; the last takes a module or an import.
macro_rules! test_support_pub {
    ($(#[$m:meta])* struct $($item:tt)*) => {
        test_support_pub!(@both $(#[$m])* [struct $($item)*]);
    };
    ($(#[$m:meta])* enum $($item:tt)*) => {
        test_support_pub!(@both $(#[$m])* [enum $($item)*]);
    };
    ($(#[$m:meta])* fn $($item:tt)*) => {
        test_support_pub!(@both $(#[$m])* [fn $($item)*]);
    };
    ($(#[$m:meta])* async fn $($item:tt)*) => {
        test_support_pub!(@both $(#[$m])* [async fn $($item)*]);
    };
    (@both $(#[$m:meta])* [$($item:tt)*]) => {
        $(#[$m])*
        #[cfg(any(test, feature = "test-support"))]
        pub $($item)*
        $(#[$m])*
        #[cfg(not(any(test, feature = "test-support")))]
        pub(crate) $($item)*
    };
    ($($item:tt)*) => {
        #[cfg(any(test, feature = "test-support"))]
        pub $($item)*
        #[cfg(not(any(test, feature = "test-support")))]
        pub(crate) $($item)*
    };
}

pub mod acp;
pub mod agent;
pub mod api;
pub mod chat_session;
pub mod config;
pub mod control;
pub mod elicitation;
pub mod error;
pub mod extension;
pub mod knowledge;
pub mod mcp_auth;
pub mod middleware;
#[cfg(feature = "plugin-loaders")]
pub mod plugin_update;
pub mod profile_host;
pub mod send_agent;
pub mod session;
pub mod template;

/// Tools: the services-layer tools plus the agent-aware built-ins.
#[allow(unused_imports)]
pub mod tools {
    pub use querymt_agent_services::tools::*;

    pub mod builtins {
        #[allow(unused_imports)]
        pub use crate::agent::builtin_tools::{all_builtin_tools, builtin_tool_names};
        pub use querymt_agent_services::tools::builtins::*;
    }
}

/// Managed worktrees: the services layer (plus the SQLite registry in tests).
#[allow(unused_imports)]
pub mod worktree {
    #[cfg(any(test, feature = "test-support"))]
    pub use querymt_agent_services::worktree::test_support;
    pub use querymt_agent_services::worktree::*;
    #[cfg(any(test, feature = "test-support"))]
    pub use querymt_agent_sqlite::repo_workspace;
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
pub mod test_utils;

pub use agent::{AgentRuntime, KernelContext, SessionActor, SessionRegistry};
pub use error::AgentError;
pub use querymt_utils::secret_store::SecretStore;
