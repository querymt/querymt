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
#![forbid(clippy::too_many_arguments)]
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
//! The ACP package of the agent (design D1, task 9.3): the ACP translator and
//! its server, the stdio transport, the delivery of events to a client, the
//! plans announcement, the elicitation-recovery methods and the extension that
//! registers them.
//!
//! The kernel keeps the ACP vocabulary it speaks (`querymt_agent_kernel::acp`:
//! `protocol`, `client_bridge`, `cwd`, `trace_context`); this package depends on
//! the kernel and on no feature package.

// Test helpers take owned values for brevity, as the kernel's tests do.

#[doc(hidden)]
pub mod delivery;
pub mod elicitation_recovery;
pub mod extension;
#[doc(hidden)]
pub mod native_mcp;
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

/// Log and tracing targets come from module paths. The ACP package's paths
/// start with `querymt_agent_acp` since task 9.3, so a bare `querymt_agent=debug`
/// filter keeps matching them (`env_logger` and
/// `tracing_subscriber::EnvFilter` match targets by string prefix), while a
/// filter written against the old `querymt_agent_kernel::acp::<module>` path
/// of a moved module no longer does.
#[cfg(test)]
mod log_target_tests {
    const ACP_PATH: &str = module_path!();

    fn stdio_target() -> String {
        // The module path of `stdio`, where the transport logs.
        let parent = ACP_PATH
            .strip_suffix("::log_target_tests")
            .expect("test module path ends with ::log_target_tests");
        format!("{parent}::stdio")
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
            ACP_PATH.starts_with("querymt_agent"),
            "ACP log targets must keep the `querymt_agent` prefix, got {ACP_PATH}"
        );
        assert_eq!(ACP_PATH, "querymt_agent_acp::log_target_tests");
        assert_eq!(stdio_target(), "querymt_agent_acp::stdio");
    }

    #[test]
    fn env_logger_filters_match_acp_targets() {
        let target = stdio_target();
        assert!(env_logger_enables("querymt_agent=debug", &target));
        assert!(env_logger_enables("querymt_agent_acp=debug", &target));
        assert!(env_logger_enables(
            "querymt_agent_acp::stdio=debug",
            &target
        ));
        // A filter written against the old runtime path no longer matches.
        let old_path = format!("querymt_agent_kernel::acp::{}=debug", "stdio");
        assert!(!env_logger_enables(&old_path, &target));
        assert!(!env_logger_enables("libp2p=debug", &target));
    }
}
