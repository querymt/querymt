//! Outbound native MCP port. The connection edge owns registrations and wire routing.

use querymt_agent_core::protocol::{
    Error, McpError, McpServer, McpServerAcpId, SessionId, ToolCallId,
};
use serde_json::{Map, Value};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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

    /// A registration's revocation signal, scoped to this port's connection.
    fn registration_lifetime(&self, _server: &McpServerAcpId) -> Option<CancellationToken> {
        None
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
    incarnation: Arc<()>,
    committed: Option<Arc<AtomicBool>>,
}

/// The edge commits this guard when it queues a successful setup response.
/// Dropping it earlier invalidates only the routes created by that setup.
#[must_use]
pub struct NativeMcpSetup {
    committed: Arc<AtomicBool>,
    lifetime: CancellationToken,
}

impl NativeMcpSetup {
    pub fn commit(self) {
        self.committed.store(true, Ordering::Release);
    }
}

impl Drop for NativeMcpSetup {
    fn drop(&mut self) {
        if !self.committed.load(Ordering::Acquire) {
            self.lifetime.cancel();
        }
    }
}

impl NativeMcpScope {
    pub fn new(port: Arc<dyn NativeMcpPort>, lifetime: CancellationToken) -> Self {
        Self {
            port,
            lifetime,
            incarnation: Arc::new(()),
            committed: None,
        }
    }

    pub fn begin_setup(&self) -> (Self, NativeMcpSetup) {
        let lifetime = self.lifetime.child_token();
        let committed = Arc::new(AtomicBool::new(false));
        (
            Self {
                lifetime: lifetime.clone(),
                committed: Some(committed.clone()),
                ..self.clone()
            },
            NativeMcpSetup {
                committed,
                lifetime,
            },
        )
    }

    pub fn is_live(&self) -> bool {
        !self.lifetime.is_cancelled()
    }

    fn is_active(&self) -> bool {
        self.is_live()
            && self
                .committed
                .as_ref()
                .is_none_or(|flag| flag.load(Ordering::Acquire))
    }

    pub(crate) fn same_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.incarnation, &other.incarnation)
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

pub(crate) struct NativeRoute {
    pub(crate) scope: NativeMcpScope,
    pub(crate) name: String,
    pub(crate) id: McpServerAcpId,
    pub(crate) lifetime: CancellationToken,
    pub(crate) attachment: Option<uuid::Uuid>,
    pub(crate) refresh: tokio::sync::Mutex<()>,
}

impl NativeRoute {
    pub(crate) fn is_active(&self) -> bool {
        self.scope.is_active() && !self.lifetime.is_cancelled()
    }
}

pub(crate) struct NativeCatalog {
    pub(crate) route: Arc<NativeRoute>,
    pub(crate) page_hints: Vec<Option<PageHint>>,
    pub(crate) tools: Vec<Arc<NativeTool>>,
}

pub(crate) struct PageHint {
    expires: tokio::time::Instant,
    scope: rmcp::model::CacheScope,
}

impl PageHint {
    fn parse(value: &Value) -> Option<Self> {
        let ttl = value.get("ttlMs")?.as_u64().filter(|ttl| *ttl > 0)?;
        let scope = serde_json::from_value(value.get("cacheScope")?.clone()).ok()?;
        let expires =
            tokio::time::Instant::now().checked_add(std::time::Duration::from_millis(ttl))?;
        Some(Self { expires, scope })
    }
}

impl NativeCatalog {
    pub(crate) fn is_fresh(&self) -> bool {
        let Some(Some(first)) = self.page_hints.first() else {
            return false;
        };
        let now = tokio::time::Instant::now();
        self.page_hints.iter().all(|page| {
            page.as_ref()
                .is_some_and(|page| page.scope == first.scope && now < page.expires)
        })
    }
}

impl Drop for NativeCatalog {
    fn drop(&mut self) {
        self.route.lifetime.cancel();
    }
}

pub(crate) struct NativeTool {
    pub(crate) route: Arc<NativeRoute>,
    pub(crate) descriptor: querymt::chat::Tool,
    pub(crate) requires_approval: bool,
    pub(crate) input_schema: jsonschema::Validator,
    pub(crate) output_definition: Option<Arc<Map<String, Value>>>,
    pub(crate) output_schema: Option<jsonschema::Validator>,
}

pub(crate) async fn discover_catalog(
    scope: &NativeMcpScope,
    server: &querymt_agent_core::protocol::McpServerAcp,
) -> Result<NativeCatalog, NativeMcpFailure> {
    discover_catalog_for(scope, server, None).await
}

pub(crate) async fn discover_catalog_for(
    scope: &NativeMcpScope,
    server: &querymt_agent_core::protocol::McpServerAcp,
    attachment: Option<uuid::Uuid>,
) -> Result<NativeCatalog, NativeMcpFailure> {
    let route = Arc::new(NativeRoute {
        scope: scope.clone(),
        attachment,
        name: server.name.clone(),
        id: server.server_id.clone(),
        lifetime: scope
            .port
            .registration_lifetime(&server.server_id)
            .as_ref()
            .unwrap_or(&scope.lifetime)
            .child_token(),
        refresh: tokio::sync::Mutex::new(()),
    });
    let (tools, page_hints) = read_catalog(&route).await?;
    Ok(NativeCatalog {
        route,
        tools,
        page_hints,
    })
}

pub(crate) async fn read_catalog(
    route: &Arc<NativeRoute>,
) -> Result<(Vec<Arc<NativeTool>>, Vec<Option<PageHint>>), NativeMcpFailure> {
    let cancel = route.lifetime.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let request = |method, cursor: Option<String>| {
        let params = cursor
            .into_iter()
            .map(|cursor| ("cursor".into(), cursor.into()))
            .collect();
        route.scope.request(
            &route.id,
            NativeMcpOperation {
                method,
                params,
                attribution: None,
                cancel: cancel.clone(),
                progress: None,
            },
        )
    };
    let mut hints = Vec::new();
    let attempt = async {
        let mut bytes_remaining = 1024 * 1024;
        let discovery = request(NativeMcpMethod::Discover, None).await?;
        check_catalog_page(&discovery, &mut bytes_remaining)?;
        hints.push(PageHint::parse(&discovery));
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
            hints.push(PageHint::parse(&page));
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
                let input_schema = build_catalog_validator(&tool.input_schema)?;
                let output_definition = tool.output_schema.clone();
                let output_schema = tool
                    .output_schema
                    .as_deref()
                    .map(build_catalog_validator)
                    .transpose()?;
                let requires_approval = tool.meta.take().is_some_and(|meta| {
                    meta.get("querymt/toolApproval").and_then(Value::as_str) == Some("everyCall")
                });
                let descriptor = querymt::chat::Tool::try_from(tool)
                    .map_err(|_| NativeMcpFailure::InvalidResult)?;
                tools.push(Arc::new(NativeTool {
                    route: route.clone(),
                    descriptor,
                    requires_approval,
                    input_schema,
                    output_definition,
                    output_schema,
                }));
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
    Ok((tools, hints))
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

pub(crate) fn build_catalog_validator(
    schema: &Map<String, Value>,
) -> Result<jsonschema::Validator, NativeMcpFailure> {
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
