use super::contract::Extension;
use super::endpoint_resolver::EndpointResolver;
use crate::agent::agent_config::AgentConfig;
use crate::agent::session_registry::SessionRegistry;
use std::sync::Arc;
use tokio::sync::Mutex;

/// What an extension that the composition root builds needs from the runtime
/// it is installed in, because the runtime does not exist yet when the root
/// lists its extensions.
pub struct ExtensionEnv {
    /// The configuration of the runtime.
    pub config: Arc<AgentConfig>,
    /// The sessions of the runtime.
    pub registry: Arc<Mutex<SessionRegistry>>,
    /// Whether a mesh is active; `None` in a build without the mesh.
    pub endpoints: Option<Arc<dyn EndpointResolver>>,
}

/// Builds an extension once the runtime's [`ExtensionEnv`] exists. Given to
/// `LocalAgentHandle::from_config_with`.
pub type ExtensionFactory = Box<dyn FnOnce(&ExtensionEnv) -> Arc<dyn Extension> + Send>;
