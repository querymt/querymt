//! Structured error type for the agent crate.
//!
//! Replaces 77 occurrences of raw `Error::new(-32xxx, ...)` scattered across
//! 12 files.  Every variant carries typed context and maps to a specific ACP
//! error code via the `From<AgentError> for AcpError` impl.

use agent_client_protocol::Error as AcpError;
use querymt::error::{LLMErrorPayload, ProviderErrorKind};
use querymt_remote::RemoteTransportFailure;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Structured, serializable error type for the agent crate.
///
/// Every variant carries typed context and maps to a specific ACP
/// error code via the `From<AgentError> for AcpError` impl.
#[derive(Debug, Error, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub enum AgentError {
    // --- Configuration / Setup ---
    #[error("provider is required in config")]
    ProviderRequired,

    #[error("unknown provider: {name}")]
    UnknownProvider { name: String },

    /// A model selection cannot be used as asked (recipe unknown, not downloaded ...). Maps to an
    /// invalid-params error whose data carries `error` (a stable code) and the details.
    #[error("{message}")]
    ModelSelectionRejected {
        message: String,
        data: serde_json::Value,
    },

    #[error("mesh not bootstrapped -- start with --mesh")]
    MeshNotBootstrapped,

    // --- Session lifecycle ---
    #[error("session not found: {session_id}")]
    SessionNotFound { session_id: String },

    #[error("cannot fork empty session")]
    EmptySessionFork,

    #[error("session semaphore closed")]
    SessionSemaphoreClosed,

    /// Another process on this machine holds the session's run lease.
    #[error("session is running in another process")]
    SessionRunningElsewhere { session_id: String },

    #[error("session execution timeout: {details}")]
    SessionTimeout { details: String },

    #[error("schedule not found: {schedule_public_id}")]
    ScheduleNotFound { schedule_public_id: String },

    // --- MCP / Protocol ---
    #[error("MCP {transport} server failed: {reason}")]
    McpServerFailed { transport: String, reason: String },

    /// An OAuth MCP server has no usable credentials; the user must log in
    /// with provider `mcp:<server>`.
    #[error("authorization required for MCP server {server}; log in with provider mcp:{server}")]
    McpAuthRequired { server: String },

    /// The authorization of an OAuth MCP server could not be checked (for
    /// example the authorization server is unreachable). The server is
    /// skipped; the session continues without it.
    #[error("authorization for MCP server {server} is unavailable: {reason}")]
    McpAuthUnavailable { server: String, reason: String },

    #[error("method not implemented: {method}")]
    MethodNotImplemented { method: String },

    // --- Provider / LLM ---
    #[error("provider error: {0}")]
    Provider(String),

    #[error("provider chat failed ({operation}): {reason}")]
    ProviderChat { operation: String, reason: String },

    #[error("provider request failed: {message}")]
    ProviderFailure {
        message: String,
        provider: Option<String>,
        model: Option<String>,
        retryable: bool,
        error: Box<LLMErrorPayload>,
    },

    // --- Client bridge ---
    #[error("client bridge closed")]
    ClientBridgeClosed,

    #[error("permission request cancelled")]
    PermissionCancelled,

    #[error("permission response channel dropped")]
    PermissionChannelDropped,

    #[error("workspace query response channel dropped")]
    WorkspaceQueryChannelDropped,

    // --- Remote / Mesh ---
    #[error("mesh access denied")]
    MeshAccessDenied,

    #[error("remote actor error: {0}")]
    RemoteActor(String),

    /// A remote transport failure with typed classification.
    ///
    /// Unlike [`AgentError::RemoteActor`], this variant stays machine-readable
    /// so the operation layer can make safe retry decisions (failure kind,
    /// delivery certainty) without parsing strings. Handler and provider
    /// errors are never represented as this variant.
    #[error("{0}")]
    RemoteTransport(RemoteTransportFailure),

    #[error("swarm lookup failed for '{key}': {reason}")]
    SwarmLookupFailed { key: String, reason: String },

    #[error("remote session not found: {details}")]
    RemoteSessionNotFound { details: String },

    /// The events a load needs could not be transferred from the owner in
    /// time. Retryable; never returned together with partial history.
    #[error("remote history transfer failed for session {session_id}: {message}")]
    RemoteTransferFailed { session_id: String, message: String },

    #[error("mesh admission rejected: {reason}")]
    AdmissionRejected { reason: String },

    /// The remote node does not serve a requested message: it runs an
    /// incompatible build. All mesh nodes must be upgraded together.
    #[error("remote node '{node}' must be upgraded: it runs an incompatible build")]
    RemoteNodeUpgradeRequired { node: String },

    /// A submitted interaction answer failed validation; the interaction stays pending.
    #[error("invalid interaction response: {detail}")]
    InvalidInteractionResponse { detail: String },

    #[error("turn control error: {message}")]
    TurnControl { kind: String, message: String },

    #[error("invalid prompt content: {message}")]
    InvalidPromptContent { message: String },

    /// A `session/fork` the owning node refused with a client-facing error
    /// (an invalid target or workspace option, a read-only source). The owner's
    /// ACP code, message and data travel unchanged, so a viewer reports the
    /// same error a local fork would. Nothing was created.
    #[error("fork rejected ({code}): {message}")]
    ForkRejected {
        code: i32,
        message: String,
        #[serde(default)]
        data: Option<serde_json::Value>,
    },

    #[error("session control revision conflict: expected {expected}, found {found}")]
    SessionControlRevisionConflict { expected: u64, found: u64 },

    // --- Serialization ---
    #[error("serialization error: {0}")]
    Serialization(String),

    // --- Generic internal ---
    #[error("internal error: {0}")]
    Internal(String),
}

