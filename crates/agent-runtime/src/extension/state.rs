//! The state that extensions keep in the runtime they are installed in.

use super::endpoint_resolver::EndpointResolver;
use crate::agent::LocalAgentHandle;
use parking_lot::Mutex;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

type ShutdownHook = Box<dyn FnOnce(&LocalAgentHandle) + Send>;

/// One value per type, the endpoints slot and the shutdown hooks of one
/// runtime. An extension that owns state its own handlers and the runtime's
/// other code reach (the mesh keeps its attachments here) keeps it in this
/// map, keyed by the type, instead of in a field of the runtime. Shared by the
/// [`ExtensionEnv`](super::ExtensionEnv) the factories see and the handle.
#[derive(Default)]
pub struct RuntimeState {
    values: Mutex<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
    endpoints: OnceLock<Arc<dyn EndpointResolver>>,
    shutdown: Mutex<Vec<ShutdownHook>>,
}

impl RuntimeState {
    /// The value of type `T`, made by `init` on the first call. `init` must
    /// not call back into this map.
    pub fn get_or_init<T: Send + Sync + 'static>(&self, init: impl FnOnce() -> T) -> Arc<T> {
        let mut values = self.values.lock();
        let value = values
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Arc::new(init()))
            .clone();
        drop(values);
        value
            .downcast::<T>()
            .unwrap_or_else(|_| unreachable!("the map is keyed by the type"))
    }

    /// The value of type `T`, when one was made.
    #[must_use]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let value = self.values.lock().get(&TypeId::of::<T>()).cloned()?;
        value.downcast::<T>().ok()
    }

    /// Sets the resolver of sessions on other nodes that factories listed
    /// after the caller see in their [`ExtensionEnv`](super::ExtensionEnv).
    /// The first one wins.
    pub fn set_endpoints(&self, endpoints: Arc<dyn EndpointResolver>) {
        let _ = self.endpoints.set(endpoints);
    }

    /// The resolver, when an extension set one.
    #[must_use]
    pub fn endpoints(&self) -> Option<Arc<dyn EndpointResolver>> {
        self.endpoints.get().cloned()
    }

    /// Runs `hook` when the runtime shuts down, after its members and its
    /// delegation service stopped. Hooks run in registration order.
    pub fn on_shutdown(&self, hook: impl FnOnce(&LocalAgentHandle) + Send + 'static) {
        self.shutdown.lock().push(Box::new(hook));
    }

    pub(crate) fn run_shutdown(&self, handle: &LocalAgentHandle) {
        let hooks = std::mem::take(&mut *self.shutdown.lock());
        for hook in hooks {
            hook(handle);
        }
    }
}
