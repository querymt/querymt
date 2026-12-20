use crate::acp::protocol::{ContentBlock, Error as AcpError, PromptRequest, PromptResponse};
use crate::agent::core::AgentMode;
use crate::agent::file_proxy::{FileProxyError, GetFileIndexResponse, ReadRemoteFileResponse};
use crate::agent::local_session::LocalSession;
use crate::agent::messages;
use crate::agent::session_control::{
    SessionControlState, SessionControlTransition, SessionModelSelection,
};
use crate::agent::undo::{RedoResult, UndoError, UndoResult};
use crate::error::AgentError;
use crate::session::store::LLMConfig;
use async_trait::async_trait;
use querymt::chat::ReasoningEffort;
use querymt_agent_core::events::{AgentEvent, SessionLimits};
use querymt_agent_core::model::AgentMessage;
use std::time::Duration;

/// What identifies the actor that serves a session on another node: the
/// owner's peer, the actor's id there and the owner's node id. Two endpoints
/// of one session reach the same actor when their keys are equal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteActorKey {
    /// The peer that hosts the actor.
    pub peer: Option<String>,
    /// The actor's sequence id on that peer.
    pub actor: u64,
    /// The owner's stable node id, when known.
    pub node: Option<String>,
}

/// A session as the kernel reaches it, wherever it runs (design D9). Object
/// safe; the registry stores `Arc<dyn SessionEndpoint>`.
///
/// [`LocalSession`] implements it in the kernel over the session's actor. The
/// mesh implements it for a session on another node (`RemoteSession`) over
/// the wire messages. Every operation here is one both sides support; the
/// ones only a local session has (`runtime`, `tool_inventory`, a scheduled
/// prompt, a turn under a peer's authority, a shutdown with an authority) are
/// on [`LocalSession`] and reached through [`local`](Self::local).
#[async_trait]
pub trait SessionEndpoint: std::fmt::Debug + Send + Sync + 'static {
    /// The session this endpoint serves.
    fn session_id(&self) -> &str;

    /// The local session, when the session lives in this process. `None` for
    /// a session served by another node.
    fn local(&self) -> Option<&LocalSession>;

    /// Whether the session is served by another node.
    fn is_remote(&self) -> bool {
        self.local().is_none()
    }

    /// Human-readable label for the node hosting the session.
    fn node_label(&self) -> &str;

    /// Stable id of the node hosting the session, when it is another one.
    fn remote_node_id(&self) -> Option<&str>;

    /// The actor serving the session on another node; `None` for a local
    /// session.
    fn remote_actor(&self) -> Option<RemoteActorKey> {
        None
    }

    /// Send a prompt and wait for its completion.
    async fn prompt_agent(&self, req: PromptRequest) -> Result<PromptResponse, AgentError>;

    /// [`prompt_agent`](Self::prompt_agent) with the error as an ACP error.
    async fn prompt(&self, req: PromptRequest) -> Result<PromptResponse, AcpError> {
        self.prompt_agent(req).await.map_err(AcpError::from)
    }

    /// Submit input (a queued prompt or a steer) to the session.
    async fn submit_input(
        &self,
        input: messages::SubmitInput,
    ) -> Result<messages::SubmitInputResult, AgentError>;

    /// Steer the run `expected_run_id` with `prompt`.
    async fn steer(
        &self,
        session_id: String,
        expected_run_id: String,
        prompt: Vec<ContentBlock>,
    ) -> Result<messages::SubmitInputResult, AgentError> {
        self.submit_input(messages::SubmitInput {
            session_id,
            client_input_id: None,
            expected_run_id: Some(expected_run_id),
            delivery: messages::InputDelivery::Steer,
            prompt,
        })
        .await
    }

    /// Queue `prompt` behind the running turn.
    async fn queue(
        &self,
        session_id: String,
        prompt: Vec<ContentBlock>,
    ) -> Result<messages::SubmitInputResult, AgentError> {
        self.submit_input(messages::SubmitInput {
            session_id,
            client_input_id: None,
            expected_run_id: None,
            delivery: messages::InputDelivery::Queue,
            prompt,
        })
        .await
    }

    /// Discard a queued input.
    async fn discard_queued_input(
        &self,
        input_id: String,
    ) -> Result<messages::DiscardQueuedInputResult, AgentError>;

    /// Cancel the running turn. A local cancellation is fire-and-forget; a
    /// remote owner acknowledges it so a refusal is not silently lost.
    async fn cancel(&self) -> Result<(), AgentError>;

    /// Snapshot the pending interactions (see
    /// [`messages::ListPendingInteractions`]).
    async fn list_pending_interactions(
        &self,
        assign_authority: Option<String>,
    ) -> Result<Vec<crate::elicitation::PendingElicitationSnapshot>, AgentError>;

    /// Claim delivery of pending interactions for a connection (see
    /// [`messages::ClaimInteractionDelivery`]).
    async fn claim_interaction_delivery(
        &self,
        interaction_id: Option<String>,
        connection_id: String,
        authority: Option<String>,
    ) -> Result<Vec<crate::elicitation::ClaimedElicitationDelivery>, AgentError>;

    /// Resolve a pending interaction (see [`messages::ResolveInteraction`]).
    async fn resolve_interaction(
        &self,
        interaction_id: String,
        connection_id: String,
        delivery_generation: Option<u64>,
        response: crate::elicitation::ElicitationResponse,
    ) -> Result<crate::elicitation::ElicitationResolution, AgentError>;

    /// Set the agent mode.
    async fn set_mode(&self, mode: AgentMode) -> Result<SessionControlTransition, AgentError>;

    /// The current agent mode.
    async fn get_mode(&self) -> Result<AgentMode, AgentError>;

    /// Set the reasoning effort; `None` clears the override.
    async fn set_reasoning_effort(
        &self,
        effort: Option<ReasoningEffort>,
    ) -> Result<SessionControlTransition, AgentError>;

    /// The current reasoning effort.
    async fn get_reasoning_effort(&self) -> Result<Option<ReasoningEffort>, AgentError>;

    /// The complete authoritative session control state.
    async fn get_session_control(&self) -> Result<SessionControlState, AgentError>;

    /// Apply a complete LLM configuration through the atomic control path.
    async fn set_llm_config(
        &self,
        config: querymt::LLMParams,
        provider_node_id: Option<String>,
    ) -> Result<(), AgentError>;

    /// Set the effective model and remember it for the current mode.
    async fn set_session_model(
        &self,
        selection: SessionModelSelection,
    ) -> Result<SessionControlTransition, AgentError>;

    /// Undo filesystem changes back to a message. For a session on another
    /// node the handler runs on the owner, where the filesystem lives.
    async fn undo(&self, message_id: String) -> Result<UndoResult, UndoError>;

    /// Restore to the pre-undo state (on the owner for a remote session).
    async fn redo(&self) -> Result<RedoResult, UndoError>;

    /// The session's history.
    async fn get_history(&self) -> Result<Vec<AgentMessage>, AcpError>;

    /// Structured user prompt records, optionally restricted to
    /// `message_ids`.
    async fn get_user_prompts(
        &self,
        message_ids: Option<Vec<String>>,
    ) -> Result<Vec<crate::session::load_snapshot::UserPromptRecord>, AgentError>;

    /// The image tool call `call_id` returned to the model, from the owner's
    /// stored history; `None` when there is none.
    async fn get_tool_image(
        &self,
        call_id: String,
    ) -> Result<Option<messages::ToolImage>, AgentError>;

    /// The whole durable event stream, ordered by sequence number.
    async fn get_event_stream(&self) -> Result<Vec<AgentEvent>, AcpError>;

    /// One size-bounded chunk of the durable event stream.
    async fn get_event_stream_chunk(
        &self,
        request: messages::GetEventStreamChunk,
    ) -> Result<messages::EventStreamChunk, AgentError>;

    /// The current LLM config.
    async fn get_llm_config(&self) -> Result<Option<LLMConfig>, AcpError>;

    /// The session limits.
    async fn get_session_limits(&self) -> Result<Option<SessionLimits>, AgentError>;

    /// The current runtime status, for stop orchestration.
    async fn get_runtime_status(&self) -> Result<messages::SessionRuntimeStatus, AgentError>;

    /// The runtime status with bounded mailbox and reply waits.
    async fn get_runtime_status_with_timeout(
        &self,
        mailbox_timeout: Duration,
        reply_timeout: Duration,
    ) -> Result<messages::SessionRuntimeStatus, AgentError>;

    /// Publish a marker in the session's own sequence and observe it.
    async fn session_delivery_barrier(
        &self,
    ) -> Result<messages::SessionDeliveryObservation, AgentError>;

    /// Inject a planning summary into the session's system prompt.
    async fn set_planning_context(&self, summary: String) -> Result<(), AcpError>;

    /// The workspace file index of the session's node.
    async fn get_file_index(&self) -> Result<GetFileIndexResponse, FileProxyError>;

    /// Read a file or directory on the session's node.
    async fn read_remote_file(
        &self,
        path: String,
        offset: usize,
        limit: usize,
    ) -> Result<ReadRemoteFileResponse, FileProxyError>;

    /// Check the current grant without transferring history, before a cached
    /// read is served. A local session always passes.
    async fn check_history_access(&self) -> Result<(), AgentError> {
        if self.is_remote() {
            // Past any real sequence: the owner answers with an empty chunk,
            // or refuses the history read.
            self.get_event_stream_chunk(messages::GetEventStreamChunk {
                after_source_seq: Some(i64::MAX),
                before_source_seq: None,
                tail: false,
                max_events: 1,
                max_bytes: messages::MAX_EVENT_STREAM_CHUNK_BYTES,
            })
            .await?;
        }
        Ok(())
    }

    /// Stop the session gracefully. A session on another node is not stopped
    /// from here.
    async fn shutdown(&self) -> Result<(), AgentError>;

    /// Stop the session for a permanent delete and wait until the tasks of its
    /// runs have ended (one still running after `run_wait` is aborted).
    async fn shutdown_for_delete(&self, run_wait: Duration) -> Result<(), AgentError>;

    /// [`shutdown`](Self::shutdown) with bounded waits.
    async fn shutdown_with_timeout(
        &self,
        mailbox_timeout: Duration,
        reply_timeout: Duration,
    ) -> Result<(), AgentError>;
}
