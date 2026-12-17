//! What a connect to a session hosted on another node answers: the result, its
//! outcome and the typed failure (design D9, `EndpointResolver`). Plain data,
//! built by the mesh and read by the kernel.

#![allow(
    missing_docs,
    reason = "types moved verbatim from the mesh's connect coordinator; their variants and fields are documented there in the code that builds them"
)]

use crate::extension::SessionEndpoint;
use crate::session::store::RemoteSessionBookmark;
use querymt_remote::RemoteTransportFailure;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteConnectOutcome {
    /// Installed attachment reused as-is; no network work performed.
    Reused,
    /// Fresh attachment installed straight from a DHT publication.
    Reattached,
    /// Fresh attachment installed after node-manager resume (the handoff
    /// branch included — it originates from a create/resume response).
    Resumed,
}

impl RemoteConnectOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reused => "reused",
            Self::Reattached => "reattached",
            Self::Resumed => "resumed",
        }
    }
}

/// Result of a successful connect attempt. `session_ref`/`bookmark` are read
/// by Phase 6/8 callers; the current ext attach migration only needs
/// success/failure and the generation (`attachment_id`).
#[derive(Debug, Clone)]
pub struct ConnectedRemoteSession {
    pub session_ref: Arc<dyn SessionEndpoint>,
    /// Attachment generation (relay actor id) installed/observed by this call.
    pub attachment_id: u64,
    /// Durable identity. `None` only when the store lookup failed on the
    /// reuse path (logged there); fresh attaches always persist first.
    pub bookmark: Option<RemoteSessionBookmark>,
    pub outcome: RemoteConnectOutcome,
}

// ── Connect error ───────────────────────────────────────────────────────

/// Typed connect failure. Codes are stable strings aligned with plan §13 so
/// later protocol plumbing does not need string matching.
#[derive(Debug)]
pub enum RemoteSessionConnectError {
    /// No durable identity (bookmark) and no node hint — nothing to connect to.
    BookmarkMissing { session_id: String },
    /// The bookmark store itself failed; refused rather than guessing.
    BookmarkLookupFailed { session_id: String, message: String },
    /// The bookmark could not be persisted before the attachment was
    /// committed; refused rather than connecting without durable identity.
    BookmarkSaveFailed { session_id: String, message: String },
    /// Local durable/actor state conflicts with a remote attachment.
    LocationConflict { session_id: String, message: String },
    /// Mesh runtime is not bootstrapped locally, so no remote work is possible.
    MeshUnavailable { node_id: String },
    /// The owner rejected this peer's access to the session.
    AccessDenied,
    /// The target node could not be contacted at all.
    NodeUnavailable {
        node_id: String,
        transport: Option<RemoteTransportFailure>,
        message: String,
    },
    /// Node was reachable but resume/handoff resolution failed.
    RecoveryFailed {
        transport: Option<RemoteTransportFailure>,
        message: String,
    },
    /// The recovery budget elapsed before a connected attachment existed.
    TimedOut { budget_ms: u64 },
    /// A candidate attachment failed the bounded control health check.
    HealthCheckFailed {
        session_id: String,
        transport: Option<RemoteTransportFailure>,
        message: String,
    },
    /// The owner's node does not serve a message the attachment needs: it
    /// runs an incompatible build. Never retried, never counted toward the
    /// cooldown, and reported to the caller as such.
    RemoteNodeUpgradeRequired { node: String },
    /// The host is reachable but explicitly reports the session does not exist
    /// there (resume-side `RemoteSessionNotFound`). Kept distinct so callers
    /// get a not-found (-32002) response, not a transient-looking failure.
    SessionNotFoundOnHost {
        session_id: String,
        node_id: String,
        message: String,
    },
    /// Recent attempts for this session failed; the caller must wait before
    /// retrying so a dead remote session cannot be hammered in a hot loop.
    CoolingDown {
        session_id: String,
        retry_after_ms: u64,
        owner_unreachable: bool,
    },
}

