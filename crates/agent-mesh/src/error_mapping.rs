//! The mappings of errors that travel between nodes (design D9): what the
//! kernel's `AgentError` does not need to know.

use querymt_agent_runtime::acp::protocol::Error as AcpError;
use querymt_agent_runtime::error::AgentError;

/// Whether an owner refused a request because of the caller's mesh access.
pub(crate) fn is_acp_mesh_access_denied(error: &AcpError) -> bool {
    error
        .data
        .as_ref()
        .and_then(|data| data.get("code"))
        .and_then(serde_json::Value::as_str)
        == Some("mesh_access_denied")
}

/// An owner's failed `session/fork`, as it travels to the viewer.
///
/// A client-facing refusal (an invalid target or option `-32602`, a
/// read-only source `-32600`) keeps its code, message and data, so the
/// viewer reports what a local fork would. An internal error stays
/// internal.
pub(crate) fn from_fork_error(error: AcpError) -> AgentError {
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

#[cfg(test)]
mod tests {
    use super::*;
    use querymt_agent_runtime::acp::protocol::ErrorCode;

    #[test]
    fn owner_fork_errors_keep_their_code_unless_internal() {
        use querymt_agent_runtime::agent::session_materializer::ReadOnlyReason;

        for reason in [
            ReadOnlyReason::OwnerTransferred {
                owner: "successor".to_string(),
            },
            ReadOnlyReason::WorkspaceArchived {
                workspace_id: "w1".to_string(),
            },
        ] {
            let local = reason.error("s1");
            let viewer: AcpError = from_fork_error(local.clone()).into();
            assert_eq!(viewer.code, ErrorCode::INVALID_REQUEST, "{reason:?}");
            assert_eq!(viewer.message, local.message);
            assert_eq!(viewer.data, local.data);
            assert_eq!(viewer.data.as_ref().unwrap()["code"], reason.code());
        }

        let options = AcpError::invalid_params().data(serde_json::json!({
            "code": "invalid_options",
            "message": "forking a managed session requires an independent worktree",
        }));
        let viewer: AcpError = from_fork_error(options.clone()).into();
        assert_eq!(viewer.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(viewer.data, options.data);

        let internal = from_fork_error(AcpError::internal_error().data("disk"));
        assert!(matches!(internal, AgentError::Internal(_)), "{internal:?}");
    }
}
