//! Message types for SessionActor.
//!
//! Each message is a separate struct. Messages no longer carry `session_id`
//! because the actor IS the session.
//!
//! ## Serialization
//!
//! Public messages that may be sent across the kameo mesh (when the `remote`
//! feature is enabled) derive `Serialize + Deserialize`. Internal-only messages
//! (`PromptFinished`, `Shutdown`) do NOT — they are local-only and
//! contain non-serializable types.

use crate::acp::protocol::{ExtNotification as AcpExtNotification, ExtRequest, PromptRequest};
use crate::agent::core::AgentMode;
use crate::agent::session_actor::TurnAuthority;
use crate::agent::session_control::{
    SessionControlState, SessionControlTransition, SessionModelSelection,
};
pub use crate::agent::turn_control::{InputDelivery, SubmitInput, SubmitInputResult};
use querymt::LLMParams;
use querymt::chat::ReasoningEffort;
pub use querymt_agent_core::runtime_status::{
    RuntimeAvailability, RuntimeObservation, SessionRuntimePhase, SessionRuntimeStatus,
};
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

/// Wire payload of a request to a session on another node.
///
/// The owner compares `session_id` with the session the addressed actor serves
/// and refuses a mismatch as "actor not running", so a stale reference that now
/// belongs to another session cannot act on it. The message id on the wire is
/// that of `M` (see the `RemoteMessage<ForSession<M>>` implementation).
#[cfg(feature = "remote")]
#[derive(Serialize, Deserialize)]
pub struct ForSession<M> {
    pub session_id: String,
    pub message: M,
}

// ══════════════════════════════════════════════════════════════════════════
//  Execution
// ══════════════════════════════════════════════════════════════════════════

/// Run a prompt on this session.
///
/// The handler uses `ctx.spawn()` to execute the state machine in a
/// detached task so the actor stays responsive for `Cancel`, `SetMode`, etc.
/// Turn authority is mailbox-only; mesh ingress supplies it after decoding.
#[derive(Serialize, Deserialize)]
pub struct Prompt {
    pub req: PromptRequest,
    #[serde(skip)]
    pub(crate) authority: TurnAuthority,
    /// A model pass the submitting node signed for a session bound to a third
    /// node's model. The session host honors it only for a remote caller.
    #[cfg(feature = "remote")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<querymt_remote::ModelPass>,
}

impl Prompt {
    pub fn new(req: PromptRequest) -> Self {
        Self {
            req,
            authority: TurnAuthority::Local,
            #[cfg(feature = "remote")]
            pass: None,
        }
    }
}

/// Submit explicitly steered or queued input.
#[derive(Serialize, Deserialize)]
pub struct SubmitSessionInput {
    pub input: SubmitInput,
    #[serde(skip)]
    pub(crate) authority: TurnAuthority,
    /// A model pass for the turn this input starts. See [`Prompt::pass`].
    #[cfg(feature = "remote")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<querymt_remote::ModelPass>,
}

impl SubmitSessionInput {
    pub fn new(input: SubmitInput) -> Self {
        Self {
            input,
            authority: TurnAuthority::Local,
            #[cfg(feature = "remote")]
            pass: None,
        }
    }
}

/// Remove an input that has not started from the session queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscardQueuedInput {
    pub input_id: String,
    #[serde(skip)]
    pub(crate) authority: TurnAuthority,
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

// MessagePack encodes a unit struct as an empty array, not the nil used for `()`.
#[derive(Serialize, Deserialize)]
struct UnitTurnPayload;

/// Signal cancellation of the running prompt.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cancel {
    unit: UnitTurnPayload,
    #[serde(skip)]
    pub(crate) authority: TurnAuthority,
}

