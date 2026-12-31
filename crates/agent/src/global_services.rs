//! Application-owned services shared by all profile runtimes in a process.

mod acp;
mod config;
mod service;
#[cfg(test)]
mod tests;

pub(crate) use acp::ServicesExtension;
pub use service::{GlobalService, OperationError};

use crate::api::AgentInfra;
use futures_util::future::BoxFuture;
use futures_util::stream::{FuturesUnordered, StreamExt};
use querymt_agent_kernel::extension::WeakAgentRuntime;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// Inputs shared with a service's start factory. No profile runtime is needed.
pub struct ServiceContext {
    pub infra: AgentInfra,
    pub settings: toml::Table,
    pub services: ServiceRegistry,
}

type Start = Box<
    dyn FnOnce(ServiceContext) -> BoxFuture<'static, anyhow::Result<Arc<dyn GlobalService>>> + Send,
>;
type PendingStop = (String, BoxFuture<'static, anyhow::Result<()>>);

/// A service definition, including the operations ACP is allowed to dispatch.
pub struct ServiceRegistration {
    name: String,
    operations: Vec<String>,
    start: Start,
}

impl ServiceRegistration {
    /// Register a factory that validates its settings and starts one instance.
    /// The factory must clean up partial work before returning a start error.
    /// Start error messages are logged; do not include secret settings.
    pub fn new<F, Fut>(name: impl Into<String>, operations: Vec<String>, start: F) -> Self
    where
        F: FnOnce(ServiceContext) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<Arc<dyn GlobalService>>> + Send + 'static,
    {
        Self {
            name: name.into(),
            operations,
            start: Box::new(move |context| Box::pin(start(context))),
        }
    }
}

/// Definitions for one process. Constructing the catalog never starts services.
#[derive(Default)]
pub struct ServiceCatalog(Vec<ServiceRegistration>);

impl ServiceCatalog {
    /// Reject empty or duplicate names before starting any services.
    pub fn new(registrations: Vec<ServiceRegistration>) -> anyhow::Result<Self> {
        let mut names = HashSet::new();
        for entry in &registrations {
            anyhow::ensure!(
                !entry.name.is_empty(),
                "global service name must not be empty"
            );
            anyhow::ensure!(
                names.insert(&entry.name),
                "duplicate global service name: {}",
                entry.name
            );
        }
        Ok(Self(registrations))
    }

    /// Read application configuration once and start enabled services before `serve`.
    /// Whether `serve` succeeds or returns an error, close admission and signal every
    /// started service before polling cleanup. `teardown` shares the shutdown budget.
    pub async fn run<S, R>(
        self,
        infra: &AgentInfra,
        budget: Duration,
        state: S,
        serve: impl AsyncFnOnce(ServiceRegistry, &mut S) -> R,
        teardown: impl AsyncFnOnce(S),
    ) -> R {
        self.run_configured(infra, config::load(), budget, state, serve, teardown)
            .await
    }

    pub(crate) async fn run_configured<S, R>(
        self,
        infra: &AgentInfra,
        config: toml::Table,
        budget: Duration,
        mut state: S,
        serve: impl AsyncFnOnce(ServiceRegistry, &mut S) -> R,
        teardown: impl AsyncFnOnce(S),
    ) -> R {
        let host = self.start(infra, config).await;
        let result = serve(host.handle(), &mut state).await;
        let stops = host.begin_shutdown();
        let cleanup = async {
            tokio::join!(finish_stops(stops), teardown(state));
        };
        if tokio::time::timeout(budget, cleanup).await.is_err() {
            log::warn!(
                "Shutdown did not finish within {}s; exiting anyway",
                budget.as_secs()
            );
        }
        result
    }

    async fn start(self, infra: &AgentInfra, mut config: toml::Table) -> Host {
        let host = Host::new(&self.0);
        for registration in self.0 {
            let name = registration.name;
            let Some(entry) = config.remove(&name) else {
                continue;
            };
            let state = match config::settings(entry) {
                Ok(Some(settings)) => {
                    let context = ServiceContext {
                        infra: infra.clone(),
                        settings,
                        services: host.handle(),
                    };
                    (registration.start)(context).await.map(State::Ready)
                }
                Ok(None) => continue,
                Err(error) => Err(error),
            };
            let state = state.unwrap_or_else(|error| {
                tracing::warn!("Global service '{name}' could not start: {error:#}");
                State::Error
            });
            host.0.lock().unwrap().entries.get_mut(&name).unwrap().state = state;
        }
        for name in config.keys() {
            tracing::warn!("Ignoring configuration for unknown global service '{name}'");
        }
        host
    }
}

struct Host(Arc<Mutex<Entries>>);

impl Host {
    fn new(registrations: &[ServiceRegistration]) -> Self {
        let entries = registrations
            .iter()
            .map(|def| {
                (
                    def.name.clone(),
                    Entry {
                        public: def.operations.clone(),
                        state: State::Disabled,
                    },
                )
            })
            .collect();
        Self(Arc::new(Mutex::new(Entries {
            open: true,
            entries,
        })))
    }

    fn handle(&self) -> ServiceRegistry {
        ServiceRegistry(Arc::downgrade(&self.0))
    }

    fn begin_shutdown(&self) -> Vec<PendingStop> {
        let ready: Vec<_> = {
            let mut registry = self.0.lock().unwrap();
            registry.open = false;
            registry
                .entries
                .iter_mut()
                .filter_map(|(name, entry)| {
                    if let State::Ready(_) = entry.state
                        && let State::Ready(service) =
                            std::mem::replace(&mut entry.state, State::Disabled)
                    {
                        return Some((name.clone(), service));
                    }
                    None
                })
                .collect()
        };
        ready
            .into_iter()
            .map(|(name, service)| (name, service.stop()))
            .collect()
    }
}

async fn finish_stops(stops: Vec<PendingStop>) {
    let mut pending: FuturesUnordered<_> = stops
        .into_iter()
        .map(|(name, stop)| async move {
            if let Err(error) = stop.await {
                tracing::warn!("Global service '{name}' could not stop: {error:#}");
            }
        })
        .collect();
    while pending.next().await.is_some() {}
}

struct Entries {
    open: bool,
    entries: BTreeMap<String, Entry>,
}

struct Entry {
    public: Vec<String>,
    state: State,
}

enum State {
    Disabled,
    Ready(Arc<dyn GlobalService>),
    Error,
}

#[derive(Serialize)]
struct ServiceInfo {
    name: String,
    status: &'static str,
    operations: Vec<String>,
}

/// Non-owning process registry handle, safe to retain inside a stored service.
/// Code in a hosted runtime gets it with `runtime_state().get::<ServiceRegistry>()`;
/// an unhosted runtime has none.
#[derive(Clone)]
pub struct ServiceRegistry(Weak<Mutex<Entries>>);

/// Resolution or execution failure from a registry call.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CallError {
    #[error("unknown service")]
    UnknownService,
    #[error("service is unavailable")]
    Unavailable,
    #[error(transparent)]
    Operation(#[from] OperationError),
}

impl ServiceRegistry {
    /// Invoke an internal or public operation. A registered target that is
    /// disabled, failed, or not yet started returns [`CallError::Unavailable`].
    /// This does not start or wait for the target; startup order is not a contract.
    pub async fn call(
        &self,
        name: &str,
        operation: &str,
        input: Value,
    ) -> Result<Value, CallError> {
        Ok(self
            .resolve(name, operation, false)?
            .call(operation, input)
            .await?)
    }

    fn resolve(
        &self,
        name: &str,
        operation: &str,
        public: bool,
    ) -> Result<Arc<dyn GlobalService>, CallError> {
        let registry = self.0.upgrade().ok_or(CallError::Unavailable)?;
        let registry = registry.lock().unwrap();
        if !registry.open {
            return Err(CallError::Unavailable);
        }
        let entry = registry
            .entries
            .get(name)
            .ok_or(CallError::UnknownService)?;
        let State::Ready(service) = &entry.state else {
            return Err(CallError::Unavailable);
        };
        if public && !entry.public.iter().any(|op| op == operation) {
            return Err(OperationError::UnknownOperation.into());
        }
        Ok(service.clone())
    }

    fn runtime_started(&self, runtime: &WeakAgentRuntime) {
        let Some(registry) = self.0.upgrade() else {
            return;
        };
        let ready: Vec<_> = {
            let registry = registry.lock().unwrap();
            let states = registry.entries.values().map(|entry| &entry.state);
            states
                .filter_map(|state| match state {
                    State::Ready(service) => Some(service.clone()),
                    _ => None,
                })
                .collect()
        };
        for service in ready {
            service.runtime_started(runtime);
        }
    }

    fn list(&self) -> Vec<ServiceInfo> {
        let Some(registry) = self.0.upgrade() else {
            return Vec::new();
        };
        registry
            .lock()
            .unwrap()
            .entries
            .iter()
            .map(|(name, entry)| ServiceInfo {
                name: name.clone(),
                status: match entry.state {
                    State::Disabled => "disabled",
                    State::Ready(_) => "ready",
                    State::Error => "error",
                },
                operations: entry.public.clone(),
            })
            .collect()
    }
}
