//! The stages of delegation (design D1, D6).
//!
//! Delegation raises them and the hooks extension handles them; neither
//! package depends on the other. The types are the hook requests and
//! results as they were, with the types they reference: [`HookNotice`] and
//! [`HookEventConfig`]. With no handler the outcome is the default: go on
//! and change nothing.

#![allow(
    missing_docs,
    reason = "the fields are those of the hook requests and results as they were, described by the hook schema"
)]

use querymt_agent_core::stage::{Stage, StageOutcome};
use querymt_agent_core::worktree::domain::DelegationIsolation;
use std::path::PathBuf;

/// A message a hook asked to show to the user.
#[derive(Debug, Clone)]
pub struct HookNotice {
    pub event_name: String,
    pub message: String,
    pub is_error: bool,
}

/// The events a hook can be configured for.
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

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdatedDelegation {
    pub target_agent_id: Option<String>,
    pub objective: Option<String>,
    pub context: Option<String>,
    pub constraints: Option<String>,
    pub expected_output: Option<String>,
    /// Execution isolation override for this delegate. `None` keeps the
    /// request's value.
    pub isolation: Option<DelegationIsolation>,
}

/// A subagent joined or left the roster. Not tied to a session.
#[derive(Debug, Clone)]
pub struct SubagentChangeRequest {
    /// `SubagentAdded` or `SubagentRemoved`.
    pub event: HookEventConfig,
    pub subagent_id: String,
    pub name: String,
    pub description: String,
    pub capabilities: Vec<String>,
    pub origin: String,
    pub location: String,
    pub generation: u64,
    pub profile_id: Option<String>,
    /// Working directory the hook runs in; the root's, when it has one.
    pub cwd: Option<PathBuf>,
}

#[derive(Debug, Clone, Default)]
pub struct SubagentChangeResult {
    pub notices: Vec<HookNotice>,
}

impl Stage for SubagentChangeRequest {
    type Outcome = SubagentChangeResult;
    const NAME: &'static str = "subagent_change";
}

impl StageOutcome for SubagentChangeResult {}

/// A delegation is about to start; a hook may block it or update it.
#[derive(Debug, Clone)]
pub struct PreDelegationRequest {
    pub session_id: String,
    pub turn_id: String,
    pub cwd: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub tool_use_id: String,
    pub target_agent_id: String,
    pub objective: String,
    pub context: Option<String>,
    pub constraints: Option<String>,
    pub expected_output: Option<String>,
    /// Isolation requested on the delegate tool call, before policy hooks.
    pub isolation: DelegationIsolation,
    /// Earlier delegation whose worktree this delegate takes over by
    /// ownership handoff. Read-only for hooks.
    pub handoff_from: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PreDelegationResult {
    pub should_block: bool,
    pub block_reason: Option<String>,
    pub updated_delegation: Option<UpdatedDelegation>,
    pub additional_contexts: Vec<String>,
    pub notices: Vec<HookNotice>,
}

impl Stage for PreDelegationRequest {
    type Outcome = PreDelegationResult;
    const NAME: &'static str = "pre_delegation";
}

impl StageOutcome for PreDelegationResult {
    fn blocks(&self) -> bool {
        self.should_block
    }
}

#[derive(Debug, Clone)]
pub struct DelegationStartRequest {
    pub session_id: String,
    pub parent_cwd: Option<PathBuf>,
    pub turn_id: String,
    pub cwd: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub delegation_id: String,
    pub target_agent_id: String,
    pub objective: String,
    pub context: Option<String>,
    pub constraints: Option<String>,
    pub expected_output: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Default)]
pub struct DelegationStartResult {
    pub additional_contexts: Vec<String>,
    pub notices: Vec<HookNotice>,
}

impl Stage for DelegationStartRequest {
    type Outcome = DelegationStartResult;
    const NAME: &'static str = "delegation_start";
}

impl StageOutcome for DelegationStartResult {}

#[derive(Debug, Clone)]
pub struct PostDelegationRequest {
    pub session_id: String,
    pub parent_cwd: Option<PathBuf>,
    pub turn_id: String,
    pub cwd: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub delegation_id: String,
    pub target_agent_id: String,
    pub child_session_id: String,
    pub objective: String,
    pub status: String,
    pub summary: String,
    pub verification_passed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct PostDelegationResult {
    pub additional_contexts: Vec<String>,
    pub notices: Vec<HookNotice>,
}

impl Stage for PostDelegationRequest {
    type Outcome = PostDelegationResult;
    const NAME: &'static str = "post_delegation";
}

impl StageOutcome for PostDelegationResult {}

#[derive(Debug, Clone)]
pub struct DelegationFailureRequest {
    pub session_id: String,
    pub turn_id: String,
    pub cwd: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub delegation_id: String,
    pub target_agent_id: String,
    pub objective: String,
    pub status: String,
    pub error: String,
    pub error_type: String,
}

#[derive(Debug, Clone, Default)]
pub struct DelegationFailureResult {
    pub additional_contexts: Vec<String>,
    pub notices: Vec<HookNotice>,
}

impl Stage for DelegationFailureRequest {
    type Outcome = DelegationFailureResult;
    const NAME: &'static str = "delegation_failure";
}

impl StageOutcome for DelegationFailureResult {}
