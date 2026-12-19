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
//! `.agents` Protocol support (draft).
//!
//! This module discovers, parses, layers, and adapts portable `.agents/`
//! configuration into QueryMT runtime inputs. Discovery and parsing are
//! deliberately **side-effect free**: [`DotagentsLoader`] produces a
//! [`DotagentsManifest`] that callers can preview without starting MCP
//! servers, scheduling tasks, or ingesting memories. Runtime adaptation and
//! persistence reconciliation happen in later, explicitly invoked phases.
//!
//! The upstream protocol is a draft that describes conventions rather than a
//! complete versioned schema. This module therefore:
//!
//! - keeps protocol types isolated from runtime construction;
//! - retains or diagnoses unknown fields for forward compatibility;
//! - attaches source-aware diagnostics to every parse, merge, and adaptation
//!   outcome;
//! - redacts resolved secret values from public/manifest views.
//!
//! Protocol support is opt-in. When [`DotagentsLoadOptions::enabled`] is
//! `false`, or when no protocol directory exists, existing QueryMT behavior is
//! preserved and no `.agents` directory is created.

use querymt_agent_core::dotagents::{diagnostics, frontmatter, layer};

mod adapters;
mod automation;
mod confine;
mod coordinator;
mod discovery;
mod loader;
mod manifest;
mod memory;
mod merge;
mod options;
mod parsers;
mod reconcile;
mod settings;
mod subagent;
mod tasks;

pub use adapters::{
    DotagentsLlmOverlay, DotagentsMcpPlan, DotagentsMcpServerView, DotagentsModelPresetView,
    RedactedValue, apply_selected_model_preset, convert_server,
    convert_server_with_workspace_stdio_approval, select_model_overlay, validate_preset_provider,
};
#[cfg(any(test, feature = "test-support"))]
pub use automation::SqliteDotagentsAutomationRepository;
pub use automation::{
    AUTOMATION_SESSION_KIND, DotagentsAutomationIdentity, DotagentsAutomationRepository,
    bind_automation_session_profile,
};
pub use confine::{ConfineResult, ConfinementPolicy, read_confined_text};
pub use coordinator::{
    DotagentsActivatedTask, DotagentsActivationContext, DotagentsActivationReport,
    DotagentsExecutionTarget, DotagentsExecutionTargetResolver, DotagentsRuntimeCoordinator,
    DotagentsStartupTrigger, ensure_target_session,
};
pub use diagnostics::{DotagentsDiagnostic, DotagentsDiagnosticCode, DotagentsSeverity};
pub use discovery::{
    PROTOCOL_DIR_NAME, ResolvedLayerRoot, default_global_root, default_workspace_root,
    discover_layer_roots,
};
pub use frontmatter::{
    ParsedFrontmatter, field_bool, field_list, field_present, field_string, field_u64,
    parse_frontmatter_markdown,
};
pub use layer::{DotagentsLayer, DotagentsSource, DotagentsSourceRef};
pub use loader::{DotagentsLoadError, DotagentsLoader, assemble_layer};
#[doc(hidden)]
pub use loader::{compose_prompt, resolve_for_builder};
pub use manifest::{
    DotagentsAgent, DotagentsAgentConfig, DotagentsAgentConnection, DotagentsAgentConnectionType,
    DotagentsAgentRole, DotagentsManifest, DotagentsMcpServer, DotagentsMcpTransport,
    DotagentsMemory, DotagentsModelPreset, DotagentsPrompt, DotagentsTask, DotagentsTaskKind,
    DotagentsUnsupported, DotagentsUnsupportedKind,
};
pub use memory::{
    DotagentsMemoryDeactivation, DotagentsMemoryDeactivationReason, DotagentsMemoryIngest,
    DotagentsMemoryPlan, DotagentsMemoryReconcileAction, DotagentsMemoryReconcileOutcome,
    DotagentsMemoryReconcileReport, DotagentsMemorySkip, DotagentsStoredMemory,
    decide_memory_reconciliation, memory_source_key, memory_summary, memory_text,
    normalize_importance, plan_memory_ingest as plan_memory, reconcile_memories,
    reconcile_memory_plan,
};
pub use reconcile::{DotagentsTaskApplied, DotagentsTaskReconciler};

