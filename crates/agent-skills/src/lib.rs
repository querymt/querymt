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
// Test helpers take owned arguments for ergonomic call sites.
//! Agent Skills implementation - agentskills.io specification, and the user's
//! slash commands (`querymt-agent-skills`, design D1).
//!
//! This crate implements lazy-loading skills discovery and execution.
//! Skills are discovered from multiple sources but loaded on-demand via
//! the `skill` tool, keeping initial context small while allowing agents
//! to gain domain-specific knowledge when needed. The slash commands, their
//! registry and its reload (`slash_commands`, `slash_reload`) are served to
//! the kernel through the `SessionTools`, `PromptExpansion` and
//! `CommandCatalog` ports by the [`extension`].

pub mod catalog;
pub mod discovery;
pub mod extension;
pub mod mcp;
pub mod parser;
pub mod registry;
pub mod remote;
pub mod slash_commands;
pub mod slash_reload;
pub mod tool;
pub mod types;

pub use catalog::SkillCatalog;
pub use discovery::{
    SkillScanOptions, SkillScanReport, default_search_paths, discover, discover_from_source,
};
pub use parser::{PROTOCOL_SKILL_FILENAME, SKILL_FILENAME, parse_skill_file, parse_skill_file_ex};
pub use querymt_agent_config::config::{PermissionLevel, SkillPermissions};
pub use registry::SkillRegistry;
pub use tool::SkillTool;
pub use types::{
    Skill, SkillInventoryEntry, SkillMetadata, SkillProblem, SkillProblemKind, SkillSource,
    SkillSourceKind, ToolAccessPolicy,
};

#[cfg(test)]
mod tests {
    use super::*;
    use querymt_agent_config::config::SkillsConfig;
    use std::fs;
    use std::sync::Arc;
    use tempfile::TempDir;

    /// Task 5.4: schema collection through `SkillCatalog::from_config` +
    /// `ToolRegistry::definitions()` refreshes the skill tool, so standalone
    /// construction tracks the filesystem without a restart.
    ///
    /// Quorum delegate/planner construction shares this exact builder
    /// (agent/api/quorum.rs), so this coverage applies there unchanged; no
    /// separate quorum test is needed.
    #[test]
    fn test_definitions_collection_refreshes_built_skill_tool() {
        let project = TempDir::new().unwrap();
        let skills_dir = project.path().join("custom-skills");
        let skill_dir = skills_dir.join("integration-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: integration-skill\ndescription: Before edit\n---\nContent\n",
        )
        .unwrap();

        // Only configured sources are used so the test does not depend on
        // developer-global skill directories.
        let config = SkillsConfig {
            paths: vec![skills_dir.clone()],
            include_external: false,
            ..Default::default()
        };

        let catalog = SkillCatalog::from_config(&config, project.path());
        let rebind = || {
            let mut registry = querymt_agent_services::tools::ToolRegistry::new();
            registry.add(Arc::new(catalog.bind(
                Some(project.path()),
                querymt_agent_kernel::agent::core::McpToolState::empty(),
                Default::default(),
                Default::default(),
            )));
            registry
        };
        let registry = rebind();

        // Initial schema advertises the discovered skill.
        let skill_def = |defs: &[querymt::chat::Tool]| {
            defs.iter()
                .find(|tool| tool.function.name == SkillTool::NAME)
                .unwrap()
                .clone()
        };

        let defs = registry.definitions();
        let def = skill_def(&defs);
        assert!(def.function.description.contains("integration-skill"));

        // Edit an existing skill: the next collected schema reflects it.
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: integration-skill\ndescription: After edit\n---\nContent\n",
        )
        .unwrap();
        let defs = registry.definitions();
        let def = skill_def(&defs);
        assert!(def.function.description.contains("After edit"));

        // Add a skill: it is advertised without reconstructing the tool.
        let added_dir = skills_dir.join("added-skill");
        fs::create_dir_all(&added_dir).unwrap();
        fs::write(
            added_dir.join("SKILL.md"),
            "---\nname: added-skill\ndescription: Added later\n---\nContent\n",
        )
        .unwrap();
        let defs = registry.definitions();
        let def = skill_def(&defs);
        assert!(def.function.description.contains("added-skill"));
        assert_eq!(
            tool::listed_skill_ids(&def),
            vec!["added-skill", "integration-skill"]
        );

        // Remove a skill: it disappears from the next collected schema.
        fs::remove_dir_all(&added_dir).unwrap();
        let defs = registry.definitions();
        let def = skill_def(&defs);
        assert_eq!(tool::listed_skill_ids(&def), vec!["integration-skill"]);
    }
}

/// Log and tracing targets come from module paths. The skills' paths start
/// with `querymt_agent_skills` since task 8.4, so a bare `querymt_agent=debug`
/// filter keeps matching them (`env_logger` and
/// `tracing_subscriber::EnvFilter` match targets by string prefix), while a
/// filter written against the old `querymt_agent_kernel::skills` path no
/// longer does.
#[cfg(test)]
mod log_target_tests {
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::layer::SubscriberExt;

    const SKILLS_PATH: &str = module_path!();

    fn tool_target() -> String {
        // The module path of `tool`, where the skill tool logs.
        let parent = SKILLS_PATH
            .strip_suffix("::log_target_tests")
            .expect("test module path ends with ::log_target_tests");
        format!("{parent}::tool")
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
                tracing::enabled!(target: SKILLS_PATH, tracing::Level::DEBUG)
            })
        }};
    }

    #[test]
    fn agent_log_targets_keep_querymt_agent_prefix() {
        assert!(
            SKILLS_PATH.starts_with("querymt_agent"),
            "skills log targets must keep the `querymt_agent` prefix, got {SKILLS_PATH}"
        );
        assert_eq!(SKILLS_PATH, "querymt_agent_skills::log_target_tests");
        assert_eq!(tool_target(), "querymt_agent_skills::tool");
    }

    #[test]
    fn env_logger_filters_match_skills_targets() {
        let target = tool_target();
        assert!(env_logger_enables("querymt_agent=debug", &target));
        assert!(env_logger_enables("querymt_agent_skills=debug", &target));
        assert!(env_logger_enables(
            "querymt_agent_skills::tool=debug",
            &target
        ));
        // A filter written against the old runtime path no longer matches.
        assert!(!env_logger_enables(
            "querymt_agent_kernel::skills=debug",
            &target
        ));
        assert!(!env_logger_enables("libp2p=debug", &target));
    }

    #[test]
    fn tracing_env_filters_match_skills_targets() {
        assert!(tracing_enables!("querymt_agent=debug"));
        assert!(tracing_enables!("querymt_agent_skills=debug"));
        assert!(!tracing_enables!("querymt_agent_kernel::skills=debug"));
        assert!(!tracing_enables!("libp2p=debug"));
    }
}
