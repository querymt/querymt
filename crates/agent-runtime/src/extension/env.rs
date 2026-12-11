use super::contract::Extension;
use super::endpoint_resolver::EndpointResolver;
use super::state::RuntimeState;
use crate::agent::agent_config::AgentConfig;
use crate::agent::session_registry::SessionRegistry;
use crate::model_inventory::ModelInventory;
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
    /// The model inventory of the runtime, which a model source is added to.
    pub models: ModelInventory,
    /// The state extensions keep in the runtime (see [`RuntimeState`]).
    pub state: Arc<RuntimeState>,
}

impl ExtensionEnv {
    /// Whether a mesh is active: the resolver that a factory listed before
    /// this one set; `None` in a build without the mesh.
    #[must_use]
    pub fn endpoints(&self) -> Option<Arc<dyn EndpointResolver>> {
        self.state.endpoints()
    }
}

/// Builds an extension once the runtime's [`ExtensionEnv`] exists. Given to
/// `LocalAgentHandle::from_config_with`.
pub type ExtensionFactory = Box<dyn FnOnce(&ExtensionEnv) -> Arc<dyn Extension> + Send>;

/// Makes the factories of the extensions that the members of a runtime get,
/// one set per member (a factory runs once).
pub type MemberExtensions = Arc<dyn Fn() -> Vec<ExtensionFactory> + Send + Sync>;
