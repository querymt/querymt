//! The hooks extension: the engine as the `Decide` handler of every hook
//! stage (design D6). The kernel raises the stages; this is the only place
//! that connects them to the engine.

use super::Hooks;
use crate::extension::hook_stages::{
    ContextHookRequest, PermissionRequestRequest, PostCompactionRequest, PostToolUseRequest,
    PreCompactionRequest, PreToolUseRequest, SessionEndRequest, SessionStartRequest, StopRequest,
    UserPromptSubmitRequest,
};
use crate::extension::{
    AgentRuntimeBuilder, Extension, ExtensionId, Handles, InstallError, StageCx, StageTable,
};
use async_trait::async_trait;
use querymt_agent_core::stage::{Stage, StageError};
use querymt_agent_services::control::delegation_stages::{
    DelegationFailureRequest, DelegationStartRequest, PostDelegationRequest, PreDelegationRequest,
    SubagentChangeRequest,
};
use std::sync::Arc;

/// Registers the hook engine as the handler of every hook stage.
pub struct HooksExtension {
    hooks: Arc<Hooks>,
}

impl HooksExtension {
    /// The extension for `hooks`. A disabled engine is installed too: its
    /// stages answer the default outcome, as its `run_*` functions do.
    #[must_use]
    pub fn new(hooks: Hooks) -> Self {
        Self {
            hooks: Arc::new(hooks),
        }
    }
}

impl Extension for HooksExtension {
    fn id(&self) -> ExtensionId {
        ExtensionId::new("hooks")
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.handler::<SessionEndRequest>(self.hooks.clone());
        b.handler::<SessionStartRequest>(self.hooks.clone());
        b.handler::<UserPromptSubmitRequest>(self.hooks.clone());
        b.handler::<PreToolUseRequest>(self.hooks.clone());
        b.handler::<PermissionRequestRequest>(self.hooks.clone());
        b.handler::<PostToolUseRequest>(self.hooks.clone());
        b.handler::<ContextHookRequest>(self.hooks.clone());
        b.handler::<StopRequest>(self.hooks.clone());
        b.handler::<PreCompactionRequest>(self.hooks.clone());
        b.handler::<PostCompactionRequest>(self.hooks.clone());
        b.handler::<PreDelegationRequest>(self.hooks.clone());
        b.handler::<DelegationStartRequest>(self.hooks.clone());
        b.handler::<PostDelegationRequest>(self.hooks.clone());
        b.handler::<DelegationFailureRequest>(self.hooks.clone());
        b.handler::<SubagentChangeRequest>(self.hooks.clone());
        // Unclassified owner hooks can implement mandatory admission rules,
        // and a command hook runs in the workspace whatever the tool
        // declares.
        let hooks = self.hooks.clone();
        b.has_owner_rules(move || hooks.is_enabled());
        let hooks = self.hooks.clone();
        b.may_modify_workspace_in_tool_segment(move || hooks.is_enabled());
        Ok(())
    }
}

/// The engine answers a stage by running its hooks of that event: the
/// engine's `run_*` function for the stage. Its error fails the raise.
macro_rules! engine_handles {
    ($($stage:ty => $run:ident),+ $(,)?) => {$(
        #[async_trait]
        impl Handles<$stage> for Hooks {
            async fn handle(
                &self,
                _cx: &StageCx<'_>,
                stage: &$stage,
                out: &mut <$stage as Stage>::Outcome,
            ) -> Result<(), StageError> {
                *out = self
                    .$run(stage.clone())
                    .await
                    .map_err(|error| StageError::handler(<$stage>::NAME, error))?;
                Ok(())
            }
        }
    )+};
}

engine_handles! {
    SessionEndRequest => run_session_end,
    SessionStartRequest => run_session_start,
    UserPromptSubmitRequest => run_user_prompt_submit,
    PreToolUseRequest => run_pre_tool_use,
    PermissionRequestRequest => run_permission_request,
    PostToolUseRequest => run_post_tool_use,
    ContextHookRequest => run_context,
    StopRequest => run_stop,
    PreCompactionRequest => run_pre_compaction,
    PostCompactionRequest => run_post_compaction,
    PreDelegationRequest => run_pre_delegation,
    DelegationStartRequest => run_delegation_start,
    PostDelegationRequest => run_post_delegation,
    DelegationFailureRequest => run_delegation_failure,
    SubagentChangeRequest => run_subagent_change,
}

/// The handlers of a config built with `hooks` and no runtime yet: only the
/// hooks. A runtime that installs its extensions replaces this table in its
/// config (`StageSlot`).
pub(crate) fn stage_table(hooks: &Hooks) -> Arc<StageTable> {
    let mut builder = AgentRuntimeBuilder::new();
    builder
        .extension(Arc::new(HooksExtension::new(hooks.clone())))
        .expect("the hooks extension installs on an empty builder");
    builder
        .build()
        .expect("a builder with the hooks extension builds")
        .stage_table()
}
