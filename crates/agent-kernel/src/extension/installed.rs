use super::contract::WeakAgentRuntime;
use super::error::ExtensionError;
use super::lifecycle::Lifecycle;
use super::ports::Ports;
use super::router::Router;
use super::stage::StageTable;
use super::turn_ports::TurnPorts;
use querymt_agent_core::type_map::TypeMap;
use std::sync::Arc;

/// What a successful [`AgentRuntimeBuilder::build`](super::AgentRuntimeBuilder::build)
/// produces: the contributions of every extension, checked, and the lifecycle
/// that starts and stops them. A runtime takes it once with
/// `AgentRuntime::install_extensions`.
#[cfg_attr(
    not(any(test, feature = "test-support")),
    expect(unreachable_pub, reason = "pub for test-support users")
)]
pub struct InstalledExtensions {
    pub(super) ports: Ports,
    pub(super) stages: Arc<StageTable>,
    pub(super) turn_ports: Arc<TurnPorts>,
    pub(super) router: Router,
    lifecycle: Lifecycle,
}

impl InstalledExtensions {
    pub(super) fn new(
        ports: Ports,
        stages: Arc<StageTable>,
        router: Router,
        lifecycle: Lifecycle,
        tool_state: TypeMap,
    ) -> Self {
        let mut turn_ports = ports.turn_ports();
        turn_ports.tool_state = Arc::new(tool_state);
        Self {
            turn_ports: Arc::new(turn_ports),
            ports,
            stages,
            router,
            lifecycle,
        }
    }

    /// The handlers of the stages the extensions handle.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn stage_table(&self) -> Arc<StageTable> {
        self.stages.clone()
    }

    /// The ports the extensions provide.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn ports(&self) -> &Ports {
        &self.ports
    }

    /// The extensions in the order they start. They stop in the reverse.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub(crate) fn start_order(&self) -> Vec<super::ExtensionId> {
        self.lifecycle.start_order()
    }

    /// Starts the extensions in start order.
    ///
    /// When one fails to start, the ones already started are stopped in
    /// reverse order and the error, which names the failing extension, is
    /// returned.
    ///
    /// # Errors
    ///
    /// `ExtensionError::Start`, naming the extension that failed.
    pub(crate) async fn start(&self, runtime: &WeakAgentRuntime) -> Result<(), ExtensionError> {
        self.lifecycle.start(runtime).await
    }

    /// Stops the started extensions in the reverse of their start order,
    /// each at most once, within the deadline of each and the cap of the
    /// whole shutdown. A second call stops nothing.
    pub(crate) async fn stop(&self) {
        self.lifecycle.stop().await;
    }

    #[cfg(test)]
    pub(super) fn handles_stage<S: querymt_agent_core::stage::Stage>(&self) -> bool {
        self.stages.handles::<S>()
    }
}
