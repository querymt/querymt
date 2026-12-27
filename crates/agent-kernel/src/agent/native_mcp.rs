//! Outbound native MCP port. The connection edge owns registrations and wire routing.

use querymt_agent_core::protocol::{
    Error, McpError, McpServer, McpServerAcpId, SessionId, ToolCallId,
};
use serde_json::{Map, Value};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[async_trait::async_trait]
pub trait NativeMcpPort: Send + Sync {
    async fn request(
        &self,
        server: &McpServerAcpId,
        operation: NativeMcpOperation,
    ) -> Result<Value, NativeMcpFailure>;
}

/// Supplied only by an initialized duplex connection, never deserialized from a request.
#[derive(Clone)]
pub struct NativeMcpScope {
    port: Arc<dyn NativeMcpPort>,
    lifetime: CancellationToken,
}

impl NativeMcpScope {
    pub fn new(port: Arc<dyn NativeMcpPort>, lifetime: CancellationToken) -> Self {
        Self { port, lifetime }
    }

    pub fn is_live(&self) -> bool {
        !self.lifetime.is_cancelled()
    }

    pub async fn request(
        &self,
        server: &McpServerAcpId,
        operation: NativeMcpOperation,
    ) -> Result<Value, NativeMcpFailure> {
        if !self.is_live() {
            return Err(NativeMcpFailure::Disconnected);
        }
        self.port.request(server, operation).await
    }
}

pub struct NativeMcpOperation {
    pub method: NativeMcpMethod,
    pub params: Map<String, Value>,
    pub attribution: Option<NativeMcpAttribution>,
    pub cancel: CancellationToken,
    pub progress: Option<tokio::sync::watch::Sender<Option<NativeMcpProgress>>>,
}

#[derive(Clone, Copy)]
pub enum NativeMcpMethod {
    Discover,
    ListTools,
    CallTool,
}

pub struct NativeMcpAttribution {
    pub session_id: SessionId,
    pub tool_call_id: Option<ToolCallId>,
}

#[derive(Clone)]
pub struct NativeMcpProgress {
    pub progress: f64,
    pub total: Option<f64>,
    pub message: Option<String>,
}

/// Transport failures and private MCP errors are not model-visible tool content.
pub enum NativeMcpFailure {
    Binding(NativeMcpBindingFailure),
    Inner(Box<McpError>),
    InvalidCarrier,
    InvalidResult,
    DuplicateOperation,
    Cancelled,
    Disconnected,
    Overloaded,
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeMcpBindingFailure {
    pub code: i32,
    pub kind: NativeMcpBindingKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeMcpBindingKind {
    InvalidParams,
    Cancelled,
    Overloaded,
    Unavailable,
    Backend,
    Unknown,
}

pub fn no_native_mcp_route() -> Error {
    Error::invalid_params()
        .data("Native MCP declarations require an initialized duplex ACP connection")
}

pub(crate) fn check_setup_route(
    servers: &[McpServer],
    scope: Option<&NativeMcpScope>,
) -> Result<(), Error> {
    if servers
        .iter()
        .any(|server| matches!(server, McpServer::Acp(_)))
    {
        if !scope.is_some_and(NativeMcpScope::is_live) {
            return Err(no_native_mcp_route());
        }
        crate::agent::mcp::validate_client_server_names(servers)?;
        let mut ids = std::collections::HashSet::new();
        for server in servers {
            if let McpServer::Acp(native) = server {
                if native.name.trim().is_empty() || native.server_id.0.is_empty() {
                    return Err(
                        Error::invalid_params().data("Invalid native MCP registration identity")
                    );
                }
                if !ids.insert(&native.server_id) {
                    return Err(Error::invalid_params().data("Duplicate native MCP registration"));
                }
            }
        }
        // Catalog materialization must be installed before a live scope can admit setup.
        return Err(Error::internal_error().data("Native MCP setup is not available"));
    }
    Ok(())
}
