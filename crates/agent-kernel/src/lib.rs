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

pub mod acp;
pub mod agent;
pub mod chat_session;
pub use querymt_agent_config::{config, template};
pub mod control;
pub mod elicitation;
pub mod error;
pub mod extension;
pub mod knowledge;
pub mod mcp_auth;
pub mod middleware;
pub mod profile_host;
pub mod send_agent;
pub mod session;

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

/// Log and tracing targets come from module paths. The kernel's paths start
/// with `querymt_agent_kernel` since task 9.7, so a bare `querymt_agent=debug`
/// filter keeps matching them (`env_logger` matches targets by string prefix),
/// while a filter written against the old `querymt_agent_runtime` path no
/// longer does.
#[cfg(test)]
mod log_target_tests {
    const KERNEL_PATH: &str = module_path!();

    fn session_target() -> String {
        let parent = KERNEL_PATH
            .strip_suffix("::log_target_tests")
            .expect("test module path ends with ::log_target_tests");
        format!("{parent}::agent::session_actor")
    }

    fn env_logger_enables(filter: &str, target: &str) -> bool {
        use log::Log;
        let logger = env_logger::Builder::new().parse_filters(filter).build();
        let metadata = log::Metadata::builder()
            .level(log::Level::Debug)
            .target(target)
            .build();
        logger.enabled(&metadata)
    }

    #[test]
    fn agent_log_targets_keep_querymt_agent_prefix() {
        assert!(
            KERNEL_PATH.starts_with("querymt_agent"),
            "kernel log targets must keep the `querymt_agent` prefix, got {KERNEL_PATH}"
        );
        assert_eq!(KERNEL_PATH, "querymt_agent_kernel::log_target_tests");
        assert_eq!(
            session_target(),
            "querymt_agent_kernel::agent::session_actor"
        );
    }

    #[test]
    fn env_logger_filters_match_kernel_targets() {
        let target = session_target();
        assert!(env_logger_enables("querymt_agent=debug", &target));
        assert!(env_logger_enables("querymt_agent_kernel=debug", &target));
        assert!(env_logger_enables(
            "querymt_agent_kernel::agent=debug",
            &target
        ));
        // A filter written against the old runtime path no longer matches.
        assert!(!env_logger_enables(
            "querymt_agent_runtime::agent=debug",
            &target
        ));
        assert!(!env_logger_enables("libp2p=debug", &target));
    }
}
