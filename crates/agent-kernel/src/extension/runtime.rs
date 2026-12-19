//! The part of the runtime handle that belongs to the extension contract.

use super::error::{ExtensionError, InstallError};
use super::installed::InstalledExtensions;
use super::ports::Ports;
use super::report::ReportParts;
use super::router::{self, MethodScope, Router};
use super::stage::{StageCx, StageTable};
#[cfg(any(test, feature = "test-support"))]
use super::turn_ports::TurnPorts;
use crate::acp::protocol::Error;
use crate::agent::AgentRuntime;
use querymt_agent_core::stage::{Stage, StageError};
use querymt_agent_core::type_map::TypeMap;
use serde_json::Value;
use serde_json::value::RawValue;
use std::sync::Arc;

impl AgentRuntime {
    fn installed(&self) -> &InstalledExtensions {
        // A runtime nobody installed extensions on has the in-place
        // composition (design D14), installed on first use.
        self.extensions.get_or_init(|| {
            let installed = crate::agent::handle::ext_methods::Core::default_extensions(
                &self.profiles,
                &self.config,
                Vec::new(),
            );
            installed.router.connect_clients(self.client_notifier());
            self.session_observers
                .extend(installed.ports.session_observers());
            self.config.stages.store(installed.stages.clone());
            self.config.turn_ports.store(installed.turn_ports.clone());
            installed
        })
    }

    pub(super) fn extension_router(&self) -> &Router {
        &self.installed().router
    }

    test_support_pub! {
    /// The table the runtime raises through; `config.stages` holds the same
    /// one (`Arc::ptr_eq`).
    fn extension_stages(&self) -> Arc<StageTable> {
        self.installed().stages.clone()
    }
    }

    /// The providers of the ports the kernel reads from the config, during a
    /// turn and when a session is created, loaded or forked;
    /// `config.turn_ports` holds the same one (`Arc::ptr_eq`).
    #[cfg(any(test, feature = "test-support"))]
    pub fn extension_turn_ports(&self) -> Arc<TurnPorts> {
        self.installed().turn_ports.clone()
    }

    /// The ports of the installed extensions. A runtime without extensions
    /// has no provider for any port.
    #[must_use]
    pub fn ports(&self) -> &Ports {
        &self.installed().ports
    }

    test_support_pub! {
    /// Installs `installed` as the runtime's composition. `from_config_with` calls
    /// it with the kernel's extensions and the composition root's; that is how
    /// a composition root builds its runtime. A test calls it on a
    /// `from_config_uninstalled` runtime with a composition of its own, which
    /// has no built-in method. Done once, before any session exists.
    ///
    /// # Errors
    ///
    /// `InstallError::AlreadyInstalled` when the runtime has extensions.
    fn install_extensions(&self, installed: InstalledExtensions) -> Result<(), InstallError> {
        installed.router.connect_clients(self.client_notifier());
        // The registry calls the observers from now on; the runtime has no
        // session yet (see `from_config_with`).
        let stages = installed.stages.clone();
        let turn_ports = installed.turn_ports.clone();
        let observers = installed.ports.session_observers().to_vec();
        self.extensions
            .set(installed)
            .map_err(|_| InstallError::AlreadyInstalled)?;
        // Only an accepted composition gives the turns its handlers.
        self.config.stages.store(stages);
        self.config.turn_ports.store(turn_ports);
        self.session_observers.extend(&observers);
        Ok(())
    }
    }

    /// Starts the installed extensions in start order. When one fails the
    /// ones already started are stopped before the error is returned.
    ///
    /// # Errors
    ///
    /// `ExtensionError::Start`, naming the extension that failed.
    pub async fn start_extensions(self: &Arc<Self>) -> Result<(), ExtensionError> {
        // Without installed extensions there is nothing to start: the
        // in-place composition installed on first use has no lifecycle.
        match self.extensions.get() {
            Some(installed) => installed.start(&Arc::downgrade(self)).await,
            None => Ok(()),
        }
    }

    /// The ids of the installed extensions in the order they start (they stop
    /// in the reverse); empty for a runtime with no installed extensions.
    /// `pub` only under `test-support`, for `querymt-agent`'s
    /// `lifecycle_order_of_the_default_composition`.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn extension_start_order(&self) -> Vec<super::ExtensionId> {
        self.extensions
            .get()
            .map(|installed| installed.start_order())
            .unwrap_or_default()
    }

    /// Stops the started extensions in reverse start order. `shutdown` does
    /// this first.
    pub(crate) async fn stop_extensions(&self) {
        if let Some(installed) = self.extensions.get() {
            installed.stop().await;
        }
    }

    /// Raises stage `S` and returns what its handlers decided. With no
    /// handler the outcome is `S::Outcome::default()`.
    /// Extension API of design D2, no caller outside the kernel yet.
    ///
    /// # Errors
    ///
    /// The error of a `Decide` handler.
    pub async fn raise<S: Stage>(
        &self,
        cx: &StageCx<'_>,
        stage: S,
    ) -> Result<S::Outcome, StageError> {
        self.extension_stages().raise(cx, &stage).await
    }

    /// The extension methods that are registered and available now, in
    /// registration order.
    #[must_use]
    pub fn listed_extension_methods(&self) -> Vec<&'static str> {
        self.extension_router().listed_methods(self)
    }

    /// The extension notifications that are registered and available now,
    /// in registration order.
    #[must_use]
    pub fn listed_extension_notifications(&self) -> Vec<&'static str> {
        self.extension_router().listed_notifications(self)
    }

    /// The parts of the capabilities report that the extensions fill.
    #[must_use]
    pub fn extension_report(&self) -> ReportParts {
        self.extension_router().report_parts(self)
    }

    /// The registered methods that are about one session, in registration
    /// order (tests only).
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn session_scoped_methods(&self) -> Vec<&'static str> {
        self.extension_router().session_scoped_methods()
    }

    /// Whether the runtime's stage table has a handler of stage `S` (tests
    /// only).
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn handles_stage<S: Stage>(&self) -> bool {
        self.extension_stages().handles::<S>()
    }

    /// How often the handler of `name` was called (tests only).
    #[cfg(any(test, feature = "test-support"))]
    pub fn extension_handler_calls(&self, name: &str) -> usize {
        let reached = self.extension_router().reached.lock().unwrap();
        reached.get(name).copied().unwrap_or(0)
    }

    test_support_pub! {
    /// Where the session of a call to `name` with `params` is and whether
    /// the session is attached first, for a session-scoped method.
    #[must_use]
    fn extension_method_scope(&self, name: &str, params: &RawValue) -> Option<MethodScope> {
        self.extension_router().scope(name, params)
    }
    }

    /// Serves the extension method `name`.
    ///
    /// A name nobody registered is answered with method-not-found
    /// (`-32601`). A call to a registered method always reaches its handler,
    /// listed or not. Every call, a session-scoped one included, is served
    /// by this runtime; a handler finds the owner of a session through the
    /// `SessionHost` list port. `extras` is what the caller attaches to the
    /// call.
    ///
    /// # Errors
    ///
    /// The error of the handler, invalid-params for parameters that do not
    /// fit the method, or method-not-found.
    pub async fn call_extension_method(
        &self,
        name: &str,
        params: &RawValue,
        extras: &TypeMap,
    ) -> Result<Value, Error> {
        router::dispatch(self, name, params, extras).await
    }
}
