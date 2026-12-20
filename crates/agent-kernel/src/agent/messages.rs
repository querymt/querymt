//! Message types for SessionActor.
//!
//! Each message is a separate struct. Messages no longer carry `session_id`
//! because the actor IS the session.
//!
//! ## Serialization
//!
//! These messages carry no serde: what a peer sends is a type of
//! `agent::remote::wire`, from which the owner's gateway builds the message and
//! attaches the authority of the authenticated peer. Only reply and payload
//! types derive `Serialize + Deserialize`.

use crate::acp::protocol::PromptRequest;
use crate::agent::core::AgentMode;
use crate::agent::session_actor::TurnAuthority;
use crate::agent::session_control::{
    SessionControlState, SessionControlTransition, SessionModelSelection,
};
pub use crate::agent::turn_control::{InputDelivery, SubmitInput, SubmitInputResult};
use querymt::LLMParams;
use querymt::chat::ReasoningEffort;
// Kernel contract: the production code of `querymt-agent-acp`, `-delegation` and `-mesh` names these types.
pub use querymt_agent_core::runtime_status::{
    RuntimeAvailability, RuntimeObservation, SessionRuntimePhase, SessionRuntimeStatus,
};
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

// ══════════════════════════════════════════════════════════════════════════
//  Execution
// ══════════════════════════════════════════════════════════════════════════

/// Run a prompt on this session.
///
/// The handler uses `ctx.spawn()` to execute the state machine in a
/// detached task so the actor stays responsive for `Cancel`, `SetMode`, etc.
/// Turn authority is mailbox-only; mesh ingress supplies it after decoding.
pub struct Prompt {
    pub req: PromptRequest,
    pub authority: TurnAuthority,
}

impl Prompt {
    pub fn new(req: PromptRequest) -> Self {
        Self {
            req,
            authority: TurnAuthority::Local,
        }
    }
}

/// Submit explicitly steered or queued input.
pub struct SubmitSessionInput {
    pub input: SubmitInput,
    pub authority: TurnAuthority,
}

impl SubmitSessionInput {
    pub fn new(input: SubmitInput) -> Self {
        Self {
            input,
            authority: TurnAuthority::Local,
        }
    }
}

/// Remove an input that has not started from the session queue.
#[derive(Debug, Clone)]
pub struct DiscardQueuedInput {
    pub input_id: String,
    pub authority: TurnAuthority,
}

impl DiscardQueuedInput {
    pub fn new(input_id: String) -> Self {
        Self {
            input_id,
            authority: TurnAuthority::Local,
        }
    }
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "data", rename_all = "snake_case")]
pub enum DiscardQueuedInputResult {
    Discarded { input_id: String },
    NotPending { input_id: String },
}

/// Signal cancellation of the running prompt.
pub struct Cancel {
    pub authority: TurnAuthority,
}

#[expect(non_upper_case_globals, reason = "constant named after its type")]
pub const Cancel: Cancel = Cancel {
    authority: TurnAuthority::Local,
};

/// Internal message sent by the spawned prompt task when it finishes.
///
/// Carries the prompt generation that completed so the actor can ignore stale
/// completions from older queued tasks.
///
/// NOT serializable — only sent by spawned task within the same actor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunCompletionDisposition {
    Completed,
    Failed,
    Cancelled,
    /// The run ended on a middleware stop (e.g. the model's output limit).
    Stopped {
        stop_type: querymt_agent_core::events::StopType,
        reason: String,
    },
}

pub(crate) struct PromptFinished {
    pub generation: u64,
    pub run_id: querymt_agent_core::model::TurnId,
    pub disposition: RunCompletionDisposition,
}

pub(crate) struct RunPhaseChanged {
    pub generation: u64,
    pub run_id: querymt_agent_core::model::TurnId,
    pub phase: Option<crate::agent::turn_control::RunPhase>,
}

