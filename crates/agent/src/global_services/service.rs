use async_trait::async_trait;
use futures_util::future::BoxFuture;
use querymt_agent_kernel::extension::WeakAgentRuntime;
use serde_json::Value;

/// A running application service, with no ownership of a profile runtime.
#[async_trait]
pub trait GlobalService: Send + Sync {
    /// Handle an operation or report that it does not exist. The registry checks
    /// visibility before forwarding public calls.
    async fn call(&self, operation: &str, input: Value) -> Result<Value, OperationError>;

    /// A hosted profile runtime started; services start before any of them. Must
    /// not block. Keep only the weak handle, so profiles can still be reloaded.
    fn runtime_started(&self, _runtime: &WeakAgentRuntime) {}

    /// Request stop synchronously, then return a future that waits for cleanup.
    /// The owner signals all services before waiting on any of these futures.
    fn stop(&self) -> BoxFuture<'static, anyhow::Result<()>>;
}

/// An error from a running service. Messages are sent verbatim to ACP clients;
/// give an actionable reason, never raw internal errors, credentials or paths.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum OperationError {
    #[error("unknown operation")]
    UnknownOperation,
    #[error("{0}")]
    Rejected(String),
    #[error("{0}")]
    Failed(String),
}