/// Map each `AgentError` variant to the appropriate ACP error code.
///
/// | Code    | ACP meaning        | Used for                                          |
/// |---------|--------------------|---------------------------------------------------|
/// | -32601  | MethodNotFound     | `MethodNotImplemented`                            |
/// | -32002  | ResourceNotFound   | `SessionNotFound`, `RemoteSessionNotFound`, `ScheduleNotFound` |
/// | -32603  | InternalError      | everything else (replaces the old -32000 catch-all) |
const MCP_AUTH_REQUIRED_CATEGORY: &str = "mcp_auth_required";

/// The server name when `err` is an [`AgentError::McpAuthRequired`] converted
/// to ACP, so callers can recognise it without parsing messages.
pub(crate) fn mcp_auth_required_server(err: &AcpError) -> Option<&str> {
    let data = err.data.as_ref()?;
    if data.get("category")?.as_str()? != MCP_AUTH_REQUIRED_CATEGORY {
        return None;
    }
    data.get("server")?.as_str()
}

const MCP_AUTH_UNAVAILABLE_CATEGORY: &str = "mcp_auth_unavailable";

/// `(server, reason)` when `err` is an [`AgentError::McpAuthUnavailable`]
/// converted to ACP.
pub(crate) fn mcp_auth_unavailable(err: &AcpError) -> Option<(&str, &str)> {
    let data = err.data.as_ref()?;
    if data.get("category")?.as_str()? != MCP_AUTH_UNAVAILABLE_CATEGORY {
        return None;
    }
    Some((data.get("server")?.as_str()?, data.get("reason")?.as_str()?))
}