impl RemoteSessionConnectError {
    /// Stable machine-readable code (future protocol codes per plan §13).
    pub fn code(&self) -> &'static str {
        match self {
            Self::BookmarkMissing { .. } => "session_bookmark_missing",
            Self::BookmarkLookupFailed { .. } => "session_bookmark_lookup_failed",
            Self::BookmarkSaveFailed { .. } => "session_bookmark_save_failed",
            Self::LocationConflict { .. } => "session_location_conflict",
            Self::AccessDenied => "mesh_access_denied",
            Self::MeshUnavailable { .. } => "remote_node_unavailable",
            Self::NodeUnavailable { .. } => "remote_node_unavailable",
            Self::RecoveryFailed { .. } => "remote_recovery_failed",
            Self::TimedOut { .. } => "remote_recovery_timeout",
            Self::HealthCheckFailed { .. } => "remote_recovery_failed",
            Self::RemoteNodeUpgradeRequired { .. } => "remote_upgrade_required",
            Self::SessionNotFoundOnHost { .. } => "remote_session_not_found_on_host",
            Self::CoolingDown { .. } => "remote_connect_cooling_down",
        }
    }

    /// Whether the failure means the owner could not be reached, as opposed
    /// to the owner (or local state) giving a definite answer. A load may
    /// still be served from a local copy in the former case.
    pub fn owner_unreachable(&self) -> bool {
        match self {
            Self::MeshUnavailable { .. } | Self::TimedOut { .. } => true,
            Self::NodeUnavailable { transport, .. } => transport
                .as_ref()
                .is_none_or(RemoteTransportFailure::owner_unreachable),
            Self::RecoveryFailed { transport, .. } | Self::HealthCheckFailed { transport, .. } => {
                transport
                    .as_ref()
                    .is_some_and(RemoteTransportFailure::owner_unreachable)
            }
            Self::CoolingDown {
                owner_unreachable, ..
            } => *owner_unreachable,
            _ => false,
        }
    }

    test_support_pub! {
    /// Typed transport failure for retry/invalidation decisions (Phase 6).
    /// `None` when the failure is local/structural rather than transport.
    fn transport_failure(&self) -> Option<&RemoteTransportFailure> {
        match self {
            Self::NodeUnavailable { transport, .. }
            | Self::RecoveryFailed { transport, .. }
            | Self::HealthCheckFailed { transport, .. } => transport.as_ref(),
            _ => None,
        }
    }
    }

    test_support_pub! {
    /// Whether a caller may reasonably retry this connect attempt. Local
    /// structural errors (missing identity, conflicts) are not retriable.
    fn is_retriable(&self) -> bool {
        match self {
            Self::BookmarkMissing { .. }
            | Self::BookmarkLookupFailed { .. }
            | Self::BookmarkSaveFailed { .. }
            | Self::LocationConflict { .. }
            | Self::SessionNotFoundOnHost { .. }
            | Self::RemoteNodeUpgradeRequired { .. }
            | Self::AccessDenied => false,
            Self::MeshUnavailable { .. }
            | Self::NodeUnavailable { .. }
            | Self::RecoveryFailed { .. }
            | Self::TimedOut { .. }
            | Self::CoolingDown { .. }
            | Self::HealthCheckFailed { .. } => true,
        }
    }
    }

    pub fn to_acp_error(&self) -> agent_client_protocol::Error {
        let code = match self {
            Self::BookmarkMissing { .. }
            | Self::LocationConflict { .. }
            | Self::SessionNotFoundOnHost { .. } => -32002,
            Self::AccessDenied => -32000,
            _ => -32603,
        };
        let mut data = serde_json::json!({
            "category": "remote_session_connect",
            "code": self.code(),
            "retriable": self.is_retriable(),
            "message": self.to_string(),
        });
        match self {
            Self::BookmarkMissing { session_id }
            | Self::BookmarkLookupFailed { session_id, .. }
            | Self::BookmarkSaveFailed { session_id, .. }
            | Self::LocationConflict { session_id, .. }
            | Self::HealthCheckFailed { session_id, .. } => {
                data["session_id"] = serde_json::Value::String(session_id.clone());
            }
            Self::MeshUnavailable { node_id } | Self::NodeUnavailable { node_id, .. } => {
                data["node_id"] = serde_json::Value::String(node_id.clone());
            }
            Self::RemoteNodeUpgradeRequired { node } => {
                data["category"] = serde_json::Value::String("remote_upgrade_required".into());
                data["node"] = serde_json::Value::String(node.clone());
            }
            Self::SessionNotFoundOnHost {
                session_id,
                node_id,
                ..
            } => {
                data["session_id"] = serde_json::Value::String(session_id.clone());
                data["node_id"] = serde_json::Value::String(node_id.clone());
            }
            Self::CoolingDown {
                session_id,
                retry_after_ms,
                ..
            } => {
                data["session_id"] = serde_json::Value::String(session_id.clone());
                data["retry_after_ms"] = serde_json::Value::from(*retry_after_ms);
            }
            Self::AccessDenied | Self::RecoveryFailed { .. } | Self::TimedOut { .. } => {}
        }
        if let Some(failure) = self.transport_failure() {
            data["transport_kind"] =
                serde_json::to_value(failure.kind).unwrap_or(serde_json::Value::Null);
            data["transport_delivery"] =
                serde_json::to_value(failure.delivery).unwrap_or(serde_json::Value::Null);
        }
        agent_client_protocol::Error::new(code, self.to_string()).data(data)
    }
}

