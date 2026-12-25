//! The delegation service of a root runtime, as an extension (deviations.md
//! DEV-97, design D2).
//!
//! `build_root` composes [`DelegationExtension`] into the root's runtime and
//! does not start anything. Starting the runtime's extensions creates the
//! orchestrator and starts its listener; stopping them stops the service,
//! shuts the members down and clears what the `delegate` tool checks.

use super::DelegationOrchestrator;
use super::root::build_summarizer;
use super::roster::AgentRoster;
use async_trait::async_trait;
use parking_lot::Mutex;
use querymt::plugin::host::PluginRegistry;
use querymt_agent_config::config::DelegationSettings;
use querymt_agent_core::stage::StageError;
use querymt_agent_kernel::agent::AgentRuntime;
use querymt_agent_kernel::agent::agent_config::KernelContext;
use querymt_agent_kernel::extension::hook_stages::SessionReconcile;
use querymt_agent_kernel::extension::{
    After, AgentRuntimeBuilder, Extension, ExtensionError, ExtensionId, Handles, InstallError,
    Phase, PortId, RoutingTable, StageCx, WeakAgentRuntime,
};
use querymt_agent_kernel::session::store::SessionStore;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::task::JoinHandle;

/// A running delegation service: the orchestrator and the task that feeds it.
struct DelegationService {
    orchestrator: Arc<DelegationOrchestrator>,
    listener: JoinHandle<()>,
}

impl Drop for DelegationService {
    fn drop(&mut self) {
        // A runtime dropped without `shutdown()` must not leave the listener running.
        self.listener.abort();
    }
}

/// Where the running service is kept: in the runtime's extension state, so
/// the handle has no field for it.
#[derive(Default)]
pub(crate) struct ServiceSlot {
    service: Mutex<Option<DelegationService>>,
}

impl ServiceSlot {
    pub(crate) fn orchestrator(&self) -> Option<Arc<DelegationOrchestrator>> {
        self.service
            .lock()
            .as_ref()
            .map(|service| service.orchestrator.clone())
    }

    fn install(&self, service: DelegationService) {
        let previous = self.service.lock().replace(service);
        drop(previous);
    }

    /// Stops the service: no new claims, listener drained (aborted after
    /// one second), active delegations cancelled.
    async fn stop(&self) {
        let Some(mut service) = self.service.lock().take() else {
            return;
        };
        service.orchestrator.begin_shutdown();
        let listener = &mut service.listener;
        tokio::select! {
            _ = &mut *listener => {}
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {
                listener.abort();
                let _ = (&mut *listener).await;
            }
        }
        service.orchestrator.cancel_active_delegations().await;
    }
}

/// Whether the service of a root was started. The `delegate` tool reads it:
/// on a root whose extensions were never started nothing listens for the
/// request, so the call fails instead of waiting for an outcome that cannot
/// come.
#[derive(Default)]
pub(crate) struct ServiceGate {
    started: AtomicBool,
}

impl ServiceGate {
    pub(crate) fn is_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }
}

/// What the service is built from when it starts.
pub(crate) struct ServiceParams {
    pub(crate) config: Arc<KernelContext>,
    pub(crate) roster: Arc<AgentRoster>,
    pub(crate) overrides:
        querymt_agent_core::delegation::model_overrides::DelegateModelOverrideStore,
    pub(crate) settings: DelegationSettings,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) routing_table: Option<Arc<dyn RoutingTable>>,
    pub(crate) profile_id: Option<String>,
    pub(crate) plugin_registry: Arc<PluginRegistry>,
    pub(crate) session_store: Arc<dyn SessionStore>,
    /// The workspace service of the runtime (the same value its members
    /// share), for the lease root and the isolation of a delegate.
    pub(crate) workspace_service: Option<Arc<querymt_agent_services::worktree::WorkspaceService>>,
}

#[async_trait]
impl Handles<SessionReconcile> for DelegationExtension {
    /// An enrich handler: its errors are logged and never fail a load.
    fn phase(&self) -> Phase {
        Phase::Enrich
    }