impl From<AgentError> for AcpError {
    fn from(e: AgentError) -> Self {
        if let AgentError::ProviderFailure {
            message,
            provider,
            model,
            retryable,
            error,
        } = &e
        {
            let (kind, provider_message) = provider_error_metadata(error);
            #[cfg(feature = "remote")]
            if let LLMErrorPayload::ProviderError {
                code: Some(code),
                error_type,
                ..
            } = error.as_ref()
                && let Some(details) =
                    querymt_remote::peer_access::quota::QuotaDenialDetails::from_provider_metadata(
                        code,
                        error_type.as_deref(),
                    )
            {
                let querymt_remote::peer_access::quota::QuotaDenialDetails::Limits { limits } =
                    details;
                let limits: Vec<_> = limits.into_iter().map(|limit| {
                    let mut value = serde_json::json!({"scope": limit.scope, "available_tokens": limit.available_tokens.to_string()});
                    if let Some(reset) = limit.next_reset_at
                        .and_then(|seconds| time::OffsetDateTime::from_unix_timestamp(seconds).ok())
                        .and_then(|date| date.format(&time::format_description::well_known::Rfc3339).ok())
                    {
                        value["next_reset_at"] = serde_json::json!(reset);
                    }
                    value
                }).collect();
                let data = serde_json::json!({"code": code, "category": "provider", "kind": kind, "provider": provider, "model": model, "retryable": false, "limits": limits});
                return AcpError::new(-32000, provider_message.unwrap_or_else(|| message.clone()))
                    .data(data);
            }
            return AcpError::new(-32010, "Provider request failed").data(serde_json::json!({
                "category": "provider",
                "kind": kind,
                "message": provider_message.unwrap_or_else(|| message.clone()),
                "provider": provider,
                "model": model,
                "retryable": retryable,
                "error": error,
            }));
        }
        if let AgentError::TurnControl { kind, message } = &e {
            return AcpError::new(-32602, message.clone()).data(serde_json::json!({
                "category": "turn_control",
                "kind": kind,
                "message": message,
            }));
        }
        if let AgentError::ForkRejected {
            code,
            message,
            data,
        } = &e
        {
            let error = AcpError::new(*code, message.clone());
            return match data {
                Some(data) => error.data(data.clone()),
                None => error,
            };
        }
        if let AgentError::InvalidPromptContent { message } = &e {
            return AcpError::new(-32602, message.clone()).data(serde_json::json!({
                "category": "prompt_content",
                "message": message,
            }));
        }
        if let AgentError::SessionControlRevisionConflict { expected, found } = &e {
            return AcpError::new(-32603, e.to_string()).data(serde_json::json!({
                "category": "session_control",
                "kind": "revision_conflict",
                "expected": expected,
                "found": found,
            }));
        }
        if let AgentError::RemoteNodeUpgradeRequired { node } = &e {
            return AcpError::new(-32603, e.to_string()).data(serde_json::json!({
                "category": "remote_upgrade_required",
                "node": node,
                "message": e.to_string(),
            }));
        }
        if let AgentError::RemoteTransferFailed {
            session_id,
            message,
        } = &e
        {
            return AcpError::new(-32603, e.to_string()).data(serde_json::json!({
                "category": "remote_transfer",
                "code": "remote_transfer_failed",
                "retryable": true,
                "session_id": session_id,
                "sessionId": session_id,
                "message": message,
            }));
        }
        if let AgentError::SessionRunningElsewhere { session_id } = &e {
            return AcpError::new(-32603, e.to_string()).data(serde_json::json!({
                "category": "session_running_elsewhere",
                "session_id": session_id,
                "message": e.to_string(),
            }));
        }
        if let AgentError::McpAuthRequired { server } = &e {
            return AcpError::new(-32603, e.to_string()).data(serde_json::json!({
                "category": MCP_AUTH_REQUIRED_CATEGORY,
                "server": server,
                "provider_id": format!("mcp:{server}"),
                "message": e.to_string(),
            }));
        }
        if let AgentError::McpAuthUnavailable { server, reason } = &e {
            return AcpError::new(-32603, e.to_string()).data(serde_json::json!({
                "category": MCP_AUTH_UNAVAILABLE_CATEGORY,
                "server": server,
                "reason": reason,
                "message": e.to_string(),
            }));
        }
        if let AgentError::ModelSelectionRejected { message, data } = &e {
            let mut data = data.clone();
            if let Some(object) = data.as_object_mut() {
                object.insert("message".to_string(), serde_json::json!(message));
            }
            return AcpError::invalid_params().data(data);
        }
        if let AgentError::InvalidInteractionResponse { detail } = &e {
            return AcpError::invalid_params().data(detail.clone());
        }
        if let AgentError::RemoteTransport(failure) = &e {
            return AcpError::new(-32603, e.to_string()).data(serde_json::json!({
                "category": "remote_transport",
                "kind": failure.kind,
                "delivery": failure.delivery,
                "message": failure.message,
            }));
        }

        if matches!(e, AgentError::MeshAccessDenied) {
            return AcpError::new(-32000, e.to_string())
                .data(serde_json::json!({ "code": "mesh_access_denied" }));
        }
        let code: i32 = match &e {
            AgentError::MethodNotImplemented { .. } => -32601,
            AgentError::SessionNotFound { .. }
            | AgentError::RemoteSessionNotFound { .. }
            | AgentError::ScheduleNotFound { .. } => -32002,
            _ => -32603,
        };
        AcpError::new(code, e.to_string())
    }
}

fn provider_error_metadata(error: &LLMErrorPayload) -> (Option<ProviderErrorKind>, Option<String>) {
    match error {
        LLMErrorPayload::ProviderError { message, kind, .. } => (*kind, Some(message.clone())),
        LLMErrorPayload::RateLimited { message, .. } => {
            (Some(ProviderErrorKind::RateLimited), Some(message.clone()))
        }
        LLMErrorPayload::AuthError { message } => (
            Some(ProviderErrorKind::Authentication),
            Some(message.clone()),
        ),
        LLMErrorPayload::InvalidRequest { message } => (
            Some(ProviderErrorKind::InvalidRequest),
            Some(message.clone()),
        ),
        LLMErrorPayload::NotImplemented { message } => (
            Some(ProviderErrorKind::UnsupportedOperation),
            Some(message.clone()),
        ),
        _ => (None, None),
    }
}

