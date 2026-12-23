//! ACP `_meta` namespace used by QueryMT extensions.

/// QueryMT extension namespace inside ACP's `_meta` escape hatch. Defined with
/// the shared replay projection so the agent and clients name one value.
pub use querymt_agent_protocol_types::replay::QUERYMT_META_NAMESPACE;

use crate::events::RunOutcome;
use serde::Deserialize as _;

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

/// Set `key` in the reply's QueryMT namespace.
fn insert(response: &mut crate::protocol::PromptResponse, key: &str, value: serde_json::Value) {
    let meta = response.meta.get_or_insert_with(crate::protocol::Meta::new);
    let namespace = meta
        .entry(QUERYMT_META_NAMESPACE.to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if let Some(namespace) = namespace.as_object_mut() {
        namespace.insert(key.to_string(), value);
    }
}

/// Attach the id of the user message the prompt inserted to a prompt reply.
pub fn with_message_id(
    mut response: crate::protocol::PromptResponse,
    message_id: &str,
) -> crate::protocol::PromptResponse {
    insert(&mut response, MESSAGE_ID_META_KEY, message_id.into());
    response
}

/// `_meta.querymt.runOutcome` key: how the run ended, and the text of its last
/// reply (or of a built-in command's answer) under `text`. Like the event tip
/// it travels in the prompt reply between nodes and never reaches the client,
/// which gets the ACP stop reason.
pub const RUN_OUTCOME_META_KEY: &str = "runOutcome";

const RUN_OUTCOME_TEXT_KEY: &str = "text";

/// Attach how the run ended, and its text, to a prompt reply.
pub fn with_run_outcome(
    mut response: crate::protocol::PromptResponse,
    outcome: &RunOutcome,
    text: String,
) -> crate::protocol::PromptResponse {
    let mut value = serde_json::json!(outcome);
    value[RUN_OUTCOME_TEXT_KEY] = text.into();
    insert(&mut response, RUN_OUTCOME_META_KEY, value);
    response
}

/// How the run ended, and its text. `None` when the reply does not say, or not
/// in a way this build knows.
pub fn run_outcome(response: &crate::protocol::PromptResponse) -> Option<(RunOutcome, String)> {
    let value = response
        .meta
        .as_ref()?
        .get(QUERYMT_META_NAMESPACE)?
        .get(RUN_OUTCOME_META_KEY)?;
    let text = value.get(RUN_OUTCOME_TEXT_KEY)?.as_str()?.to_owned();
    Some((RunOutcome::deserialize(value).ok()?, text))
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
        insert(&mut response, EVENT_TIP_META_KEY, tip.into());
    }
    response
}

/// Remove and return the event tip of a prompt reply, and remove the run
/// outcome with it: both are for the nodes, not for the client. A missing (or
/// malformed) tip means "no watermark": the response is not held back.
pub fn take_event_tip(response: &mut crate::protocol::PromptResponse) -> Option<i64> {
    let meta = response.meta.as_mut()?;
    let namespace = meta.get_mut(QUERYMT_META_NAMESPACE)?.as_object_mut()?;
    namespace.remove(RUN_OUTCOME_META_KEY);
    let tip = namespace.remove(EVENT_TIP_META_KEY);
    if namespace.is_empty() {
        meta.remove(QUERYMT_META_NAMESPACE);
    }
    if meta.is_empty() {
        response.meta = None;
    }
    tip?.as_i64().filter(|tip| *tip > 0)
}
