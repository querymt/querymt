use super::*;

pub(super) fn format_error_chain(err: &anyhow::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    for cause in err.chain() {
        let message = cause.to_string();
        if parts.last() != Some(&message) {
            parts.push(message);
        }
    }
    parts.join(": ")
}

pub(super) fn format_prefixed_error_chain(prefix: &str, err: &anyhow::Error) -> String {
    format!("{prefix}: {}", format_error_chain(err))
}

#[cfg(feature = "remote")]
pub(super) fn with_error_session_id(
    mut error: agent_client_protocol::Error,
    session_id: &str,
) -> agent_client_protocol::Error {
    let mut data = match error.data.take() {
        Some(value @ serde_json::Value::Object(_)) => value,
        Some(detail) => serde_json::json!({"message": detail}),
        None => serde_json::json!({"message": error.message}),
    };
    data["sessionId"] = serde_json::json!(session_id);
    error.data(data)
}

/// Helper to build an `ExtResponse` from a serializable value.
pub(super) fn ext_json_response<T: serde::Serialize>(
    value: &T,
) -> Result<ExtResponse, agent_client_protocol::Error> {
    let json = serde_json::to_string(value).map_err(|e| {
        agent_client_protocol::Error::from(crate::error::AgentError::Serialization(e.to_string()))
    })?;
    let raw = serde_json::value::RawValue::from_string(json).map_err(|e| {
        agent_client_protocol::Error::from(crate::error::AgentError::Serialization(e.to_string()))
    })?;
    Ok(ExtResponse::new(Arc::from(raw)))
}
