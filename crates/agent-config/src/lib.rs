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
//! Configuration of the querymt agent (design D10, task 9.4): every section
//! type (single agent, quorum, mesh, hooks, dotagents, middleware entries),
//! loading, validation, the JSON schema, and the session templates.
//!
//! The package depends on lower packages only (`querymt-agent-core`,
//! `querymt-agent-services`, `querymt-agent-knowledge`, `querymt-remote`); it
//! names no kernel and no feature package. The kernel and the `querymt-agent`
//! façade re-export `config` and `template` at their old paths (provisional,
//! deviations.md DEV-190).

pub mod config;
pub mod template;

/// Log and tracing targets come from module paths. The configuration's paths
/// start with `querymt_agent_config` since task 9.4, so a bare
/// `querymt_agent=debug` filter keeps matching them (`env_logger` and
/// `tracing_subscriber::EnvFilter` match targets by string prefix), while a
/// filter written against the old `querymt_agent_kernel::config` or
/// `querymt_agent_kernel::template` path no longer does.
#[cfg(test)]
mod log_target_tests {
    const CONFIG_PATH: &str = module_path!();

    fn crate_path() -> &'static str {
        CONFIG_PATH
            .strip_suffix("::log_target_tests")
            .expect("test module path ends with ::log_target_tests")
    }

    /// The target of the quorum deprecation warning (`config/loader.rs`).
    fn loader_target() -> String {
        format!("{}::config::loader", crate_path())
    }

    /// The target of the template warning (`template.rs`).
    fn template_target() -> String {
        format!("{}::template", crate_path())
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
            CONFIG_PATH.starts_with("querymt_agent"),
            "config log targets must keep the `querymt_agent` prefix, got {CONFIG_PATH}"
        );
        assert_eq!(CONFIG_PATH, "querymt_agent_config::log_target_tests");
        assert_eq!(loader_target(), "querymt_agent_config::config::loader");
        assert_eq!(template_target(), "querymt_agent_config::template");
    }

    #[test]
    fn env_logger_filters_match_config_targets() {
        for target in [loader_target(), template_target()] {
            assert!(env_logger_enables("querymt_agent=debug", &target));
            assert!(env_logger_enables("querymt_agent_config=debug", &target));
            // A filter written against the old runtime path no longer matches.
            assert!(!env_logger_enables(
                "querymt_agent_kernel::config=debug",
                &target
            ));
            assert!(!env_logger_enables(
                "querymt_agent_kernel::template=debug",
                &target
            ));
            assert!(!env_logger_enables("libp2p=debug", &target));
        }
        assert!(env_logger_enables(
            "querymt_agent_config::config::loader=debug",
            &loader_target()
        ));
        assert!(env_logger_enables(
            "querymt_agent_config::template=debug",
            &template_target()
        ));
    }
}
