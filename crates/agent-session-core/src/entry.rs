//! Turn entries: the unit a client renders and caches.

use querymt_agent_protocol_types::events::SlashCommandRecord;
use querymt_agent_protocol_types::protocol::ContentBlock;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

/// Delivery state of a user prompt.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PromptStatus {
    /// Shown optimistically; the agent has not echoed it yet.
    Pending,
    /// Confirmed by the agent (or loaded from history).
    Sent,
    /// The client reported that submitting failed.
    Failed,
}

/// A user message.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserMessage {
    pub message_id: Option<String>,
    pub client_prompt_id: Option<String>,
    #[typeshare(serialized_as = "any")]
    pub blocks: Vec<ContentBlock>,
    pub status: PromptStatus,
    pub error: Option<String>,
    /// Client time the prompt was submitted; only optimistic prompts have one.
    #[typeshare(serialized_as = "Option<number>")]
    pub at_ms: Option<i64>,
    /// The slash command this message came from, when the agent said so
    /// (`_meta.querymt.slashCommand`). The blocks stay what the model
    /// receives: for a prompt command, its expansion.
    pub slash_command: Option<SlashCommandRecord>,
}

/// One assistant message: all text chunks that share a message id.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessage {
    pub message_id: Option<String>,
    pub text: String,
}

/// The reply of a slash command: an agent message that carries the command's
/// record (`_meta.querymt.slashCommand`). It is never part of an assistant
/// message.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandReply {
    pub message_id: Option<String>,
    pub slash_command: SlashCommandRecord,
    pub text: String,
    /// The stable error code (`_meta.querymt.slashCommandError`) when the
    /// command was refused or failed. An open wire value, so a string.
    pub code: Option<String>,
}

/// One reasoning part of an assistant message.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningPart {
    pub message_id: Option<String>,
    /// Empty when the agent sent no `_meta.querymt.reasoning_part_id`.
    pub part_id: String,
    pub text: String,
}

/// A tool call with its latest known state.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallEntry {
    pub tool_call_id: String,
    pub title: String,
    /// ACP tool kind, snake case (`read`, `edit`, `execute`, ...).
    pub kind: String,
    /// ACP tool call status: `pending`, `in_progress`, `completed` or `failed`.
    pub status: String,
    #[typeshare(serialized_as = "any")]
    pub raw_input: Option<serde_json::Value>,
    #[typeshare(serialized_as = "any")]
    pub raw_output: Option<serde_json::Value>,
    /// ACP tool call content, kept as received.
    #[typeshare(serialized_as = "any")]
    pub content: Vec<serde_json::Value>,
    /// Full size in bytes when the result in this view is only a prefix.
    #[typeshare(serialized_as = "Option<number>")]
    pub result_full_bytes: Option<u64>,
    /// Full size in bytes when the arguments in this view are only a prefix.
    #[typeshare(serialized_as = "Option<number>")]
    pub arguments_full_bytes: Option<u64>,
    /// Child session spawned by this tool call (delegation).
    pub child_session_id: Option<String>,
    /// What a delegation of this tool call is doing while it has no child
    /// session yet: `queued` (waiting for a delegation slot) or `executing`
    /// (holds a slot, child not created). Cleared once a child is linked and
    /// when the call fails or its delegation ended without a child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegation_stage: Option<String>,
}

/// What a tool call update says about its delegation's pre-child stage in
/// `_meta.querymt.delegation.stage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DelegationStageUpdate {
    /// The delegation has no child yet and is at this stage.
    Set(String),
    /// The delegation ended without a child (`stage: null`).
    Clear,
}

impl ToolCallEntry {
    /// Whether the call ended `failed`. A failed call has no delegation stage.
    pub(crate) fn is_failed(&self) -> bool {
        self.status == "failed"
    }

    /// Apply a delegation stage update. A stage means "no child yet", so one
    /// that arrives after the child link, or for a failed call, is stale and
    /// ignored. Returns whether the entry changed.
    pub(crate) fn apply_delegation_stage(&mut self, update: &DelegationStageUpdate) -> bool {
        match update {
            DelegationStageUpdate::Set(stage)
                if self.child_session_id.is_none()
                    && !self.is_failed()
                    && self.delegation_stage.as_deref() != Some(stage) =>
            {
                self.delegation_stage = Some(stage.clone());
                true
            }
            DelegationStageUpdate::Set(_) => false,
            DelegationStageUpdate::Clear => self.delegation_stage.take().is_some(),
        }
    }
}

/// Lifecycle state of a compaction.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CompactionState {
    InProgress,
    Completed,
    Failed,
    Cancelled,
    /// A status this reducer does not know; never treated as completed.
    Other,
}

impl CompactionState {
    /// Completed, failed and cancelled compactions never return to in progress.
    pub fn is_settled(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// A context compaction boundary.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionEntry {
    pub compaction_id: String,
    pub state: CompactionState,
    /// The raw status string when `state` is `other`.
    pub other_status: Option<String>,
    #[typeshare(serialized_as = "any")]
    pub summary: Vec<ContentBlock>,
    pub error: Option<String>,
    #[typeshare(serialized_as = "any")]
    pub meta: Option<serde_json::Map<String, serde_json::Value>>,
    /// The `/compact` invocation that started this compaction, when one did.
    /// Once set it stays when later updates do not repeat it.
    pub slash_command: Option<SlashCommandRecord>,
}

/// What an entry holds.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
#[non_exhaustive]
pub enum EntryKind {
    UserMessage(UserMessage),
    AssistantMessage(AssistantMessage),
    Reasoning(ReasoningPart),
    ToolCall(ToolCallEntry),
    Compaction(CompactionEntry),
    CommandReply(CommandReply),
}

/// One renderable item of a turn. `id` never changes; `revision` grows
/// whenever the entry changes.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    #[typeshare(serialized_as = "number")]
    pub revision: u64,
    /// When a user message was written, or when the text of an assistant
    /// message was complete: milliseconds since the epoch, whole seconds.
    /// `None` when no input said so, and for the other kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<number>")]
    pub at_ms: Option<i64>,
    /// When the agent took a user message that waited for it: steering, or
    /// the queued input that started the turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<number>")]
    pub read_at_ms: Option<i64>,
    pub kind: EntryKind,
}

/// A user prompt (or compaction boundary) and everything that followed it.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub id: String,
    /// Grows whenever any entry of the turn changes.
    #[typeshare(serialized_as = "number")]
    pub revision: u64,
    /// When the turn started, as [`Entry::at_ms`]: its run's start, else its
    /// first user message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<number>")]
    pub started_at_ms: Option<i64>,
    /// When the turn ended: its run's end; without a known run its last
    /// assistant message. `None` for a run that was interrupted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<number>")]
    pub ended_at_ms: Option<i64>,
    pub entries: Vec<Entry>,
}
