//! Outbound native MCP port. The connection edge owns registrations and wire routing.

use querymt_agent_core::protocol::{
    Error, McpError, McpServer, McpServerAcpId, SessionId, ToolCallId,
};
use serde_json::{Map, Value};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[async_trait::async_trait]
pub trait NativeMcpPort: Send + Sync {
    /// Check connection history without reserving any new identities.
    fn check_registrations(
        &self,
        _declarations: &[querymt_agent_core::protocol::McpServerAcp],
    ) -> Result<(), Error> {
        Ok(())
    }

    /// Admit the complete batch atomically, rechecking connection history.
    fn admit_registrations(
        &self,
        _declarations: &[querymt_agent_core::protocol::McpServerAcp],
    ) -> Result<(), Error> {
        Err(no_native_mcp_route())
    }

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

pub(crate) struct NativeCatalog {
    // These are consumed by the private ordered tool view, not peer snapshots.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the ordered native tool view is wired separately")
    )]
    pub(crate) scope: NativeMcpScope,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the ordered native tool view is wired separately")
    )]
    pub(crate) tools: Arc<[rmcp::model::Tool]>,
}

pub(crate) async fn discover_catalog(
    scope: &NativeMcpScope,
    server: &querymt_agent_core::protocol::McpServerAcp,
) -> Result<NativeCatalog, NativeMcpFailure> {
    let cancel = scope.lifetime.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let request = |method, cursor: Option<String>| {
        let params = cursor
            .into_iter()
            .map(|cursor| ("cursor".into(), cursor.into()))
            .collect();
        scope.request(
            &server.server_id,
            NativeMcpOperation {
                method,
                params,
                attribution: None,
                cancel: cancel.clone(),
                progress: None,
            },
        )
    };
    let attempt = async {
        let mut bytes_remaining = 1024 * 1024;
        let discovery = request(NativeMcpMethod::Discover, None).await?;
        check_catalog_page(&discovery, &mut bytes_remaining)?;
        let versions = discovery["supportedVersions"]
            .as_array()
            .ok_or(NativeMcpFailure::InvalidResult)?;
        if !versions.iter().all(Value::is_string)
            || !versions.iter().any(|version| version == "2026-07-28")
        {
            return Err(NativeMcpFailure::InvalidResult);
        }
        let capabilities = discovery["capabilities"]
            .as_object()
            .ok_or(NativeMcpFailure::InvalidResult)?;
        match capabilities.get("tools") {
            None => return Ok(Vec::new()),
            Some(Value::Object(_)) => {}
            Some(_) => return Err(NativeMcpFailure::InvalidResult),
        }

        let mut tools = Vec::new();
        let mut names = std::collections::HashSet::new();
        let mut cursors = std::collections::HashSet::new();
        let mut cursor = None;
        // Bound both retained catalog size and the number of round trips.
        for _ in 0..32 {
            let mut page = request(NativeMcpMethod::ListTools, cursor).await?;
            check_catalog_page(&page, &mut bytes_remaining)?;
            cursor = match page.get("nextCursor") {
                None | Some(Value::Null) => None,
                Some(Value::String(next)) if cursors.insert(next.clone()) => Some(next.clone()),
                _ => return Err(NativeMcpFailure::InvalidResult),
            };
            let entries = page
                .get_mut("tools")
                .ok_or(NativeMcpFailure::InvalidResult)?
                .take();
            for mut tool in serde_json::from_value::<Vec<rmcp::model::Tool>>(entries)
                .map_err(|_| NativeMcpFailure::InvalidResult)?
            {
                if tool.name.trim().is_empty() || !names.insert(tool.name.clone()) {
                    return Err(NativeMcpFailure::InvalidResult);
                }
                validate_catalog_schema(&tool.input_schema)?;
                if let Some(schema) = &tool.output_schema {
                    validate_catalog_schema(schema)?;
                }
                tool.meta = None;
                tools.push(tool);
            }
            if cursor.is_none() {
                return Ok(tools);
            }
        }
        Err(NativeMcpFailure::InvalidResult)
    };
    let tools = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(NativeMcpFailure::Disconnected),
        result = tokio::time::timeout(super::protocol::CLIENT_MCP_CONNECT_TIMEOUT, attempt) => {
            result.map_err(|_| NativeMcpFailure::TimedOut)??
        }
    };
    Ok(NativeCatalog {
        scope: scope.clone(),
        tools: tools.into(),
    })
}

fn check_catalog_page(value: &Value, bytes_remaining: &mut usize) -> Result<(), NativeMcpFailure> {
    fn bounded_depth(value: &Value, depth: usize) -> bool {
        depth > 0
            && match value {
                Value::Object(object) => {
                    object.values().all(|child| bounded_depth(child, depth - 1))
                }
                Value::Array(array) => array.iter().all(|child| bounded_depth(child, depth - 1)),
                _ => true,
            }
    }
    if !value.is_object()
        || !bounded_depth(value, 64)
        || value
            .get("resultType")
            .is_some_and(|kind| kind != "complete")
    {
        return Err(NativeMcpFailure::InvalidResult);
    }
    let bytes = serde_json::to_vec(value)
        .map_err(|_| NativeMcpFailure::InvalidResult)?
        .len();
    *bytes_remaining = bytes_remaining
        .checked_sub(bytes)
        .ok_or(NativeMcpFailure::Overloaded)?;
    Ok(())
}

fn validate_catalog_schema(schema: &Map<String, Value>) -> Result<(), NativeMcpFailure> {
    struct Offline;
    impl jsonschema::Retrieve for Offline {
        fn retrieve(
            &self,
            _: &jsonschema::Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            Err("external schema references are not supported".into())
        }
    }
    if schema.get("$schema").is_some_and(|dialect| {
        !matches!(
            dialect.as_str(),
            Some(
                "https://json-schema.org/draft/2020-12/schema"
                    | "https://json-schema.org/draft/2020-12/schema#"
            )
        )
    }) {
        return Err(NativeMcpFailure::InvalidResult);
    }
    let value = Value::Object(schema.clone());
    if !jsonschema::draft202012::meta::is_valid(&value) {
        return Err(NativeMcpFailure::InvalidResult);
    }
    jsonschema::draft202012::options()
        .with_retriever(Offline)
        .build(&value)
        .map(|_| ())
        .map_err(|_| NativeMcpFailure::InvalidResult)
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
    }
    Ok(())
}

pub(crate) fn check_setup_registrations(
    servers: &[McpServer],
    scope: Option<&NativeMcpScope>,
    admit: bool,
) -> Result<(), Error> {
    let declarations: Vec<_> = servers
        .iter()
        .filter_map(|server| match server {
            McpServer::Acp(native) => Some(native.clone()),
            _ => None,
        })
        .collect();
    if !declarations.is_empty() {
        let scope = scope
            .filter(|scope| scope.is_live())
            .ok_or_else(no_native_mcp_route)?;
        if admit {
            scope.port.admit_registrations(&declarations)?;
        } else {
            scope.port.check_registrations(&declarations)?;
        }
    }
    Ok(())
}
