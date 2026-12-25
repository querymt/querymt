// Lint guardrails (see "Lint guardrails" in AGENTS.md; thresholds in clippy.toml).
// Suppress with `#[expect(.., reason = "..")]`, never `#[allow]`: an `expect` fails
// the build once the code no longer needs it, so the suppressions only shrink.
#![warn(
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::dbg_macro,
    clippy::multiple_inherent_impl,
    clippy::todo
)]
#![cfg_attr(
    not(test),
    warn(
        clippy::excessive_nesting,
        clippy::fn_params_excessive_bools,
        clippy::large_futures,
        clippy::struct_excessive_bools,
        clippy::too_many_lines
    )
)]
#![recursion_limit = "256"]
#![warn(unreachable_pub)]
// Test helpers take owned arguments for ergonomic call sites.
//! Kernel of the querymt agent.
//!
//! The agent handle, session actors, the extension contract and ports, the
//! turn loop, MCP connections, compaction, snapshots and undo. Depends on the
//! config, core, index, knowledge and services packages and on the protocol
//! types; the SQLite implementation only under `test-support` and in tests.

/// An item that is `pub` under `test-support` (and in the kernel's own tests)
/// for the tests of other packages, and `pub(crate)` otherwise (DEV-108,
/// DEV-226). Attributes and doc comments go inside the braces. rustfmt does
/// not format the item inside the braces.
macro_rules! test_support_pub {
    ($(#[$meta:meta])* $kind:ident $($item:tt)*) => {
        $(#[$meta])*
        #[cfg(any(test, feature = "test-support"))]
        pub $kind $($item)*
        $(#[$meta])*
        #[cfg(not(any(test, feature = "test-support")))]
        pub(crate) $kind $($item)*
    };
}

pub mod acp;
pub mod agent;
pub mod chat_session;
pub mod control;
pub mod elicitation;
pub mod error;
pub mod extension;
pub mod mcp_auth;
pub mod middleware;
pub mod profile_host;
pub mod send_agent;
pub mod session;

// The lower packages' modules under the names the kernel's own lines use
// (`crate::config::…`, `crate::template::…`, `crate::tools::…`,
// `crate::worktree::…`). These are private names, not public items: the kernel
// re-exports none of them (task 9.7, deviations.md DEV-212, "9.7 layout and
// façade, one answer." point 2); users outside the kernel name the home package.
#[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
#[allow(
    clippy::useless_attribute,
    unused_imports,
    reason = "unused in some build configs"
)]
use querymt_agent_config::{config, template};
#[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
#[allow(
    clippy::useless_attribute,
    unused_imports,
    reason = "unused in some build configs"
)]
use querymt_agent_services::{tools, worktree};

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(
    not(test),
    expect(clippy::allow_attributes, reason = "fires in some build configs only")
)]
#[cfg_attr(
    not(test),
    allow(dead_code, unused_imports, reason = "unused in some build configs")
)]
pub mod test_utils;

pub use agent::{AgentRuntime, KernelContext, SessionActor, SessionRegistry};
pub use error::AgentError;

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