/// Run a scheduled prompt on this session.
///
/// Sent by the `SchedulerActor` when a schedule fires. Carries per-cycle
/// execution limits and the `ExecutionOrigin::Scheduled` correlation so
/// the session emits explicit terminal events back to the scheduler.
///
/// NOT serializable across the mesh — scheduled execution is always local
/// to the scheduler leader node.
pub struct ScheduledPrompt {
    /// Public ID of the schedule that triggered this execution.
    pub schedule_public_id: String,
    /// The id of the run this fires. The scheduler picks it so that it can
    /// tell the cycle's terminal events from those of an earlier cycle of the
    /// same schedule; the session uses it as the run's id.
    pub turn_id: querymt_agent_core::model::TurnId,
    /// Public ID of the recurring task that triggered this execution.
    pub task_public_id: String,
    /// Prompt text derived from the task's `expected_deliverable`.
    pub prompt_text: String,
    /// Optional per-cycle execution limits (max_steps, max_cost_usd).
    pub execution_limits: Option<crate::session::domain_schedule::ScheduleExecutionLimits>,
    /// Trusted origin loaded by the scheduler from the stored schedule.
    pub origin: crate::session::domain_schedule::ScheduleOrigin,
}

// ══════════════════════════════════════════════════════════════════════════
//  Configuration
// ══════════════════════════════════════════════════════════════════════════

/// Set the agent mode for this session.
pub struct SetMode {
    pub mode: AgentMode,
}

/// Get the current agent mode for this session.
pub struct GetMode;

/// Get the complete authoritative control state for this session.
pub struct GetSessionControl;

/// Set the reasoning effort level for this session.
/// `None` clears the explicit override and restores model/provider defaults.
pub struct SetReasoningEffort {
    pub effort: Option<ReasoningEffort>,
}

/// Get the current reasoning effort for this session.
pub struct GetReasoningEffort;

/// Switch provider and model for this session (simple form).
pub struct SetProvider {
    pub provider: String,
    pub model: String,
}

/// Switch provider configuration for this session (advanced form).
pub struct SetLlmConfig {
    pub config: LLMParams,
    pub provider_node_id: Option<String>,
}

/// Set the effective model and remember it for the current session mode.
pub struct SetSessionModel {
    pub selection: SessionModelSelection,
}

/// Serializable reply aliases keep remote actor signatures explicit.
pub type SetModeReply = Result<SessionControlTransition, crate::error::AgentError>;
pub type SetReasoningEffortReply = Result<SessionControlTransition, crate::error::AgentError>;
pub type SetSessionModelReply = Result<SessionControlTransition, crate::error::AgentError>;
pub type GetSessionControlReply = Result<SessionControlState, crate::error::AgentError>;

/// Set the tool policy for this session.
pub struct SetToolPolicy {
    pub policy: crate::agent::core::ToolPolicy,
}

/// Set the allowed tools whitelist.
pub struct SetAllowedTools {
    pub tools: Vec<crate::config::ToolSpec>,
}

/// Clear the allowed tools whitelist.
pub struct ClearAllowedTools;

/// Set the denied tools blacklist.
pub struct SetDeniedTools {
    pub tools: Vec<crate::config::ToolSpec>,
}

/// Clear the denied tools blacklist.
pub struct ClearDeniedTools;

// ══════════════════════════════════════════════════════════════════════════
//  State Queries
// ══════════════════════════════════════════════════════════════════════════

/// Get session limits from configured middleware.
pub struct GetSessionLimits;

/// Query the current runtime status for stop/resume orchestration.
pub struct GetRuntimeStatus {
    pub authority: TurnAuthority,
}

#[expect(non_upper_case_globals, reason = "constant named after its type")]
pub const GetRuntimeStatus: GetRuntimeStatus = GetRuntimeStatus {
    authority: TurnAuthority::Local,
};

/// Publish an ordered runtime observation and return its delivery watermark.
pub struct SessionDeliveryBarrier;

#[derive(Serialize, Deserialize)]
pub struct SessionDeliveryObservation {
    pub runtime: SessionRuntimeStatus,
    /// Zero when there is no live actor and no marker was emitted.
    pub tip: i64,
}

/// Get current LLM config for this session.
pub struct GetLlmConfig;

// ══════════════════════════════════════════════════════════════════════════
//  Undo / Redo
// ══════════════════════════════════════════════════════════════════════════