impl std::fmt::Display for RemoteSessionConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BookmarkMissing { session_id } => write!(
                f,
                "remote session '{session_id}' has no bookmark and no node hint was provided"
            ),
            Self::BookmarkLookupFailed {
                session_id,
                message,
            } => write!(
                f,
                "failed to read bookmark for remote session '{session_id}': {message}"
            ),
            Self::BookmarkSaveFailed {
                session_id,
                message,
            } => write!(
                f,
                "failed to persist bookmark for remote session '{session_id}': {message}"
            ),
            Self::LocationConflict {
                session_id,
                message,
            } => write!(
                f,
                "remote session '{session_id}' conflicts with local state: {message}"
            ),
            Self::MeshUnavailable { node_id } => write!(
                f,
                "remote mesh is not bootstrapped; cannot reach node '{node_id}'"
            ),
            Self::NodeUnavailable {
                node_id, message, ..
            } => {
                write!(f, "remote node '{node_id}' is unavailable: {message}")
            }
            Self::AccessDenied => write!(f, "mesh access denied"),
            Self::RecoveryFailed { message, .. } => {
                write!(f, "remote session recovery failed: {message}")
            }
            Self::SessionNotFoundOnHost {
                session_id,
                node_id,
                message,
            } => write!(
                f,
                "remote session '{session_id}' not found on host '{node_id}': {message}"
            ),
            Self::TimedOut { budget_ms } => write!(
                f,
                "remote session recovery exceeded the {budget_ms}ms budget"
            ),
            Self::CoolingDown {
                session_id,
                retry_after_ms,
                ..
            } => write!(
                f,
                "remote session '{session_id}' recently failed to connect; retry in {retry_after_ms}ms"
            ),
            Self::HealthCheckFailed {
                session_id,
                message,
                ..
            } => write!(
                f,
                "remote session '{session_id}' attachment failed health verification: {message}"
            ),
            Self::RemoteNodeUpgradeRequired { node } => write!(
                f,
                "remote node '{node}' must be upgraded: it runs an incompatible build"
            ),
        }
    }
}

impl std::error::Error for RemoteSessionConnectError {}