#[allow(non_upper_case_globals)]
pub const Cancel: Cancel = Cancel {
    unit: UnitTurnPayload,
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
#[derive(Serialize, Deserialize)]
pub struct SetMode {
    pub mode: AgentMode,
}

/// Get the current agent mode for this session.
#[derive(Serialize, Deserialize)]
pub struct GetMode;

/// Get the complete authoritative control state for this session.
#[derive(Serialize, Deserialize)]
pub struct GetSessionControl;

/// Set the reasoning effort level for this session.
/// `None` clears the explicit override and restores model/provider defaults.
#[derive(Serialize, Deserialize)]
pub struct SetReasoningEffort {
    pub effort: Option<ReasoningEffort>,
}

/// Get the current reasoning effort for this session.
#[derive(Serialize, Deserialize)]
pub struct GetReasoningEffort;

/// Switch provider and model for this session (simple form).
#[derive(Serialize, Deserialize)]
pub struct SetProvider {
    pub provider: String,
    pub model: String,
}

/// Switch provider configuration for this session (advanced form).
#[derive(Serialize, Deserialize)]
pub struct SetLlmConfig {
    pub config: LLMParams,
    #[serde(default)]
    pub provider_node_id: Option<String>,
}

/// Set the effective model and remember it for the current session mode.
#[derive(Serialize, Deserialize)]
pub struct SetSessionModel {
    pub selection: SessionModelSelection,
}

/// Serializable reply aliases keep remote actor signatures explicit.
pub type SetModeReply = Result<SessionControlTransition, crate::error::AgentError>;
pub type SetReasoningEffortReply = Result<SessionControlTransition, crate::error::AgentError>;
pub type SetSessionModelReply = Result<SessionControlTransition, crate::error::AgentError>;
pub type GetSessionControlReply = Result<SessionControlState, crate::error::AgentError>;

/// Set the tool policy for this session.
#[derive(Serialize, Deserialize)]
pub struct SetToolPolicy {
    pub policy: crate::agent::core::ToolPolicy,
}

/// Set the allowed tools whitelist.
#[derive(Serialize, Deserialize)]
pub struct SetAllowedTools {
    pub tools: Vec<crate::config::ToolSpec>,
}

/// Clear the allowed tools whitelist.
#[derive(Serialize, Deserialize)]
pub struct ClearAllowedTools;

/// Set the denied tools blacklist.
#[derive(Serialize, Deserialize)]
pub struct SetDeniedTools {
    pub tools: Vec<crate::config::ToolSpec>,
}

/// Clear the denied tools blacklist.
#[derive(Serialize, Deserialize)]
pub struct ClearDeniedTools;

// ══════════════════════════════════════════════════════════════════════════
//  State Queries
// ══════════════════════════════════════════════════════════════════════════

/// Get session limits from configured middleware.
#[derive(Serialize, Deserialize)]
pub struct GetSessionLimits;

/// Query the current runtime status for stop/resume orchestration.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub struct GetRuntimeStatus {
    unit: UnitTurnPayload,
    #[serde(skip)]
    pub(crate) authority: TurnAuthority,
}

#[allow(non_upper_case_globals)]
pub const GetRuntimeStatus: GetRuntimeStatus = GetRuntimeStatus {
    unit: UnitTurnPayload,
    authority: TurnAuthority::Local,
};

/// Publish an ordered runtime observation and return its delivery watermark.
#[derive(Serialize, Deserialize)]
pub struct SessionDeliveryBarrier;

#[derive(Serialize, Deserialize)]
pub struct SessionDeliveryObservation {
    pub runtime: SessionRuntimeStatus,
    /// Zero when there is no live actor and no marker was emitted.
    pub tip: i64,
}

/// Get current LLM config for this session.
#[derive(Serialize, Deserialize)]
pub struct GetLlmConfig;

/// Local-only query: the slash-command registry this session actually
/// expands prompts with (set at materialization for managed-checkout
/// sessions). Lets the advertised catalog and invocation share one
/// authority. Not serializable: it never crosses the mesh.
pub struct GetSessionSlashRegistry;

/// Local-only: read the slash command files again (a global command file
/// changed). Not serializable: it never crosses the mesh.
pub struct ReloadSlashCommands;

// ══════════════════════════════════════════════════════════════════════════
//  Undo / Redo
// ══════════════════════════════════════════════════════════════════════════

/// Undo filesystem changes back to a specific message.
#[derive(Serialize, Deserialize)]
pub struct Undo {
    pub message_id: String,
}

