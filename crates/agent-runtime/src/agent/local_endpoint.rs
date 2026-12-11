//! `LocalSession` as a [`SessionEndpoint`] (design D9), and the operations only
//! a local session has.

use crate::acp::protocol::{Error as AcpError, PromptRequest, PromptResponse};
use crate::agent::core::AgentMode;
use crate::agent::file_proxy::{FileProxyError, GetFileIndexResponse, ReadRemoteFileResponse};
use crate::agent::local_session::LocalSession;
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
    /// The runtime of the session's actor.
    pub async fn runtime(
        &self,
    ) -> Result<std::sync::Arc<crate::agent::core::SessionRuntime>, AgentError> {
        self.actor()
            .ask(messages::GetRuntime)
            .await
            .map(|reply| reply.0)
            .map_err(actor_error)
    }

    /// The tool inventory of the session's actor.
    pub async fn tool_inventory(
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
        self.actor()
            .ask(messages::GetHistory)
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
        self.actor()
            .ask(messages::GetUserPrompts { message_ids })
            .await
            .map_err(map_local_agent_send_error)
    }

    #[tracing::instrument(
        name = "remote.session_ref.get_event_stream",
        skip(self),
        fields(is_remote = false, peer_label = "local")
    )]
    async fn get_event_stream(&self) -> Result<Vec<AgentEvent>, AcpError> {
        self.actor()
            .ask(messages::GetEventStream)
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
        self.actor()
            .ask(request)
            .await
            .map_err(map_local_agent_send_error)
    }

    async fn get_llm_config(&self) -> Result<Option<LLMConfig>, AcpError> {
        self.actor()
            .ask(messages::GetLlmConfig)
            .await
            .map_err(|e| AcpError::from(actor_error(e)))
    }

    async fn get_session_limits(&self) -> Result<Option<SessionLimits>, AgentError> {
        self.actor()
            .ask(messages::GetSessionLimits)
            .await
            .map_err(actor_error)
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
        self.actor()
            .ask(messages::GetFileIndex)
            .await
            .map_err(|e| FileProxyError::ActorSend(e.to_string()))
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
        self.actor()
            .ask(messages::ReadRemoteFile {
                path,
                offset,
                limit,
            })
            .await
            .map_err(|e| FileProxyError::ActorSend(e.to_string()))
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
/// registry.
#[cfg(any(test, feature = "test-support"))]
pub fn test_endpoint(
    actor: kameo::actor::ActorRef<crate::agent::session_actor::SessionActor>,
) -> std::sync::Arc<dyn SessionEndpoint> {
    std::sync::Arc::new(LocalSession::new(actor.id().to_string(), actor))
}