impl AgentError {
    #[cfg(feature = "remote")]
    pub(crate) fn is_acp_mesh_access_denied(error: &AcpError) -> bool {
        error
            .data
            .as_ref()
            .and_then(|data| data.get("code"))
            .and_then(serde_json::Value::as_str)
            == Some("mesh_access_denied")
    }

    /// Wrap a classified remote transport failure.
    pub fn from_transport_failure(failure: RemoteTransportFailure) -> Self {
        Self::RemoteTransport(failure)
    }

    /// Returns the typed transport failure when this error is one, so callers
    /// can decide about recovery/retry without parsing strings.
    pub fn transport_failure(&self) -> Option<&RemoteTransportFailure> {
        match self {
            Self::RemoteTransport(failure) => Some(failure),
            _ => None,
        }
    }
}

#[cfg(feature = "remote")]
impl From<kameo::error::Infallible> for AgentError {
    fn from(error: kameo::error::Infallible) -> Self {
        match error {}
    }
}

impl From<crate::agent::turn_control::TurnControlError> for AgentError {
    fn from(error: crate::agent::turn_control::TurnControlError) -> Self {
        Self::TurnControl {
            kind: error.kind().to_string(),
            message: error.to_string(),
        }
    }
}

impl From<crate::slash_commands::builtin::BuiltinError> for AgentError {
    fn from(error: crate::slash_commands::builtin::BuiltinError) -> Self {
        Self::InvalidPromptContent {
            message: error.to_string(),
        }
    }
}

impl From<crate::slash_commands::expander::SteeredCommandError> for AgentError {
    fn from(error: crate::slash_commands::expander::SteeredCommandError) -> Self {
        Self::InvalidPromptContent {
            message: error.to_string(),
        }
    }
}

impl From<crate::slash_commands::builtin::BuiltinError> for AcpError {
    fn from(error: crate::slash_commands::builtin::BuiltinError) -> Self {
        AgentError::from(error).into()
    }
}

impl From<querymt_agent_core::model::PromptContentError> for AgentError {
    fn from(error: querymt_agent_core::model::PromptContentError) -> Self {
        Self::InvalidPromptContent {
            message: error.to_string(),
        }
    }
}

impl From<anyhow::Error> for AgentError {
    fn from(e: anyhow::Error) -> Self {
        AgentError::Internal(e.to_string())
    }
}

impl From<serde_json::Error> for AgentError {
    fn from(e: serde_json::Error) -> Self {
        AgentError::Serialization(e.to_string())
    }
}

impl AgentError {
    pub(crate) fn is_session_control_revision_conflict(&self) -> bool {
        matches!(self, Self::SessionControlRevisionConflict { .. })
    }

    /// An owner's failed `session/fork`, as it travels to the viewer.
    ///
    /// A client-facing refusal (an invalid target or option `-32602`, a
    /// read-only source `-32600`) keeps its code, message and data, so the
    /// viewer reports what a local fork would. An internal error stays
    /// internal.
    #[cfg(feature = "remote")]
    pub(crate) fn from_fork_error(error: AcpError) -> Self {
        let code: i32 = error.code.into();
        if code == -32603 {
            AgentError::Internal(error.to_string())
        } else {
            AgentError::ForkRejected {
                code,
                message: error.message,
                data: error.data,
            }
        }
    }
}

impl From<crate::session::error::SessionError> for AgentError {
    fn from(e: crate::session::error::SessionError) -> Self {
        use crate::session::error::SessionError;
        match e {
            SessionError::SessionNotFound(id) => AgentError::SessionNotFound { session_id: id },
            SessionError::SessionControlRevisionConflict { expected, found } => {
                AgentError::SessionControlRevisionConflict { expected, found }
            }
            other => AgentError::Internal(other.to_string()),
        }
    }
}

