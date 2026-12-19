//! Configuration file support for agents
//!
//! Supports both single-agent and multi-agent (quorum) configurations from TOML files.

use anyhow::{Context, Result, anyhow};
use regex::{Captures, Regex};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

mod delegates;
mod dotagents_plan;
mod dotagents_settings;
mod extensions;
mod hooks;
mod loader;
mod member;
mod mesh;
mod permissions;
mod prompt;
mod quorum;
mod schema;
mod single;
mod skill_permissions;
mod tools;
mod vars;

pub use delegates::*;
pub use dotagents_plan::{DotagentsLlmOverlay, DotagentsSubAgentPlan, DotagentsSubAgentPlans};
pub use dotagents_settings::{DotagentsSettings, DotagentsStrictness, DotagentsTaskTrustPolicy};
pub use extensions::*;
pub use hooks::*;
pub use loader::{ConfigSource, interpolate_env_vars, load_config};
pub use member::{
    MemberBuildSpec, RuntimeScope, available_local_tool_names, builtin_tool_names,
    infer_required_capabilities,
};
pub use mesh::*;
pub use permissions::*;
pub use prompt::SystemPart;
pub(crate) use prompt::{deserialize_system_parts, resolve_system_parts};
pub use querymt_agent_core::config::execution::*;
pub use querymt_agent_core::config::mcp::*;
pub use querymt_agent_core::config::workspace::WorkspaceSettings;
pub use querymt_agent_knowledge::settings::{
    REPOSITORY_KNOWLEDGE_MAX_DELIVERY_BYTES, REPOSITORY_KNOWLEDGE_MAX_DELIVERY_CARDS,
    REPOSITORY_KNOWLEDGE_MAX_DELIVERY_TOKENS, REPOSITORY_KNOWLEDGE_MAX_RESPONSE_BYTES,
    REPOSITORY_KNOWLEDGE_MAX_RESULT_LIMIT, REPOSITORY_KNOWLEDGE_MIN_RESPONSE_BYTES,
    RepositoryKnowledgeDeliveryOverride, RepositoryKnowledgeDeliverySettings,
    RepositoryKnowledgeSettings,
};
pub use querymt_agent_services::worktree::storage_root::resolved_storage_root;
pub use quorum::*;
pub use schema::{schema_for_system_parts, schema_for_value, schema_for_vars};
pub use single::*;
pub use skill_permissions::{PermissionLevel, SkillPermissions};
pub use tools::*;
pub use vars::{
    DEFAULT_VAR_TIMEOUT_SEC, MAX_VAR_NAME_LEN, VAR_TIMEOUT_SEC_RANGE, VarSource, merge_vars,
    validate_vars,
};
pub(crate) use vars::{anchor_vars, deserialize_vars, reject_file_vars};

/// Top-level config discriminator
#[derive(Debug)]
pub enum Config {
    Single(Box<SingleAgentConfig>),
    Multi(Box<QuorumConfig>),
}

impl Config {
    /// Managed-worktree settings of the root agent (`[agent.workspace]` or
    /// `[quorum.workspace]`).
    pub fn workspace_settings(&self) -> &WorkspaceSettings {
        match self {
            Self::Single(config) => &config.agent.workspace,
            Self::Multi(config) => &config.quorum.workspace,
        }
    }

    /// Every MCP server the configuration declares: the top-level `[[mcp]]`
    /// entries and, for a quorum, each delegate's own `mcp` entries.
    ///
    /// A server shared by several delegates is yielded once per declaration.
    pub fn mcp_servers(&self) -> impl Iterator<Item = &McpServerConfig> {
        let (top, delegates): (&[McpServerConfig], &[DelegateConfig]) = match self {
            Self::Single(config) => (&config.mcp, &config.delegates),
            Self::Multi(config) => (&config.mcp, &config.delegates),
        };
        top.iter()
            .chain(delegates.iter().flat_map(|delegate| delegate.mcp.iter()))
    }

    /// Protocol (`.agents/`) settings of the configuration.
    #[doc(hidden)]
    pub fn dotagents(&self) -> &DotagentsSettings {
        match self {
            Self::Single(config) => &config.dotagents,
            Self::Multi(config) => &config.dotagents,
        }
    }

    /// Working directory the configuration selects, if any.
    #[doc(hidden)]
    pub fn cwd(&self) -> Option<&Path> {
        match self {
            Self::Single(config) => config.agent.cwd.as_deref(),
            Self::Multi(config) => config.quorum.cwd.as_deref(),
        }
    }
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests;
