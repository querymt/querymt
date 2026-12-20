//! `LocalSession` as a [`SessionEndpoint`] (design D9), and the operations only
//! a local session has.

use crate::acp::protocol::{Error as AcpError, PromptRequest, PromptResponse};
use crate::agent::core::{AgentMode, SessionRuntime};
use crate::agent::file_proxy::{FileProxyError, GetFileIndexResponse, ReadRemoteFileResponse};
use crate::agent::local_session::{CallTimeouts, LocalCallError, LocalSession};
use crate::agent::messages;
use crate::agent::session_actor::TurnAuthority;
use crate::agent::session_control::{
    SessionControlState, SessionControlTransition, SessionModelSelection,
};
use crate::agent::undo::{RedoResult, UndoError, UndoResult};
use crate::error::AgentError;
use crate::extension::SessionEndpoint;
use crate::session::store::LLMConfig;
use async_trait::async_trait;
use querymt::chat::ReasoningEffort;
use querymt_agent_core::events::{AgentEvent, SessionLimits};
use querymt_agent_core::model::AgentMessage;
use std::time::Duration;

/// An in-process send failure that carries the handler's own error.
pub(crate) fn map_local_agent_send_error<M>(
    error: kameo::error::SendError<M, AgentError>,
) -> AgentError {
    match error {
        kameo::error::SendError::HandlerError(err) => err,
        other => AgentError::RemoteActor(other.to_string()),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn map_local_prompt_send_error(
    error: kameo::error::SendError<messages::Prompt, AgentError>,
) -> AcpError {
    AcpError::from(map_local_agent_send_error(error))
}

fn actor_error(error: impl std::fmt::Display) -> AgentError {
    AgentError::RemoteActor(error.to_string())
}

/// The handler's own error of a plain read, or the actor's failure as text.
fn read_error(error: LocalCallError<AgentError>) -> AgentError {
    match error {
        LocalCallError::Handler(error) => error,
        other => actor_error(other),
    }
}

/// Prompt `session` under `authority`. A turn under a peer's authority runs
/// on a local session only; any other endpoint refuses it.
pub async fn prompt_with_authority(
    session: &dyn SessionEndpoint,
    req: PromptRequest,
    authority: &TurnAuthority,
) -> Result<PromptResponse, AcpError> {
    if let TurnAuthority::External(_) = authority {
        let Some(local) = session.local() else {
            return Err(AcpError::from(AgentError::MeshAccessDenied));
        };
        let mut message = messages::Prompt::new(req);
        message.authority = authority.clone();
        return local
            .actor()
            .ask(message)
            .await
            .map_err(map_local_agent_send_error)
            .map_err(AcpError::from);
    }
    session.prompt(req).await
}

// The operations only a local session has.
impl LocalSession {
    test_support_pub! {
    /// The runtime of the session's actor.
    async fn runtime(
        &self,
    ) -> Result<std::sync::Arc<crate::agent::core::SessionRuntime>, AgentError> {
        self.actor()
            .ask(messages::GetRuntime)
            .await
            .map(|reply| reply.0)
            .map_err(actor_error)
    }
    }

    /// The tool inventory of the session's actor.
    pub(crate) async fn tool_inventory(
        &self,
    ) -> Result<crate::control::tool_inventory::ToolInventoryResponse, AgentError> {
        self.actor()
            .ask(messages::GetToolInventory)
            .await
            .map(|reply| reply.0)
            .map_err(actor_error)
    }

    /// Send a scheduled prompt to the session. Scheduled execution is always
    /// local to the scheduler's node.
    pub async fn tell_scheduled_prompt(
        &self,
        msg: messages::ScheduledPrompt,
    ) -> Result<(), AgentError> {
        self.actor().tell(msg).await.map_err(actor_error)
    }

    // The plain reads (deviations.md DEV-170): they read the session's kernel
    // context and the stores, not the actor's own state, so they do not use
    // the mailbox and are not ordered by it. A session whose actor stopped
    // answers `NotRunning`.

    fn running<E>(&self) -> Result<(), LocalCallError<E>> {
        self.is_alive()
            .then_some(())
            .ok_or(LocalCallError::NotRunning)
    }

    /// The full message history of the session.
    ///
    /// # Errors
    ///
    /// `NotRunning` when the actor stopped, `Handler` when the store failed.
    pub async fn history(&self) -> Result<Vec<AgentMessage>, LocalCallError<AgentError>> {
        self.running()?;
        let store = self.context().provider.history_store();
        store
            .get_history(self.session_id())
            .await
            .map_err(|e| LocalCallError::Handler(AgentError::Internal(e.to_string())))
    }

    /// The structured user prompt records of the session.
    ///
    /// # Errors
    ///
    /// As [`Self::history`].
    pub async fn user_prompts(
        &self,
        message_ids: Option<&[String]>,
    ) -> Result<Vec<crate::session::load_snapshot::UserPromptRecord>, LocalCallError<AgentError>>
    {
        self.running()?;
        let store = self.context().provider.history_store();
        store
            .get_user_prompts(self.session_id(), message_ids)
            .await
            .map_err(|e| LocalCallError::Handler(AgentError::Internal(e.to_string())))
    }

    /// The image tool call `call_id` returned to the model.
    ///
    /// # Errors
    ///
    /// As [`Self::history`].
    pub async fn tool_image(
        &self,
        call_id: &str,
    ) -> Result<Option<messages::ToolImage>, LocalCallError<AgentError>> {
        self.running()?;
        let store = self.context().provider.history_store();
        let parts = store
            .get_tool_result(self.session_id(), call_id)
            .await
            .map_err(|e| LocalCallError::Handler(AgentError::Internal(e.to_string())))?;
        Ok(parts.and_then(|parts| messages::ToolImage::from_parts(&parts)))
    }

    /// One size-bounded chunk of the session's durable event stream.
    ///
    /// # Errors
    ///
    /// As [`Self::history`].
    pub async fn event_stream_chunk(
        &self,
        request: &messages::GetEventStreamChunk,
    ) -> Result<messages::EventStreamChunk, LocalCallError<AgentError>> {
        self.running()?;
        crate::agent::event_chunk::build_event_stream_chunk(
            &**self.context().event_sink.journal(),
            self.session_id(),
            request,
        )
        .await
        .map_err(LocalCallError::Handler)
    }

    /// The limits of the session's model, when it has any.
    ///
    /// # Errors
    ///
    /// `NotRunning` when the actor stopped.
    pub fn session_limits(&self) -> Result<Option<SessionLimits>, LocalCallError<AgentError>> {
        self.running()?;
        Ok(self.context().get_session_limits())
    }

    /// The session's file index. The session's runtime is asked of the actor
    /// with `timeouts`.
    ///
    /// # Errors
    ///
    /// The call failures of [`Self::call`]; `Handler` with the file error.
    pub async fn file_index(
        &self,
        timeouts: CallTimeouts,
    ) -> Result<GetFileIndexResponse, LocalCallError<FileProxyError>> {
        let reply = self
            .call(messages::GetRuntime, timeouts)
            .await
            .map_err(|error| error.map_handler(|never| match never {}))?;
        file_index_of(&reply.0).map_err(LocalCallError::Handler)
    }

    async fn event_stream(&self) -> Result<Vec<AgentEvent>, LocalCallError<AgentError>> {
        self.running()?;
        let journal = self.context().event_sink.journal();
        journal
            .load_session_stream(self.session_id(), None, None)
            .await
            .map(|events| events.into_iter().map(AgentEvent::from).collect())
            .map_err(|e| LocalCallError::Handler(AgentError::Internal(e.to_string())))
    }

    /// One bounded page of the durable event stream after a source-side
    /// cursor. No production caller: the mesh refuses its wire id as removed.
    #[cfg(test)]
    pub(crate) async fn event_stream_since(
        &self,
        request: messages::GetEventStreamSince,
    ) -> Result<messages::EventStreamPage, LocalCallError<AgentError>> {
        self.running()?;
        let internal = |e: &dyn std::fmt::Display| {
            LocalCallError::Handler(AgentError::Internal(e.to_string()))
        };
        let journal = self.context().event_sink.journal();
        // The page is capped and a negative cursor floored at zero: a hostile
        // `usize` must neither wrap in the journal's signed `LIMIT ?` cast nor
        // materialize the whole stream in one reply.
        let limit = request.limit.min(messages::MAX_EVENT_STREAM_PAGE_SIZE);
        let after = request.after_source_seq.map(|seq| seq.max(0));
        // Raw `stream_seq` order: the receiver's cursor must strictly increase.
        let events = journal
            .load_session_page(self.session_id(), after, Some(limit))
            .await
            .map_err(|e| internal(&e))?;
        let latest_source_seq = journal
            .max_stream_seq(self.session_id())
            .await
            .map_err(|e| internal(&e))?;
        Ok(messages::EventStreamPage {
            events: events.into_iter().map(AgentEvent::from).collect(),
            latest_source_seq,
        })
    }

    /// The runtime the file reads are anchored to. A stopped actor answers
    /// with the send failure's text, as the message did.
    async fn file_runtime(&self) -> Result<std::sync::Arc<SessionRuntime>, FileProxyError> {
        self.actor()
            .ask(messages::GetRuntime)
            .await
            .map(|reply| reply.0)
            .map_err(|e| FileProxyError::ActorSend(e.to_string()))
    }
}

/// The index of the workspace the runtime indexed.
fn file_index_of(runtime: &SessionRuntime) -> Result<GetFileIndexResponse, FileProxyError> {
    let handle = runtime
        .workspace_handle
        .get()
        .ok_or(FileProxyError::IndexNotReady)?;
    let index = handle.file_index().ok_or(FileProxyError::IndexNotReady)?;
    Ok(GetFileIndexResponse {
        files: index.files.clone(),
        generated_at: index.generated_at,
        workspace_root: index.root.display().to_string(),
    })
}

/// A file of the runtime's working directory, read for a peer that shares
/// the session.
async fn read_file_of(
    runtime: &crate::agent::core::SessionRuntime,
    path: &str,
    offset: usize,
    limit: usize,
) -> Result<ReadRemoteFileResponse, FileProxyError> {
    use crate::tools::builtins::read_shared::render_read_output;

    let cwd = runtime
        .cwd
        .as_ref()
        .ok_or(FileProxyError::NoWorkingDirectory)?;
    let path = std::path::Path::new(path);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let resolved = joined
        .canonicalize()
        .map_err(|e| FileProxyError::PathResolution(e.to_string()))?;
    let root = querymt_agent_index::resolve_workspace_root(cwd);
    if !resolved.starts_with(&root) {
        return Err(FileProxyError::PathOutsideWorkspace(
            resolved.display().to_string(),
        ));
    }
    let blocks = render_read_output(&resolved, offset, limit)
        .await
        .map_err(FileProxyError::ReadError)?;
    Ok(ReadRemoteFileResponse::from_blocks(blocks))
}

#[async_trait]
impl SessionEndpoint for LocalSession {
    fn session_id(&self) -> &str {
        LocalSession::session_id(self)
    }

    fn local(&self) -> Option<&LocalSession> {
        Some(self)
    }

    fn node_label(&self) -> &str {
        "local"
    }

    fn remote_node_id(&self) -> Option<&str> {
        None
    }

    #[tracing::instrument(
        name = "remote.session_ref.prompt",
        skip(self, req),
        fields(is_remote = false, peer_label = "local", timed_out = tracing::field::Empty)
    )]
    async fn prompt_agent(&self, req: PromptRequest) -> Result<PromptResponse, AgentError> {
        self.actor()
            .ask(messages::Prompt::new(req))
            .await
            .map_err(map_local_agent_send_error)
    }

    async fn submit_input(
        &self,
        input: messages::SubmitInput,
    ) -> Result<messages::SubmitInputResult, AgentError> {
        self.actor()
            .ask(messages::SubmitSessionInput::new(input))
            .await
            .map_err(map_local_agent_send_error)
    }

    async fn discard_queued_input(
        &self,
        input_id: String,
    ) -> Result<messages::DiscardQueuedInputResult, AgentError> {
        self.actor()
            .ask(messages::DiscardQueuedInput::new(input_id))
            .await
            .map_err(map_local_agent_send_error)
    }

    async fn cancel(&self) -> Result<(), AgentError> {
        self.actor()
            .tell(messages::Cancel)
            .await
            .map_err(actor_error)
    }

    async fn list_pending_interactions(
        &self,
        assign_authority: Option<String>,
    ) -> Result<Vec<crate::elicitation::PendingElicitationSnapshot>, AgentError> {
        self.actor()
            .ask(messages::ListPendingInteractions { assign_authority })
            .await
            .map_err(map_local_agent_send_error)
    }

    async fn claim_interaction_delivery(
        &self,
        interaction_id: Option<String>,
        connection_id: String,
        authority: Option<String>,
    ) -> Result<Vec<crate::elicitation::ClaimedElicitationDelivery>, AgentError> {
        self.actor()
            .ask(messages::ClaimInteractionDelivery {
                interaction_id,
                connection_id,
                authority,
            })
            .await
            .map_err(map_local_agent_send_error)
    }

    async fn resolve_interaction(
        &self,
        interaction_id: String,
        connection_id: String,
        delivery_generation: Option<u64>,
        response: crate::elicitation::ElicitationResponse,
    ) -> Result<crate::elicitation::ElicitationResolution, AgentError> {
        self.actor()
            .ask(messages::ResolveInteraction {
                interaction_id,
                connection_id,
                delivery_generation,
                response,
            })
            .await
            .map_err(map_local_agent_send_error)
    }

    async fn set_mode(&self, mode: AgentMode) -> Result<SessionControlTransition, AgentError> {
        self.actor()
            .ask(messages::SetMode { mode })
            .await
            .map_err(map_local_agent_send_error)
    }

    async fn get_mode(&self) -> Result<AgentMode, AgentError> {
        self.actor()
            .ask(messages::GetMode)
            .await
            .map_err(actor_error)
    }

    async fn set_reasoning_effort(
        &self,
        effort: Option<ReasoningEffort>,
    ) -> Result<SessionControlTransition, AgentError> {
        self.actor()
            .ask(messages::SetReasoningEffort { effort })
            .await
            .map_err(map_local_agent_send_error)
    }

    async fn get_reasoning_effort(&self) -> Result<Option<ReasoningEffort>, AgentError> {
        self.actor()
            .ask(messages::GetReasoningEffort)
            .await
            .map_err(actor_error)
    }

    async fn get_session_control(&self) -> Result<SessionControlState, AgentError> {
        self.actor()
            .ask(messages::GetSessionControl)
            .await
            .map_err(map_local_agent_send_error)
    }

    async fn set_llm_config(
        &self,
        config: querymt::LLMParams,
        provider_node_id: Option<String>,
    ) -> Result<(), AgentError> {
        self.actor()
            .ask(messages::SetLlmConfig {
                config,
                provider_node_id,
            })
            .await
            .map_err(map_local_agent_send_error)
    }

    async fn set_session_model(
        &self,
        selection: SessionModelSelection,
    ) -> Result<SessionControlTransition, AgentError> {
        self.actor()
            .ask(messages::SetSessionModel { selection })
            .await
            .map_err(map_local_agent_send_error)
    }

    async fn undo(&self, message_id: String) -> Result<UndoResult, UndoError> {
        self.actor()
            .ask(messages::Undo { message_id })
            .await
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(error) => error,
                error => UndoError::ActorSend(error.to_string()),
            })
    }

    async fn redo(&self) -> Result<RedoResult, UndoError> {
        self.actor().ask(messages::Redo).await.map_err(|e| match e {
            kameo::error::SendError::HandlerError(error) => error,
            error => UndoError::ActorSend(error.to_string()),
        })
    }

    #[tracing::instrument(
        name = "remote.session_ref.get_history",
        skip(self),
        fields(is_remote = false, peer_label = "local")
    )]
    async fn get_history(&self) -> Result<Vec<AgentMessage>, AcpError> {
        self.history()
            .await
            .map_err(|e| AcpError::from(actor_error(e)))
    }

    #[tracing::instrument(
        name = "remote.session_ref.get_user_prompts",
        skip(self, message_ids),
        fields(is_remote = false, peer_label = "local")
    )]
    async fn get_user_prompts(
        &self,
        message_ids: Option<Vec<String>>,
    ) -> Result<Vec<crate::session::load_snapshot::UserPromptRecord>, AgentError> {
        self.user_prompts(message_ids.as_deref())
            .await
            .map_err(read_error)
    }

    async fn get_tool_image(
        &self,
        call_id: String,
    ) -> Result<Option<messages::ToolImage>, AgentError> {
        self.tool_image(&call_id).await.map_err(read_error)
    }

    #[tracing::instrument(
        name = "remote.session_ref.get_event_stream",
        skip(self),
        fields(is_remote = false, peer_label = "local")
    )]
    async fn get_event_stream(&self) -> Result<Vec<AgentEvent>, AcpError> {
        self.event_stream()
            .await
            .map_err(|e| AcpError::from(actor_error(e)))
    }

    #[tracing::instrument(
        name = "remote.session_ref.get_event_stream_chunk",
        skip(self, request),
        fields(is_remote = false, peer_label = "local")
    )]
    async fn get_event_stream_chunk(
        &self,
        request: messages::GetEventStreamChunk,
    ) -> Result<messages::EventStreamChunk, AgentError> {
        self.event_stream_chunk(&request).await.map_err(read_error)
    }

    async fn get_llm_config(&self) -> Result<Option<LLMConfig>, AcpError> {
        self.actor()
            .ask(messages::GetLlmConfig)
            .await
            .map_err(|e| AcpError::from(actor_error(e)))
    }

    async fn get_session_limits(&self) -> Result<Option<SessionLimits>, AgentError> {
        self.session_limits().map_err(actor_error)
    }

    async fn get_runtime_status(&self) -> Result<messages::SessionRuntimeStatus, AgentError> {
        self.actor()
            .ask(messages::GetRuntimeStatus)
            .await
            .map_err(actor_error)
    }

    async fn get_runtime_status_with_timeout(
        &self,
        mailbox_timeout: Duration,
        reply_timeout: Duration,
    ) -> Result<messages::SessionRuntimeStatus, AgentError> {
        self.actor()
            .ask(messages::GetRuntimeStatus)
            .mailbox_timeout(mailbox_timeout)
            .reply_timeout(reply_timeout)
            .send()
            .await
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(err) => match err {},
                kameo::error::SendError::Timeout(_) => AgentError::SessionTimeout {
                    details: format!(
                        "GetRuntimeStatus timed out (mailbox={}ms, reply={}ms)",
                        mailbox_timeout.as_millis(),
                        reply_timeout.as_millis()
                    ),
                },
                other => AgentError::RemoteActor(other.to_string()),
            })
    }

    async fn session_delivery_barrier(
        &self,
    ) -> Result<messages::SessionDeliveryObservation, AgentError> {
        self.actor()
            .ask(messages::SessionDeliveryBarrier)
            .await
            .map_err(actor_error)
    }

    async fn set_planning_context(&self, summary: String) -> Result<(), AcpError> {
        self.actor()
            .ask(messages::SetPlanningContext { summary })
            .await
            .map_err(|e| AcpError::from(actor_error(e)))?;
        Ok(())
    }

    #[tracing::instrument(
        name = "remote.session_ref.get_file_index",
        skip(self),
        fields(is_remote = false, peer_label = "local")
    )]
    async fn get_file_index(&self) -> Result<GetFileIndexResponse, FileProxyError> {
        let runtime = self.file_runtime().await?;
        file_index_of(&runtime).map_err(|e| FileProxyError::ActorSend(e.to_string()))
    }

    #[tracing::instrument(
        name = "remote.session_ref.read_remote_file",
        skip(self),
        fields(is_remote = false, peer_label = "local", path = %path, offset, limit)
    )]
    async fn read_remote_file(
        &self,
        path: String,
        offset: usize,
        limit: usize,
    ) -> Result<ReadRemoteFileResponse, FileProxyError> {
        let runtime = self.file_runtime().await?;
        let read = read_file_of(&runtime, &path, offset, limit).await;
        read.map_err(|e| FileProxyError::ActorSend(e.to_string()))
    }

    async fn shutdown(&self) -> Result<(), AgentError> {
        let actor = self.actor();
        actor.tell(messages::Shutdown).await.map_err(actor_error)?;
        actor
            .wait_for_shutdown_result()
            .await
            .map(|_| ())
            .map_err(actor_error)
    }

    async fn shutdown_for_delete(&self, run_wait: Duration) -> Result<(), AgentError> {
        let actor = self.actor();
        let messages::RunTasks(tasks) =
            actor.ask(messages::ShutdownForDelete).await.map_err(|e| {
                // The actor stopped before handing its run tasks over: they
                // cannot be awaited here; the deleted session's stream rejects
                // whatever they still emit.
                log::warn!("session actor did not hand over its runs for delete: {e}");
                actor_error(e)
            })?;
        let stopped = actor
            .wait_for_shutdown_result()
            .await
            .map(|_| ())
            .map_err(actor_error);
        let deadline = tokio::time::Instant::now() + run_wait;
        for mut task in tasks {
            if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
                log::warn!("run task did not end after cancellation; aborting it");
                task.abort();
                let _ = task.await;
            }
        }
        stopped
    }

    async fn shutdown_with_timeout(
        &self,
        mailbox_timeout: Duration,
        reply_timeout: Duration,
    ) -> Result<(), AgentError> {
        let actor = self.actor();
        actor
            .tell(messages::Shutdown)
            .mailbox_timeout(mailbox_timeout)
            .send()
            .await
            .map_err(actor_error)?;
        tokio::time::timeout(reply_timeout, actor.wait_for_shutdown_result())
            .await
            .map_err(|_| AgentError::SessionTimeout {
                details: format!(
                    "Shutdown timed out waiting for actor stop (reply={}ms)",
                    reply_timeout.as_millis()
                ),
            })?
            .map(|_| ())
            .map_err(actor_error)
    }
}

/// The endpoint of a bare session actor, for tests that spawn one without a
/// registry. It names the session by the actor's id, so a plain read through
/// it (history, events, prompts) reads that id, not the session's: a test that
/// reads through the endpoint builds `LocalSession::new` with the session id.
#[cfg(any(test, feature = "test-support"))]
pub fn test_endpoint(
    actor: kameo::actor::ActorRef<crate::agent::session_actor::SessionActor>,
    context: &std::sync::Arc<crate::agent::agent_config::KernelContext>,
) -> std::sync::Arc<dyn SessionEndpoint> {
    std::sync::Arc::new(LocalSession::new(
        actor.id().to_string(),
        actor,
        context.clone(),
    ))
}