/// Undo filesystem changes back to a specific message.
pub struct Undo {
    pub message_id: String,
}

/// Redo: restore to pre-undo state.
pub struct Redo;

// ══════════════════════════════════════════════════════════════════════════
//  Lifecycle (local-only, NOT serializable)
// ══════════════════════════════════════════════════════════════════════════

/// Stop this session actor gracefully.
///
/// NOT serializable — local lifecycle only.
pub struct Shutdown;

/// Stop this session actor for a permanent delete, like [`Shutdown`], and
/// hand back the tasks of its runs: the caller waits for them (they are
/// cancelled by the stop) before deleting the session's journal, so no run
/// writes after the delete.
///
/// NOT serializable — local lifecycle only.
pub struct ShutdownForDelete;

/// Reply of [`ShutdownForDelete`]: the run tasks still running.
#[derive(kameo::Reply)]
pub struct RunTasks(pub Vec<tokio::task::JoinHandle<()>>);

/// Get this session's runtime (MCP servers and tool state, execution permit,
/// working directory). A server change runs in the request's task and works on
/// it directly (design D1).
///
/// NOT serializable — local actors only.
pub struct GetRuntime;

/// Reply of [`GetRuntime`].
#[derive(kameo::Reply)]
pub struct SessionRuntimeReply(pub std::sync::Arc<crate::agent::core::SessionRuntime>);

/// Get this session's tool inventory: the tools a local turn would offer now,
/// the ones left out and why, and the MCP servers (`querymt/session/tools`).
///
/// NOT serializable — local actors only.
pub struct GetToolInventory;

/// Reply of [`GetToolInventory`].
#[derive(kameo::Reply)]
pub struct ToolInventoryReply(pub crate::control::tool_inventory::ToolInventoryResponse);

// ══════════════════════════════════════════════════════════════════════════
//  Remote-ready messages (new for kameo mesh support)
// ══════════════════════════════════════════════════════════════════════════

/// Get the full message history for this session.
///
/// Reply: `Result<Vec<AgentMessage>, Error>`
///
/// For local sessions, reads from the local `SessionStore`.
/// For remote sessions, the reply is serialized and sent back over the mesh.
pub struct GetHistory;

/// Structured user prompt records (prompt / steering content blocks) of this
/// session, projected from the owner's message history.
///
/// Reply: `Result<Vec<UserPromptRecord>, Error>`
///
/// `message_ids: Some(ids)` restricts the reply to those prompt messages, so
/// a peer transfers only prompts it does not hold yet.
#[derive(Clone, Debug, Default)]
pub struct GetUserPrompts {
    pub message_ids: Option<Vec<String>>,
}

/// The image tool call `call_id` returned to the model, read from the owner's
/// stored history (the original a `ToolImagePreview` stands for).
///
/// Reply: `Result<Option<ToolImage>, Error>`; `None` when the session has no
/// stored result of that call or the result holds no inline image.
#[derive(Clone, Debug, Default)]
pub struct GetToolImage {
    pub call_id: String,
}

/// An image as a tool returned it to the model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolImage {
    pub mime_type: String,
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
}

impl ToolImage {
    /// The first inline image among a tool result's parts.
    pub fn from_parts(parts: &[querymt::chat::ToolResultPart]) -> Option<Self> {
        use querymt::chat::{MediaKind, MediaSource, ToolResultPart};
        parts.iter().find_map(|part| match part {
            ToolResultPart::Attachment(media) if media.kind == MediaKind::Image => {
                let media_type = media.media_type()?;
                let mime_type = format!("{}/{}", media_type.type_(), media_type.subtype());
                match media.source() {
                    MediaSource::Inline { data } => Some(Self {
                        mime_type,
                        data: data.clone(),
                    }),
                    _ => None,
                }
            }
            _ => None,
        })
    }
}

/// Retrieve the full durable event stream for this session.
///
/// Reply: `Result<Vec<AgentEvent>, Error>`
///
/// Returns all persisted `AgentEvent` entries from the event journal,
/// ordered by sequence number. Used by remote peers to replay the session's
/// event history on first attach.
pub struct GetEventStream;

