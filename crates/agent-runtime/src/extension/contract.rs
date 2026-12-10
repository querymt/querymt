use super::builder::AgentRuntimeBuilder;
use super::error::{ExtensionError, InstallError};
use super::ids::{ExtensionId, PortId};
use crate::agent::LocalAgentHandle;
use async_trait::async_trait;
use std::sync::{Arc, Weak};

/// A weak reference to the runtime, handed to `Extension::start`. A strong
/// reference kept by an extension would be a reference cycle.
///
/// Until the handle is renamed `AgentRuntime`, it refers to
/// [`LocalAgentHandle`].
pub type WeakAgentRuntime = Weak<LocalAgentHandle>;

/// What an extension needs to be running before it starts.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum After {
    /// An extension it is built from.
    Extension(ExtensionId),
    /// A port it calls while it runs. A port nobody provides adds no
    /// constraint.
    Port(PortId),
}

/// A feature that installs its contributions in the runtime at startup.
///
/// The composition root builds it from its configuration and installs it
/// before any session exists. It contributes methods and notifications,
/// ports, stage handlers, tools and middleware through the
/// [`AgentRuntimeBuilder`]. Extensions start after what they declare in
/// [`after`](Extension::after) and stop in the reverse order.
#[async_trait]
pub trait Extension: Send + Sync + 'static {
    /// The name of the extension. Unique within a runtime.
    fn id(&self) -> ExtensionId;

    /// What must be running before this extension starts.
    fn after(&self) -> Vec<After> {
        Vec::new()
    }

    /// Registers the contributions of the extension, once.
    ///
    /// # Errors
    ///
    /// An [`InstallError`] that fails the build of the runtime.
    fn install(self: Arc<Self>, builder: &mut AgentRuntimeBuilder) -> Result<(), InstallError>;

    /// Starts the background work of the extension.
    ///
    /// # Errors
    ///
    /// An error aborts startup: the extensions already started are stopped
    /// and the error is reported.
    async fn start(&self, _runtime: &WeakAgentRuntime) -> Result<(), ExtensionError> {
        Ok(())
    }

    /// Stops the background work of the extension. Called at most once.
    ///
    /// # Errors
    ///
    /// An error is logged at warning level; the other extensions are still
    /// stopped.
    async fn stop(&self) -> Result<(), ExtensionError> {
        Ok(())
    }
}
