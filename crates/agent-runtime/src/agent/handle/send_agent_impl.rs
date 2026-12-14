use super::*;

/// SendAgent implementation for AgentRuntime
///
/// All methods delegate to either the kameo session registry or the shared config.
/// This replaces the `impl SendAgent for QueryMTAgent` from protocol.rs.
#[async_trait]
impl SendAgent for AgentRuntime {
    async fn initialize(&self, req: InitializeRequest) -> Result<InitializeResponse, Error> {
        self.handle_initialize(req).await
    }

    async fn authenticate(&self, req: AuthenticateRequest) -> Result<AuthenticateResponse, Error> {
        self.handle_authenticate(req).await
    }

    async fn new_session(&self, req: NewSessionRequest) -> Result<NewSessionResponse, Error> {
        self.new_session(req).await
    }

    async fn prompt(&self, req: PromptRequest) -> Result<PromptResponse, Error> {
        let session_id = req.session_id.to_string();
        // Native commands gate on the read-only reason themselves: an archived
        // session may still inspect and remove its workspace.
        let native = super::ext_methods::Worktree::handle_native_prompt(self, &req).await?;
        if let Some(response) = native {
            return Ok(response);
        }
        self.session_materializer
            .ensure_writable(&session_id)
            .await?;
        self.execute_session_operation(
            &session_id,
            session_operation::SessionOperation::LegacyPrompt,
            |session_ref| Box::pin(session_ref.prompt_agent(req.clone())),
        )
        .await
        .map_err(session_operation::SessionOperationError::into_acp_error)
    }

    async fn cancel(&self, notif: CancelNotification) -> Result<(), Error> {
        let session_id = notif.session_id.to_string();
        // A step that runs without the session's actor (a handoff summary)
        // has none to cancel: stop it here. A session never has both.
        if super::ext_methods::Sessions::cancel_admin_operation(self, &session_id).await {
            return Ok(());
        }
        // The child of a running delegation is cancelled through its
        // delegation, exactly as a cancel requested by the agent: that path
        // stops the child, resolves the delegation as cancelled and reports
        // the tool call and the child's state.
        if let Some(delegation) = self
            .config
            .event_sink
            .running_delegation_for_child(&session_id)
        {
            self.config.emit_event(
                &delegation.session_id,
                querymt_agent_core::events::AgentEventKind::DelegationCancelRequested {
                    delegation_id: delegation.delegation_id,
                },
            );
            return Ok(());
        }
        // An archived workspace's owner or a previous owner is read-only and
        // never has an actor, so there is nothing to cancel. Cancel is a
        // notification: answer it without effect rather than an internal error.
        if matches!(
            self.session_materializer
                .read_only_reason(&session_id)
                .await,
            Ok(Some(_))
        ) {
            return Ok(());
        }
        match self
            .execute_session_operation(
                &session_id,
                session_operation::SessionOperation::Cancel,
                |session_ref| Box::pin(session_ref.cancel()),
            )
            .await
        {
            Ok(()) => Ok(()),
            // A session that is unknown, or stored but not loaded, has no run
            // to cancel. A binding that cannot be resolved is still reported.
            Err(error) if error.is_unknown_session() => Ok(()),
            // Cancel is best-effort: a transient connection failure means
            // the run is currently unreachable, not that the cancel was
            // rejected. Structural errors (e.g. SessionNotFoundOnHost)
            // still surface through into_acp_error.
            Err(session_operation::SessionOperationError::Connect(connect_error))
                if connect_error.is_retriable() =>
            {
                Ok(())
            }
            Err(error) => Err(error.into_acp_error()),
        }
    }

    async fn load_session(&self, req: LoadSessionRequest) -> Result<LoadSessionResponse, Error> {
        self.load_session(req).await
    }

    async fn list_sessions(&self, req: ListSessionsRequest) -> Result<ListSessionsResponse, Error> {
        self.handle_list_sessions(req).await
    }

    async fn fork_session(&self, req: ForkSessionRequest) -> Result<ForkSessionResponse, Error> {
        self.handle_fork_session(req).await
    }

    async fn resume_session(
        &self,
        req: ResumeSessionRequest,
    ) -> Result<ResumeSessionResponse, Error> {
        self.handle_resume_session(req).await
    }

    async fn close_session(&self, req: CloseSessionRequest) -> Result<CloseSessionResponse, Error> {
        self.handle_close_session(req).await
    }

    async fn delete_session(
        &self,
        req: DeleteSessionRequest,
    ) -> Result<DeleteSessionResponse, Error> {
        self.handle_delete_session(req).await
    }

    async fn set_session_model(
        &self,
        req: SetSessionModelRequest,
    ) -> Result<SetSessionModelResponse, Error> {
        self.handle_set_session_model(req).await
    }

    async fn set_session_mode(
        &self,
        req: crate::acp::protocol::SetSessionModeRequest,
    ) -> Result<crate::acp::protocol::SetSessionModeResponse, Error> {
        self.handle_set_session_mode(req).await
    }

    async fn set_session_config_option(
        &self,
        req: crate::acp::protocol::SetSessionConfigOptionRequest,
    ) -> Result<crate::acp::protocol::SetSessionConfigOptionResponse, Error> {
        self.handle_set_session_config_option(req).await
    }

    async fn ext_method(&self, req: ExtRequest) -> Result<ExtResponse, Error> {
        super::ext_methods::Core::handle_ext_method(self, req).await
    }

    fn ext_method_scope(
        &self,
        method: &str,
        params: &serde_json::value::RawValue,
    ) -> Option<crate::extension::MethodScope> {
        self.extension_method_scope(method, params)
    }

    #[tracing::instrument(name = "acp.ext_notification", skip_all)]
    async fn ext_notification(&self, notif: ExtNotification) -> Result<(), Error> {
        super::ext_methods::Core::handle_ext_notification(notif).await
    }

    async fn available_slash_commands(
        &self,
        session_id: &str,
    ) -> Option<crate::acp::protocol::SessionNotification> {
        Some(self.slash_command_catalog(session_id).await)
    }

    fn local(&self) -> Option<&AgentRuntime> {
        Some(self)
    }
}
