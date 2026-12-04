//! Agent session implementation

use super::callbacks::EventCallbacksState;
use crate::acp::protocol::{ContentBlock, PromptRequest, TextContent};
use crate::agent::LocalAgentHandle as AgentHandle;
use crate::agent::handle::session_operation::SessionOperation;
use crate::agent::utils::latest_assistant_message;
use crate::chat_session::ChatSession;
use crate::send_agent::SendAgent;
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use querymt::LLMParams;
use serde_json::Value;
use std::sync::Arc;

pub struct AgentSession {
    agent: Arc<AgentHandle>,
    session_id: String,
    callbacks: Arc<EventCallbacksState>,
    workspace: Option<Value>,
}

impl AgentSession {
    #[doc(hidden)]
    pub fn new(agent: Arc<AgentHandle>, session_id: String) -> Self {
        let callbacks = Arc::new(EventCallbacksState::new(Some(session_id.clone())));
        Self {
            agent,
            session_id,
            callbacks,
            workspace: None,
        }
    }

    /// Attach the workspace binding disclosed when the session was created.
    #[doc(hidden)]
    pub fn with_workspace(mut self, workspace: Option<Value>) -> Self {
        self.workspace = workspace;
        self
    }

    /// The managed-workspace binding of this session (execution cwd, workspace
    /// id, branch, baseline mode/OID and excluded content), or `None` for a
    /// local session.
    pub fn workspace(&self) -> Option<&Value> {
        self.workspace.as_ref()
    }

    pub fn id(&self) -> &str {
        &self.session_id
    }

    pub fn on_tool_call<F>(&self, callback: F) -> &Self
    where
        F: Fn(String, Value) + Send + Sync + 'static,
    {
        self.callbacks.on_tool_call(callback);
        self.callbacks
            .ensure_listener(self.agent.subscribe_events());
        self
    }

    pub fn on_tool_complete<F>(&self, callback: F) -> &Self
    where
        F: Fn(String, String) + Send + Sync + 'static,
    {
        self.callbacks.on_tool_complete(callback);
        self.callbacks
            .ensure_listener(self.agent.subscribe_events());
        self
    }

    pub fn on_message<F>(&self, callback: F) -> &Self
    where
        F: Fn(String, String) + Send + Sync + 'static,
    {
        self.callbacks.on_message(callback);
        self.callbacks
            .ensure_listener(self.agent.subscribe_events());
        self
    }

    pub fn on_delegation<F>(&self, callback: F) -> &Self
    where
        F: Fn(String, String) + Send + Sync + 'static,
    {
        self.callbacks.on_delegation(callback);
        self.callbacks
            .ensure_listener(self.agent.subscribe_events());
        self
    }

    pub fn on_error<F>(&self, callback: F) -> &Self
    where
        F: Fn(String) + Send + Sync + 'static,
    {
        self.callbacks.on_error(callback);
        self.callbacks
            .ensure_listener(self.agent.subscribe_events());
        self
    }

    pub async fn chat(&self, prompt: &str) -> Result<String> {
        let request = PromptRequest::new(
            self.session_id.clone(),
            vec![ContentBlock::Text(TextContent::new(prompt))],
        );
        self.agent
            .prompt(request)
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        let history = self
            .agent
            .config
            .provider
            .history_store()
            .get_history(&self.session_id)
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        latest_assistant_message(&history).ok_or_else(|| anyhow!("No assistant response found"))
    }

    pub async fn runtime_state(&self) -> Result<crate::agent::messages::SessionRuntimeStatus> {
        let state = self
            .agent
            .observe_session_runtimes(std::slice::from_ref(&self.session_id))
            .await
            .remove(&self.session_id)
            .unwrap_or_else(|| {
                crate::agent::messages::SessionRuntimeStatus::unavailable("observation_unavailable")
            });
        if state.observation.reason.as_deref() == Some("session_not_found") {
            return Err(anyhow!("unknown session"));
        }
        Ok(state)
    }

    pub async fn steer(&self, expected_run_id: &str, prompt: &str) -> Result<()> {
        self.agent
            .execute_session_operation(
                &self.session_id,
                SessionOperation::SubmitInput { has_key: false },
                |session| {
                    let session_id = self.session_id.clone();
                    let expected_run_id = expected_run_id.to_string();
                    let prompt = vec![ContentBlock::Text(TextContent::new(prompt))];
                    Box::pin(
                        async move { session.steer(session_id, expected_run_id, prompt).await },
                    )
                },
            )
            .await
            .map_err(|error| anyhow!(error.into_acp_error().to_string()))?;
        Ok(())
    }

    pub async fn queue(&self, prompt: &str) -> Result<()> {
        self.agent
            .execute_session_operation(
                &self.session_id,
                SessionOperation::SubmitInput { has_key: false },
                |session| {
                    let session_id = self.session_id.clone();
                    let prompt = vec![ContentBlock::Text(TextContent::new(prompt))];
                    Box::pin(async move { session.queue(session_id, prompt).await })
                },
            )
            .await
            .map_err(|error| anyhow!(error.into_acp_error().to_string()))?;
        Ok(())
    }

    pub async fn set_provider(&self, provider: &str, model: &str) -> Result<()> {
        self.agent
            .set_provider(&self.session_id, provider, model)
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        Ok(())
    }

    pub async fn set_llm_config(&self, config: LLMParams) -> Result<()> {
        self.agent
            .set_llm_config(&self.session_id, config)
            .await
            .map_err(|e| anyhow!(e.to_string()))?;
        Ok(())
    }
}

#[async_trait]
impl ChatSession for AgentSession {
    fn id(&self) -> &str {
        &self.session_id
    }

    async fn chat(&self, prompt: &str) -> Result<String> {
        AgentSession::chat(self, prompt).await
    }

    fn on_tool_call_boxed(&self, callback: Box<dyn Fn(String, Value) + Send + Sync>) {
        self.callbacks.on_tool_call(callback);
        self.callbacks
            .ensure_listener(self.agent.subscribe_events());
    }

    fn on_tool_complete_boxed(&self, callback: Box<dyn Fn(String, String) + Send + Sync>) {
        self.callbacks.on_tool_complete(callback);
        self.callbacks
            .ensure_listener(self.agent.subscribe_events());
    }

    fn on_message_boxed(&self, callback: Box<dyn Fn(String, String) + Send + Sync>) {
        self.callbacks.on_message(callback);
        self.callbacks
            .ensure_listener(self.agent.subscribe_events());
    }

    fn on_error_boxed(&self, callback: Box<dyn Fn(String) + Send + Sync>) {
        self.callbacks.on_error(callback);
        self.callbacks
            .ensure_listener(self.agent.subscribe_events());
    }
}