impl From<crate::middleware::error::MiddlewareError> for AgentError {
    fn from(e: crate::middleware::error::MiddlewareError) -> Self {
        AgentError::Internal(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::ErrorCode;
    use querymt_remote::{DeliveryCertainty, RemoteTransportFailureKind};

    // ── From<AgentError> for AcpError ──────────────────────────────────────

    #[test]
    fn invalid_prompt_content_maps_to_invalid_params() {
        let error: AcpError = AgentError::InvalidPromptContent {
            message: "invalid base64 attachment data".to_string(),
        }
        .into();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    }

    #[test]
    fn fork_rejected_keeps_the_owners_code_and_data_across_the_wire() {
        // A read-only source is `-32600` with a machine-readable code; the
        // viewer must report exactly that, not an internal error.
        let owner_error = AcpError::invalid_request().data(serde_json::json!({
            "code": "owner_transferred",
            "ownerSessionId": "successor",
            "message": "session s handed its workspace to successor and is read-only",
        }));
        let rejected = AgentError::ForkRejected {
            code: owner_error.code.into(),
            message: owner_error.message.clone(),
            data: owner_error.data.clone(),
        };
        let wire = serde_json::to_string(&rejected).unwrap();
        let received: AgentError = serde_json::from_str(&wire).unwrap();

        let error: AcpError = received.into();
        assert_eq!(error.code, ErrorCode::INVALID_REQUEST);
        assert_eq!(error.message, owner_error.message);
        assert_eq!(error.data, owner_error.data);
    }

    #[cfg(feature = "remote")]
    #[test]
    fn owner_fork_errors_keep_their_code_unless_internal() {
        use crate::agent::session_materializer::ReadOnlyReason;

        for reason in [
            ReadOnlyReason::OwnerTransferred {
                owner: "successor".to_string(),
            },
            ReadOnlyReason::WorkspaceArchived {
                workspace_id: "w1".to_string(),
            },
        ] {
            let local = reason.error("s1");
            let viewer: AcpError = AgentError::from_fork_error(local.clone()).into();
            assert_eq!(viewer.code, ErrorCode::INVALID_REQUEST, "{reason:?}");
            assert_eq!(viewer.message, local.message);
            assert_eq!(viewer.data, local.data);
            assert_eq!(viewer.data.as_ref().unwrap()["code"], reason.code());
        }

        let options = AcpError::invalid_params().data(serde_json::json!({
            "code": "invalid_options",
            "message": "forking a managed session requires an independent worktree",
        }));
        let viewer: AcpError = AgentError::from_fork_error(options.clone()).into();
        assert_eq!(viewer.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(viewer.data, options.data);

        let internal = AgentError::from_fork_error(AcpError::internal_error().data("disk"));
        assert!(matches!(internal, AgentError::Internal(_)), "{internal:?}");
    }

    #[test]
    fn fork_rejected_without_data_maps_to_a_bare_error() {
        let error: AcpError = AgentError::ForkRejected {
            code: -32602,
            message: "Invalid params".to_string(),
            data: None,
        }
        .into();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert!(error.data.is_none());
    }

    #[test]
    fn session_control_revision_conflict_maps_to_internal_error() {
        let error: AcpError = AgentError::SessionControlRevisionConflict {
            expected: 30,
            found: 31,
        }
        .into();
        assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
        assert!(error.message.contains("expected 30"));
        assert!(error.message.contains("found 31"));
    }

    #[test]
    fn session_running_elsewhere_maps_to_descriptive_acp_error() {
        let acp: AcpError = AgentError::SessionRunningElsewhere {
            session_id: "s-1".to_string(),
        }
        .into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
        assert_eq!(acp.message, "session is running in another process");
        assert_eq!(
            acp.data.as_ref().and_then(|d| d.get("session_id")),
            Some(&serde_json::json!("s-1"))
        );
    }

    #[test]
    fn provider_required_maps_to_internal_error() {
        let acp: AcpError = AgentError::ProviderRequired.into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
        assert!(acp.message.contains("provider is required"));
    }

    #[test]
    fn unknown_provider_maps_to_internal_error() {
        let acp: AcpError = AgentError::UnknownProvider {
            name: "bad-llm".to_string(),
        }
        .into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
        assert!(acp.message.contains("bad-llm"));
    }

    #[test]
    fn method_not_implemented_maps_to_method_not_found() {
        let acp: AcpError = AgentError::MethodNotImplemented {
            method: "session/set_mode".to_string(),
        }
        .into();
        assert_eq!(acp.code, ErrorCode::METHOD_NOT_FOUND);
        assert!(acp.message.contains("session/set_mode"));
    }

    #[test]
    fn session_not_found_maps_to_resource_not_found() {
        let acp: AcpError = AgentError::SessionNotFound {
            session_id: "abc-123".to_string(),
        }
        .into();
        assert_eq!(acp.code, ErrorCode::RESOURCE_NOT_FOUND);
        assert!(acp.message.contains("abc-123"));
    }

    #[test]
    fn remote_session_not_found_maps_to_resource_not_found() {
        let acp: AcpError = AgentError::RemoteSessionNotFound {
            details: "DHT lookup missed".to_string(),
        }
        .into();
        assert_eq!(acp.code, ErrorCode::RESOURCE_NOT_FOUND);
        assert!(acp.message.contains("DHT lookup missed"));
    }

    #[test]
    fn session_timeout_maps_to_internal_error() {
        let acp: AcpError = AgentError::SessionTimeout {
            details: "exceeded 30s".to_string(),
        }
        .into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
        assert!(acp.message.contains("exceeded 30s"));
    }

    #[test]
    fn mcp_server_failed_maps_to_internal_error() {
        let acp: AcpError = AgentError::McpServerFailed {
            transport: "stdio".to_string(),
            reason: "process exited".to_string(),
        }
        .into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
        assert!(acp.message.contains("stdio"));
        assert!(acp.message.contains("process exited"));
    }

    #[test]
    fn provider_chat_maps_to_internal_error() {
        let acp: AcpError = AgentError::ProviderChat {
            operation: "chat_with_tools".to_string(),
            reason: "rate limit".to_string(),
        }
        .into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
        assert!(acp.message.contains("chat_with_tools"));
        assert!(acp.message.contains("rate limit"));
    }

    #[cfg(feature = "remote")]
    #[test]
    fn quota_denial_identifies_the_relevant_reset_time() {
        use querymt_remote::peer_access::quota::{LimitingQuota, QuotaError, QuotaScope};
        let scope = QuotaScope {
            provider_id: "fixture".into(),
            model_id: Some("model".into()),
        };
        let exhausted = QuotaError::Exhausted(vec![LimitingQuota {
            scope: scope.clone(),
            available_tokens: 9007199254740993,
            next_reset_at: Some(1_709_164_800),
        }]);
        let payload = exhausted.into_provider_error().to_payload();
        let wire = serde_json::to_vec(&payload).unwrap();
        let payload =
            querymt::error::LLMError::from_payload(serde_json::from_slice(&wire).unwrap())
                .to_payload();
        let acp = AcpError::from(AgentError::ProviderFailure {
            message: "provider dispatch refused".into(),
            provider: Some("fixture".into()),
            model: Some("model".into()),
            retryable: false,
            error: Box::new(payload),
        });
        assert_eq!(acp.code, ErrorCode::new(-32000));
        let data = acp.data.unwrap();
        assert_eq!(data["code"], "mesh_quota_exhausted");
        assert_eq!(
            data["limits"],
            serde_json::json!([{
                "scope": scope, "available_tokens": "9007199254740993", "next_reset_at": "2024-02-29T00:00:00Z",
            }])
        );
    }

    #[test]
    fn structured_quota_failure_maps_to_provider_acp_error() {
        let acp: AcpError = AgentError::ProviderFailure {
            message: "LLM streaming error".to_string(),
            provider: Some("codex".to_string()),
            model: Some("gpt-5.6-sol".to_string()),
            retryable: false,
            error: Box::new(LLMErrorPayload::ProviderError {
                message: "The usage limit has been reached".to_string(),
                kind: Some(ProviderErrorKind::QuotaExceeded),
                code: Some("usage_limit_reached".to_string()),
                error_type: Some("usage_limit_reached".to_string()),
                request_id: None,
                retry_after_secs: None,
            }),
        }
        .into();

        assert_eq!(acp.code, ErrorCode::new(-32010));
        assert_eq!(acp.message, "Provider request failed");
        assert_eq!(
            acp.data,
            Some(serde_json::json!({
                "category": "provider",
                "kind": "quota_exceeded",
                "message": "The usage limit has been reached",
                "provider": "codex",
                "model": "gpt-5.6-sol",
                "retryable": false,
                "error": {
                    "type": "provider_error",
                    "message": "The usage limit has been reached",
                    "kind": "quota_exceeded",
                    "code": "usage_limit_reached",
                    "error_type": "usage_limit_reached"
                }
            }))
        );
    }

    #[test]
    fn structured_unsupported_operation_maps_to_provider_acp_error() {
        let acp: AcpError = AgentError::ProviderFailure {
            message: "LLM streaming error".to_string(),
            provider: Some("openrouter".to_string()),
            model: Some("qwen/qwen3.5-122b-a10b".to_string()),
            retryable: false,
            error: Box::new(LLMErrorPayload::NotImplemented {
                message: "Streaming request construction not supported by this HTTP provider"
                    .to_string(),
            }),
        }
        .into();

        assert_eq!(acp.code, ErrorCode::new(-32010));
        assert_eq!(
            acp.data,
            Some(serde_json::json!({
                "category": "provider",
                "kind": "unsupported_operation",
                "message": "Streaming request construction not supported by this HTTP provider",
                "provider": "openrouter",
                "model": "qwen/qwen3.5-122b-a10b",
                "retryable": false,
                "error": {
                    "type": "not_implemented",
                    "message": "Streaming request construction not supported by this HTTP provider"
                }
            }))
        );
    }

    #[test]
    fn structured_auth_failure_maps_to_provider_acp_error() {
        let acp: AcpError = AgentError::ProviderFailure {
            message: "LLM provider initialization error".to_string(),
            provider: Some("groq".to_string()),
            model: Some("openai/gpt-oss-20b".to_string()),
            retryable: false,
            error: Box::new(LLMErrorPayload::AuthError {
                message: "No API key found for provider 'groq'. Set GROQ_API_KEY or run 'qmt auth login groq'"
                    .to_string(),
            }),
        }
        .into();

        assert_eq!(acp.code, ErrorCode::new(-32010));
        assert_eq!(
            acp.data,
            Some(serde_json::json!({
                "category": "provider",
                "kind": "authentication",
                "message": "No API key found for provider 'groq'. Set GROQ_API_KEY or run 'qmt auth login groq'",
                "provider": "groq",
                "model": "openai/gpt-oss-20b",
                "retryable": false,
                "error": {
                    "type": "auth_error",
                    "message": "No API key found for provider 'groq'. Set GROQ_API_KEY or run 'qmt auth login groq'"
                }
            }))
        );
    }

    #[test]
    fn client_bridge_closed_maps_to_internal_error() {
        let acp: AcpError = AgentError::ClientBridgeClosed.into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
        assert!(acp.message.contains("client bridge closed"));
    }

    #[test]
    fn permission_cancelled_maps_to_internal_error() {
        let acp: AcpError = AgentError::PermissionCancelled.into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
    }

    #[test]
    fn permission_channel_dropped_maps_to_internal_error() {
        let acp: AcpError = AgentError::PermissionChannelDropped.into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
    }

    #[test]
    fn remote_actor_maps_to_internal_error() {
        let acp: AcpError = AgentError::RemoteActor("actor dead".to_string()).into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
        assert!(acp.message.contains("actor dead"));
    }

    #[test]
    fn remote_transport_maps_to_structured_acp_error() {
        let acp: AcpError = AgentError::from_transport_failure(RemoteTransportFailure::new(
            RemoteTransportFailureKind::ConnectionClosed,
            DeliveryCertainty::Unknown,
            "connection closed",
        ))
        .into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
        assert!(acp.message.contains("connection closed"));
        assert!(acp.message.contains("kind=connection_closed"));
        assert_eq!(
            acp.data,
            Some(serde_json::json!({
                "category": "remote_transport",
                "kind": "connection_closed",
                "delivery": "unknown",
                "message": "connection closed",
            }))
        );
    }

    #[test]
    fn remote_transport_failure_accessor_roundtrips() {
        let failure = RemoteTransportFailure::new(
            RemoteTransportFailureKind::ReplyTimeout,
            DeliveryCertainty::Unknown,
            "SubmitInput timed out on remote session",
        );
        let error = AgentError::from_transport_failure(failure.clone());
        assert_eq!(error.transport_failure(), Some(&failure));
        assert!(
            AgentError::RemoteActor("x".to_string())
                .transport_failure()
                .is_none()
        );
    }

    #[test]
    fn remote_transport_serde_roundtrip() {
        let error = AgentError::from_transport_failure(RemoteTransportFailure::new(
            RemoteTransportFailureKind::ProtocolMismatch,
            DeliveryCertainty::NotDelivered,
            "bad actor type",
        ));
        let json = serde_json::to_string(&error).unwrap();
        let parsed: AgentError = serde_json::from_str(&json).unwrap();
        assert_eq!(
            parsed.transport_failure().map(|f| (f.kind, f.delivery)),
            Some((
                RemoteTransportFailureKind::ProtocolMismatch,
                DeliveryCertainty::NotDelivered
            ))
        );
    }

    #[test]
    fn swarm_lookup_failed_maps_to_internal_error() {
        let acp: AcpError = AgentError::SwarmLookupFailed {
            key: "session::abc".to_string(),
            reason: "timeout".to_string(),
        }
        .into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
        assert!(acp.message.contains("session::abc"));
    }

    #[test]
    fn empty_session_fork_maps_to_internal_error() {
        let acp: AcpError = AgentError::EmptySessionFork.into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
    }

    #[test]
    fn mesh_not_bootstrapped_maps_to_internal_error() {
        let acp: AcpError = AgentError::MeshNotBootstrapped.into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
        assert!(acp.message.contains("--mesh"));
    }

    #[test]
    fn internal_maps_to_internal_error() {
        let acp: AcpError = AgentError::Internal("oops".to_string()).into();
        assert_eq!(acp.code, ErrorCode::INTERNAL_ERROR);
        assert!(acp.message.contains("oops"));
    }

    // ── From conversions ───────────────────────────────────────────────────

    #[test]
    fn from_anyhow_error() {
        let anyhow_err = anyhow::anyhow!("something went wrong");
        let agent_err: AgentError = anyhow_err.into();
        assert!(matches!(agent_err, AgentError::Internal(_)));
        assert!(agent_err.to_string().contains("something went wrong"));
    }

    #[test]
    fn from_serde_json_error() {
        let json_err: serde_json::Error =
            serde_json::from_str::<serde_json::Value>("{ bad json").unwrap_err();
        let agent_err: AgentError = json_err.into();
        assert!(matches!(agent_err, AgentError::Serialization(_)));
    }

    #[test]
    fn from_session_error_session_not_found() {
        let session_err = crate::session::error::SessionError::SessionNotFound("xyz".to_string());
        let agent_err: AgentError = session_err.into();
        assert!(matches!(
            agent_err,
            AgentError::SessionNotFound { session_id } if session_id == "xyz"
        ));
    }

    #[test]
    fn from_session_error_other_wraps_as_internal() {
        let session_err = crate::session::error::SessionError::TaskNotFound("t-1".to_string());
        let agent_err: AgentError = session_err.into();
        assert!(matches!(agent_err, AgentError::Internal(_)));
    }

    #[test]
    fn from_session_error_revision_conflict_is_typed() {
        let session_err = crate::session::error::SessionError::SessionControlRevisionConflict {
            expected: 1,
            found: 31,
        };
        let agent_err: AgentError = session_err.into();
        assert!(matches!(
            agent_err,
            AgentError::SessionControlRevisionConflict {
                expected: 1,
                found: 31
            }
        ));
    }

    #[test]
    fn invalid_operation_conflict_text_is_not_a_typed_conflict() {
        let session_err = crate::session::error::SessionError::InvalidOperation(
            "session control revision conflict".to_string(),
        );
        let agent_err: AgentError = session_err.into();
        assert!(matches!(agent_err, AgentError::Internal(_)));
        assert!(!agent_err.is_session_control_revision_conflict());
    }

    #[test]
    fn from_middleware_error_wraps_as_internal() {
        let mw_err = crate::middleware::error::MiddlewareError::Transition("bad state".to_string());
        let agent_err: AgentError = mw_err.into();
        assert!(matches!(agent_err, AgentError::Internal(_)));
    }

    // ── Serde round-trip ───────────────────────────────────────────────────

    #[test]
    fn agent_error_serde_round_trip() {
        let original = AgentError::SessionNotFound {
            session_id: "sess-999".to_string(),
        };
        let json = serde_json::to_string(&original).expect("serialize");
        let restored: AgentError = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(original.to_string(), restored.to_string());
    }

    #[test]
    fn agent_error_provider_chat_serde_round_trip() {
        let original = AgentError::ProviderChat {
            operation: "stream".to_string(),
            reason: "context too long".to_string(),
        };
        let json = serde_json::to_string(&original).unwrap();
        let restored: AgentError = serde_json::from_str(&json).unwrap();
        assert_eq!(original.to_string(), restored.to_string());
    }

    // ── Display messages ───────────────────────────────────────────────────

    #[test]
    fn display_messages_are_human_readable() {
        assert_eq!(
            AgentError::ProviderRequired.to_string(),
            "provider is required in config"
        );
        assert_eq!(
            AgentError::MeshNotBootstrapped.to_string(),
            "mesh not bootstrapped -- start with --mesh"
        );
        assert_eq!(
            AgentError::EmptySessionFork.to_string(),
            "cannot fork empty session"
        );
        assert_eq!(
            AgentError::SessionSemaphoreClosed.to_string(),
            "session semaphore closed"
        );
        assert_eq!(
            AgentError::ClientBridgeClosed.to_string(),
            "client bridge closed"
        );
        assert_eq!(
            AgentError::PermissionCancelled.to_string(),
            "permission request cancelled"
        );
        assert_eq!(
            AgentError::PermissionChannelDropped.to_string(),
            "permission response channel dropped"
        );
    }
}
