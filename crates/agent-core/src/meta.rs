//! ACP `_meta` namespace used by QueryMT extensions.

/// QueryMT extension namespace inside ACP's `_meta` escape hatch. Defined with
/// the shared replay projection so the agent and clients name one value.
pub use querymt_agent_protocol_types::replay::QUERYMT_META_NAMESPACE;

/// The id the client gave its prompt (`_meta.querymt.client_prompt_id`), so
/// the record of a command's outcome can name the prompt it answers.
pub fn client_prompt_id_from_meta(meta: Option<&crate::protocol::Meta>) -> Option<String> {
    meta.and_then(|meta| meta.get("querymt"))
        .and_then(serde_json::Value::as_object)
        .and_then(|querymt| querymt.get("client_prompt_id"))
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .map(ToOwned::to_owned)
}

/// `_meta.querymt.messageId` key: the id of the user message a prompt inserted.
/// Unlike the event tip it stays on the response the client receives.
pub const MESSAGE_ID_META_KEY: &str = "messageId";

/// Attach the id of the user message the prompt inserted to a prompt reply.
pub fn with_message_id(
    mut response: crate::protocol::PromptResponse,
    message_id: &str,
) -> crate::protocol::PromptResponse {
    let meta = response.meta.get_or_insert_with(crate::protocol::Meta::new);
    let namespace = meta
        .entry(QUERYMT_META_NAMESPACE.to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if let Some(namespace) = namespace.as_object_mut() {
        namespace.insert(
            MESSAGE_ID_META_KEY.to_string(),
            serde_json::Value::String(message_id.to_owned()),
        );
    }
    response
}

/// `_meta.querymt.eventTip` key: the last `session_seq` a prompt run produced.
/// It travels in the prompt reply between nodes and is consumed (removed) by
/// the transport before the response reaches the client.
pub const EVENT_TIP_META_KEY: &str = "eventTip";

/// Attach the run's event tip to a prompt reply. A tip of `0` (no events) is
/// not attached.
pub fn with_event_tip(
    mut response: crate::protocol::PromptResponse,
    tip: i64,
) -> crate::protocol::PromptResponse {
    if tip > 0 {
        let meta = response.meta.get_or_insert_with(crate::protocol::Meta::new);
        let namespace = meta
            .entry(QUERYMT_META_NAMESPACE.to_string())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if let Some(namespace) = namespace.as_object_mut() {
            namespace.insert(EVENT_TIP_META_KEY.to_string(), serde_json::json!(tip));
        }
    }
    response
}