/// Redo: restore to pre-undo state.
#[derive(Serialize, Deserialize)]
pub struct Redo;

// ══════════════════════════════════════════════════════════════════════════
//  Extensions
// ══════════════════════════════════════════════════════════════════════════

/// Handle extension method calls.
#[derive(Serialize, Deserialize)]
pub struct ExtMethod {
    pub req: ExtRequest,
}

/// Handle extension notifications.
#[derive(Serialize, Deserialize)]
pub struct ExtNotification {
    pub notif: AcpExtNotification,
}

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
#[derive(Serialize, Deserialize)]
pub struct GetHistory;

/// Structured user prompt records (prompt / steering content blocks) of this
/// session, projected from the owner's message history.
///
/// Reply: `Result<Vec<UserPromptRecord>, Error>`
///
/// `message_ids: Some(ids)` restricts the reply to those prompt messages, so
/// a peer transfers only prompts it does not hold yet.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GetUserPrompts {
    #[serde(default)]
    pub message_ids: Option<Vec<String>>,
}

/// Retrieve the full durable event stream for this session.
///
/// Reply: `Result<Vec<AgentEvent>, Error>`
///
/// Returns all persisted `AgentEvent` entries from the event journal,
/// ordered by sequence number. Used by remote peers to replay the session's
/// event history on first attach.
#[derive(Serialize, Deserialize)]
pub struct GetEventStream;

/// Hard cap on a single `GetEventStreamSince` page (plan §16). Bounds one
/// reply so an oversized or hostile `limit` can neither wrap the journal's
/// signed `LIMIT ?` cast nor materialize the whole stream at once; backfill
/// pages at exactly this size.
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
#[derive(Serialize, Deserialize)]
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
pub(crate) const MAX_EVENT_STREAM_CHUNK_EVENTS: usize = 5_000;

