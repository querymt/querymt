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
#![warn(unreachable_pub)]
//! Delegation of the querymt agent: the orchestrator, the roster and its
//! members, the `delegate` tool, the roster methods of `querymt/agents/*` and
//! the root builder. An extension of the runtime kernel (`querymt-agent-kernel`):
//! the composition root lists it, and the kernel does not name it.
mod core;
pub mod delegate;
pub(crate) mod ext_roster;
pub mod member;
pub mod members;
pub mod protocol_targets;
pub mod root;
pub mod roster;
pub mod roster_changes;
pub(crate) mod service;
use querymt_agent_core::delegation::model_overrides;
mod summarizer;
pub(crate) mod wait;
pub(crate) mod watchdog;

#[cfg(any(test, feature = "test-support"))]
pub use core::resolve_delegate_provider_node;
// Re-export public items from core
pub use core::*;
pub use model_overrides::{
    DelegateModelOverride, DelegateModelOverrideStore, DelegateReasoningEffort,
};
pub use querymt_agent_core::delegation::roster::AgentInfo;

pub use delegate::DelegateTool;
pub use root::{RootParts, build_root, delegation_enabled};
pub use roster_changes::RosterHandle;
pub use service::DelegationHandle;
pub use summarizer::DelegationSummarizer;

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(
    not(test),
    expect(clippy::allow_attributes, reason = "fires in some build configs only")
)]
#[cfg_attr(
    not(test),
    allow(unused_imports, dead_code, reason = "unused in some build configs")
)]
pub mod delegation_loop_fixtures;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(
    not(test),
    expect(clippy::allow_attributes, reason = "fires in some build configs only")
)]
#[cfg_attr(
    not(test),
    allow(unused_imports, dead_code, reason = "unused in some build configs")
)]
pub mod root_fixtures;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(
    not(test),
    expect(clippy::allow_attributes, reason = "fires in some build configs only")
)]
#[cfg_attr(
    not(test),
    allow(unused_imports, dead_code, reason = "unused in some build configs")
)]
pub mod test_utils;

#[cfg(test)]
mod delegation_loop_tests;
#[cfg(test)]
mod exited_delegation_tests;
#[cfg(test)]
mod forwarding_tests;
#[cfg(test)]
mod handoff_announcement_tests;
#[cfg(test)]
pub(crate) mod handoff_tests;
#[cfg(test)]
mod mcp_tool_tests;
#[cfg(test)]
mod member_tests;
#[cfg(test)]
mod root_middleware_tests;
#[cfg(test)]
mod root_tests;
#[cfg(test)]
mod roster_ext_tests;
#[cfg(test)]
mod session_host_tests;
#[cfg(test)]
mod startup_span_tests;
#[cfg(test)]
pub(crate) mod template_vars_tests;
#[cfg(test)]
mod wait_driver_tests;
#[cfg(test)]
mod wait_turn_tests;

/// Log and tracing targets come from module paths. The delegation paths start
/// with `querymt_agent_delegation` since task 8.3, so a bare `querymt_agent=debug`
/// filter keeps matching them (`env_logger` and `tracing_subscriber::EnvFilter`
/// match targets by string prefix), while a filter written against the old
/// `querymt_agent_kernel::delegation` path no longer does.
#[cfg(test)]
mod log_target_tests {
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::layer::SubscriberExt;

    const DELEGATION_PATH: &str = module_path!();

    fn core_target() -> String {
        // The module path of `core`, where the orchestrator logs.
        let parent = DELEGATION_PATH
            .strip_suffix("::log_target_tests")
            .expect("test module path ends with ::log_target_tests");
        format!("{parent}::core")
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

    /// Evaluates `tracing::enabled!` at a fresh call site (tracing caches
    /// interest per call site) under an `EnvFilter` built from `$filter`.
    macro_rules! tracing_enables {
        ($filter:expr) => {{
            let subscriber = tracing_subscriber::registry().with(EnvFilter::new($filter));
            tracing::subscriber::with_default(subscriber, || {
                tracing::enabled!(target: DELEGATION_PATH, tracing::Level::DEBUG)
            })
        }};
    }

    #[test]
    fn agent_log_targets_keep_querymt_agent_prefix() {
        assert!(
            DELEGATION_PATH.starts_with("querymt_agent"),
            "delegation log targets must keep the `querymt_agent` prefix, got {DELEGATION_PATH}"
        );
        assert_eq!(
            DELEGATION_PATH,
            "querymt_agent_delegation::log_target_tests"
        );
        assert_eq!(core_target(), "querymt_agent_delegation::core");
    }

    #[test]
    fn env_logger_filters_match_delegation_targets() {
        let target = core_target();
        assert!(env_logger_enables("querymt_agent=debug", &target));
        assert!(env_logger_enables(
            "querymt_agent_delegation=debug",
            &target
        ));
        assert!(env_logger_enables(
            "querymt_agent_delegation::core=debug",
            &target
        ));
        // A filter written against the old runtime path no longer matches.
        assert!(!env_logger_enables(
            "querymt_agent_kernel::delegation=debug",
            &target
        ));
        assert!(!env_logger_enables("libp2p=debug", &target));
    }

    #[test]
    fn tracing_env_filters_match_delegation_targets() {
        assert!(tracing_enables!("querymt_agent=debug"));
        assert!(tracing_enables!("querymt_agent_delegation=debug"));
        assert!(!tracing_enables!("querymt_agent_kernel::delegation=debug"));
        assert!(!tracing_enables!("libp2p=debug"));
    }
}
