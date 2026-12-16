//! What a finished tool call sets off: the kernel's [`AfterCallCx`].
//!
//! `record_tool_side_effects` asks the tool that made the call. It gives the
//! tool this context over the turn, runs [`Tool::after_call`] and stores what
//! the tool rewrote. It matches no tool name.

use crate::agent::agent_config::KernelContext;
use crate::agent::core::AgentMode;
use crate::agent::execution::turn::TurnEnv;
use crate::extension::StageCx;
use crate::middleware::ToolResult;
use crate::session::runtime::RuntimeContext;
use async_trait::async_trait;
use querymt::chat::ToolResultPart;
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_core::stage::StageRaiser;
use querymt_agent_core::{OriginId, TurnPolicy};
use querymt_agent_services::tools::{AfterCallCx, AfterCallError};
use std::path::Path;

/// The turn, as a tool sees it after one of its calls finished.
pub(super) struct TurnAfterCall<'a> {
    config: &'a KernelContext,
    env: &'a TurnEnv,
    state: &'a mut RuntimeContext,
    result: &'a mut ToolResult,
    batch_id: &'a str,
    turn_id: String,
    cycle_id: String,
    model: String,
    args: serde_json::Value,
    args_rewritten: bool,
    raiser: StageCx<'a>,
}

impl<'a> TurnAfterCall<'a> {
    pub(super) fn new(
        config: &'a KernelContext,
        env: &'a TurnEnv,
        state: &'a mut RuntimeContext,
        result: &'a mut ToolResult,
        batch_id: &'a str,
    ) -> Self {
        let args = serde_json::from_str(result.tool_arguments.as_deref().unwrap_or("{}"))
            .unwrap_or_default();
        Self {
            config,
            env,
            state,
            result,
            batch_id,
            turn_id: env.turn_id().to_string(),
            cycle_id: env.cycle_accounting.cycle_id().to_string(),
            model: env
                .llm_config()
                .map(|cfg| cfg.model.clone())
                .unwrap_or_default(),
            args,
            args_rewritten: false,
            raiser: StageCx::of_config(config),
        }
    }

    /// Stores the arguments the tool rewrote with the result.
    pub(super) fn finish(self) {
        if self.args_rewritten
            && let Ok(serialized) = serde_json::to_string(&self.args)
        {
            self.result.tool_arguments = Some(serialized);
        }
    }
}

#[async_trait]
impl AfterCallCx for TurnAfterCall<'_> {
    fn call_id(&self) -> &str {
        &self.result.call_id
    }

    fn session_id(&self) -> &str {
        &self.env.session_id
    }

    fn turn_id(&self) -> &str {
        &self.turn_id
    }

    fn batch_id(&self) -> &str {
        self.batch_id
    }

    fn cycle_id(&self) -> &str {
        &self.cycle_id
    }

    fn cwd(&self) -> Option<&Path> {
        self.env.cwd()
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn permission_mode(&self) -> AgentMode {
        self.env.turn_mode
    }

    fn policy(&self) -> TurnPolicy {
        self.env.policy()
    }

    fn allows_tool(&self, name: &str) -> bool {
        self.env.allows_tool(name)
    }

    fn origin(&self) -> OriginId {
        OriginId::of(&self.env.turn_authority().stored_origin())
    }

    async fn require_authority(&mut self) -> Result<(), AfterCallError> {
        self.env
            .require_turn_authority()
            .await
            .map_err(|error| AfterCallError::Other(error.into()))
    }

    fn result(&self) -> &[ToolResultPart] {
        &self.result.content
    }

    fn result_is_error(&self) -> bool {
        self.result.is_error
    }

    fn set_result(&mut self, content: Vec<ToolResultPart>, is_error: bool) {
        self.result.content = content;
        self.result.is_error = is_error;
    }

    fn stored_args(&self) -> &serde_json::Value {
        &self.args
    }

    fn set_stored_args(&mut self, args: serde_json::Value) {
        self.args = args;
        self.args_rewritten = true;
    }

    fn records(&mut self) -> &mut RuntimeContext {
        self.state
    }

    async fn emit(&mut self, kind: AgentEventKind) {
        self.config.emit_event(&self.env.session_id, kind);
    }

    fn raiser(&self) -> &dyn StageRaiser {
        &self.raiser
    }
}