/// Hard cap on a single `GetEventStreamSince` page (plan §16). Bounds one
/// reply so an oversized or hostile `limit` can neither wrap the journal's
/// signed `LIMIT ?` cast nor materialize the whole stream at once; backfill
/// pages at exactly this size.
#[cfg(test)]
pub(crate) const MAX_EVENT_STREAM_PAGE_SIZE: usize = 200;

/// Retrieve one bounded page of the durable event stream after a source-side
/// cursor.
///
/// Reply: `Result<EventStreamPage, Error>`
///
/// Used by remote peers for cursor-based backfill after reconnect (plan §16):
/// events carry the host journal sequence in `AgentEvent.seq`, which is the
/// source-side cursor the requesting peer deduplicates against via
/// `(session_id, source_node_id, source_seq)`. Mixed-version hosts that do
/// not register this message produce a typed transport failure; the requester
/// marks history potentially stale instead of failing the connection.
pub struct GetEventStreamSince {
    /// Return only events with a source sequence strictly greater than this
    /// cursor. `None` starts from the beginning of the session's stream.
    pub after_source_seq: Option<i64>,
    /// Maximum number of events to return in this page.
    pub limit: usize,
}

/// One page of a cursor-based event-stream backfill (plan §16).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventStreamPage {
    /// Events ordered by source sequence. `AgentEvent.seq` is the host
    /// journal sequence and doubles as the backfill cursor.
    pub events: Vec<querymt_agent_core::events::AgentEvent>,
    /// The host's current stream tip. Once a page reaches this value the
    /// backfill is complete. Overlap between pages and the live relay is
    /// allowed and deduplicated requester-side via source identity.
    pub latest_source_seq: i64,
}

/// Upper bound on events in one [`EventStreamChunk`].
pub const MAX_EVENT_STREAM_CHUNK_EVENTS: usize = 5_000;

/// Upper bound on the msgpack-encoded size of the events in one
/// [`EventStreamChunk`]. A chunk always carries at least one event, so a single
/// oversized event can exceed this and still make progress.
pub const MAX_EVENT_STREAM_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Retrieve one size-bounded chunk of the durable event stream, forward from a
/// cursor or backward from a position (tail-first sync and older history).
///
/// Reply: `Result<EventStreamChunk, Error>`
///
/// * Forward (`tail == false`): events with `seq > after_source_seq` (and
///   `seq < before_source_seq` when set), ascending.
/// * Backward (`tail == true`): events with `seq < before_source_seq` (or up to
///   the tip when `None`), returned ascending, starting at a run-based turn
///   boundary when one fits within the limits. `after_source_seq` is an
///   exclusive lower bound.
///
/// The only history message between nodes. An owner that does not serve it
/// runs an incompatible build.
#[derive(Clone, Debug)]
pub struct GetEventStreamChunk {
    pub after_source_seq: Option<i64>,
    pub before_source_seq: Option<i64>,
    pub tail: bool,
    /// Requested event limit; clamped to [`MAX_EVENT_STREAM_CHUNK_EVENTS`].
    pub max_events: usize,
    /// Requested encoded-size limit; clamped to [`MAX_EVENT_STREAM_CHUNK_BYTES`].
    pub max_bytes: usize,
}

/// One chunk of the durable event stream.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventStreamChunk {
    /// Events in ascending source-sequence order (`AgentEvent.seq`).
    pub events: Vec<querymt_agent_core::events::AgentEvent>,
    /// The owner's current stream tip.
    pub latest_source_seq: i64,
    /// Owner-side counter bumped whenever journal events are deleted (undo).
    /// A change means previously transferred history was rewritten.
    pub history_epoch: u64,
    /// More events remain beyond this chunk in the requested direction.
    pub has_more: bool,
}

/// Answer to `wire::VerifyAttachment`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentStatus {
    /// The owner holds a running forwarder for the relay.
    pub subscribed: bool,
}