/// The knowledge scope protocol memories import into.
///
/// Protocol memories are workspace knowledge, so they share the scope the agent
/// already uses for a working directory. This keeps imported memories
/// retrievable through the normal knowledge path instead of isolating them in a
/// protocol-only namespace.
pub fn protocol_knowledge_scope(workspace: Option<&std::path::Path>) -> String {
    workspace
        .map(|path| {
            std::fs::canonicalize(path)
                .unwrap_or_else(|_| lexical_normalize_path(path))
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_else(|| "global".to_string())
}

fn lexical_normalize_path(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;

    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut normalized = std::path::PathBuf::new();

    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => match normalized.components().next_back() {
                Some(Component::Normal(_)) => {
                    normalized.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                Some(Component::ParentDir) | None => normalized.push(component.as_os_str()),
                Some(Component::CurDir) => {
                    unreachable!("components omit current-directory entries")
                }
            },
            Component::Normal(part) => normalized.push(part),
        }
    }

    normalized
}
pub use merge::{DotagentsLayerContent, insert_unique, merge_layers, normalize_id, source_of};
pub use options::{DotagentsLoadOptions, DotagentsSkillScan};
pub use parsers::{
    ParsedAgentDocument, ParsedMcpDocument, ParsedModelsDocument, fingerprint, parse_agent_config,
    parse_agent_document, parse_mcp_document, parse_memory_document, parse_models_document,
    parse_prompt_document, parse_task_document,
};
pub use querymt_agent_config::config::{
    DotagentsSettings, DotagentsStrictness, DotagentsTaskTrustPolicy,
};
pub use settings::load_options;
pub use subagent::{
    DotagentsSubAgentPlan, DotagentsSubAgentPlans, plan_agent as plan_sub_agent,
    plans_from_manifest,
};
pub use tasks::{
    DotagentsActivationDisposition, DotagentsActivationFacility, DotagentsAutomationBinding,
    DotagentsScheduleRecord, DotagentsStartupFire, DotagentsStartupPlan,
    DotagentsStartupSkipReason, DotagentsTaskActivation, DotagentsTaskActivationError,
    DotagentsTaskApproval, DotagentsTaskApprovalDecision, DotagentsTaskApprovalRequest,
    DotagentsTaskApprover, DotagentsTaskIdentity, DotagentsTaskOwnership,
    DotagentsTaskReconcileAction, DotagentsTaskReconcileOutcome, DotagentsTaskRecord,
    DotagentsTaskRetireAction, DotagentsTaskRetireOutcome, DotagentsTaskRetireReason,
    DotagentsTaskStateRepository, DotagentsTaskTrustOutcome, classify_activation_unavailable,
    decide_task_reconciliation, evaluate_task_trust, plan_startup_fire, plan_task_activation,
    plan_task_retirement, summarize_prompt, task_execution_fingerprint,
};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod repo_knowledge_independence_tests;

/// Log and tracing targets come from module paths. The `.agents` Protocol paths
/// start with `querymt_agent_dotagents` since task 8.5, so a bare
/// `querymt_agent=debug` filter keeps matching them (`env_logger` and
/// `tracing_subscriber::EnvFilter` match targets by string prefix), while a
/// filter written against the old `querymt_agent_kernel::dotagents` path no
/// longer does.
#[cfg(test)]
mod log_target_tests {
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::layer::SubscriberExt;

    const DOTAGENTS_PATH: &str = module_path!();

    fn loader_target() -> String {
        // The module path of `loader`, where the protocol loader logs.
        let parent = DOTAGENTS_PATH
            .strip_suffix("::log_target_tests")
            .expect("test module path ends with ::log_target_tests");
        format!("{parent}::loader")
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
                tracing::enabled!(target: DOTAGENTS_PATH, tracing::Level::DEBUG)
            })
        }};
    }

    #[test]
    fn agent_log_targets_keep_querymt_agent_prefix() {
        assert!(
            DOTAGENTS_PATH.starts_with("querymt_agent"),
            "dotagents log targets must keep the `querymt_agent` prefix, got {DOTAGENTS_PATH}"
        );
        assert_eq!(DOTAGENTS_PATH, "querymt_agent_dotagents::log_target_tests");
        assert_eq!(loader_target(), "querymt_agent_dotagents::loader");
    }

    #[test]
    fn env_logger_filters_match_dotagents_targets() {
        let target = loader_target();
        assert!(env_logger_enables("querymt_agent=debug", &target));
        assert!(env_logger_enables("querymt_agent_dotagents=debug", &target));
        assert!(env_logger_enables(
            "querymt_agent_dotagents::loader=debug",
            &target
        ));
        // A filter written against the old runtime path no longer matches.
        assert!(!env_logger_enables(
            "querymt_agent_kernel::dotagents=debug",
            &target
        ));
        assert!(!env_logger_enables("libp2p=debug", &target));
    }

    #[test]
    fn tracing_env_filters_match_dotagents_targets() {
        assert!(tracing_enables!("querymt_agent=debug"));
        assert!(tracing_enables!("querymt_agent_dotagents=debug"));
        assert!(!tracing_enables!("querymt_agent_kernel::dotagents=debug"));
        assert!(!tracing_enables!("libp2p=debug"));
    }
}
