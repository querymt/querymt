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
pub mod engine;
pub mod error;
pub mod extension;
pub mod output_parser;
pub mod runner;
pub mod schema;

#[cfg(test)]
mod tests;

pub use engine::{
    ContextHookRequest, ContextHookResult, DelegationFailureRequest, DelegationFailureResult,
    DelegationStartRequest, DelegationStartResult, HookContextContribution, HookNotice, Hooks,
    PermissionRequestDecision, PermissionRequestRequest, PermissionRequestResult,
    PostCompactionRequest, PostCompactionResult, PostDelegationRequest, PostDelegationResult,
    PostToolUseRequest, PostToolUseResult, PreCompactionRequest, PreCompactionResult,
    PreDelegationRequest, PreDelegationResult, PreToolUseRequest, PreToolUseResult,
    SessionEndRequest, SessionEndResult, SessionStartRequest, SessionStartResult, StopRequest,
    StopResult, SubagentChangeRequest, SubagentChangeResult, SummarySource, UpdatedDelegation,
    UserPromptSubmitRequest, UserPromptSubmitResult,
};
pub use error::HookError;
pub use querymt_agent_config::config::{
    HookCommandConfig, HookConfigError, HookEventConfig, HookHandlerConfig, HookMcpToolConfig,
    HooksConfig, MatcherGroupConfig,
};

pub use querymt_agent_kernel::extension::hook_stages::permission_mode_label;

/// Log and tracing targets come from module paths. The hook engine's paths
/// start with `querymt_agent_hooks` since task 8.2, so a bare `querymt_agent=debug`
/// filter keeps matching them (`env_logger` and `tracing_subscriber::EnvFilter`
/// match targets by string prefix), while a filter written against the old
/// `querymt_agent_kernel::hooks` path no longer does.
#[cfg(test)]
mod log_target_tests {
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::layer::SubscriberExt;

    const HOOKS_PATH: &str = module_path!();

    fn engine_target() -> String {
        // The module path of `engine`, where the hooks log.
        let parent = HOOKS_PATH
            .strip_suffix("::log_target_tests")
            .expect("test module path ends with ::log_target_tests");
        format!("{parent}::engine")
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
                tracing::enabled!(target: HOOKS_PATH, tracing::Level::DEBUG)
            })
        }};
    }

    #[test]
    fn agent_log_targets_keep_querymt_agent_prefix() {
        assert!(
            HOOKS_PATH.starts_with("querymt_agent"),
            "hook log targets must keep the `querymt_agent` prefix, got {HOOKS_PATH}"
        );
        assert_eq!(HOOKS_PATH, "querymt_agent_hooks::log_target_tests");
        assert_eq!(engine_target(), "querymt_agent_hooks::engine");
    }

    #[test]
    fn env_logger_filters_match_hook_targets() {
        let target = engine_target();
        assert!(env_logger_enables("querymt_agent=debug", &target));
        assert!(env_logger_enables("querymt_agent_hooks=debug", &target));
        assert!(env_logger_enables(
            "querymt_agent_hooks::engine=debug",
            &target
        ));
        // A filter written against the old runtime path no longer matches.
        assert!(!env_logger_enables(
            "querymt_agent_kernel::hooks=debug",
            &target
        ));
        assert!(!env_logger_enables("libp2p=debug", &target));
    }

    #[test]
    fn tracing_env_filters_match_hook_targets() {
        assert!(tracing_enables!("querymt_agent=debug"));
        assert!(tracing_enables!("querymt_agent_hooks=debug"));
        assert!(!tracing_enables!("querymt_agent_kernel::hooks=debug"));
        assert!(!tracing_enables!("libp2p=debug"));
    }
}
