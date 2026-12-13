//! Runtime adapters for post-construction `.agents` activation.
//!
//! Delegation targets come from `dotagents::plans_from_manifest` and
//! `querymt_agent_delegation::protocol_targets`; this module is
//! intentionally separate because activation targets and startup triggering are
//! runtime lifecycle concerns, not delegation registry concerns.

use std::sync::{Arc, Weak};

use super::profiles::ProfileRuntimeHandle;
use crate::agent::LocalAgentHandle as AgentHandle;
use crate::dotagents::{
    DotagentsExecutionTarget, DotagentsExecutionTargetResolver, DotagentsStartupTrigger,
};

/// Resolves the default runtime and optional named profile runtimes.
pub(crate) struct SingleAgentTargetResolver {
    handle: Weak<AgentHandle>,
    profiles: Option<ProfileRuntimeHandle>,
}

impl SingleAgentTargetResolver {
    pub(crate) fn new(handle: Weak<AgentHandle>, profiles: Option<ProfileRuntimeHandle>) -> Self {
        Self { handle, profiles }
    }
}

#[async_trait::async_trait]
impl DotagentsExecutionTargetResolver for SingleAgentTargetResolver {
    async fn default_target(&self) -> Option<DotagentsExecutionTarget> {
        let handle = self.handle.upgrade()?;
        let profile_id = match &self.profiles {
            Some(profiles) => Some(profiles.active_profile_id().await),
            None => None,
        };
        Some(DotagentsExecutionTarget::new(
            profile_id,
            scheduler_available(&handle).await,
        ))
    }

    async fn target_for_profile(&self, profile_id: &str) -> Option<DotagentsExecutionTarget> {
        self.handle.upgrade()?;
        let profiles = self.profiles.as_ref()?;
        let runtime = profiles.runtime_for_profile(profile_id).await.ok()?;
        Some(DotagentsExecutionTarget::new(
            Some(profile_id.to_string()),
            scheduler_available(&runtime.handle()).await,
        ))
    }
}

/// Whether the runtime has a scheduler that can run its schedules, asked of
/// the runtime's `ScheduleControl` port.
async fn scheduler_available(handle: &AgentHandle) -> bool {
    match handle.ports().schedule_control() {
        Some(control) => control.available().await,
        None => false,
    }
}

/// Fires `runOnStartup` schedules through the root runtime scheduler.
pub(crate) struct SchedulerStartupTrigger {
    handle: Arc<AgentHandle>,
}

impl SchedulerStartupTrigger {
    pub(crate) fn new(handle: Arc<AgentHandle>) -> Self {
        Self { handle }
    }
}

#[async_trait::async_trait]
impl DotagentsStartupTrigger for SchedulerStartupTrigger {
    async fn trigger_schedule(&self, schedule_public_id: &str) -> Result<(), String> {
        let control = self
            .handle
            .ports()
            .schedule_control()
            .ok_or_else(|| "scheduler unavailable".to_string())?;
        control
            .trigger(None, schedule_public_id)
            .await
            .map_err(|error| error.to_string())
    }
}
