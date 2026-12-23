//! The kernel stages of the hook points (design D6).
//!
//! Each stage is the request type of its hook point and each outcome the
//! result type, with today's fields (deviations.md DEV-68 records that the
//! types keep their names). The kernel raises them where it called the hook
//! engine; the hooks extension handles them. With no handler the outcome is
//! the default: go on and change nothing.

#![allow(
    missing_docs,
    reason = "the fields are those of the hook requests and results as they were, described by the hook schema (hooks/schema.rs)"
)]

use querymt_agent_core::HookContextContribution;
use querymt_agent_core::stage::{Stage, StageOutcome};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

/// The name of an agent mode in the permission-mode field of a hook request.
pub fn permission_mode_label(mode: crate::agent::core::AgentMode) -> &'static str {
    match mode {
        crate::agent::core::AgentMode::Build => "default",
        crate::agent::core::AgentMode::Plan => "plan",
        crate::agent::core::AgentMode::Review => "accept_edits",
    }
}

/// A message a hook asked to show to the user. Defined with the delegation
/// stages, which also report it (task 7.2).
pub use querymt_agent_services::control::delegation_stages::HookNotice;

/// A session ends (`close`, `delete`). Raised outside any turn.
#[derive(Debug, Clone)]
pub struct SessionEndRequest {
    pub session_id: String,
    pub cwd: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct SessionEndResult {
    pub notices: Vec<HookNotice>,
}

impl Stage for SessionEndRequest {
    type Outcome = SessionEndResult;
    const NAME: &'static str = "session_end";
}

impl StageOutcome for SessionEndResult {}

/// A session was created and registered. Raised outside any turn.
#[derive(Debug, Clone)]
pub struct SessionStartRequest {
    pub session_id: String,
    pub cwd: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub source: String,
}

#[derive(Debug, Clone, Default)]
pub struct SessionStartResult {
    pub additional_contexts: Vec<String>,
    pub stop_reason: Option<String>,
    pub notices: Vec<HookNotice>,
}

impl Stage for SessionStartRequest {
    type Outcome = SessionStartResult;
    const NAME: &'static str = "session_start";
}

impl StageOutcome for SessionStartResult {}

/// A session was created and stored; no runtime exists for it yet. Raised
/// where a new session or a handoff successor is prepared.
pub struct SessionPrepared {
    pub session_id: String,
}

#[derive(Default)]
pub struct SessionPreparedOutcome;

impl Stage for SessionPrepared {
    type Outcome = SessionPreparedOutcome;
    const NAME: &'static str = "session_prepared";
}

impl StageOutcome for SessionPreparedOutcome {}

/// A local session is about to be loaded: raised after run reconciliation at
/// the two load-snapshot paths (before the audit view is read) and at actor
/// materialization (before the actor spawns), with the session id, whatever
/// the reconciliation returned. Extensions close what a dead process left
/// open for the session. A handler must not load, resume or lock the session,
/// and its failure never fails the load.
pub struct SessionReconcile {
    pub session_id: String,
}

#[derive(Default)]
pub struct SessionReconcileOutcome;

impl Stage for SessionReconcile {
    type Outcome = SessionReconcileOutcome;
    const NAME: &'static str = "session_reconcile";
}

impl StageOutcome for SessionReconcileOutcome {}

/// A prompt was submitted. Not raised on a restricted turn.
#[derive(Debug, Clone)]
pub struct UserPromptSubmitRequest {
    pub session_id: String,
    pub turn_id: String,
    pub cwd: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub prompt: String,
}

#[derive(Debug, Clone, Default)]
pub struct UserPromptSubmitResult {
    pub should_block: bool,
    pub block_reason: Option<String>,
    pub additional_contexts: Vec<String>,
    pub context_contributions: Vec<HookContextContribution>,
    pub notices: Vec<HookNotice>,
}

impl Stage for UserPromptSubmitRequest {
    type Outcome = UserPromptSubmitResult;
    const NAME: &'static str = "user_prompt_submit";
}

impl StageOutcome for UserPromptSubmitResult {
    fn blocks(&self) -> bool {
        self.should_block
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionRequestDecision {
    Allow,
    Deny { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreToolPermissionDecision {
    Allow,
    /// Prompt the user on this call; `reason` is the hook's summary.
    Ask {
        reason: Option<String>,
    },
}

/// A tool call is about to run. Raised on a restricted turn too.
#[derive(Clone)]
pub struct PreToolUseRequest {
    pub session_id: String,
    /// MCP server that provides the tool, if any.
    pub mcp_server: Option<String>,
    pub mcp_tool_state: Option<Arc<crate::agent::core::McpToolState>>,
    pub turn_id: String,
    pub cwd: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub tool_name: String,
    pub tool_input: Value,
    pub tool_use_id: String,
}

#[derive(Debug, Clone, Default)]
pub struct PreToolUseResult {
    pub should_block: bool,
    pub block_reason: Option<String>,
    pub permission_decision: Option<PreToolPermissionDecision>,
    pub updated_input: Option<Value>,
    pub additional_contexts: Vec<String>,
    pub context_contributions: Vec<HookContextContribution>,
    pub notices: Vec<HookNotice>,
}

impl Stage for PreToolUseRequest {
    type Outcome = PreToolUseResult;
    const NAME: &'static str = "pre_tool_use";
}

impl StageOutcome for PreToolUseResult {
    fn blocks(&self) -> bool {
        self.should_block
    }
}

/// A tool call needs the user's approval. Raised on a restricted turn too.
#[derive(Clone)]
pub struct PermissionRequestRequest {
    pub session_id: String,
    pub mcp_tool_state: Option<Arc<crate::agent::core::McpToolState>>,
    pub turn_id: String,
    pub cwd: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub tool_name: String,
    pub tool_input: Value,
}

#[derive(Debug, Clone, Default)]
pub struct PermissionRequestResult {
    pub decision: Option<PermissionRequestDecision>,
    pub notices: Vec<HookNotice>,
}

impl Stage for PermissionRequestRequest {
    type Outcome = PermissionRequestResult;
    const NAME: &'static str = "permission_request";
}

impl StageOutcome for PermissionRequestResult {}

/// The model request of a step is about to be built. Not raised on a
/// restricted turn (the caller keeps the messages as they are).
#[derive(Clone)]
pub struct ContextHookRequest {
    pub session_id: String,
    pub mcp_tool_state: Option<Arc<crate::agent::core::McpToolState>>,
    pub turn_id: String,
    pub cwd: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub trigger: String,
    pub context_window: u32,
    pub messages: Vec<querymt::chat::ChatMessage>,
}

#[derive(Debug, Clone, Default)]
pub struct ContextHookResult {
    /// Durable messages for this request, possibly replaced by a hook.
    pub messages: Option<Vec<querymt::chat::ChatMessage>>,
    /// Rendered `additional_context` from the hooks, in handler order. It is
    /// request-scoped: the caller sends it in the request tail and never
    /// stores it or merges it into a durable message.
    pub additional_context: Vec<String>,
    pub estimated_tokens: usize,
    pub notices: Vec<HookNotice>,
}

impl Stage for ContextHookRequest {
    type Outcome = ContextHookResult;
    const NAME: &'static str = "context";
}

impl StageOutcome for ContextHookResult {}

/// A tool call finished. Not raised on a restricted turn.
#[derive(Clone)]
pub struct PostToolUseRequest {
    pub session_id: String,
    /// MCP server that provides the tool, if any.
    pub mcp_server: Option<String>,
    pub mcp_tool_state: Option<Arc<crate::agent::core::McpToolState>>,
    pub turn_id: String,
    pub cwd: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub tool_name: String,
    pub tool_input: Value,
    pub content: Vec<querymt::chat::ToolResultPart>,
    pub is_error: bool,
    pub execution_is_error: bool,
    pub tool_source: String,
    pub tool_use_id: String,
}

#[derive(Debug, Clone, Default)]
pub struct PostToolUseResult {
    pub content: Option<Vec<querymt::chat::ToolResultPart>>,
    pub is_error: Option<bool>,
    pub should_block: bool,
    pub block_reason: Option<String>,
    pub stop_reason: Option<String>,
    pub additional_contexts: Vec<String>,
    pub context_contributions: Vec<HookContextContribution>,
    pub notices: Vec<HookNotice>,
}

impl Stage for PostToolUseRequest {
    type Outcome = PostToolUseResult;
    const NAME: &'static str = "post_tool_use";
}

impl StageOutcome for PostToolUseResult {
    fn blocks(&self) -> bool {
        self.should_block
    }
}

/// A turn is about to end. Not raised on a restricted turn.
#[derive(Debug, Clone)]
pub struct StopRequest {
    pub session_id: String,
    pub turn_id: String,
    pub cwd: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub stop_reason: String,
    /// The text of the assistant reply that ended the turn: its text parts in
    /// order, without reasoning or tool calls. Empty when the reply has no text.
    pub last_assistant_message: String,
}

#[derive(Debug, Clone, Default)]
pub struct StopResult {
    pub should_continue: bool,
    pub block_reason: Option<String>,
    pub stop_reason: Option<String>,
    pub additional_contexts: Vec<String>,
    pub notices: Vec<HookNotice>,
}

impl Stage for StopRequest {
    type Outcome = StopResult;
    const NAME: &'static str = "stop";
}

impl StageOutcome for StopResult {}

/// A compaction is about to ask for its summary. Raised on a restricted
/// turn too.
#[derive(Debug, Clone)]
pub struct PreCompactionRequest {
    pub session_id: String,
    pub turn_id: String,
    pub cwd: Option<PathBuf>,
    /// The provider the summary is requested from (the session's unless
    /// `[agent.execution.compaction]` selects another).
    pub provider: String,
    /// The model the summary is requested from.
    pub model: String,
    pub permission_mode: String,
    pub trigger: String,
    pub token_estimate: u32,
    pub message_count: u32,
    pub messages: Vec<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct PreCompactionResult {
    pub should_block: bool,
    pub block_reason: Option<String>,
    pub custom_summary: Option<String>,
    pub additional_contexts: Vec<String>,
    pub notices: Vec<HookNotice>,
}

impl Stage for PreCompactionRequest {
    type Outcome = PreCompactionResult;
    const NAME: &'static str = "pre_compaction";
}

impl StageOutcome for PreCompactionResult {
    fn blocks(&self) -> bool {
        self.should_block
    }
}

/// Where a compaction summary came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummarySource {
    /// The compaction model wrote it.
    Model,
    /// A `pre_compaction` hook supplied it; no model request was made.
    Hook,
}

impl SummarySource {
    /// The value hooks see in `summary_source`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Hook => "hook",
        }
    }
}

/// A compaction produced its summary. Raised on a restricted turn too.
#[derive(Debug, Clone)]
pub struct PostCompactionRequest {
    pub session_id: String,
    pub turn_id: String,
    pub cwd: Option<PathBuf>,
    /// The provider the summary was requested from, or would have been when a
    /// `pre_compaction` hook supplied it.
    pub provider: String,
    /// The model the summary was requested from, or would have been when a
    /// `pre_compaction` hook supplied it.
    pub model: String,
    pub permission_mode: String,
    pub trigger: String,
    /// Where the summary came from.
    pub summary_source: SummarySource,
    pub summary: String,
    pub original_token_count: u32,
    pub summary_token_count: u32,
    pub message_count: u32,
}

#[derive(Debug, Clone, Default)]
pub struct PostCompactionResult {
    pub additional_contexts: Vec<String>,
    pub notices: Vec<HookNotice>,
}

impl Stage for PostCompactionRequest {
    type Outcome = PostCompactionResult;
    const NAME: &'static str = "post_compaction";
}

impl StageOutcome for PostCompactionResult {}