/// Upper bound on the msgpack-encoded size of the events in one
/// [`EventStreamChunk`]. A chunk always carries at least one event, so a single
/// oversized event can exceed this and still make progress.
pub(crate) const MAX_EVENT_STREAM_CHUNK_BYTES: usize = 4 * 1024 * 1024;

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
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetEventStreamChunk {
    #[serde(default)]
    pub after_source_seq: Option<i64>,
    #[serde(default)]
    pub before_source_seq: Option<i64>,
    #[serde(default)]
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

/// Subscribe a remote `EventRelayActor` to this session's events.
///
/// Reply: `Result<(), Error>`
///
/// When handled, the session registers an `EventForwarder` on its local
/// `EventFanout` that forwards events to the specified relay actor.
#[derive(Serialize, Deserialize)]
pub struct SubscribeEvents {
    pub relay_actor_id: u64,
    /// Direct relay capability used by peers that support capability handoff.
    #[cfg(feature = "remote")]
    #[serde(default)]
    pub relay_ref:
        Option<kameo::actor::RemoteActorRef<crate::agent::remote::event_relay::EventRelayActor>>,
    /// Peer-scoped DHT name retained as a mixed-version fallback.
    ///
    /// `Some` serializes identically to the legacy required string field, so
    /// older hosts can ignore `relay_ref` and continue resolving this name.
    #[serde(default)]
    pub relay_dht_name: Option<String>,
    /// Reserved for cursor-based event backfill (Phase 10).
    #[serde(default)]
    pub after_source_seq: Option<i64>,
}

/// Unsubscribe a previously registered event relay.
///
/// Reply: `Result<(), Error>`
#[derive(Serialize, Deserialize)]
pub struct UnsubscribeEvents {
    pub relay_actor_id: u64,
    /// Peer-scoped DHT name, matching the one sent in `SubscribeEvents`.
    pub relay_dht_name: String,
}

/// Ask the owner whether the sender's event relay is still subscribed.
///
/// Sent by an attaching agent before it uses an attachment whose connection to
/// the owner was lost. The owner builds the relay key from the authenticated
/// sender, as for `UnsubscribeEvents`.
///
/// Reply: `Result<AttachmentStatus, Error>`
#[derive(Serialize, Deserialize)]
pub struct VerifyAttachment {
    pub relay_actor_id: u64,
    /// Peer-scoped DHT name, matching the one sent in `SubscribeEvents`.
    pub relay_dht_name: String,
}

/// Answer to [`VerifyAttachment`].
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
#[derive(Serialize, Deserialize)]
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
#[derive(Serialize, Deserialize)]
pub struct ListPendingInteractions {
    #[serde(default)]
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
#[derive(Serialize, Deserialize)]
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
#[derive(Serialize, Deserialize)]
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
#[derive(Serialize, Deserialize)]
pub struct GetFileIndex;

/// Read a file or directory on this session's node.
///
/// Reply: `Result<ReadRemoteFileResponse, FileProxyError>`
///
/// Used by the `@` mention expansion pipeline to inline file content for
/// remote sessions. The handler resolves the path relative to the session's
/// `cwd` and enforces the workspace-root sandbox.
#[derive(Serialize, Deserialize)]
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

    // ── Serialization round-trips ────────────────────────────────────────────

    #[test]
    fn prompt_message_serializes() {
        // PromptRequest uses #[serde(rename_all = "camelCase")], so session_id → sessionId
        // and the content field is called "prompt" in the protocol schema.
        let json = r#"{"req":{"sessionId":"sess-1","prompt":[]}}"#;
        let rt: Prompt = serde_json::from_str(json).unwrap();
        assert_eq!(rt.req.session_id.to_string(), "sess-1");
        let back = serde_json::to_string(&rt).unwrap();
        assert!(back.contains("sess-1"));
    }

    #[test]
    fn unit_turn_messages_keep_legacy_wire_payloads() {
        let legacy = [0x90]; // MessagePack empty array
        assert_eq!(rmp_serde::to_vec_named(&Cancel).unwrap(), legacy);
        assert_eq!(rmp_serde::to_vec_named(&GetRuntimeStatus).unwrap(), legacy);
        let cancel: Cancel = rmp_serde::from_slice(&legacy).unwrap();
        let status: GetRuntimeStatus = rmp_serde::from_slice(&legacy).unwrap();
        assert!(matches!(cancel.authority, TurnAuthority::Local));
        assert!(matches!(status.authority, TurnAuthority::Local));
    }

    #[test]
    fn set_mode_message_serializes() {
        let msg = SetMode {
            mode: AgentMode::Plan,
        };
        let json = serde_json::to_string(&msg).unwrap();
        let rt: SetMode = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.mode, AgentMode::Plan);
    }

    #[test]
    fn get_mode_message_serializes() {
        let msg = GetMode;
        let json = serde_json::to_string(&msg).unwrap();
        let _rt: GetMode = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn set_reasoning_effort_message_serializes() {
        let msg = SetReasoningEffort {
            effort: Some(ReasoningEffort::High),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let rt: SetReasoningEffort = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.effort, Some(ReasoningEffort::High));
    }

    #[test]
    fn set_reasoning_effort_none_serializes() {
        let msg = SetReasoningEffort { effort: None };
        let json = serde_json::to_string(&msg).unwrap();
        let rt: SetReasoningEffort = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.effort, None);
    }

    #[test]
    fn get_reasoning_effort_message_serializes() {
        let msg = GetReasoningEffort;
        let json = serde_json::to_string(&msg).unwrap();
        let _rt: GetReasoningEffort = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn set_provider_message_serializes() {
        let msg = SetProvider {
            provider: "openai".to_string(),
            model: "gpt-4".to_string(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let rt: SetProvider = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.provider, "openai");
        assert_eq!(rt.model, "gpt-4");
    }

    #[test]
    #[cfg(feature = "remote")]
    fn set_session_model_serializes() {
        let peer_id = libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id()
            .to_string();
        let msg = SetSessionModel {
            selection: SessionModelSelection {
                model_id: "anthropic/claude-3".to_string(),
                provider_node_id: Some(peer_id.clone()),
            },
        };
        let json = serde_json::to_string(&msg).unwrap();
        let rt: SetSessionModel = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.selection.model_id, "anthropic/claude-3");
        assert_eq!(
            rt.selection.provider_node_id.as_deref(),
            Some(peer_id.as_str())
        );
    }

    #[cfg(feature = "remote")]
    #[test]
    fn a_pass_is_optional_on_prompt_and_input_and_omitted_when_absent() {
        let pass = querymt_remote::ModelPass {
            version: 1,
            issuer: "issuer".into(),
            audience: "host".into(),
            model_node: "node".into(),
            provider: "p".into(),
            model: "m".into(),
            session_id: "s".into(),
            issued_at: 1,
            expires_at: 2,
            signature: "00".into(),
        };
        let prompt = Prompt::new(PromptRequest::new("s".to_string(), vec![]));
        let json = serde_json::to_value(&prompt).unwrap();
        assert!(json.get("pass").is_none(), "an absent pass is not sent");
        // Older senders omit the field.
        let decoded: Prompt = serde_json::from_value(json).unwrap();
        assert!(decoded.pass.is_none());

        let mut with_pass = prompt;
        with_pass.pass = Some(pass.clone());
        let json = serde_json::to_value(&with_pass).unwrap();
        let decoded: Prompt = serde_json::from_value(json).unwrap();
        assert_eq!(decoded.pass, Some(pass.clone()));
        // The turn authority never travels with the message.
        assert!(matches!(decoded.authority, TurnAuthority::Local));

        let input = SubmitInput {
            session_id: "s".into(),
            client_input_id: None,
            expected_run_id: None,
            delivery: InputDelivery::Queue,
            prompt: vec![],
        };
        let mut submit = SubmitSessionInput::new(input);
        assert!(serde_json::to_value(&submit).unwrap().get("pass").is_none());
        submit.pass = Some(pass.clone());
        let decoded: SubmitSessionInput =
            serde_json::from_value(serde_json::to_value(&submit).unwrap()).unwrap();
        assert_eq!(decoded.pass, Some(pass));
    }

    #[test]
    fn set_tool_policy_serializes() {
        let msg = SetToolPolicy {
            policy: crate::agent::core::ToolPolicy::BuiltInOnly,
        };
        let json = serde_json::to_string(&msg).unwrap();
        let rt: SetToolPolicy = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.policy, crate::agent::core::ToolPolicy::BuiltInOnly);
    }

    #[test]
    fn set_allowed_tools_serializes() {
        let msg = SetAllowedTools {
            tools: vec!["shell".parse().unwrap(), "alpha.*".parse().unwrap()],
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(json, r#"{"tools":["shell","alpha.*"]}"#);
        let rt: SetAllowedTools = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.tools, msg.tools);
    }

    #[test]
    fn malformed_selector_fails_to_decode() {
        assert!(serde_json::from_str::<SetAllowedTools>(r#"{"tools":["a."]}"#).is_err());
        assert!(serde_json::from_str::<SetDeniedTools>(r#"{"tools":["a.*.b"]}"#).is_err());
    }

    #[test]
    fn clear_allowed_tools_serializes() {
        let msg = ClearAllowedTools;
        let json = serde_json::to_string(&msg).unwrap();
        let _rt: ClearAllowedTools = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn set_denied_tools_serializes() {
        let msg = SetDeniedTools {
            tools: vec!["dangerous_tool".parse().unwrap()],
        };
        let json = serde_json::to_string(&msg).unwrap();
        let rt: SetDeniedTools = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.tools, msg.tools);
    }

    #[test]
    fn clear_denied_tools_serializes() {
        let msg = ClearDeniedTools;
        let json = serde_json::to_string(&msg).unwrap();
        let _rt: ClearDeniedTools = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn get_session_limits_serializes() {
        let msg = GetSessionLimits;
        let json = serde_json::to_string(&msg).unwrap();
        let _rt: GetSessionLimits = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn get_llm_config_serializes() {
        let msg = GetLlmConfig;
        let json = serde_json::to_string(&msg).unwrap();
        let _rt: GetLlmConfig = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn undo_message_serializes() {
        let msg = Undo {
            message_id: "msg-xyz".to_string(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let rt: Undo = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.message_id, "msg-xyz");
    }

    #[test]
    fn redo_message_serializes() {
        let msg = Redo;
        let json = serde_json::to_string(&msg).unwrap();
        let _rt: Redo = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn get_history_message_serializes() {
        let msg = GetHistory;
        let json = serde_json::to_string(&msg).unwrap();
        let _rt: GetHistory = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn subscribe_events_message_serializes() {
        let msg = SubscribeEvents {
            relay_actor_id: 42,
            #[cfg(feature = "remote")]
            relay_ref: None,
            relay_dht_name: Some("event_relay::sess-1::peer-A".to_string()),
            after_source_seq: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        let rt: SubscribeEvents = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.relay_actor_id, 42);
        assert_eq!(
            rt.relay_dht_name.as_deref(),
            Some("event_relay::sess-1::peer-A")
        );
        assert_eq!(rt.after_source_seq, None);
    }

    #[test]
    fn subscribe_events_deserializes_legacy_payload() {
        let rt: SubscribeEvents =
            serde_json::from_str(r#"{"relay_actor_id":42,"relay_dht_name":"event_relay::legacy"}"#)
                .unwrap();
        assert_eq!(rt.relay_actor_id, 42);
        #[cfg(feature = "remote")]
        assert!(rt.relay_ref.is_none());
        assert_eq!(rt.relay_dht_name.as_deref(), Some("event_relay::legacy"));
        assert_eq!(rt.after_source_seq, None);
    }

    #[test]
    fn unsubscribe_events_message_serializes() {
        let msg = UnsubscribeEvents {
            relay_actor_id: 99,
            relay_dht_name: "event_relay::sess-2::peer-B".to_string(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let rt: UnsubscribeEvents = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.relay_actor_id, 99);
        assert_eq!(rt.relay_dht_name, "event_relay::sess-2::peer-B");
    }

    #[test]
    fn set_planning_context_message_serializes() {
        let msg = SetPlanningContext {
            summary: "The plan is to do X then Y".to_string(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let rt: SetPlanningContext = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.summary, "The plan is to do X then Y");
    }

    #[test]
    fn get_file_index_message_serializes() {
        let msg = GetFileIndex;
        let json = serde_json::to_string(&msg).unwrap();
        let _rt: GetFileIndex = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn read_remote_file_message_serializes() {
        let msg = ReadRemoteFile {
            path: "/tmp/test.txt".to_string(),
            offset: 10,
            limit: 100,
        };
        let json = serde_json::to_string(&msg).unwrap();
        let rt: ReadRemoteFile = serde_json::from_str(&json).unwrap();
        assert_eq!(rt.path, "/tmp/test.txt");
        assert_eq!(rt.offset, 10);
        assert_eq!(rt.limit, 100);
    }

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
    fn get_event_stream_chunk_msgpack_roundtrip() {
        let msg = GetEventStreamChunk {
            after_source_seq: Some(7),
            before_source_seq: None,
            tail: true,
            max_events: 5_000,
            max_bytes: 4 * 1024 * 1024,
        };
        let rt = msgpack_roundtrip(&msg);
        assert_eq!(rt.after_source_seq, Some(7));
        assert_eq!(rt.before_source_seq, None);
        assert!(rt.tail);
        assert_eq!(rt.max_events, 5_000);
        assert_eq!(rt.max_bytes, 4 * 1024 * 1024);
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

    #[test]
    fn get_event_stream_chunk_defaults_optional_fields() {
        #[derive(Serialize)]
        struct Minimal {
            max_events: usize,
            max_bytes: usize,
        }
        let bytes = rmp_serde::to_vec_named(&Minimal {
            max_events: 10,
            max_bytes: 100,
        })
        .unwrap();
        let rt: GetEventStreamChunk = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(rt.after_source_seq, None);
        assert_eq!(rt.before_source_seq, None);
        assert!(!rt.tail);
    }

    #[test]
    fn set_llm_config_message_serializes() {
        let config = querymt::LLMParams::new().provider("openai").model("gpt-4");
        let msg = SetLlmConfig {
            config,
            provider_node_id: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        let _rt: SetLlmConfig = serde_json::from_str(&json).unwrap();
    }
}
