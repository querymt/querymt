use super::*;

pub fn format_error_chain(err: &anyhow::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    for cause in err.chain() {
        let message = cause.to_string();
        if parts.last() != Some(&message) {
            parts.push(message);
        }
    }
    parts.join(": ")
}

pub fn format_prefixed_error_chain(prefix: &str, err: &anyhow::Error) -> String {
    format!("{prefix}: {}", format_error_chain(err))
}

/// The text of an ACP error: its `data.message`, else its `Display`.
pub(crate) fn error_message_of(error: &agent_client_protocol::Error) -> String {
    error
        .data
        .as_ref()
        .and_then(|data| data.get("message"))
        .and_then(serde_json::Value::as_str)
        .map_or_else(|| error.to_string(), str::to_owned)
}

/// Helper to build an `ExtResponse` from a serializable value.
pub fn ext_json_response<T: serde::Serialize>(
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

/// The reply value of a typed method: the same serialization (and error) as
/// [`ext_json_response`], without the text round trip.
#[cfg_attr(not(feature = "plugin-loaders"), allow(dead_code))]
pub(super) fn reply_value<T: serde::Serialize>(
    value: &T,
) -> Result<serde_json::Value, agent_client_protocol::Error> {
    serde_json::to_value(value).map_err(|e| {
        agent_client_protocol::Error::from(crate::error::AgentError::Serialization(e.to_string()))
    })
}