    async fn handle(
        &self,
        cx: &StageCx<'_>,
        stage: &SessionReconcile,
        _out: &mut <SessionReconcile as querymt_agent_core::stage::Stage>::Outcome,
    ) -> Result<(), StageError> {
        let Some(config) = cx.kernel() else {
            return Ok(());
        };
        // Not started yet: a later load closes what is stale.
        let Some(orchestrator) = self.slot.orchestrator() else {
            tracing::debug!(
                session_id = %stage.session_id,
                "delegations not reconciled: the delegation service is not started"
            );
            return Ok(());
        };
        orchestrator
            .close_exited_delegations(config, &stage.session_id)
            .await;
        Ok(())
    }
}

/// Starts and stops the delegation service of a root runtime.
pub(crate) struct DelegationExtension {
    slot: Arc<ServiceSlot>,
    gate: Arc<ServiceGate>,
    params: ServiceParams,
}

impl DelegationExtension {
    pub(crate) fn new(
        slot: Arc<ServiceSlot>,
        gate: Arc<ServiceGate>,
        params: ServiceParams,
    ) -> Self {
        Self { slot, gate, params }
    }
}

#[async_trait]
impl Extension for DelegationExtension {
    fn id(&self) -> ExtensionId {
        ExtensionId::new("delegation")
    }

    /// Delegation reaches peers through the endpoint resolver, so the mesh
    /// starts before it and stops after it.
    fn after(&self) -> Vec<After> {
        vec![After::Port(PortId::EndpointResolver)]
    }

    fn install(self: Arc<Self>, builder: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        // Closes the delegations a dead process left open, when a local
        // session is loaded.
        builder.handler::<SessionReconcile>(self);
        Ok(())
    }

    async fn start(&self, runtime: &WeakAgentRuntime) -> Result<(), ExtensionError> {
        let handle: Arc<AgentRuntime> = runtime
            .upgrade()
            .ok_or_else(|| ExtensionError::new("the runtime is gone"))?;
        let params = &self.params;
        let summarizer = match &params.settings.summary {
            Some(summary) => {
                build_summarizer(
                    summary,
                    params.plugin_registry.clone(),
                    params.session_store.clone(),
                )
                .await
            }
            None => None,
        };
        let config = &params.config;
        let mut orchestrator = DelegationOrchestrator::new(
            &handle,
            params.roster.clone(),
            &params.settings,
            params.cwd.clone(),
        )
        .with_delegate_model_overrides(params.overrides.clone())
        .with_summarizer(summarizer)
        .with_budget_pricing(config.budget_pricing())
        .with_budget_cap(config.budget_cap_usd());
        if let Some(service) = params.workspace_service.clone() {
            orchestrator = orchestrator.with_workspace_service(service);
        }
        if let Some(table) = &params.routing_table {
            orchestrator = orchestrator.with_routing_table(table.clone());
        }
        if let Some(profile_id) = &params.profile_id {
            orchestrator = orchestrator.with_profile_id(profile_id.clone());
        }
        let orchestrator = Arc::new(orchestrator);
        let listener = orchestrator.start_listening(config.event_sink.fanout());
        self.slot.install(DelegationService {
            orchestrator,
            listener,
        });
        self.gate.started.store(true, Ordering::Release);
        Ok(())
    }

    async fn stop(&self) -> Result<(), ExtensionError> {
        self.slot.stop().await;
        // Members own no members, so this recursion is one level deep.
        let members = self
            .params
            .roster
            .snapshot()
            .built_local()
            .cloned()
            .collect::<Vec<_>>();
        futures_util::future::join_all(
            members
                .into_iter()
                .map(|member| async move { Box::pin(member.shutdown()).await }),
        )
        .await;
        Ok(())
    }
}

/// The delegation service of a runtime, read through its extension state
/// (the handle keeps no field for it).
pub trait DelegationHandle {
    /// The delegation service of this runtime, if it is a root whose
    /// extensions have been started.
    fn delegation_orchestrator(&self) -> Option<Arc<DelegationOrchestrator>>;
}

impl DelegationHandle for AgentRuntime {
    fn delegation_orchestrator(&self) -> Option<Arc<DelegationOrchestrator>> {
        self.runtime_state().get::<ServiceSlot>()?.orchestrator()
    }
}
