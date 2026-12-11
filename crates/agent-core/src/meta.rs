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