/// Set planning context on a delegate session.
///
/// Reply: `Result<(), Error>`
///
/// Used by the delegation orchestrator to inject the parent session's
/// planning summary into a child session's system prompt, without
/// requiring direct access to the child's `SessionStore`.
pub struct SetPlanningContext {
    pub summary: String,
}

// ══════════════════════════════════════════════════════════════════════════
//  Session-owned interactions (elicitation / permission)
// ══════════════════════════════════════════════════════════════════════════

/// Snapshot the pending interactions owned by this session.
///
/// Reply: `Result<Vec<PendingElicitationSnapshot>, AgentError>`
///
/// When `assign_authority` is set, entries without an owner authority adopt it
/// before the snapshot is taken (recovery authority issue).
pub struct ListPendingInteractions {
    pub assign_authority: Option<String>,
}

/// Claim delivery of pending interactions for a connection, bumping the
/// delivery generation.
///
/// Reply: `Result<Vec<ClaimedElicitationDelivery>, AgentError>`
///
/// With `authority` the entry's owner authority must match; without it
/// `interaction_id` is required (live claim by the connection that is
/// receiving the request event).
pub struct ClaimInteractionDelivery {
    pub interaction_id: Option<String>,
    pub connection_id: String,
    pub authority: Option<String>,
}

/// Resolve a pending interaction with a user answer.
///
/// Reply: `Result<ElicitationResolution, AgentError>`
///
/// `delivery_generation: Some(_)` requires the exact claimed delivery;
/// `None` is the unclaimed path for connections without recovery authority.
/// Invalid answers return `AgentError::InvalidInteractionResponse` and leave
/// the interaction pending.
pub struct ResolveInteraction {
    pub interaction_id: String,
    pub connection_id: String,
    pub delivery_generation: Option<u64>,
    pub response: crate::elicitation::ElicitationResponse,
}

// ══════════════════════════════════════════════════════════════════════════
//  File Proxy (remote file index / file reads)
// ══════════════════════════════════════════════════════════════════════════

/// Get the file index for this session's workspace.
///
/// Reply: `Result<GetFileIndexResponse, FileProxyError>`
///
/// Used by the dashboard to serve `@` autocomplete when the session lives on
/// a remote node. The handler reads from `runtime.workspace_handle` on
/// whichever node owns the actor.
pub struct GetFileIndex;

/// Read a file or directory on this session's node.
///
/// Reply: `Result<ReadRemoteFileResponse, FileProxyError>`
///
/// Used by the `@` mention expansion pipeline to inline file content for
/// remote sessions. The handler resolves the path relative to the session's
/// `cwd` and enforces the workspace-root sandbox.
pub struct ReadRemoteFile {
    /// Path to read — absolute or relative to the session's cwd.
    pub path: String,
    /// Line offset for paged reads (0-based).
    pub offset: usize,
    /// Max lines to return.
    pub limit: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk_test_event(seq: i64) -> querymt_agent_core::events::AgentEvent {
        querymt_agent_core::events::AgentEvent {
            seq,
            session_seq: seq,
            timestamp: 1,
            session_id: "sess-1".into(),
            origin: querymt_agent_core::events::EventOrigin::Local,
            source_node: None,
            kind: querymt_agent_core::events::AgentEventKind::PromptReceived {
                slash_command: None,
                content: "hi".into(),
                message_id: None,
            },
        }
    }

    fn msgpack_roundtrip<T: Serialize + serde::de::DeserializeOwned>(value: &T) -> T {
        let bytes = rmp_serde::to_vec_named(value).expect("encode");
        rmp_serde::from_slice(&bytes).expect("decode")
    }

    #[test]
    fn event_stream_chunk_msgpack_roundtrip_keeps_epoch_and_events() {
        let chunk = EventStreamChunk {
            events: vec![chunk_test_event(3), chunk_test_event(4)],
            latest_source_seq: 9,
            history_epoch: 2,
            has_more: true,
        };
        let rt = msgpack_roundtrip(&chunk);
        assert_eq!(rt.events.len(), 2);
        assert_eq!(rt.events[1].seq, 4);
        assert_eq!(rt.latest_source_seq, 9);
        assert_eq!(rt.history_epoch, 2);
        assert!(rt.has_more);
    }
}
