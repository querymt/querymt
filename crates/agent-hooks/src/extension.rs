//! The hooks extension: the engine as the `Decide` handler of every hook
//! stage (design D6). The kernel raises the stages; this is the only place
//! that connects them to the engine.

use super::Hooks;
use async_trait::async_trait;
use querymt_agent_config::config::MemberBuildSpec;
use querymt_agent_core::stage::{Stage, StageError};
use querymt_agent_kernel::extension::hook_stages::{
    ContextHookRequest, PermissionRequestRequest, PostCompactionRequest, PostToolUseRequest,
    PreCompactionRequest, PreToolUseRequest, SessionEndRequest, SessionStartRequest, StopRequest,
    UserPromptSubmitRequest,
};
use querymt_agent_kernel::extension::{
    AgentRuntimeBuilder, Extension, ExtensionFactory, ExtensionId, Handles, InstallError,
    MemberBuilder, MemberInstaller, StageCx,
};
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

/// The hooks extension for `hooks`, as the composition root lists it
/// (`AgentRuntime::from_config_with`).
pub fn factory(hooks: Hooks) -> querymt_agent_kernel::extension::ExtensionFactory {
    Box::new(move |_env| Arc::new(HooksExtension::new(hooks)))
}

/// What a member gets of the hooks: its own hooks, when it declares any. A
/// member does not run the root's hooks, so one without `hooks` gets no
/// hooks extension at all.
struct HooksMember;

impl MemberInstaller for HooksMember {
    fn install_member(
        &self,
        member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        if !member.hooks.is_active() {
            return Ok(());
        }
        let hooks = Hooks::new(member.hooks.clone()).map_err(|error| InstallError::Failed {
            extension: ExtensionId::new("hooks"),
            source: format!("member '{}' hooks: {error}", member.id).into(),
        })?;
        builder.extension(factory(hooks));
        Ok(())
    }
}

/// Registers the members' hooks installer on the runtime it is listed in.
struct MemberHooks;

impl Extension for MemberHooks {
    fn id(&self) -> ExtensionId {
        ExtensionId::new("member hooks")
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.ports().member_installer(Arc::new(HooksMember));
        Ok(())
    }
}

/// The factory of the extension that registers the members' hooks installer.
/// The composition root lists it next to the root's own hooks factory, whether
/// or not the root has hooks: a member's `hooks` are its own.
pub fn member_factory() -> ExtensionFactory {
    Box::new(|_env| Arc::new(MemberHooks))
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
