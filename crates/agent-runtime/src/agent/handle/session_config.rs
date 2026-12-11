use super::*;

impl LocalAgentHandle {
    #[doc(hidden)]
    pub async fn session_reasoning_effort(
        &self,
        session_ref: &std::sync::Arc<dyn crate::extension::SessionEndpoint>,
        session_id: &str,
    ) -> Option<querymt::chat::ReasoningEffort> {
        match session_ref.get_reasoning_effort().await {
            Ok(effort) => effort,
            Err(err) => {
                tracing::warn!(
                    session_id,
                    error = %err,
                    "failed to get session reasoning effort; using initial config"
                );
                self.config.provider.initial_config().reasoning_effort
            }
        }
    }

    /// Switch provider and model for a session (simple form).
    ///
    /// This is a model selection, not a configuration override: the session
    /// actor keeps the session's system prompt and reasoning effort, seeds the
    /// profile's parameters when the profile's own model is selected, and
    /// leaves a session already bound to this model untouched.
    pub async fn set_provider(
        &self,
        session_id: &str,
        provider: &str,
        model: &str,
    ) -> Result<(), Error> {
        self.select_session_model(session_id, format!("{provider}/{model}"), None)
            .await
            .map(|_| ())
    }

    /// Switch provider configuration for a session (advanced form).
    pub async fn set_llm_config(&self, session_id: &str, config: LLMParams) -> Result<(), Error> {
        let provider = config
            .provider
            .as_ref()
            .ok_or_else(|| Error::from(crate::error::AgentError::ProviderRequired))?;
        if self
            .config
            .provider
            .plugin_registry()
            .get(provider)
            .await
            .is_none()
        {
            return Err(Error::from(crate::error::AgentError::UnknownProvider {
                name: provider.clone(),
            }));
        }
        // A remote session's model is served by this node unless told
        // otherwise, as for a model selection.
        let local_node = self.local_mesh_node_id();
        self.execute_session_operation(
            session_id,
            session_operation::SessionOperation::SetLlmConfig,
            |session_ref| {
                let config = config.clone();
                let provider_node_id = session_ref
                    .is_remote()
                    .then(|| local_node.clone())
                    .flatten();
                Box::pin(async move { session_ref.set_llm_config(config, provider_node_id).await })
            },
        )
        .await
        .map_err(session_operation::SessionOperationError::into_acp_error)
    }

    /// Get current LLM config for a session
    pub async fn get_session_llm_config(
        &self,
        session_id: &str,
    ) -> Result<Option<LLMConfig>, Error> {
        self.config
            .provider
            .history_store()
            .get_session_llm_config(session_id)
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))
    }

    /// Get LLM config by ID
    pub async fn get_llm_config(&self, config_id: i64) -> Result<Option<LLMConfig>, Error> {
        self.config
            .provider
            .history_store()
            .get_llm_config(config_id)
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))
    }

    /// Creates a CompositeDriver from the configured middleware drivers
    pub fn create_driver(&self) -> CompositeDriver {
        self.config.create_driver()
    }

    /// Returns the session limits from configured middleware
    pub fn get_session_limits(&self) -> Option<querymt_agent_core::events::SessionLimits> {
        self.config.get_session_limits()
    }

    /// Builds delegation metadata for ACP AgentCapabilities._meta field
    pub fn build_delegation_meta(&self) -> Option<serde_json::Map<String, serde_json::Value>> {
        self.config.build_delegation_meta()
    }

    /// Refuse undo/redo for a read-only session (previous owner or archived
    /// workspace): its snapshots are context-only and must never touch a
    /// checkout it no longer owns.
    async fn refuse_if_read_only(
        &self,
        session_id: &str,
    ) -> Result<(), crate::agent::undo::UndoError> {
        self.session_materializer
            .ensure_writable(session_id)
            .await
            .map_err(|err| {
                let field = |key: &str| {
                    err.data
                        .as_ref()
                        .and_then(|d| d.get(key))
                        .and_then(|v| v.as_str())
                };
                crate::agent::undo::UndoError::Other(format!(
                    "{}: {}",
                    field("code").unwrap_or("read_only"),
                    field("message").unwrap_or("session is read-only")
                ))
            })
    }

    /// Undo: revert filesystem to state at the given message_id.
    ///
    /// Runs on the session's owner through the shared session-operation path:
    /// a remote session that is not attached is connected first.
    pub async fn undo(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> Result<crate::agent::undo::UndoResult, crate::agent::undo::UndoError> {
        self.undo_routed(session_id, message_id)
            .await
            .unwrap_or_else(|error| Err(error.into_undo_error(session_id)))
    }

    /// [`Self::undo`] with the routing failure kept apart from the owner's
    /// answer: the outer `Err` is the session-operation failure (unknown
    /// session, connect failure, ...), the inner `Result` is the undo itself.
    pub(crate) async fn undo_routed(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> Result<
        Result<crate::agent::undo::UndoResult, crate::agent::undo::UndoError>,
        session_operation::SessionOperationError,
    > {
        if let Err(error) = self.refuse_if_read_only(session_id).await {
            return Ok(Err(error));
        }
        self.execute_session_operation(
            session_id,
            session_operation::SessionOperation::Undo,
            |session_ref| {
                let message_id = message_id.to_string();
                Box::pin(async move {
                    match session_ref.undo(message_id).await {
                        Ok(result) => Ok(Ok(result)),
                        Err(error) => error.into_routed().map(Err),
                    }
                })
            },
        )
        .await
    }

    /// Redo: re-apply the next change in the redo stack.
    ///
    /// Routed like [`Self::undo`].
    pub async fn redo(
        &self,
        session_id: &str,
    ) -> Result<crate::agent::undo::RedoResult, crate::agent::undo::UndoError> {
        self.redo_routed(session_id)
            .await
            .unwrap_or_else(|error| Err(error.into_undo_error(session_id)))
    }

    /// [`Self::redo`] with the routing failure kept apart, as in
    /// [`Self::undo_routed`].
    pub(crate) async fn redo_routed(
        &self,
        session_id: &str,
    ) -> Result<
        Result<crate::agent::undo::RedoResult, crate::agent::undo::UndoError>,
        session_operation::SessionOperationError,
    > {
        if let Err(error) = self.refuse_if_read_only(session_id).await {
            return Ok(Err(error));
        }
        self.execute_session_operation(
            session_id,
            session_operation::SessionOperation::Redo,
            |session_ref| {
                Box::pin(async move {
                    match session_ref.redo().await {
                        Ok(result) => Ok(Ok(result)),
                        Err(error) => error.into_routed().map(Err),
                    }
                })
            },
        )
        .await
    }
}
