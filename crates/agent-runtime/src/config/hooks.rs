//! The `[hooks]` section of the configuration and its validation.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use thiserror::Error;

/// A hook configuration that cannot be used. `event` is the hook event label.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum HookConfigError {
    #[error("unsupported hook event(s): {0}")]
    UnsupportedEvents(String),
    #[error("{event} hook id must not be empty")]
    EmptyId { event: &'static str },
    #[error("{event} hook additional_context_limit must be greater than zero")]
    ZeroContextLimit { event: &'static str },
    #[error("{event} matcher group {group} has an invalid matcher regex `{pattern}`: {source}")]
    InvalidMatcher {
        event: &'static str,
        group: usize,
        pattern: String,
        #[source]
        source: regex::Error,
    },
    #[error("{event} matcher group {group} must contain at least one hook")]
    EmptyGroup { event: &'static str, group: usize },
    #[error("{event} hook command must not be empty")]
    EmptyCommand { event: &'static str },
    #[error("{event} does not have execution-scoped MCP access")]
    McpUnsupported { event: &'static str },
    #[error("{event} MCP hook server and tool must not be empty")]
    EmptyMcpTarget { event: &'static str },
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(default)]
pub struct HooksConfig {
    /// Hooks run whenever any are configured; set `false` to switch them off.
    pub enabled: bool,
    pub bypass_trust: bool,
    pub session_start: Vec<MatcherGroupConfig>,
    pub user_prompt_submit: Vec<MatcherGroupConfig>,
    pub pre_tool_use: Vec<MatcherGroupConfig>,
    pub permission_request: Vec<MatcherGroupConfig>,
    pub post_tool_use: Vec<MatcherGroupConfig>,
    pub context: Vec<MatcherGroupConfig>,
    pub stop: Vec<MatcherGroupConfig>,
    pub pre_compaction: Vec<MatcherGroupConfig>,
    pub post_compaction: Vec<MatcherGroupConfig>,
    pub pre_delegation: Vec<MatcherGroupConfig>,
    pub delegation_start: Vec<MatcherGroupConfig>,
    pub post_delegation: Vec<MatcherGroupConfig>,
    pub delegation_failure: Vec<MatcherGroupConfig>,
    pub session_end: Vec<MatcherGroupConfig>,
    pub subagent_added: Vec<MatcherGroupConfig>,
    pub subagent_removed: Vec<MatcherGroupConfig>,
    #[schemars(skip)]
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
    /// Folder of the config file the hooks were loaded from. Hook commands see
    /// it as `QMT_PROFILE_DIR`, since they run in the session's directory.
    #[schemars(skip)]
    #[serde(skip)]
    pub base_dir: Option<PathBuf>,
}

impl Default for HooksConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bypass_trust: false,
            session_start: Vec::new(),
            user_prompt_submit: Vec::new(),
            pre_tool_use: Vec::new(),
            permission_request: Vec::new(),
            post_tool_use: Vec::new(),
            context: Vec::new(),
            stop: Vec::new(),
            pre_compaction: Vec::new(),
            post_compaction: Vec::new(),
            pre_delegation: Vec::new(),
            delegation_start: Vec::new(),
            post_delegation: Vec::new(),
            delegation_failure: Vec::new(),
            session_end: Vec::new(),
            subagent_added: Vec::new(),
            subagent_removed: Vec::new(),
            extra: BTreeMap::new(),
            base_dir: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MatcherGroupConfig {
    pub matcher: Option<String>,
    pub hooks: Vec<HookHandlerConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum HookHandlerConfig {
    Command(HookCommandConfig),
    McpTool(HookMcpToolConfig),
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HookCommandConfig {
    pub id: Option<String>,
    pub command: String,
    pub timeout_sec: Option<u64>,
    pub status_message: Option<String>,
    pub additional_context_limit: Option<u32>,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HookMcpToolConfig {
    pub id: Option<String>,
    pub server: String,
    pub tool: String,
    pub input: Option<serde_json::Value>,
    pub timeout_sec: Option<u64>,
    pub status_message: Option<String>,
    pub additional_context_limit: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookEventConfig {
    SessionStart,
    UserPromptSubmit,
    PreToolUse,
    PermissionRequest,
    PostToolUse,
    Context,
    Stop,
    PreCompaction,
    PostCompaction,
    PreDelegation,
    DelegationStart,
    PostDelegation,
    DelegationFailure,
    SessionEnd,
    /// A subagent joined the roster. Not tied to a session.
    SubagentAdded,
    /// A subagent left the roster. Not tied to a session.
    SubagentRemoved,
}

impl HookEventConfig {
    pub fn label(self) -> &'static str {
        match self {
            Self::SessionStart => "session_start",
            Self::UserPromptSubmit => "user_prompt_submit",
            Self::PreToolUse => "pre_tool_use",
            Self::PermissionRequest => "permission_request",
            Self::PostToolUse => "post_tool_use",
            Self::Context => "context",
            Self::Stop => "stop",
            Self::PreCompaction => "pre_compaction",
            Self::PostCompaction => "post_compaction",
            Self::PreDelegation => "pre_delegation",
            Self::DelegationStart => "delegation_start",
            Self::PostDelegation => "post_delegation",
            Self::DelegationFailure => "delegation_failure",
            Self::SessionEnd => "session_end",
            Self::SubagentAdded => "subagent_added",
            Self::SubagentRemoved => "subagent_removed",
        }
    }
}

const ALL_EVENTS: [HookEventConfig; 16] = [
    HookEventConfig::SessionStart,
    HookEventConfig::UserPromptSubmit,
    HookEventConfig::PreToolUse,
    HookEventConfig::PermissionRequest,
    HookEventConfig::PostToolUse,
    HookEventConfig::Context,
    HookEventConfig::Stop,
    HookEventConfig::PreCompaction,
    HookEventConfig::PostCompaction,
    HookEventConfig::PreDelegation,
    HookEventConfig::DelegationStart,
    HookEventConfig::PostDelegation,
    HookEventConfig::DelegationFailure,
    HookEventConfig::SessionEnd,
    HookEventConfig::SubagentAdded,
    HookEventConfig::SubagentRemoved,
];

fn validate_handler_fields(
    event: HookEventConfig,
    id: Option<&str>,
    additional_context_limit: Option<u32>,
) -> Result<(), HookConfigError> {
    if id.is_some_and(|id| id.trim().is_empty()) {
        return Err(HookConfigError::EmptyId {
            event: event.label(),
        });
    }
    if additional_context_limit == Some(0) {
        return Err(HookConfigError::ZeroContextLimit {
            event: event.label(),
        });
    }
    Ok(())
}

impl HooksConfig {
    /// Hooks are on and at least one handler is configured.
    pub fn is_active(&self) -> bool {
        self.enabled && ALL_EVENTS.iter().any(|e| !self.groups_for(*e).is_empty())
    }

    pub fn groups_for(&self, event: HookEventConfig) -> &[MatcherGroupConfig] {
        match event {
            HookEventConfig::SessionStart => &self.session_start,
            HookEventConfig::UserPromptSubmit => &self.user_prompt_submit,
            HookEventConfig::PreToolUse => &self.pre_tool_use,
            HookEventConfig::PermissionRequest => &self.permission_request,
            HookEventConfig::PostToolUse => &self.post_tool_use,
            HookEventConfig::Context => &self.context,
            HookEventConfig::Stop => &self.stop,
            HookEventConfig::PreCompaction => &self.pre_compaction,
            HookEventConfig::PostCompaction => &self.post_compaction,
            HookEventConfig::PreDelegation => &self.pre_delegation,
            HookEventConfig::DelegationStart => &self.delegation_start,
            HookEventConfig::PostDelegation => &self.post_delegation,
            HookEventConfig::DelegationFailure => &self.delegation_failure,
            HookEventConfig::SessionEnd => &self.session_end,
            HookEventConfig::SubagentAdded => &self.subagent_added,
            HookEventConfig::SubagentRemoved => &self.subagent_removed,
        }
    }

    pub fn validate(&self) -> Result<(), HookConfigError> {
        if !self.extra.is_empty() {
            let mut keys: Vec<_> = self.extra.keys().cloned().collect();
            keys.sort();
            return Err(HookConfigError::UnsupportedEvents(keys.join(", ")));
        }

        for event in ALL_EVENTS {
            for (group_idx, group) in self.groups_for(event).iter().enumerate() {
                // An invalid pattern would otherwise never match, silently
                // disabling the hook.
                if let Some(pattern) = group.matcher.as_deref().filter(|m| !m.trim().is_empty())
                    && let Err(source) = regex::Regex::new(pattern)
                {
                    return Err(HookConfigError::InvalidMatcher {
                        event: event.label(),
                        group: group_idx,
                        pattern: pattern.to_string(),
                        source,
                    });
                }
                if group.hooks.is_empty() {
                    return Err(HookConfigError::EmptyGroup {
                        event: event.label(),
                        group: group_idx,
                    });
                }
                for hook in &group.hooks {
                    match hook {
                        HookHandlerConfig::Command(cmd) => {
                            if cmd.command.trim().is_empty() {
                                return Err(HookConfigError::EmptyCommand {
                                    event: event.label(),
                                });
                            }
                            validate_handler_fields(
                                event,
                                cmd.id.as_deref(),
                                cmd.additional_context_limit,
                            )?;
                        }
                        HookHandlerConfig::McpTool(mcp) => {
                            if !matches!(
                                event,
                                HookEventConfig::PreToolUse
                                    | HookEventConfig::PermissionRequest
                                    | HookEventConfig::PostToolUse
                                    | HookEventConfig::Context
                            ) {
                                return Err(HookConfigError::McpUnsupported {
                                    event: event.label(),
                                });
                            }
                            if mcp.server.trim().is_empty() || mcp.tool.trim().is_empty() {
                                return Err(HookConfigError::EmptyMcpTarget {
                                    event: event.label(),
                                });
                            }
                            validate_handler_fields(
                                event,
                                mcp.id.as_deref(),
                                mcp.additional_context_limit,
                            )?;
                        }
                    }
                }
            }
        }

        Ok(())
    }
}
