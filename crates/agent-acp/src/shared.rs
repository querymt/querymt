//! Shared types and functions for ACP server implementations.
//!
//! This module provides common types and utilities used by both stdio and WebSocket
//! ACP server implementations, including JSON-RPC types, event translation, and
//! RPC message handling.

use crate::snapshot_view::LoadSnapshotView;
use querymt_agent_core::events::{AgentEvent, AgentEventKind, EventEnvelope, RunOutcome};
use querymt_agent_core::replay::{
    CompactionIds, delegation_stage_update, is_todo_write_tool, pending_delegation_stage,
    stored_summary_updates, subagent_update_from_snapshot, todo_plan_of,
};
use querymt_agent_kernel::acp::protocol::AGENT_METHOD_NAMES;
use querymt_agent_kernel::acp::protocol::{
    ClientCapabilities, CompactionId, CompactionStatus, CompactionSummaryChunk, CompactionUpdate,
    ConfigOptionUpdate, Content, ContentBlock, ContentChunk, CreateElicitationRequest,
    CreateElicitationResponse, CurrentModeUpdate, ElicitationAction as AcpElicitationAction,
    ElicitationFormMode, ElicitationSchema, ElicitationSessionScope, Error, MaybeUndefined,
    MessageId, Notice, NoticeSeverity, Plan, PlanEntry, PlanId, PlanRemoved,
    RequestPermissionOutcome, SessionId, SessionInfoUpdate, SessionModeId, SessionUpdate,
    StopReason, TextContent, ToolCallContent, ToolCallId, ToolCallStatus, ToolCallUpdate,
    ToolCallUpdateFields, UsageUpdate,
};
use querymt_agent_kernel::agent::AgentRuntime as AgentHandle;
use querymt_agent_kernel::send_agent::SendAgent;
use querymt_agent_kernel::session::config_projection::SessionConfigProjection;
use querymt_agent_kernel::session::domain::ForkOrigin;
pub use querymt_agent_protocol_types::session::state_update::{
    SESSION_STATE_UPDATE_METHOD, SessionStateUpdate,
};
use querymt_agent_services::control::delegation_notifications::DelegationUpdateNotification;
use querymt_agent_services::event_fanout::EventFanout;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Weak};
use tokio::sync::{Mutex, mpsc};

/// Session subscriptions keyed by session id.
///
/// Multiple connections may subscribe to the same session so browser tabs do not
/// steal live updates from one another.
type SessionRequestLocks = Arc<Mutex<HashMap<(String, String), Weak<Mutex<()>>>>>;

#[derive(Clone, Default)]
pub struct SessionOwnerMap {
    owners: Arc<Mutex<HashMap<String, HashSet<String>>>>,
    interaction_owners: Arc<Mutex<HashMap<String, String>>>,
    request_locks: SessionRequestLocks,
}

impl SessionOwnerMap {
    /// Lock the session subscription map.
    pub async fn lock(&self) -> tokio::sync::MutexGuard<'_, HashMap<String, HashSet<String>>> {
        self.owners.lock().await
    }

    /// Live human-input requests follow the input submitter, not every observer.
    #[doc(hidden)]
    pub async fn owns_interactions(&self, session_id: &str, conn_id: &str) -> bool {
        self.interaction_owner(session_id).await.as_deref() == Some(conn_id)
    }

    #[doc(hidden)]
    pub async fn interaction_owner(&self, session_id: &str) -> Option<String> {
        let owners = self.owners.lock().await;
        let subscribers = owners.get(session_id)?;
        let mut interaction_owners = self.interaction_owners.lock().await;
        if interaction_owners
            .get(session_id)
            .is_none_or(|owner| !subscribers.contains(owner))
        {
            let Some(owner) = subscribers.iter().min() else {
                interaction_owners.remove(session_id);
                return None;
            };
            interaction_owners.insert(session_id.to_string(), owner.clone());
        }
        interaction_owners.get(session_id).cloned()
    }

    #[doc(hidden)]
    pub async fn forget_interaction_owner(&self, session_id: &str, conn_id: &str) {
        let mut owners = self.interaction_owners.lock().await;
        if owners.get(session_id).is_some_and(|owner| owner == conn_id) {
            owners.remove(session_id);
        }
    }

    async fn set_interaction_owner(&self, session_id: &str, conn_id: &str) {
        let owners = self.owners.lock().await;
        if owners
            .get(session_id)
            .is_some_and(|subscribers| subscribers.contains(conn_id))
        {
            self.interaction_owners
                .lock()
                .await
                .insert(session_id.to_string(), conn_id.to_string());
        }
    }

    async fn request_lock(&self, session_id: &str, conn_id: &str) -> Arc<Mutex<()>> {
        let key = (session_id.to_string(), conn_id.to_string());
        let mut request_locks = self.request_locks.lock().await;
        request_locks.retain(|_, request_lock| request_lock.strong_count() > 0);
        if let Some(request_lock) = request_locks.get(&key).and_then(Weak::upgrade) {
            return request_lock;
        }

        let request_lock = Arc::new(Mutex::new(()));
        request_locks.insert(key, Arc::downgrade(&request_lock));
        request_lock
    }
}

async fn subscribe_connection(
    session_owners: &SessionOwnerMap,
    session_id: String,
    conn_id: &str,
) -> bool {
    let mut owners = session_owners.lock().await;
    let inserted = owners
        .entry(session_id.clone())
        .or_default()
        .insert(conn_id.to_string());
    session_owners
        .interaction_owners
        .lock()
        .await
        .entry(session_id)
        .or_insert_with(|| conn_id.to_string());
    inserted
}

async fn unsubscribe_connection(session_owners: &SessionOwnerMap, session_id: &str, conn_id: &str) {
    let mut owners = session_owners.lock().await;
    let remove_session = owners.get_mut(session_id).is_some_and(|subscribers| {
        subscribers.remove(conn_id);
        subscribers.is_empty()
    });
    if remove_session {
        owners.remove(session_id);
    }
    session_owners
        .forget_interaction_owner(session_id, conn_id)
        .await;
}

/// Type alias for pending elicitation requests (elicitation_id -> response sender)
pub type PendingElicitationMap = querymt_agent_kernel::elicitation::PendingElicitationMap;

#[doc(hidden)]
pub fn create_elicitation_request(
    elicitation_id: &str,
    session_id: String,
    message: String,
    requested_schema: serde_json::Value,
    source: &str,
) -> Result<CreateElicitationRequest, Error> {
    let schema = serde_json::from_value::<ElicitationSchema>(requested_schema).map_err(|err| {
        Error::invalid_params().data(format!("Invalid elicitation schema: {err}"))
    })?;

    for (name, property) in &schema.properties {
        if let querymt_agent_kernel::acp::protocol::ElicitationPropertySchema::Other(other) =
            property
        {
            return Err(Error::invalid_params().data(format!(
                "Unsupported elicitation property type `{}` for property `{name}`",
                other.type_
            )));
        }
    }

    let scope = ElicitationSessionScope::new(SessionId::from(session_id));
    let mode = ElicitationFormMode::new(scope, schema);
    let mut meta = serde_json::Map::new();
    meta.insert(
        "querymt".to_string(),
        serde_json::json!({
            "elicitation_id": elicitation_id,
            "source": source,
        }),
    );

    Ok(CreateElicitationRequest::new(mode, message).meta(meta))
}

pub(crate) fn convert_elicitation_response(
    response: CreateElicitationResponse,
) -> Result<querymt_agent_kernel::elicitation::ElicitationResponse, Error> {
    let (action, content) = match response.action {
        AcpElicitationAction::Accept(accepted) => {
            let content = accepted
                .content
                .map(serde_json::to_value)
                .transpose()
                .map_err(Error::into_internal_error)?;
            (
                querymt_agent_kernel::elicitation::ElicitationAction::Accept,
                content,
            )
        }
        AcpElicitationAction::Decline => (
            querymt_agent_kernel::elicitation::ElicitationAction::Decline,
            None,
        ),
        AcpElicitationAction::Cancel => (
            querymt_agent_kernel::elicitation::ElicitationAction::Cancel,
            None,
        ),
        _ => {
            return Err(Error::invalid_params().data("Unsupported elicitation response action"));
        }
    };

    Ok(querymt_agent_kernel::elicitation::ElicitationResponse { action, content })
}

/// Convert a client's `session/request_permission` response into the answer
/// carried by a pending permission interaction.
///
/// Only an explicitly selected option is an answer. A client-side `cancelled`
/// outcome is not a decision (`Ok(None)`: the delivery ends, the request stays
/// pending) and anything unparseable is an error handled as undelivered.
#[doc(hidden)]
pub fn convert_permission_response_value(
    value: serde_json::Value,
) -> Result<Option<querymt_agent_kernel::elicitation::ElicitationResponse>, Error> {
    let response: querymt_agent_kernel::acp::protocol::RequestPermissionResponse =
        serde_json::from_value(value).map_err(|err| {
            Error::invalid_params().data(format!("Invalid permission response: {err}"))
        })?;
    match response.outcome {
        RequestPermissionOutcome::Selected(selected) => Ok(Some(
            querymt_agent_kernel::elicitation::ElicitationResponse::permission_selected(
                selected.option_id.0.as_ref(),
            ),
        )),
        RequestPermissionOutcome::Cancelled => Ok(None),
        _ => Err(Error::invalid_params().data("Unsupported permission outcome")),
    }
}

#[doc(hidden)]
pub fn convert_elicitation_response_value(
    value: serde_json::Value,
) -> Result<querymt_agent_kernel::elicitation::ElicitationResponse, Error> {
    let response = serde_json::from_value(value).map_err(|err| {
        Error::invalid_params().data(format!("Invalid elicitation response: {err}"))
    })?;
    convert_elicitation_response(response)
}

/// JSON-RPC 2.0 method call envelope for both requests and notifications.
#[derive(Deserialize)]
pub struct RpcMessage {
    #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
    #[allow(dead_code, reason = "unused in some build configs")]
    pub jsonrpc: String,
    pub method: String,
    pub params: serde_json::Value,
    pub id: Option<serde_json::Value>,
}

/// JSON-RPC 2.0 response structure
#[derive(Serialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<serde_json::Value>,
    pub id: serde_json::Value,
}

pub struct RpcDispatchOutput {
    pub notifications: Vec<serde_json::Value>,
    pub response: Option<RpcResponse>,
    /// When true the transport must send `notifications` before `response`.
    ///
    /// Only `session/load` sets this: its notifications carry the replayed
    /// history, and the client needs that content before its load promise
    /// resolves so replay is never misapplied as live traffic.
    pub notify_before_response: bool,
    /// Set when a `session/load` answered: the live events it held back are
    /// released once the transport has sent the response.
    #[doc(hidden)]
    pub load_release: Option<(crate::delivery::LoadHold, Option<crate::delivery::LoadCut>)>,
}

impl RpcDispatchOutput {
    /// Whether the transport should send the response ahead of the queued
    /// notifications.
    pub(crate) fn response_precedes_notifications(&self) -> bool {
        !self.notify_before_response
    }
}

/// Dispatch one JSON-RPC method call and forward all resulting wire messages.
///
/// Transports spawn this helper for each inbound call so a long-running request
/// cannot prevent a later notification, such as `session/cancel`, from running.
/// The dispatched work intentionally outlives a client connection; sessions are
/// owned by the agent runtime rather than a transport connection.
pub(crate) async fn dispatch_rpc_message<S: SendAgent>(
    agent: Arc<S>,
    session_owners: SessionOwnerMap,
    pending_elicitations: PendingElicitationMap,
    conn_id: String,
    request: RpcMessage,
    tx: mpsc::Sender<String>,
) {
    dispatch_rpc_message_with_context(
        RpcDispatchState {
            agent,
            session_owners,
            pending_elicitations,
            conn_id,
            tx,
        },
        request,
        RpcDispatchContext::default(),
    )
    .await;
}

#[derive(Clone)]
#[doc(hidden)]
pub struct RpcDispatchState<S> {
    pub agent: Arc<S>,
    pub session_owners: SessionOwnerMap,
    pub pending_elicitations: PendingElicitationMap,
    pub conn_id: String,
    pub tx: mpsc::Sender<String>,
}

#[doc(hidden)]
pub async fn dispatch_rpc_message_with_context<S: SendAgent>(
    state: RpcDispatchState<S>,
    request: RpcMessage,
    context: RpcDispatchContext,
) {
    let RpcDispatchState {
        agent,
        session_owners,
        pending_elicitations,
        conn_id,
        tx,
    } = state;
    let output = handle_rpc_message_with_context(
        agent.as_ref(),
        &session_owners,
        &pending_elicitations,
        &conn_id,
        request,
        context,
    )
    .await;

    let response_precedes_notifications = output.response_precedes_notifications();
    let RpcDispatchOutput {
        notifications,
        mut response,
        load_release,
        ..
    } = output;

    // A `session/load` returns historical `session/update` notifications that
    // the client must apply before (or together with) the response, so the
    // replay has to be delivered first. Other methods keep the original
    // respond-then-notify ordering so the client can bind the session before
    // catalog updates arrive.
    if response_precedes_notifications && let Some(response) = response.take() {
        match serde_json::to_string(&response) {
            Ok(json) => {
                if tx.send(json).await.is_err() {
                    return;
                }
            }
            Err(err) => log::warn!("Failed to serialize JSON-RPC response: {}", err),
        }
    }

    for notification in notifications {
        let json = match serde_json::to_string(&notification) {
            Ok(json) => json,
            Err(err) => {
                log::warn!("Failed to serialize JSON-RPC notification: {}", err);
                continue;
            }
        };
        if tx.send(json).await.is_err() {
            return;
        }
    }

    if let Some(response) = response {
        match serde_json::to_string(&response) {
            Ok(json) => {
                let _ = tx.send(json).await;
            }
            Err(err) => log::warn!("Failed to serialize JSON-RPC response: {}", err),
        }
    }

    // The response is queued: the held live events follow it.
    if let Some((hold, cut)) = load_release {
        match agent.local() {
            Some(local) => hold.release_with(cut, local.config.event_sink.fanout()),
            None => hold.release(cut.unwrap_or_default(), None),
        }
    }
}

#[derive(Clone, Default)]
pub struct RpcDispatchContext {
    pub session_hooks: Option<Arc<dyn AcpSessionHooks>>,
    pub session_bridge: Option<querymt_agent_kernel::acp::client_bridge::ClientBridgeSender>,
    pub elicitation_recovery: Option<crate::elicitation_recovery::ElicitationRecoveryRegistry>,
    /// The connection's live translator. On successful initialization the
    /// negotiated client capabilities are parsed into it so Preview session
    /// updates stay scoped to this connection.
    pub translator: Option<Arc<std::sync::Mutex<AcpLiveEventTranslator>>>,
    /// The connection's session-load preferences. On successful initialization
    /// the negotiated client capabilities are parsed into it so the
    /// snapshot-vs-replay choice stays scoped to this connection.
    pub session_load: Option<Arc<std::sync::Mutex<AcpSessionLoadPreferences>>>,
    /// The connection's delivery position. `session/prompt` waits on it so the
    /// response follows the session updates the prompt produced.
    pub delivery: Option<Arc<crate::delivery::ConnectionDelivery>>,
}

impl RpcDispatchContext {
    /// Reads whether this connection asked to hydrate history from the load
    /// snapshot instead of historical `session/update` replay.
    ///
    /// Absent state (for example in unit-test contexts) means standard ACP
    /// replay, because a client that never advertised the capability must not
    /// silently lose its history.
    pub(crate) fn prefers_snapshot_history(&self) -> bool {
        self.session_load
            .as_ref()
            .and_then(|preferences| preferences.lock().ok().map(|guard| guard.snapshot_history))
            .unwrap_or(false)
    }

    /// The Preview session-update capabilities this connection negotiated;
    /// none when the context has no translator.
    pub(crate) fn session_update_capabilities(&self) -> AcpSessionUpdateCapabilities {
        self.translator
            .as_ref()
            .map(|translator| {
                translator
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .capabilities()
            })
            .unwrap_or_default()
    }
}

/// True for the `invalid_params` "unknown session" errors raised when a session id is not
/// live in any registry.
fn is_unknown_session_error(error: &Error) -> bool {
    if error.code != agent_client_protocol::ErrorCode::INVALID_PARAMS {
        return false;
    }
    match error.data.as_ref() {
        Some(serde_json::Value::String(message)) => message.starts_with("unknown session"),
        Some(data) => data
            .get("message")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|message| message.starts_with("unknown session")),
        None => false,
    }
}

async fn attach_rpc_session<S: SendAgent>(
    agent: &S,
    session_owners: &SessionOwnerMap,
    conn_id: &str,
    context: &RpcDispatchContext,
    session_id: &str,
    bridge_required: bool,
) -> Result<bool, Error> {
    let request_lock = session_owners.request_lock(session_id, conn_id).await;
    let _request_guard = request_lock.lock().await;
    attach_rpc_session_locked(
        agent,
        session_owners,
        conn_id,
        context,
        session_id,
        bridge_required,
    )
    .await
}

async fn attach_rpc_session_locked<S: SendAgent>(
    agent: &S,
    session_owners: &SessionOwnerMap,
    conn_id: &str,
    context: &RpcDispatchContext,
    session_id: &str,
    bridge_required: bool,
) -> Result<bool, Error> {
    let connection_state = context
        .session_bridge
        .as_ref()
        .and_then(querymt_agent_kernel::acp::client_bridge::ClientBridgeSender::connection_state);
    let _attachment_guard = match connection_state.as_ref() {
        Some(state) => Some(state.lock_attachment().await),
        None => None,
    };
    if connection_state
        .as_ref()
        .is_some_and(|state| !state.is_active())
    {
        return if bridge_required {
            Err(Error::from(
                querymt_agent_kernel::error::AgentError::ClientBridgeClosed,
            ))
        } else {
            Ok(false)
        };
    }

    let ownership_inserted =
        subscribe_connection(session_owners, session_id.to_string(), conn_id).await;
    let Some(local_agent) = agent.local() else {
        if bridge_required {
            session_owners
                .set_interaction_owner(session_id, conn_id)
                .await;
        }
        return Ok(ownership_inserted);
    };
    let recovered = if ownership_inserted && let Some(translator) = context.translator.as_ref() {
        restore_session_history(local_agent, session_id, translator).await
    } else {
        Vec::new()
    };
    if let Some(bridge) = context.session_bridge.as_ref()
        && let Err(error) = local_agent
            .set_session_bridge(session_id, bridge.clone())
            .await
    {
        if bridge_required {
            if ownership_inserted {
                unsubscribe_connection(session_owners, session_id, conn_id).await;
            }
            return Err(error);
        }
        if is_unknown_session_error(&error) {
            log::debug!("Session {session_id} is not materialized; skipping ACP bridge attach");
        } else {
            log::warn!("Failed to attach ACP bridge for session {session_id}: {error}");
        }
    }
    if let Some(hooks) = context.session_hooks.as_ref()
        && let Err(error) = hooks.on_session_attached(local_agent, session_id).await
    {
        if ownership_inserted {
            unsubscribe_connection(session_owners, session_id, conn_id).await;
        }
        return Err(error);
    }
    if bridge_required {
        session_owners
            .set_interaction_owner(session_id, conn_id)
            .await;
        if let Some(recovery) = context.elicitation_recovery.as_ref() {
            recovery
                .authorize_live_owner(session_owners, conn_id, session_id, local_agent)
                .await;
        }
    }
    if let Some(bridge) = context.session_bridge.as_ref()
        && let Err(error) = send_recovered_delegations(bridge, recovered).await
    {
        if ownership_inserted {
            unsubscribe_connection(session_owners, session_id, conn_id).await;
        }
        return Err(error);
    }
    Ok(ownership_inserted)
}

pub(crate) async fn send_recovered_delegations(
    bridge: &querymt_agent_kernel::acp::client_bridge::ClientBridgeSender,
    updates: Vec<DelegationUpdateNotification>,
) -> Result<(), Error> {
    for update in updates {
        let params =
            serde_json::value::to_raw_value(&update).map_err(Error::into_internal_error)?;
        bridge
            .notify_ext(querymt_agent_kernel::acp::protocol::ExtNotification::new(
                QMT_NOTIFICATION_DELEGATION_UPDATE,
                Arc::from(params),
            ))
            .await?;
    }
    Ok(())
}

/// A session's events for history restore/replay. Remote sessions read the
/// local journal (after the sync barrier) instead of downloading the owner's
/// stream again.
pub(crate) async fn session_events(
    agent: &AgentHandle,
    session_id: &str,
    session_ref: &std::sync::Arc<dyn querymt_agent_kernel::extension::SessionEndpoint>,
) -> Result<Vec<AgentEvent>, Error> {
    if let Some(endpoints) = agent.ports().endpoint_resolver()
        && let Some(events) = endpoints
            .remote_session_events(agent, session_id, session_ref)
            .await
            .map_err(Error::from)?
    {
        return Ok(events);
    }
    session_ref.get_event_stream().await
}

/// Tell a connection's translator which run a just-loaded session is in, so
/// the state sent after the load and the run id on later updates are right.
///
/// The snapshot's runtime status names the run when the load carries one;
/// otherwise the session's actor is asked. A session without a run (or one
/// whose actor is not reachable here) is seeded as idle.
pub(crate) async fn seed_loaded_run_state(
    agent: &AgentHandle,
    session_id: &str,
    snapshot: Option<&LoadSnapshotView>,
    translator: &Arc<std::sync::Mutex<AcpLiveEventTranslator>>,
) {
    let from_snapshot = snapshot.map(|snapshot| snapshot.active_run_id.clone());
    let session_ref = agent.owned_session_ref(session_id).await;
    let run_id = match from_snapshot {
        Some(run_id) => run_id,
        None => match &session_ref {
            Some(session_ref) => session_ref
                .get_runtime_status()
                .await
                .ok()
                .and_then(|status| status.active_run_id),
            None => None,
        },
    };
    let waiting = match (&run_id, &session_ref) {
        (Some(_), Some(session_ref)) => session_ref
            .list_pending_interactions(None)
            .await
            .map(|pending| !pending.is_empty())
            .unwrap_or(false),
        _ => false,
    };
    translator
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .seed_run_state(session_id, run_id, waiting);
}

/// Seeds a connection's translator from a `session/load` response: the run
/// state (when the agent is local), the configuration options, the usage,
/// delegation and compaction state of the history and what the snapshot
/// reported about delegations.
///
/// `snapshot` is the view of `response`'s snapshot, read once by the caller
/// (it also takes the load's cut from it). When it carries no event list and
/// the agent is local, the history is read from the agent instead
/// ([`restore_session_history`]), so every load path seeds the same way.
///
/// Returns the delegation updates that history recovered.
pub(crate) async fn seed_translator_from_load(
    local_agent: Option<&AgentHandle>,
    session_id: &str,
    response: &querymt_agent_kernel::acp::protocol::LoadSessionResponse,
    snapshot: Option<&LoadSnapshotView>,
    translator: &Arc<std::sync::Mutex<AcpLiveEventTranslator>>,
) -> Vec<DelegationUpdateNotification> {
    if let Some(local_agent) = local_agent {
        seed_loaded_run_state(local_agent, session_id, snapshot, translator).await;
    }
    let seeded = {
        let mut translator = translator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(options) = response.config_options.as_ref() {
            translator.seed_config_options(session_id, options);
        }
        snapshot.and_then(|snapshot| translator.seed_history_from_snapshot(session_id, snapshot))
    };
    let recovered = match (seeded, local_agent) {
        (Some(recovered), _) => recovered,
        (None, Some(local_agent)) => {
            restore_session_history(local_agent, session_id, translator).await
        }
        (None, None) => Vec::new(),
    };
    if let Some(snapshot) = snapshot {
        translator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .seed_load_delegations(session_id, snapshot);
    }
    recovered
}

pub(crate) async fn restore_session_history(
    agent: &AgentHandle,
    session_id: &str,
    translator: &Arc<std::sync::Mutex<AcpLiveEventTranslator>>,
) -> Vec<DelegationUpdateNotification> {
    let needs_config = translator
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .config
        .get(session_id)
        .is_none_or(|config| config.snapshot().is_none());
    if needs_config {
        match agent
            .session_config_options(
                Some(session_id),
                querymt_agent_kernel::agent::core::AgentMode::Build,
                None,
            )
            .await
        {
            Ok(options) => translator
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .seed_config_options(session_id, &options),
            Err(error) if is_unknown_session_error(&error) => {
                // Status probes (e.g. runtimeState) may name sessions that are stored but
                // not materialized; that is expected and not worth a warning.
                tracing::debug!(session.id = %session_id, %error, "session not materialized; skipping ACP configuration restore")
            }
            Err(error) => {
                tracing::warn!(session.id = %session_id, %error, "failed to restore ACP configuration")
            }
        }
    }
    if translator
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .usage
        .get(session_id)
        .is_some_and(|usage| usage.history_loaded)
    {
        return Vec::new();
    }
    let Some(session_ref) = agent.owned_session_ref(session_id).await else {
        return Vec::new();
    };
    let events = session_events(agent, session_id, &session_ref).await;
    match events {
        Ok(events) => translator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .seed_history(session_id, &events),
        Err(error) => {
            tracing::warn!(session.id = %session_id, %error, "failed to restore ACP usage totals");
            translator
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .usage
                .entry(session_id.to_owned())
                .or_default()
                .partial = true;
            Vec::new()
        }
    }
}

#[async_trait::async_trait]
pub trait AcpSessionHooks: Send + Sync {
    async fn on_session_attached(
        &self,
        _agent: &AgentHandle,
        _session_id: &str,
    ) -> Result<(), Error> {
        Ok(())
    }

    async fn on_session_loaded(
        &self,
        _agent: &AgentHandle,
        _session_id: &str,
        _response: &mut serde_json::Value,
    ) -> Result<(), Error> {
        Ok(())
    }

    async fn on_remote_session_attached(
        &self,
        _agent: &AgentHandle,
        _session_id: &str,
        _response: &mut serde_json::Value,
    ) -> Result<(), Error> {
        Ok(())
    }
}

pub use querymt_agent_protocol_types::names::*;

fn ext_notification(method: &str, params: serde_json::Value) -> serde_json::Value {
    // Built by hand so `params` is moved into the envelope; `json!` would
    // serialize it again from a reference.
    let mut envelope = serde_json::Map::with_capacity(3);
    envelope.insert("jsonrpc".to_owned(), "2.0".into());
    envelope.insert("method".to_owned(), method.into());
    envelope.insert("params".to_owned(), params);
    serde_json::Value::Object(envelope)
}

/// JSON-RPC notification for a run state update.
pub fn state_update_notification(update: &SessionStateUpdate) -> serde_json::Value {
    ext_notification(
        SESSION_STATE_UPDATE_METHOD,
        serde_json::to_value(update).unwrap_or(serde_json::Value::Null),
    )
}

pub fn mesh_nodes_changed_notification(peer_id: &str, change: &str) -> serde_json::Value {
    ext_notification(
        QMT_NOTIFICATION_MESH_NODES_CHANGED,
        serde_json::to_value(
            querymt_agent_protocol_types::mesh_notifications::MeshNodesChangedNotification {
                peer_id: peer_id.to_string(),
                change: change.to_string(),
            },
        )
        .expect("serialize mesh nodes changed notification"),
    )
}

pub fn mesh_joined_notification(peer_id: &str, transport: &str) -> serde_json::Value {
    ext_notification(
        QMT_NOTIFICATION_MESH_JOINED,
        serde_json::to_value(
            querymt_agent_protocol_types::mesh_notifications::MeshJoinedNotification {
                peer_id: peer_id.to_string(),
                transport: transport.to_string(),
            },
        )
        .expect("serialize mesh joined notification"),
    )
}

pub fn mesh_peer_expired_notification(peer_id: &str) -> serde_json::Value {
    ext_notification(
        QMT_NOTIFICATION_MESH_PEER_EXPIRED,
        serde_json::to_value(
            querymt_agent_protocol_types::mesh_notifications::MeshPeerExpiredNotification {
                peer_id: peer_id.to_string(),
            },
        )
        .expect("serialize mesh peer expired notification"),
    )
}

/// Session notification: MCP server `server_name` needs a login with
/// `provider_id` (`mcp:<server>`).
///
/// `error` is present when authorization could not be checked at all (the
/// server was skipped, and logging in may not help until that is fixed).
pub fn mcp_auth_required_notification(
    session_id: &str,
    server_name: &str,
    provider_id: &str,
    error: Option<&str>,
    kind: querymt_agent_core::events::SkippedMcpKind,
) -> serde_json::Value {
    let params = querymt_agent_kernel::control::notifications::McpAuthRequiredNotification {
        version: querymt_agent_kernel::control::notifications::MCP_AUTH_REQUIRED_VERSION,
        session_id: session_id.to_string(),
        server_name: server_name.to_string(),
        provider_id: provider_id.to_string(),
        error: error.map(str::to_string),
        kind,
    };
    ext_notification(
        QMT_NOTIFICATION_MCP_AUTH_REQUIRED,
        serde_json::to_value(params).expect("serialize mcp auth required notification"),
    )
}

/// `querymt/session/toolsChanged`: a hint to read `querymt/session/tools` again.
pub fn tools_changed_notification(session_id: &str) -> serde_json::Value {
    ext_notification(
        QMT_NOTIFICATION_TOOLS_CHANGED,
        serde_json::to_value(
            querymt_agent_kernel::control::tool_inventory::ToolsChangedNotification {
                session_id: session_id.to_string(),
            },
        )
        .expect("serialize tools changed notification"),
    )
}

pub fn delegate_models_changed_notification(
    session_id: &str,
    revision: Option<u64>,
) -> serde_json::Value {
    ext_notification(
        QMT_NOTIFICATION_DELEGATE_MODELS_CHANGED,
        serde_json::to_value(
            querymt_agent_kernel::control::delegate_models::DelegateModelsChangedNotification {
                version: querymt_agent_kernel::control::delegate_models::DELEGATE_MODELS_VERSION,
                session_id: session_id.to_owned(),
                revision: revision.into(),
            },
        )
        .expect("serialize delegate models changed notification"),
    )
}

#[doc(hidden)]
pub async fn current_session_observations(
    agent: &AgentHandle,
    session_ids: &[String],
    fanout: &Arc<EventFanout>,
) -> (Vec<serde_json::Value>, Vec<DelegationUpdateNotification>) {
    let runtimes = agent.observe_session_runtimes(session_ids).await;
    let mut notifications = Vec::with_capacity(runtimes.len());
    for (session_id, runtime) in runtimes {
        notifications.push(ext_notification(
            QMT_NOTIFICATION_RUNTIME_CHANGED,
            serde_json::json!({"version": 1, "session_id": session_id, "runtime": runtime}),
        ));
    }
    // Include historical cleanup tombstones: live-only refresh would leave a lost stage stuck busy.
    let updates = fanout.delegation_snapshots(session_ids);
    (notifications, updates)
}

/// Plan updates, as `(session id, update)`, that bring a lagged connection's
/// view of `session_ids` in line with the stored plans. Lag can drop the
/// ephemeral rewind hint, which no journal recovery brings back; the stored
/// plan is always current. Yields nothing when the store cannot report plans.
pub async fn reconcile_session_plans(
    agent: &AgentHandle,
    session_ids: &[String],
    translator: &Arc<std::sync::Mutex<AcpLiveEventTranslator>>,
) -> Vec<(String, SessionUpdate)> {
    let Some(view_store) = agent.config.storage.view_store() else {
        return Vec::new();
    };
    let mut stored = match view_store.get_session_todo_plans(session_ids).await {
        Ok(stored) => stored,
        Err(error) => {
            tracing::debug!(%error, "cannot reconcile todo plans after lag");
            return Vec::new();
        }
    };
    let mut translator = translator
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut updates = Vec::new();
    for session_id in session_ids {
        let plan = stored.remove(session_id).unwrap_or_default();
        updates.extend(
            translator
                .reconcile_todo_plan(session_id, plan)
                .into_iter()
                .map(|update| (session_id.clone(), update)),
        );
    }
    updates
}

pub fn delegation_update_notification(
    payload: querymt_agent_services::control::delegation_notifications::DelegationUpdateNotification,
) -> serde_json::Value {
    ext_notification(
        QMT_NOTIFICATION_DELEGATION_UPDATE,
        serde_json::to_value(payload).expect("serialize delegation update notification"),
    )
}

pub fn input_state_from_event(
    event: &EventEnvelope,
) -> Option<querymt_agent_kernel::control::notifications::SessionInputStateNotification> {
    use querymt_agent_kernel::control::notifications::{
        SESSION_INPUT_STATE_VERSION, SessionInputDelivery, SessionInputState,
        SessionInputStateNotification,
    };

    let mut notification = SessionInputStateNotification {
        version: SESSION_INPUT_STATE_VERSION,
        session_id: event.session_id().to_owned(),
        input_id: String::new(),
        delivery: SessionInputDelivery::Steer,
        state: SessionInputState::Accepted,
        run_id: None,
        position: None,
        boundary: None,
        reason: None,
        latency_ms: None,
    };
    match event.kind() {
        AgentEventKind::SteeringAccepted {
            run_id,
            input_id,
            position,
            ..
        } => {
            notification.input_id.clone_from(input_id);
            notification.run_id = Some(run_id.clone());
            notification.position = Some(*position);
        }
        AgentEventKind::SteeringApplied {
            run_id,
            input_id,
            boundary,
            latency_ms,
        } => {
            notification.input_id.clone_from(input_id);
            notification.state = SessionInputState::Applied;
            notification.run_id = Some(run_id.clone());
            notification.boundary = Some(boundary.clone());
            notification.latency_ms = Some(*latency_ms);
        }
        AgentEventKind::SteeringDiscarded {
            run_id,
            input_id,
            reason,
        } => {
            notification.input_id.clone_from(input_id);
            notification.state = SessionInputState::Discarded;
            notification.run_id = Some(run_id.clone());
            notification.reason = Some(reason.clone());
        }
        AgentEventKind::InputQueued {
            input_id, position, ..
        } => {
            notification.input_id.clone_from(input_id);
            notification.delivery = SessionInputDelivery::Queue;
            notification.state = SessionInputState::Queued;
            notification.position = Some(*position);
        }
        AgentEventKind::QueuedInputStarted { input_id, run_id } => {
            notification.input_id.clone_from(input_id);
            notification.delivery = SessionInputDelivery::Queue;
            notification.state = SessionInputState::Started;
            notification.run_id = Some(run_id.clone());
        }
        AgentEventKind::QueuedInputDiscarded { input_id, reason } => {
            notification.input_id.clone_from(input_id);
            notification.delivery = SessionInputDelivery::Queue;
            notification.state = SessionInputState::Discarded;
            notification.reason = Some(reason.clone());
        }
        _ => return None,
    }
    Some(notification)
}

pub fn input_state_notification(event: &EventEnvelope) -> Option<serde_json::Value> {
    let payload = input_state_from_event(event)?;
    Some(ext_notification(
        QMT_NOTIFICATION_INPUT_STATE,
        serde_json::to_value(payload).expect("serialize session input state notification"),
    ))
}

/// The QueryMT extension method name as the agent's `ext_method` handler
/// matches it: without the leading `_` that ACP puts on extension methods.
///
/// ACP clients send `_querymt/...` and the SDK hands the extension request to
/// the agent with that underscore intact, so every transport has to normalize
/// before it calls `ext_method`.
pub(crate) fn normalize_querymt_ext_method(method: &str) -> &str {
    method.strip_prefix('_').unwrap_or(method)
}

/// `req` with a `_querymt/...` method renamed to the name the agent's
/// `ext_method` handler matches. Other extension namespaces pass through.
pub(crate) fn normalize_querymt_ext_request(
    mut req: querymt_agent_kernel::acp::protocol::ExtRequest,
) -> querymt_agent_kernel::acp::protocol::ExtRequest {
    let normalized = normalize_querymt_ext_method(&req.method);
    if normalized.starts_with("querymt/") && normalized.len() != req.method.len() {
        req.method = std::sync::Arc::from(normalized);
    }
    req
}

/// The session a remote attach request left attached to this connection, if any.
///
/// `attachSession` names it in the request; `createSession` names it in the
/// response, and only when that create attached (`attached: false` creates a
/// session that exists on the owner host only).
pub(crate) fn remote_attached_session_id(
    method: &str,
    params: &serde_json::Value,
    response: &serde_json::Value,
) -> Option<String> {
    match normalize_querymt_ext_method(method) {
        "querymt/remote/attachSession" => {
            // The mesh's `AttachRemoteSessionRequest`: both ids are strings.
            string_field(params, "node_id")?;
            string_field(params, "session_id").map(str::to_owned)
        }
        "querymt/remote/createSession"
            if response
                .get("attached")
                .and_then(serde_json::Value::as_bool)
                != Some(false) =>
        {
            querymt_session_id_from_response(method, response)
        }
        _ => None,
    }
}

fn string_field<'a>(value: &'a serde_json::Value, name: &str) -> Option<&'a str> {
    value.get(name)?.as_str()
}

fn querymt_session_id_from_response(method: &str, value: &serde_json::Value) -> Option<String> {
    match normalize_querymt_ext_method(method) {
        "querymt/remote/createSession" => {
            // The mesh's `RemoteSessionAttachInfo`.
            string_field(value, "node_id")?;
            value.get("attached")?.as_bool()?;
            value.get("config_options")?.as_array()?;
            string_field(value, "session_id").map(str::to_owned)
        }
        _ => None,
    }
}

pub fn event_envelopes_to_notifications<I>(events: I) -> Vec<serde_json::Value>
where
    I: IntoIterator<Item = EventEnvelope>,
{
    events
        .into_iter()
        .filter_map(|event| translate_replay_event_to_notification(&event))
        .collect()
}

/// One block of a user message as a `user_message_chunk`, stamped with the
/// record of the slash command the message came from, when it did.
fn user_prompt_update(
    message_id: &str,
    client_prompt_id: Option<&str>,
    block: ContentBlock,
    slash_command: Option<&querymt_agent_core::events::SlashCommandRecord>,
) -> SessionUpdate {
    let mut update =
        SessionUpdate::UserMessageChunk(user_prompt_chunk(message_id, client_prompt_id, block));
    if let Some(record) = slash_command {
        querymt_agent_core::replay::stamp_slash_command(&mut update, record, None);
    }
    update
}

pub fn replay_agent_events_to_session_notifications<I>(
    session_id: &str,
    events: I,
) -> Vec<querymt_agent_kernel::acp::protocol::SessionNotification>
where
    I: IntoIterator<Item = AgentEvent>,
{
    replay_agent_events_with_user_prompts(session_id, events, &HashMap::new())
}

fn user_prompt_chunk(
    message_id: &str,
    client_prompt_id: Option<&str>,
    block: ContentBlock,
) -> ContentChunk {
    let chunk = ContentChunk::new(block).message_id(MessageId::from(message_id.to_string()));
    match client_prompt_id {
        Some(client_prompt_id) => chunk.meta(serde_json::Map::from_iter([(
            "querymt".to_string(),
            serde_json::json!({"client_prompt_id": client_prompt_id}),
        )])),
        None => chunk,
    }
}

pub fn replay_agent_events_with_user_prompts<I>(
    session_id: &str,
    events: I,
    user_prompts: &HashMap<String, Vec<ContentBlock>>,
) -> Vec<querymt_agent_kernel::acp::protocol::SessionNotification>
where
    I: IntoIterator<Item = AgentEvent>,
{
    replay_agent_events_materialized(
        session_id,
        events,
        user_prompts,
        &AcpSessionUpdateCapabilities::default(),
    )
}

/// Most problems a skill problem notice lists in its description.
const SKILL_NOTICE_MAX_LISTED: usize = 10;

/// The notice announcing the skill problems of a session's workspace.
///
/// The title states the count and the description lists at most
/// [`SKILL_NOTICE_MAX_LISTED`] problems as `<path>: <message>`, then how many
/// more there are, so a client that ignores `_meta` still shows them. The
/// complete list is in `_meta.querymt.skillProblems`. A list that became empty
/// is an `info` notice with an empty array, which lets a client clear it.
fn skill_problems_notice(problems: &[querymt_agent_core::events::SkillProblemInfo]) -> Notice {
    let (severity, title, description) = if problems.is_empty() {
        (
            NoticeSeverity::Info,
            "Skill problems resolved".to_string(),
            None,
        )
    } else {
        let mut lines: Vec<String> = problems
            .iter()
            .take(SKILL_NOTICE_MAX_LISTED)
            .map(|problem| format!("{}: {}", problem.path, problem.message))
            .collect();
        if problems.len() > SKILL_NOTICE_MAX_LISTED {
            lines.push(format!(
                "and {} more",
                problems.len() - SKILL_NOTICE_MAX_LISTED
            ));
        }
        let title = match problems.len() {
            1 => "1 skill problem".to_string(),
            count => format!("{count} skill problems"),
        };
        (NoticeSeverity::Warning, title, Some(lines.join("\n")))
    };
    let meta = querymt_agent_kernel::acp::protocol::Meta::from_iter([(
        QUERYMT_META_NAMESPACE.to_string(),
        serde_json::json!({
            querymt_agent_core::replay::SKILL_PROBLEMS_META_KEY: problems,
        }),
    )]);
    Notice::new(severity, title)
        .description(description)
        .meta(meta)
}

/// Notice title naming why a run stopped.
fn stop_notice_title(stop_type: querymt_agent_core::events::StopType) -> &'static str {
    use querymt_agent_core::events::StopType;
    match stop_type {
        StopType::ModelTokenLimit => "Output token limit reached",
        StopType::StepLimit => "Step limit reached",
        StopType::TurnLimit => "Turn limit reached",
        StopType::PriceLimit => "Cost limit reached",
        StopType::ContextThreshold => "Context limit reached",
        StopType::ContentFilter => "Request declined",
        StopType::DelegationBlocked => "Delegation blocked",
        StopType::Other => "Run stopped",
    }
}

/// Notice title for one output-limit recovery step, e.g.
/// "Output limit hit; retrying at 128000 tokens (1)".
fn output_limit_recovery_title(
    action: querymt_agent_core::events::OutputLimitRecoveryAction,
    attempt: u32,
    from: Option<u32>,
    to: Option<u32>,
) -> String {
    use querymt_agent_core::events::OutputLimitRecoveryAction;
    match (action, to) {
        (OutputLimitRecoveryAction::Escalate, Some(to)) => {
            format!("Output limit hit; retrying at {to} tokens")
        }
        (OutputLimitRecoveryAction::Escalate, None) => "Output limit hit; retrying".to_owned(),
        (OutputLimitRecoveryAction::Continue, _) => match from {
            Some(from) => {
                format!("Output limit hit at {from} tokens; continuing (attempt {attempt})")
            }
            None => format!("Output limit hit; continuing (attempt {attempt})"),
        },
    }
}

/// Projects replayed session history with materialized state.
///
/// Durable session-update state (configuration, metadata, usage, the current
/// todo plan, and terminal compactions) is folded before notifications are
/// created, so replay emits only current state with stable identities. Notices,
/// historical compaction summary chunks, and obsolete in-progress compaction
/// states are never replayed; Preview variants are gated by the connection's
/// capability snapshot.
pub fn replay_agent_events_materialized<I>(
    session_id: &str,
    events: I,
    user_prompts: &HashMap<String, Vec<ContentBlock>>,
    capabilities: &AcpSessionUpdateCapabilities,
) -> Vec<querymt_agent_kernel::acp::protocol::SessionNotification>
where
    I: IntoIterator<Item = AgentEvent>,
{
    replay_agent_events_with_title(session_id, events, user_prompts, *capabilities, None)
}

pub(crate) fn replay_agent_events_with_title<I>(
    session_id: &str,
    events: I,
    user_prompts: &HashMap<String, Vec<ContentBlock>>,
    capabilities: AcpSessionUpdateCapabilities,
    title: Option<querymt_agent_core::session::store::SessionTitle>,
) -> Vec<querymt_agent_kernel::acp::protocol::SessionNotification>
where
    I: IntoIterator<Item = AgentEvent>,
{
    let events: Vec<AgentEvent> = events.into_iter().collect();
    let mut materialized = materialize_replay_state(&events, capabilities);
    let mut notifications = Vec::new();
    let session = querymt_agent_kernel::acp::protocol::SessionId::from(session_id.to_string());
    let push = |update: SessionUpdate, notifications: &mut Vec<_>| {
        notifications.push(
            querymt_agent_kernel::acp::protocol::SessionNotification::new(session.clone(), update),
        );
    };

    // 1. Latest current mode and configuration snapshot.
    if let Some(mode) = materialized.mode {
        push(
            SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(SessionModeId::from(
                mode.as_str().to_string(),
            ))),
            &mut notifications,
        );
    }
    if let Some(options) = materialized.config.snapshot() {
        push(
            SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(options)),
            &mut notifications,
        );
    }

    // 2. Folded session metadata patch state.
    if materialized.metadata_touched {
        if let Some(title) = title {
            materialized.metadata_title = Some(title.title);
            materialized.metadata_updated_at = Some(title.updated_at);
        }
        let mut update = SessionInfoUpdate::new();
        if let Some(title) = materialized.metadata_title {
            update.title = match title {
                Some(title) => MaybeUndefined::Value(title),
                None => MaybeUndefined::Null,
            };
        }
        if let Some(updated_at) = materialized.metadata_updated_at {
            update.updated_at = MaybeUndefined::Value(updated_at);
        }
        push(SessionUpdate::SessionInfoUpdate(update), &mut notifications);
    }

    // 3. Latest valid usage snapshot.
    // Without a reliable context measurement/limit pair, accounting is still
    // delivered through the metadata-only fallback.
    let usage_update = materialized
        .usage_used
        .and_then(|used| materialized.usage.usage_update(used));
    if let Some(update) = usage_update {
        push(SessionUpdate::UsageUpdate(update), &mut notifications);
    } else if let Some(update) = materialized.usage.accounting_only_update() {
        push(update, &mut notifications);
    }

    // 4. Current todo plan (retained only when non-empty).
    if let Some(entries) = materialized.todo_entries
        && !entries.is_empty()
    {
        if capabilities.plan_operations {
            push(
                querymt_agent_core::replay::todo_plan_update(entries),
                &mut notifications,
            );
        } else {
            push(SessionUpdate::Plan(Plan::new(entries)), &mut notifications);
        }
    }

    // 4b. The latest subagent state of every child the history delegated
    // to, one update per child, ahead of the history that references it.
    let subagents = if capabilities.subagents {
        querymt_agent_services::control::delegation_notifications::delegation_updates_from_events(
            &events,
        )
        .into_iter()
        .filter(|snapshot| snapshot.child_session_id.is_some())
        .collect()
    } else {
        Vec::new()
    };
    for update in subagents.iter().filter_map(subagent_update_from_snapshot) {
        push(SessionUpdate::SubagentUpdate(update), &mut notifications);
    }

    // 5. Historical conversation/tool content in order. A compaction's
    // terminal state (original identity, final summary; chunks and in-progress
    // states are omitted) is sent where its terminal event happened, so a
    // client places it in the timeline where it occurred.
    // The run an event belongs to is the enclosing `RunStarted`; updates carry
    // its id as live updates do.
    let mut current_run: Option<String> = None;
    // Cursors of the replayed window only (`events` is the window), each
    // announced once, derived by the rules every cursor producer shares. A
    // compaction cursor follows a compaction update, which only a client that
    // advertised `compaction` was sent.
    let mut cursors = querymt_agent_core::replay::CursorTracker::new(capabilities.compaction);
    for event in events {
        let cursor_entities = if capabilities.cursors {
            cursors.observe(event.seq, &event.kind)
        } else {
            Vec::new()
        };
        if let AgentEventKind::RunStarted { run_id, .. } = &event.kind {
            current_run = Some(run_id.clone());
        }
        let started_tool_call = match &event.kind {
            AgentEventKind::ToolCallStart { tool_call_id, .. } => Some(tool_call_id.clone()),
            _ => None,
        };
        let unsuccessful_delegation = match &event.kind {
            AgentEventKind::DelegationFailed { delegation_id, .. }
            | AgentEventKind::DelegationCancelled { delegation_id, .. } => {
                Some(delegation_id.clone())
            }
            _ => None,
        };
        let ends_run = matches!(&event.kind, AgentEventKind::RunCompleted { .. });
        let structured_updates = match &event.kind {
            AgentEventKind::PromptReceived {
                message_id: Some(message_id),
                slash_command,
                ..
            } => user_prompts.get(message_id).map(|blocks| {
                blocks
                    .iter()
                    .cloned()
                    .map(|block| {
                        user_prompt_update(message_id, None, block, slash_command.as_ref())
                    })
                    .collect::<Vec<_>>()
            }),
            _ => None,
        };
        let seq = event.seq;
        // A plan-operations client already received the materialized
        // `plan_update` (step 4); the history pass must not follow it with a
        // legacy `plan` from the same todowrite.
        let repeats_materialized_plan = capabilities.plan_operations
            && matches!(
                &event.kind,
                AgentEventKind::ToolCallStart { tool_name, .. } if is_todo_write_tool(tool_name)
            );
        let updates = if repeats_materialized_plan {
            Vec::new()
        } else {
            structured_updates.unwrap_or_else(|| {
                let envelope = EventEnvelope::from(event);
                translate_replay_event_to_updates(&envelope)
            })
        };
        for mut update in updates {
            if let Some(run_id) = &current_run {
                querymt_agent_core::replay::stamp_run_id(&mut update, run_id);
            }
            push(update, &mut notifications);
        }
        // A failed or cancelled delegation fails its delegate tool call where
        // the journal recorded the outcome, after the call's own end.
        if let Some(delegation_id) = unsuccessful_delegation {
            for snapshot in subagents
                .iter()
                .filter(|snapshot| snapshot.delegation_id == delegation_id)
            {
                if let Some(outcome) = delegation_outcome_update(snapshot) {
                    push(outcome, &mut notifications);
                }
            }
        }
        // A delegate tool call points at its child right after it starts,
        // where the live stream sends the reference once the child exists.
        if let Some(tool_call_id) = started_tool_call {
            for snapshot in subagents
                .iter()
                .filter(|snapshot| snapshot.tool_call_id.as_deref() == Some(&tool_call_id))
            {
                if let Some(child) = snapshot.child_session_id.as_deref() {
                    push(
                        session_reference_update(&tool_call_id, child),
                        &mut notifications,
                    );
                }
            }
        }
        if capabilities.compaction {
            for terminal in materialized.compactions.iter().filter(|t| t.seq == seq) {
                let mut update =
                    CompactionUpdate::new(terminal.id.clone(), terminal.status.clone());
                if let Some(summary) = &terminal.summary {
                    update = update.summary(Some(vec![ContentBlock::Text(TextContent::new(
                        summary.clone(),
                    ))]));
                }
                if let Some(error) = &terminal.error {
                    update = update.error(error.clone());
                }
                let mut update = SessionUpdate::CompactionUpdate(update);
                querymt_agent_core::replay::stamp_compaction_tokens(
                    &mut update,
                    terminal.tokens_before,
                    terminal.tokens_after,
                );
                if let Some(record) = &terminal.slash_command {
                    querymt_agent_core::replay::stamp_slash_command(&mut update, record, None);
                }
                if let Some(run_id) = &current_run {
                    querymt_agent_core::replay::stamp_run_id(&mut update, run_id);
                }
                push(update, &mut notifications);
            }
        }
        // Cursors follow the updates of the entity that introduced them.
        for entity in cursor_entities {
            push(
                querymt_agent_core::replay::cursor_update(&entity),
                &mut notifications,
            );
        }
        if ends_run {
            current_run = None;
        }
    }

    notifications
}

/// Final folded state of one compaction entity.
struct ReplayCompactionTerminal {
    id: CompactionId,
    /// The event that settled it; the update is sent at that position.
    seq: i64,
    status: CompactionStatus,
    summary: Option<String>,
    error: Option<String>,
    /// `_meta.querymt.compaction` counts, as the live updates carry them.
    tokens_before: Option<u64>,
    tokens_after: Option<u64>,
    /// The `/compact` invocation that started it, when one did.
    slash_command: Option<querymt_agent_core::events::SlashCommandRecord>,
}

/// Folds durable events into the current session-update state for replay.
fn materialize_replay_state(
    events: &[AgentEvent],
    capabilities: AcpSessionUpdateCapabilities,
) -> MaterializedReplayState {
    let _ = capabilities;
    let mut state = MaterializedReplayState::default();
    let mut compaction_ids = CompactionIds::default();

    for event in events {
        let switches_model = state.usage.selects_other_model(&event.kind);
        state
            .usage
            .observe(&event.session_id, event.seq, &event.kind);
        state.config.observe(&event.kind);
        let envelope = EventEnvelope::from(event.clone());
        match event.kind.clone() {
            AgentEventKind::SessionModeChanged { mode } => {
                state.mode = Some(mode);
            }
            AgentEventKind::SessionConfigChanged { mode, .. } => {
                state.mode = Some(mode);
            }
            AgentEventKind::SessionMetadataUpdated { title, updated_at } => {
                state.metadata_touched = true;
                if title.is_some() {
                    state.metadata_title = title;
                }
                if updated_at.is_some() {
                    state.metadata_updated_at = updated_at;
                }
            }
            AgentEventKind::ProviderChanged { context_limit, .. } => {
                state.usage.context_limit = context_limit;
                // A measurement taken for the previous model is not validated
                // for another one; live delivery invalidates it the same way.
                if switches_model {
                    state.usage_used = None;
                }
            }
            AgentEventKind::LlmRequestEnd { context_tokens, .. } => {
                // Money comes from the shared reducer (observed above), never
                // from the request-end cumulative cost.
                if state.usage.context_limit.is_some() {
                    state.usage_used = Some(context_tokens);
                } else {
                    state.usage_used = None;
                }
            }
            AgentEventKind::CompactionStart {
                compaction_id,
                token_estimate,
                slash_command,
            } => {
                let id = compaction_ids.start(compaction_id.as_deref(), envelope.seq());
                compaction_ids.start_tokens(&id, token_estimate);
                compaction_ids.remember_record(&id, slash_command.as_ref());
            }
            AgentEventKind::CompactionEnd {
                compaction_id,
                summary,
                context_tokens,
                ..
            } => {
                let id = compaction_ids.end(compaction_id.as_deref(), envelope.seq());
                let tokens_before = compaction_ids.take_tokens_before(&id);
                let slash_command = compaction_ids.take_record(&id);
                state
                    .compactions
                    .retain(|c: &ReplayCompactionTerminal| c.id != id);
                state.compactions.push(ReplayCompactionTerminal {
                    id,
                    seq: envelope.seq(),
                    status: CompactionStatus::Completed,
                    summary: (!summary.trim().is_empty()).then_some(summary),
                    error: None,
                    tokens_before,
                    tokens_after: context_tokens,
                    slash_command,
                });
                if let Some(tokens) = context_tokens {
                    state.usage_used = Some(tokens);
                }
            }
            AgentEventKind::CompactionFailed {
                compaction_id,
                reason,
                cancelled,
            } => {
                compaction_ids.failed();
                let id = CompactionId::from(compaction_id);
                let tokens_before = compaction_ids.take_tokens_before(&id);
                let slash_command = compaction_ids.take_record(&id);
                state.compactions.retain(|c| c.id != id);
                state.compactions.push(ReplayCompactionTerminal {
                    id,
                    seq: envelope.seq(),
                    status: if cancelled {
                        CompactionStatus::Cancelled
                    } else {
                        CompactionStatus::Failed
                    },
                    summary: None,
                    error: (!cancelled).then_some(reason),
                    tokens_before,
                    tokens_after: None,
                    slash_command,
                });
            }
            AgentEventKind::CompactionSummaryChunk { .. }
            | AgentEventKind::HookNotice { .. }
            | AgentEventKind::SkillProblemsChanged { .. }
            | AgentEventKind::SlashCommandsChanged { .. }
            | AgentEventKind::MiddlewareStopped { .. }
            | AgentEventKind::OutputLimitRecovery { .. } => {
                // Live-only content: notices (hook, skill problem, stop and recovery) are never
                // replayed, a command list change is superseded by the catalog
                // the load response carries, and summary chunks would duplicate
                // the materialized terminal summary.
            }
            AgentEventKind::ToolCallStart { .. } => {
                if let Some(entries) = todo_plan_of(&event.kind) {
                    state.todo_entries = Some(entries);
                }
            }
            _ => {}
        }
        // The measurement this event took counts for the compactions after it.
        compaction_ids.observe(&event.kind);
    }

    state
}

/// Materialized current state folded from durable session events.
#[derive(Default)]
struct MaterializedReplayState {
    mode: Option<querymt_agent_kernel::agent::core::AgentMode>,
    config: SessionConfigProjection,
    metadata_touched: bool,
    metadata_title: Option<Option<String>>,
    metadata_updated_at: Option<String>,
    usage: SessionUsageProjection,
    usage_used: Option<u64>,
    todo_entries: Option<Vec<PlanEntry>>,
    compactions: Vec<ReplayCompactionTerminal>,
}

/// Deterministic plan identity for QueryMT's todo list within a session.
pub use querymt_agent_core::replay::QUERYMT_TODO_PLAN_ID;

use querymt_agent_core::meta::QUERYMT_META_NAMESPACE;

/// `_meta.querymt.sessionLoadSnapshot` key. A client that advertises a
/// supported version promises it can hydrate session history directly from the
/// `querymt/sessionLoadSnapshot.v1` load-response metadata, so the agent can
/// skip emitting historical `session/update` notifications for that load.
pub const QUERYMT_SESSION_LOAD_SNAPSHOT_META_KEY: &str = "sessionLoadSnapshot";

/// Highest `sessionLoadSnapshot` revision understood by the desktop client and
/// the agent's QueryMT load-response metadata. Keep both sides in lockstep.
pub const QUERYMT_SESSION_LOAD_SNAPSHOT_EPOCH: u64 = 1;

/// Connection-scoped session-load transport preferences.
///
/// Parsed once from the client's advertised capabilities after a successful ACP
/// initialization. The snapshot is immutable for the rest of the connection so
/// one client's preference never affects another connection. Standard ACP
/// clients that do not advertise the QueryMT capability keep receiving the full
/// historical replay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AcpSessionLoadPreferences {
    /// Client advertised a supported `sessionLoadSnapshot` epoch in `_meta`,
    /// meaning it can hydrate history from the load-response snapshot and does
    /// not need historical `session/update` replay.
    pub snapshot_history: bool,
}

impl AcpSessionLoadPreferences {
    /// Derives the snapshot from negotiated client capabilities.
    ///
    /// Only the exact supported epoch opts into snapshot history. An omitted,
    /// malformed, or unknown (including newer) epoch is treated as unsupported,
    /// because a future revision may change the snapshot payload shape. Clients
    /// that omit the capability are never assumed to understand the snapshot,
    /// which keeps older clients on replay.
    pub fn from_client_capabilities(capabilities: &ClientCapabilities) -> Self {
        let advertised = capabilities
            .meta
            .as_ref()
            .and_then(|meta| meta.get(QUERYMT_META_NAMESPACE))
            .and_then(|querymt| querymt.get(QUERYMT_SESSION_LOAD_SNAPSHOT_META_KEY))
            .and_then(|value| {
                value
                    .get("epoch")
                    .or_else(|| value.get("version"))
                    .and_then(serde_json::Value::as_u64)
            });
        Self {
            snapshot_history: advertised == Some(QUERYMT_SESSION_LOAD_SNAPSHOT_EPOCH),
        }
    }

    /// Whether historical `session/update` notifications should be replayed.
    pub fn replays_history(&self) -> bool {
        !self.snapshot_history
    }
}

/// Connection-scoped snapshot of ACP v1 Preview session-update capabilities.
///
/// Parsed once from the client's advertised capabilities after a successful
/// ACP initialization. Omitted and `null` Preview capability fields map to
/// `false`, and the snapshot is immutable for the rest of the connection so
/// one client's Preview support never affects another connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "baseline debt; split, do not copy"
)]
pub struct AcpSessionUpdateCapabilities {
    /// Client advertised `plan_update` / `plan_removed` support.
    pub plan_operations: bool,
    /// Client advertised advisory `notice` support.
    pub notices: bool,
    /// Client advertised ID-addressed compaction updates.
    pub compaction: bool,
    /// Client advertised `session.cursors` (`cursor_update` support).
    pub cursors: bool,
    /// Client advertised the top-level `subagents` capability
    /// (`subagent_update` and tool-call `session` references).
    pub subagents: bool,
}

impl AcpSessionUpdateCapabilities {
    /// Derives the snapshot from negotiated client capabilities.
    pub fn from_client_capabilities(capabilities: &ClientCapabilities) -> Self {
        let session = capabilities.session.as_ref();
        Self {
            plan_operations: capabilities.plan.is_some(),
            notices: session.is_some_and(|session| session.notices.is_some()),
            compaction: session.is_some_and(|session| session.compaction.is_some()),
            cursors: session.is_some_and(|session| session.cursors.is_some()),
            subagents: capabilities.subagents.is_some(),
        }
    }
}

/// Extension method serving an older page of a session's history.
const QUERYMT_SESSION_HISTORY_METHOD: &str = "querymt/session/history";

/// Key of the cursor list in a load snapshot and in a history page.
const CURSOR_UPDATES_KEY: &str = "cursorUpdates";

/// Narrows the `cursorUpdates` of a load snapshot or a history page (`holder`)
/// to what this connection negotiated.
///
/// The agent computes the full list once; the transport owns the capability
/// decision, as it does for live and replayed updates. A client without
/// `session.cursors` gets no key, one without `compaction` gets no compaction
/// cursors (it was never sent the compactions they follow).
pub(crate) fn scope_cursor_updates(
    holder: &mut serde_json::Map<String, serde_json::Value>,
    capabilities: AcpSessionUpdateCapabilities,
) {
    use querymt_agent_core::replay::CursorTarget;
    if !capabilities.cursors {
        holder.remove(CURSOR_UPDATES_KEY);
        return;
    }
    if capabilities.compaction {
        return;
    }
    let Some(serde_json::Value::Array(updates)) = holder.get_mut(CURSOR_UPDATES_KEY) else {
        return;
    };
    updates.retain(|update| {
        let target = update
            .get("cursorId")
            .and_then(serde_json::Value::as_str)
            .and_then(CursorTarget::decode);
        !matches!(target, Some(CursorTarget::Compaction(_)))
    });
    if updates.is_empty() {
        holder.remove(CURSOR_UPDATES_KEY);
    }
}

/// [`scope_cursor_updates`] for the snapshot inside a `session/load`
/// response's `_meta`.
pub(crate) fn scope_load_cursor_updates(
    meta: Option<&mut serde_json::Map<String, serde_json::Value>>,
    capabilities: AcpSessionUpdateCapabilities,
) {
    if let Some(snapshot) = meta
        .and_then(|meta| meta.get_mut(SESSION_LOAD_SNAPSHOT_RESPONSE_KEY))
        .and_then(serde_json::Value::as_object_mut)
    {
        scope_cursor_updates(snapshot, capabilities);
    }
}

/// [`scope_cursor_updates`] for the response of the QueryMT extension
/// `method`, when it is a history page.
pub(crate) fn scope_ext_response_cursor_updates(
    method: &str,
    response: &mut serde_json::Value,
    capabilities: AcpSessionUpdateCapabilities,
) {
    if normalize_querymt_ext_method(method) != QUERYMT_SESSION_HISTORY_METHOD {
        return;
    }
    if let Some(page) = response.as_object_mut() {
        scope_cursor_updates(page, capabilities);
    }
}

// The `_meta.querymt` keys are defined with the shared replay projection, so
// the agent and every client name one value: the accounting DTO, the signal
// that the last context measurement no longer applies, and the model the
// session switched to.
pub use querymt_agent_core::replay::{
    ACCOUNTING_META_KEY as QUERYMT_ACCOUNTING_META_KEY,
    COMPACT_AT_TOKENS_META_KEY as QUERYMT_COMPACT_AT_TOKENS_META_KEY,
    CONTEXT_INVALIDATED_META_KEY as QUERYMT_CONTEXT_INVALIDATED_META_KEY, CompactAtTokens,
    MODEL_META_KEY as QUERYMT_MODEL_META_KEY,
};

/// The model-change signal: a `session_info_update` that changes neither the
/// title nor the timestamp and carries `_meta.querymt.contextInvalidated: true`
/// with the model the session switched to (`_meta.querymt.model`).
fn model_changed_update(
    provider: &str,
    model: &str,
    node: Option<&str>,
    context_limit: Option<u64>,
    compact_at: CompactAtTokens,
) -> SessionUpdate {
    let mut selected = serde_json::Map::new();
    selected.insert("provider".to_owned(), provider.into());
    selected.insert("model".to_owned(), model.into());
    if let Some(node) = node {
        selected.insert("node".to_owned(), node.into());
    }
    if let Some(limit) = context_limit {
        selected.insert("contextLimit".to_owned(), limit.into());
    }
    let mut querymt = serde_json::Map::from_iter([
        (
            QUERYMT_CONTEXT_INVALIDATED_META_KEY.to_string(),
            serde_json::Value::Bool(true),
        ),
        (QUERYMT_MODEL_META_KEY.to_string(), selected.into()),
    ]);
    if let Some(value) = compact_at.to_wire() {
        querymt.insert(QUERYMT_COMPACT_AT_TOKENS_META_KEY.to_string(), value);
    }
    let meta = serde_json::Map::from_iter([(
        QUERYMT_META_NAMESPACE.to_string(),
        serde_json::Value::Object(querymt),
    )]);
    SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new().meta(meta))
}

/// The model a session uses, as far as its context measurement is concerned.
/// Selecting the same provider, model and limit again (another configuration
/// or node) does not make a measurement stale.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ModelIdentity {
    provider: String,
    model: String,
    context_limit: Option<u64>,
}

/// Per-session usage projection state for the live context meter.
///
/// Token telemetry (`_meta.querymt.usage` v1) is derived from main-request
/// `LlmRequestEnd` events and keeps its scope. Money is derived only from the
/// shared accounting reducer; request-end cumulative costs are never read.
#[derive(Debug, Clone, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "baseline debt; split, do not copy"
)]
struct SessionUsageProjection {
    context_limit: Option<u64>,
    /// Shared reducer over attempt records; created on first accounting
    /// evidence so a session with none publishes no accounting payload.
    accounting: Option<querymt_agent_services::accounting::AccountingReducer>,
    /// `tokensBefore` of the compactions that started and did not settle,
    /// by compaction id.
    open_compactions: HashMap<String, u64>,
    /// Last main-context occupancy and the journal sequence that reported it.
    context_used: Option<u64>,
    used_seq: Option<i64>,
    latest_request: Option<TokenUsageBreakdown>,
    session_totals: Option<TokenUsageBreakdown>,
    partial: bool,
    /// Observed main requests by journal position, with their usage, so a
    /// windowed seed can split live requests around the window boundary.
    request_seqs: HashMap<i64, Option<TokenUsageBreakdown>>,
    latest_request_seq: Option<i64>,
    provider_seq: Option<i64>,
    /// The model `provider_seq` selected; see [`ModelIdentity`].
    model: Option<ModelIdentity>,
    /// Effective auto-compact point for the current selection.
    compact_at: CompactAtTokens,
    history_loaded: bool,
    /// Main requests that happened before a windowed load's first event.
    prior_requests: u64,
    /// The windowed-load summary was already applied (seeding is repeatable).
    summary_seeded: bool,
    /// The seeding snapshot reported older remote history as not yet local, so
    /// accounting totals must never claim completeness.
    untransferred_history: bool,
}

/// Exclusive categories: provider adapters already separate caching and reasoning.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TokenUsageBreakdown {
    input_tokens: u64,
    output_tokens: u64,
    reasoning_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
}

impl From<&querymt::Usage> for TokenUsageBreakdown {
    fn from(usage: &querymt::Usage) -> Self {
        Self {
            input_tokens: u64::from(usage.input_tokens),
            output_tokens: u64::from(usage.output_tokens),
            reasoning_tokens: u64::from(usage.reasoning_tokens),
            cache_read_tokens: u64::from(usage.cache_read),
            cache_write_tokens: u64::from(usage.cache_write),
        }
    }
}

impl TokenUsageBreakdown {
    fn add(&mut self, other: &Self) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(other.reasoning_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
    }
}

impl SessionUsageProjection {
    /// Apply an accounting record. Returns whether it changed accounting
    /// state (an identical redelivery does not).
    fn apply_accounting(&mut self, session_id: &str, seq: i64, kind: &AgentEventKind) -> bool {
        let reducer = self.accounting.get_or_insert_with(|| {
            querymt_agent_services::accounting::AccountingReducer::new(session_id)
        });
        match reducer.apply_at(seq, kind) {
            Ok(querymt_agent_services::accounting::Applied::New) => true,
            Ok(_) => false,
            Err(conflict) => {
                tracing::warn!(
                    session.id = %session_id,
                    attempt.id = %conflict.attempt_id,
                    detail = conflict.detail,
                    "ignoring conflicting accounting record"
                );
                false
            }
        }
    }

    /// Record a main-context measurement (request end or compaction).
    fn observe_context_used(&mut self, seq: i64, tokens: u64) {
        if self.used_seq.is_none_or(|previous| seq > previous) {
            self.context_used = Some(tokens);
            self.used_seq = Some(seq);
        }
    }

    /// The last main-context measurement, unless the active model changed
    /// after it was taken (it was not validated for the new model).
    fn reliable_used(&self) -> Option<u64> {
        let used_seq = self.used_seq?;
        self.provider_seq
            .is_none_or(|provider| used_seq > provider)
            .then_some(self.context_used)
            .flatten()
    }

    /// Whether `kind` is a model selection that switches this session to a
    /// different model (or the first one this projection sees).
    fn selects_other_model(&self, kind: &AgentEventKind) -> bool {
        let AgentEventKind::ProviderChanged {
            provider,
            model,
            context_limit,
            ..
        } = kind
        else {
            return false;
        };
        self.model.as_ref().is_none_or(|current| {
            current.provider != *provider
                || current.model != *model
                || current.context_limit != *context_limit
        })
    }

    fn accounting_snapshot(
        &self,
    ) -> Option<querymt_agent_services::accounting::AccountingSnapshot> {
        self.accounting.as_ref().map(|reducer| {
            let mut snapshot = querymt_agent_services::accounting::snapshot_from_reducer(reducer);
            if self.untransferred_history {
                snapshot.mark_untransferred_history();
            }
            snapshot
        })
    }

    /// Observe one event. Returns `true` when an accounting *settlement* (or a
    /// legacy generation record) changed accounting state and the caller
    /// should publish it. Attempt starts only update the reducer: publishing
    /// them would flash an incomplete total during every in-flight request.
    fn observe(&mut self, session_id: &str, seq: i64, kind: &AgentEventKind) -> bool {
        match kind {
            AgentEventKind::LlmAttemptStarted { .. } => {
                self.apply_accounting(session_id, seq, kind);
                false
            }
            AgentEventKind::LlmAttemptSettled { .. } => {
                self.apply_accounting(session_id, seq, kind)
            }
            AgentEventKind::ProviderChanged {
                provider,
                model,
                context_limit,
                compact_at,
                ..
            } => {
                if self.provider_seq.is_none_or(|previous| seq > previous) {
                    self.context_limit = *context_limit;
                    let switched = self.selects_other_model(kind);
                    // Only another model makes the last measurement stale.
                    if switched {
                        self.model = Some(ModelIdentity {
                            provider: provider.clone(),
                            model: model.clone(),
                            context_limit: *context_limit,
                        });
                        self.provider_seq = Some(seq);
                        self.compact_at = compact_at.map(CompactAtTokens::from).unwrap_or_default();
                    } else if let Some(record) = compact_at {
                        self.compact_at = CompactAtTokens::from(*record);
                    }
                }
                false
            }
            // A finished compaction reports the context the session holds
            // afterwards: a measurement like a request end, on every path
            // (live, seeding from a load, replay).
            AgentEventKind::CompactionEnd {
                context_tokens: Some(tokens),
                ..
            } => {
                self.observe_context_used(seq, *tokens);
                false
            }
            AgentEventKind::LlmRequestEnd {
                usage,
                context_tokens,
                accounting,
                ..
            } => {
                if self.request_seqs.contains_key(&seq) {
                    return false;
                }
                let request = usage.as_ref().map(TokenUsageBreakdown::from);
                self.request_seqs.insert(seq, request.clone());
                self.observe_context_used(seq, *context_tokens);
                let legacy_changed = if accounting.is_none() {
                    self.apply_accounting(session_id, seq, kind)
                } else {
                    false
                };
                if let Some(request) = request.as_ref() {
                    self.session_totals.get_or_insert_default().add(request);
                } else {
                    self.partial = true;
                }
                if self
                    .latest_request_seq
                    .is_none_or(|previous| seq > previous)
                {
                    self.latest_request = request;
                    self.latest_request_seq = Some(seq);
                }
                legacy_changed
            }
            _ => false,
        }
    }

    /// `_meta.querymt` namespace object: token telemetry (unchanged v1) and,
    /// once accounting evidence exists, the replacement accounting DTO.
    fn querymt_meta(
        &self,
        include_usage: bool,
    ) -> Option<serde_json::Map<String, serde_json::Value>> {
        let mut querymt = serde_json::Map::new();
        if include_usage && (!self.request_seqs.is_empty() || self.prior_requests > 0) {
            querymt.insert(
                "usage".to_string(),
                serde_json::json!({
                    "version": 1,
                    "latestRequest": self.latest_request,
                    "sessionTotals": self.session_totals,
                    "partial": self.partial,
                }),
            );
        }
        if let Some(snapshot) = self.accounting_snapshot()
            && let Ok(value) = serde_json::to_value(snapshot)
        {
            querymt.insert(QUERYMT_ACCOUNTING_META_KEY.to_string(), value);
        }
        if let Some(value) = self.compact_at.to_wire() {
            querymt.insert(QUERYMT_COMPACT_AT_TOKENS_META_KEY.to_string(), value);
        }
        (!querymt.is_empty()).then(|| {
            serde_json::Map::from_iter([(
                QUERYMT_META_NAMESPACE.to_string(),
                serde_json::Value::Object(querymt),
            )])
        })
    }

    /// Builds a `usage_update` for the given current context occupancy, or
    /// `None` when the effective context limit is unknown or meaningless.
    ///
    /// Standard `cost` is the session's complete supported estimate only; it
    /// is omitted whenever that total is unavailable (partial, unresolved,
    /// all-excluded or legacy history).
    fn usage_update(&self, used: u64) -> Option<UsageUpdate> {
        let size = self.context_limit.filter(|size| *size > 0)?;
        let mut update = UsageUpdate::new(used, size);
        if let Some(amount) = self
            .accounting_snapshot()
            .and_then(|snapshot| snapshot.session.complete_total_usd)
        {
            update = update.cost(querymt_agent_kernel::acp::protocol::Cost::new(
                amount, "USD",
            ));
        }
        if let Some(meta) = self.querymt_meta(true) {
            update = update.meta(meta);
        }
        Some(update)
    }

    /// Metadata-only accounting carrier for when no reliable context
    /// measurement/limit pair exists. It never changes the title or the
    /// activity timestamp and fabricates no context numbers.
    fn accounting_only_update(&self) -> Option<SessionUpdate> {
        // The token breakdown is session-wide and stays valid after a model
        // change, so it travels with the accounting.
        let meta = self.querymt_meta(true)?;
        meta.get(QUERYMT_META_NAMESPACE)?
            .get(QUERYMT_ACCOUNTING_META_KEY)?;
        let update = SessionInfoUpdate::new();
        Some(SessionUpdate::SessionInfoUpdate(update.meta(meta)))
    }

    /// The carrier for an accounting change: `usage_update` when a reliable
    /// main-context measurement and the active limit are available,
    /// otherwise the metadata-only fallback. Independent of notice support.
    fn accounting_update(&self) -> Option<SessionUpdate> {
        self.reliable_used()
            .and_then(|used| self.usage_update(used))
            .map(SessionUpdate::UsageUpdate)
            .or_else(|| self.accounting_only_update())
    }
}

pub struct AcpLiveEventTranslator {
    streamed_assistant_messages: HashSet<(String, String)>,
    structured_user_messages: HashSet<(String, String)>,
    delegation_updates:
        querymt_agent_services::control::delegation_notifications::DelegationUpdateProjector,
    capabilities: AcpSessionUpdateCapabilities,
    usage: HashMap<String, SessionUsageProjection>,
    config: HashMap<String, SessionConfigProjection>,
    /// Todo plan last announced to this connection per session; empty means
    /// announced as emptied, and an absent session has not been announced yet.
    /// Decides when a plan-operations client is sent `plan_removed` (once, for
    /// a plan it holds) and when the `querymt/plans` metadata patch is a repeat.
    announced_plans: HashMap<String, Vec<querymt_agent_kernel::acp::protocol::PlanEntry>>,
    /// Current run and blocking waits per session, for run state updates and
    /// the run id stamped on session updates.
    runs: HashMap<String, RunTracking>,
    /// Delegated child sessions announced to this connection with a
    /// `subagent_update`, so each child is announced once, before its traffic.
    announced_children: HashSet<String>,
    /// `(parent session id, tool call id)` pairs whose delegate tool call was
    /// sent the `session` reference to its child, so it is sent once, whether
    /// the child or the tool call id is learned first.
    referenced_tool_calls: HashSet<(String, String)>,
    /// The pre-child delegation stage last sent per delegation id, so a stage
    /// is sent once and a delegation that ends without a child is told so.
    delegate_stages: HashMap<String, SentDelegationStage>,
    /// `(session id, cursor id)` pairs already sent to this connection, so a
    /// cursor is announced once even when live and recovered paths both see
    /// its entity.
    announced_cursors: HashSet<(String, String)>,
}

/// What a connection was last told about a delegation that has no child
/// session yet.
#[derive(Debug)]
struct SentDelegationStage {
    /// The parent session the delegate tool call belongs to.
    session_id: String,
    tool_call_id: String,
    /// `None` once the delegation was reported as ended without a child;
    /// nothing more is sent for it then.
    stage: Option<querymt_agent_core::delegation_update::DelegationStage>,
}

/// One internal event as translated for a connection: the delegation
/// extension notification (still sent until it is removed) and the session
/// updates, each addressed to the session it belongs to. Updates are
/// addressed because a child's announcement belongs to the parent session
/// even when a child event triggers it.
#[derive(Debug, Default)]
pub struct TranslatedEvent {
    /// Delegation state for the legacy extension notification.
    pub delegation: Option<DelegationUpdateNotification>,
    /// `(session id, update)` in delivery order.
    pub updates: Vec<(String, SessionUpdate)>,
}

/// The delegate tool call update that points at its child session.
fn session_reference_update(tool_call_id: &str, child_session_id: &str) -> SessionUpdate {
    SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        ToolCallId::from(tool_call_id.to_owned()),
        ToolCallUpdateFields::new().content(vec![ToolCallContent::Session(
            querymt_agent_kernel::acp::protocol::SessionReference::new(SessionId::from(
                child_session_id.to_owned(),
            )),
        )]),
    ))
}

/// The final status of a delegate tool call whose delegation did not
/// succeed. The tool call itself ends `completed` as soon as the delegation is
/// accepted, so a failed or cancelled delegation is reported by a later update
/// of the same call. `None` for a delegation that completed or is still running.
fn delegation_outcome_update(
    snapshot: &querymt_agent_services::control::delegation_notifications::SubagentSnapshot,
) -> Option<SessionUpdate> {
    use querymt_agent_core::delegation_update::DelegationUpdateState;
    if !matches!(
        snapshot.state,
        DelegationUpdateState::Failed | DelegationUpdateState::Cancelled
    ) {
        return None;
    }
    snapshot.child_session_id.as_ref()?;
    let tool_call_id = snapshot.tool_call_id.as_deref()?;
    Some(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        ToolCallId::from(tool_call_id.to_owned()),
        ToolCallUpdateFields::new().status(ToolCallStatus::Failed),
    )))
}

/// Stand-in wait id for a wait a load found pending: its real id is unknown
/// until its resolution event arrives.
const LOAD_PENDING_WAIT: &str = "\u{0}load-pending";

/// The run a session is executing and the interactions it waits on.
#[derive(Debug, Default, Clone)]
struct RunTracking {
    run_id: Option<String>,
    /// Pending permission and elicitation ids of the current run.
    waiting: HashSet<String>,
}

impl Default for AcpLiveEventTranslator {
    fn default() -> Self {
        Self::new()
    }
}

/// Most cursor ids a live translator remembers before it starts over.
const MAX_ANNOUNCED_CURSORS: usize = 4096;

impl AcpLiveEventTranslator {
    pub fn new() -> Self {
        Self {
            streamed_assistant_messages: HashSet::new(),
            structured_user_messages: HashSet::new(),
            delegation_updates:
                querymt_agent_services::control::delegation_notifications::DelegationUpdateProjector::for_live_stream(
                ),
            capabilities: AcpSessionUpdateCapabilities::default(),
            usage: HashMap::new(),
            config: HashMap::new(),
            announced_plans: HashMap::new(),
            runs: HashMap::new(),
            announced_children: HashSet::new(),
            referenced_tool_calls: HashSet::new(),
            delegate_stages: HashMap::new(),
            announced_cursors: HashSet::new(),
        }
    }

    /// The `cursor_update`s an event causes for a client that advertised
    /// `session.cursors`: one per anchor the event completes, not yet sent.
    /// They follow the entity's own update in the caller's vector.
    fn cursor_updates(&mut self, event: &EventEnvelope) -> Vec<SessionUpdate> {
        if !self.capabilities.cursors {
            return Vec::new();
        }
        // A compaction cursor follows a compaction update, which only a
        // client that advertised `compaction` is sent.
        let completed = match event.kind() {
            AgentEventKind::CompactionEnd { compaction_id, .. } if self.capabilities.compaction => {
                Some(compaction_identity(compaction_id.as_deref(), event))
            }
            _ => None,
        };
        let entities =
            querymt_agent_core::replay::event_cursor_entities(event.kind(), completed.as_ref());
        if entities.is_empty() {
            return Vec::new();
        }
        // The set only suppresses a repeat announcement, which is harmless
        // (a cursor update is idempotent), so it is bounded by dropping it
        // rather than growing with the session.
        if self.announced_cursors.len() >= MAX_ANNOUNCED_CURSORS {
            self.announced_cursors.clear();
        }
        let session_id = event.session_id();
        entities
            .into_iter()
            .filter(|entity| {
                self.announced_cursors
                    .insert((session_id.to_owned(), entity.cursor_id()))
            })
            .map(|entity| querymt_agent_core::replay::cursor_update(&entity))
            .collect()
    }

    /// Observe one live event and return the run state transition it causes.
    ///
    /// Call it for every event before [`Self::translate_updates`], so the run
    /// id stamped on the event's updates is the one the event belongs to.
    /// `RunStarted` is `running`, `RunCompleted` is `idle` with the mapped stop
    /// reason, and a blocking permission or elicitation wait is
    /// `requires_action` until the last one resolves.
    pub fn translate_state_update(&mut self, event: &EventEnvelope) -> Option<SessionStateUpdate> {
        // The host's time of the transition, in ms (event timestamps are
        // whole seconds): both ends of a run are measured on this clock.
        let at_ms = event.timestamp().saturating_mul(1000);
        self.translate_state_transition(event)
            .map(|update| update.at(at_ms))
    }

    fn translate_state_transition(&mut self, event: &EventEnvelope) -> Option<SessionStateUpdate> {
        let session_id = event.session_id();
        match event.kind() {
            AgentEventKind::RunStarted { run_id, .. } => {
                let tracking = self.runs.entry(session_id.to_owned()).or_default();
                tracking.run_id = Some(run_id.clone());
                tracking.waiting.clear();
                Some(SessionStateUpdate::running(session_id, run_id))
            }
            AgentEventKind::RunCompleted {
                run_id,
                outcome,
                stop_type,
                ..
            } => {
                let tracking = self.runs.get_mut(session_id)?;
                // A completion of an older run does not end the current one.
                if tracking.run_id.as_deref().is_some_and(|id| id != run_id) {
                    return None;
                }
                self.runs.remove(session_id);
                // An outcome of a newer build still ends the turn.
                let stop_reason = RunOutcome::from_run_completed(outcome, *stop_type, None)
                    .as_ref()
                    .map_or(StopReason::EndTurn, StopReason::from);
                Some(SessionStateUpdate::idle(session_id, run_id, stop_reason))
            }
            AgentEventKind::PermissionRequested { permission_id, .. } => {
                self.begin_wait(session_id, permission_id)
            }
            AgentEventKind::ElicitationRequested { elicitation_id, .. } => {
                self.begin_wait(session_id, elicitation_id)
            }
            AgentEventKind::PermissionGranted { permission_id, .. } => {
                self.end_wait(session_id, permission_id)
            }
            AgentEventKind::ElicitationResolved { elicitation_id, .. } => {
                self.end_wait(session_id, elicitation_id)
            }
            _ => None,
        }
    }

    fn begin_wait(&mut self, session_id: &str, interaction_id: &str) -> Option<SessionStateUpdate> {
        let tracking = self.runs.get_mut(session_id)?;
        let run_id = tracking.run_id.clone()?;
        let was_empty = tracking.waiting.is_empty();
        let inserted = tracking.waiting.insert(interaction_id.to_owned());
        (inserted && was_empty).then(|| SessionStateUpdate::requires_action(session_id, &run_id))
    }

    fn end_wait(&mut self, session_id: &str, interaction_id: &str) -> Option<SessionStateUpdate> {
        let tracking = self.runs.get_mut(session_id)?;
        let run_id = tracking.run_id.clone()?;
        // A wait the load found pending resolves under its real id.
        let removed =
            tracking.waiting.remove(interaction_id) || tracking.waiting.remove(LOAD_PENDING_WAIT);
        (removed && tracking.waiting.is_empty())
            .then(|| SessionStateUpdate::running(session_id, &run_id))
    }

    /// Replace what this connection knows of the session's run with the state
    /// a load found: the run in progress (if any) and whether it waits for
    /// the user. Later events refine it.
    pub fn seed_run_state(&mut self, session_id: &str, run_id: Option<String>, waiting: bool) {
        let Some(run_id) = run_id else {
            self.runs.remove(session_id);
            return;
        };
        let tracking = self.runs.entry(session_id.to_owned()).or_default();
        tracking.run_id = Some(run_id);
        tracking.waiting.clear();
        if waiting {
            // The ids of the waits are unknown; any resolution of a wait the
            // connection did not see leaves this marker until the run moves on.
            tracking.waiting.insert(LOAD_PENDING_WAIT.to_owned());
        }
    }

    /// The text of messages that were streaming when a load answered, as the
    /// chunks a client holding the stored history is missing. Each message's
    /// text is marked streamed, so its stored form is not delivered again and
    /// later deltas append to it.
    pub fn inflight_updates(
        &mut self,
        session_id: &str,
        inflight: &querymt_agent_services::event_fanout::InflightText,
    ) -> Vec<SessionUpdate> {
        let mut updates = Vec::new();
        for message in &inflight.messages {
            for part in message.reasoning.iter().filter(|p| !p.text.is_empty()) {
                updates.push(SessionUpdate::AgentThoughtChunk(
                    querymt_agent_core::replay::thought_chunk(
                        &part.text,
                        &message.message_id,
                        part.part_id.as_deref(),
                    ),
                ));
            }
            if !message.text.is_empty() {
                self.streamed_assistant_messages
                    .insert((session_id.to_owned(), message.message_id.clone()));
                updates.push(SessionUpdate::AgentMessageChunk(
                    ContentChunk::new(ContentBlock::Text(TextContent::new(message.text.clone())))
                        .message_id(MessageId::from(message.message_id.clone())),
                ));
            }
        }
        if let Some(run_id) = self.current_run_id(session_id) {
            for update in &mut updates {
                querymt_agent_core::replay::stamp_run_id(update, run_id);
            }
        }
        updates
    }

    /// What a connection is owed first when a load released its held events:
    /// the session's current run state (none while idle) and the in-flight
    /// text, ahead of every other live update.
    pub fn released_load_prelude(
        &mut self,
        session_id: &str,
        inflight: Option<&querymt_agent_services::event_fanout::InflightText>,
    ) -> (Option<SessionStateUpdate>, Vec<SessionUpdate>) {
        let updates = inflight
            .map(|inflight| self.inflight_updates(session_id, inflight))
            .unwrap_or_default();
        (self.current_state_update(session_id), updates)
    }

    /// The run the session is executing, as observed on this connection.
    pub fn current_run_id(&self, session_id: &str) -> Option<&str> {
        self.runs.get(session_id)?.run_id.as_deref()
    }

    /// Current state of the session's foreground work; `None` when idle.
    pub fn current_state_update(&self, session_id: &str) -> Option<SessionStateUpdate> {
        let tracking = self.runs.get(session_id)?;
        let run_id = tracking.run_id.as_deref()?;
        Some(if tracking.waiting.is_empty() {
            SessionStateUpdate::running(session_id, run_id)
        } else {
            SessionStateUpdate::requires_action(session_id, run_id)
        })
    }

    /// Applies the connection's negotiated Preview capability snapshot.
    /// Called once after successful ACP initialization.
    pub fn set_capabilities(&mut self, capabilities: AcpSessionUpdateCapabilities) {
        self.capabilities = capabilities;
    }

    /// Currently applied Preview capability snapshot.
    pub fn capabilities(&self) -> AcpSessionUpdateCapabilities {
        self.capabilities
    }

    /// Merge history with any events already observed during attachment.
    fn seed_history(
        &mut self,
        session_id: &str,
        events: &[AgentEvent],
    ) -> Vec<DelegationUpdateNotification> {
        // Replay sends the plan the history ends with, so the connection holds
        // it. Remember that: a later emptied list must remove it, and an
        // unchanged one need not be announced again. A value observed live
        // is newer than history and stays.
        if let Some(entries) = events
            .iter()
            .rev()
            .find_map(|event| querymt_agent_core::replay::todo_plan_of(&event.kind))
        {
            self.announced_plans
                .entry(session_id.to_owned())
                .or_insert(entries);
        }
        let previous: HashMap<_, _> = self
            .delegation_updates
            .snapshots()
            .into_iter()
            .filter(|update| update.session_id == session_id)
            .map(|update| (update.delegation_id.clone(), update))
            .collect();
        let usage = self.usage.entry(session_id.to_owned()).or_default();
        for event in events {
            usage.observe(session_id, event.seq, &event.kind);
        }
        self.delegation_updates.seed_history(session_id, events);
        usage.history_loaded = true;
        // A queued observation can gain lifecycle or identity only during seeding.
        // Deliver its enriched snapshot once, including a still-live fork.
        self.delegation_updates
            .snapshots()
            .into_iter()
            .filter(|update| {
                update.session_id == session_id
                    && (update.finished_at.is_some() || update.source_epoch.is_some())
                    && previous.get(&update.delegation_id) != Some(update)
            })
            .collect()
    }

    /// Reuse load snapshots rather than issuing a second full history read.
    /// `None` when the snapshot carries no event list.
    pub(crate) fn seed_history_from_snapshot(
        &mut self,
        session_id: &str,
        snapshot: &LoadSnapshotView,
    ) -> Option<Vec<DelegationUpdateNotification>> {
        let history = snapshot.history.as_ref()?;
        if let Some(summary) = &snapshot.summary {
            self.seed_prior_usage(session_id, summary);
        }
        let recovered = self.seed_history(session_id, &history.events);
        if let Some(summary) = &snapshot.summary {
            self.seed_whole_session_state(session_id, summary);
        }
        let usage = self.usage.entry(session_id.to_owned()).or_default();
        usage.partial |= history.partial;
        // A later load after the fill reports exact values and lifts the limit.
        usage.untransferred_history = snapshot.untransferred_history;
        Some(recovered)
    }

    /// [`Self::seed_history_from_snapshot`] for a response's `_meta`.
    #[cfg(test)]
    pub(crate) fn seed_history_from_meta(
        &mut self,
        session_id: &str,
        meta: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Option<Vec<DelegationUpdateNotification>> {
        self.seed_history_from_snapshot(session_id, &LoadSnapshotView::from_meta(meta)?)
    }

    /// Before the window's own events are observed: start token totals from
    /// the history that precedes the window, so no event is counted twice.
    fn seed_prior_usage(
        &mut self,
        session_id: &str,
        summary: &querymt_agent_kernel::session::history_window::SessionHistorySummary,
    ) {
        let usage = self.usage.entry(session_id.to_owned()).or_default();
        if usage.summary_seeded {
            return;
        }
        let Some(prior) = &summary.usage.before_window else {
            return;
        };
        // Live requests before the window are already inside `prior`; those
        // at or after it are not (the replay skips ones seen live), so they
        // are added on top. Earlier ones stay in `request_seqs` so repeated
        // events are still deduplicated. Without a boundary every live
        // request is added.
        let start = prior.window_start.unwrap_or(i64::MIN);
        let mut totals = prior
            .session_totals
            .as_ref()
            .map(|totals| TokenUsageBreakdown {
                input_tokens: totals.input_tokens,
                output_tokens: totals.output_tokens,
                reasoning_tokens: totals.reasoning_tokens,
                cache_read_tokens: totals.cache_read_tokens,
                cache_write_tokens: totals.cache_write_tokens,
            });
        for request in usage
            .request_seqs
            .iter()
            .filter(|(seq, _)| **seq >= start)
            .filter_map(|(_, request)| request.as_ref())
        {
            totals.get_or_insert_default().add(request);
        }
        usage.session_totals = totals;
        usage.partial |= prior.partial;
        usage.prior_requests = prior.request_count;
    }

    /// After the window's events were observed: state that may live entirely
    /// before the window (latest request, context size, model, accounting).
    fn seed_whole_session_state(
        &mut self,
        session_id: &str,
        summary: &querymt_agent_kernel::session::history_window::SessionHistorySummary,
    ) {
        let usage = self.usage.entry(session_id.to_owned()).or_default();
        if usage.summary_seeded {
            return;
        }
        usage.summary_seeded = true;
        if usage.latest_request.is_none() {
            usage.latest_request =
                summary
                    .usage
                    .latest_request
                    .as_ref()
                    .map(|request| TokenUsageBreakdown {
                        input_tokens: request.input_tokens,
                        output_tokens: request.output_tokens,
                        reasoning_tokens: request.reasoning_tokens,
                        cache_read_tokens: request.cache_read_tokens,
                        cache_write_tokens: request.cache_write_tokens,
                    });
        }
        if let Some(provider) = &summary.provider
            && usage.provider_seq.is_none_or(|seq| provider.position > seq)
        {
            usage.context_limit = provider.context_limit;
            usage.provider_seq = Some(provider.position);
            usage.model = Some(ModelIdentity {
                provider: provider.provider.clone(),
                model: provider.model.clone(),
                context_limit: provider.context_limit,
            });
        }
        if let (Some(tokens), Some(position)) =
            (summary.usage.context_tokens, summary.usage.context_position)
        {
            usage.observe_context_used(position, tokens);
        }
        if let Some(reducer) = usage.accounting.as_mut() {
            reducer.replace_session_totals(summary.usage.accounting.clone());
        } else if summary.usage.accounting
            != querymt_agent_services::accounting::ScopeTotals::default()
        {
            let mut reducer =
                querymt_agent_services::accounting::AccountingReducer::new(session_id);
            reducer.replace_session_totals(summary.usage.accounting.clone());
            usage.accounting = Some(reducer);
        }
    }

    /// Seed options that have not already been observed on the live stream.
    #[doc(hidden)]
    pub fn seed_config_options(
        &mut self,
        session_id: &str,
        options: &[querymt_agent_kernel::acp::protocol::SessionConfigOption],
    ) {
        let config = self.config.entry(session_id.to_owned()).or_default();
        for option in options {
            if !config.options.iter().any(|current| current.id == option.id) {
                config.options.push(option.clone());
            }
        }
    }

    /// Drops all per-session projection state for a closed session.
    pub fn forget_session(&mut self, session_id: &str) {
        self.usage.remove(session_id);
        self.config.remove(session_id);
        self.announced_plans.remove(session_id);
        self.runs.remove(session_id);
        self.announced_children.remove(session_id);
        self.referenced_tool_calls
            .retain(|(session, _)| session != session_id);
        self.delegate_stages
            .retain(|_, sent| sent.session_id != session_id);
        self.announced_cursors
            .retain(|(session, _)| session != session_id);
        self.streamed_assistant_messages
            .retain(|(session, _)| session != session_id);
        self.structured_user_messages
            .retain(|(session, _)| session != session_id);
    }

    /// The pre-child stage update of a delegation without a child session,
    /// when its stage differs from the one last sent. A delegation that was
    /// sent a stage and has none to report any more ended without a child
    /// (failed, cancelled or cancel requested): it gets one last update with a
    /// `null` stage, and nothing after that.
    fn pending_stage_update(
        &mut self,
        snapshot: &DelegationUpdateNotification,
    ) -> Option<(String, SessionUpdate)> {
        let delegation_id = &snapshot.delegation_id;
        let stage = pending_delegation_stage(snapshot);
        let last = self
            .delegate_stages
            .get(delegation_id)
            .map(|sent| sent.stage);
        match (stage, last) {
            // Nothing was sent, or the end was already reported.
            (None, None) | (_, Some(None)) => None,
            (Some(stage), Some(Some(last))) if stage == last => None,
            (Some(stage), _) => {
                let tool_call_id = snapshot.tool_call_id.clone()?;
                let update = delegation_stage_update(&tool_call_id, delegation_id, Some(stage));
                self.delegate_stages.insert(
                    delegation_id.clone(),
                    SentDelegationStage {
                        session_id: snapshot.session_id.clone(),
                        tool_call_id,
                        stage: Some(stage),
                    },
                );
                Some((snapshot.session_id.clone(), update))
            }
            (None, Some(Some(_))) => {
                let sent = self.delegate_stages.get_mut(delegation_id)?;
                sent.stage = None;
                Some((
                    sent.session_id.clone(),
                    delegation_stage_update(&sent.tool_call_id, delegation_id, None),
                ))
            }
        }
    }

    /// The `subagent_update` for `snapshot` and, once, the delegate tool
    /// call's session reference (sent as soon as both the child and the tool
    /// call id are known). For a delegation without a child yet, its pending
    /// stage on the delegate tool call, when it changed. Empty for clients
    /// without `subagents`.
    fn subagent_updates(
        &mut self,
        snapshot: &DelegationUpdateNotification,
    ) -> Vec<(String, SessionUpdate)> {
        if !self.capabilities.subagents {
            return Vec::new();
        }
        let Some(child) = snapshot.child_session_id.as_deref() else {
            return self.pending_stage_update(snapshot).into_iter().collect();
        };
        let Some(update) = subagent_update_from_snapshot(snapshot) else {
            return Vec::new();
        };
        self.delegate_stages.remove(&snapshot.delegation_id);
        let parent = snapshot.session_id.clone();
        let mut updates = vec![(parent.clone(), SessionUpdate::SubagentUpdate(update))];
        self.announced_children.insert(child.to_owned());
        if let Some(tool_call_id) = snapshot.tool_call_id.as_deref()
            && self
                .referenced_tool_calls
                .insert((parent.clone(), tool_call_id.to_owned()))
        {
            updates.push((
                parent.clone(),
                session_reference_update(tool_call_id, child),
            ));
        }
        // A failed or cancelled delegation fails its tool call, after the
        // child's final state.
        if let Some(outcome) = delegation_outcome_update(snapshot) {
            updates.push((parent, outcome));
        }
        updates
    }

    /// Translates one internal event for this connection: the delegation
    /// state it changes and the session updates it causes, in order.
    ///
    /// A delegation event yields its `subagent_update` (then the session
    /// reference of the delegate tool call). Any other event of a delegated
    /// child that this connection has not been told about yet is preceded by
    /// that announcement, so a child never speaks before it is announced.
    pub fn translate_event(&mut self, event: &EventEnvelope) -> TranslatedEvent {
        let delegation = self.delegation_updates.project_envelope(event);
        let mut updates = match &delegation {
            Some(snapshot) => self.subagent_updates(snapshot),
            None => {
                let mut updates = Vec::new();
                if self.capabilities.subagents
                    && !self.announced_children.contains(event.session_id())
                    && let Some(snapshot) = self
                        .delegation_updates
                        .snapshot_for_child(event.session_id())
                {
                    updates.extend(self.subagent_updates(&snapshot));
                }
                let session_id = event.session_id().to_owned();
                updates.extend(
                    self.translate_unstamped_updates(event)
                        .into_iter()
                        .map(|update| (session_id.clone(), update)),
                );
                // Cursors follow the entity update that introduced them.
                let cursors = self.cursor_updates(event);
                updates.extend(
                    cursors
                        .into_iter()
                        .map(|update| (session_id.clone(), update)),
                );
                updates
            }
        };
        for (session_id, update) in &mut updates {
            if let Some(run_id) = self.current_run_id(session_id) {
                querymt_agent_core::replay::stamp_run_id(update, run_id);
            }
        }
        TranslatedEvent {
            delegation,
            updates,
        }
    }

    /// Take current delegation observations, e.g. after the stream lagged.
    /// Returns the pre-child stage updates the connection now owes its
    /// client: a stage that changed while events were lost, or the `null`
    /// stage of a delegation that ended without a child meanwhile.
    #[doc(hidden)]
    pub fn restore_delegation_observations(
        &mut self,
        updates: &[DelegationUpdateNotification],
    ) -> Vec<(String, SessionUpdate)> {
        let mut stage_updates = Vec::new();
        for update in updates {
            if self.delegation_updates.restore_observation(update.clone())
                && self.capabilities.subagents
                && update.child_session_id.is_none()
            {
                stage_updates.extend(self.pending_stage_update(update));
            }
        }
        stage_updates
    }

    /// After a load seeded the history: take what the snapshot reported
    /// about delegations, without sending anything (the client has it from
    /// the snapshot). The snapshot's delegation states let live events of a
    /// delegation requested before the window be projected, and its pending
    /// stages are recorded as sent, so a delegation that later ends without
    /// a child gets its `null` stage.
    pub(crate) fn seed_load_delegations(&mut self, session_id: &str, snapshot: &LoadSnapshotView) {
        for update in snapshot
            .delegation_updates
            .iter()
            .filter(|update| update.session_id == session_id)
        {
            self.delegation_updates.restore_observation(update.clone());
        }
        for sent in &snapshot.delegate_stages {
            // A stage sent live is newer than the snapshot's.
            self.delegate_stages
                .entry(sent.delegation_id.clone())
                .or_insert_with(|| SentDelegationStage {
                    session_id: session_id.to_owned(),
                    tool_call_id: sent.tool_call_id.clone(),
                    stage: Some(sent.stage),
                });
        }
    }

    /// Translates one internal event into zero or more ordered JSON-RPC
    /// notifications for the owning connection.
    pub fn translate_notifications(&mut self, event: &EventEnvelope) -> Vec<serde_json::Value> {
        if let AgentEventKind::RuntimeChanged { runtime } = event.kind() {
            return vec![serde_json::json!({
                "jsonrpc": "2.0", "method": QMT_NOTIFICATION_RUNTIME_CHANGED,
                "params": {"version": 1, "session_id": event.session_id(), "runtime": runtime}
            })];
        }
        if let AgentEventKind::DelegateModelsChanged { revision } = event.kind() {
            return vec![delegate_models_changed_notification(
                event.session_id(),
                *revision,
            )];
        }
        if let AgentEventKind::McpServerAuthRequired {
            server_name,
            provider_id,
            error,
            kind,
        } = event.kind()
        {
            return vec![mcp_auth_required_notification(
                event.session_id(),
                server_name,
                provider_id,
                error.as_deref(),
                *kind,
            )];
        }
        if let AgentEventKind::ToolsChanged = event.kind() {
            return vec![tools_changed_notification(event.session_id())];
        }
        if let Some(notification) = input_state_notification(event) {
            return vec![notification];
        }

        // Handle ElicitationRequested specially - it's a custom notification, not a session/update
        if let AgentEventKind::ElicitationRequested {
            elicitation_id,
            session_id,
            message,
            requested_schema,
            source,
        } = event.kind()
        {
            return vec![serde_json::json!({
                "jsonrpc": "2.0",
                "method": "elicitation/requested",
                "params": {
                    "elicitationId": elicitation_id,
                    "sessionId": session_id,
                    "message": message,
                    "requestedSchema": requested_schema,
                    "source": source,
                }
            })];
        }

        let translated = self.translate_event(event);
        let mut notifications = Vec::new();
        if let Some(update) = translated.delegation {
            notifications.push(delegation_update_notification(update));
        }
        notifications.extend(translated.updates.into_iter().map(|(session_id, update)| {
            serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": update
                }
            })
        }));
        notifications
    }

    /// Single-notification adapter over [`Self::translate_notifications`].
    ///
    /// Prefer the plural form in delivery loops so no projected update is
    /// dropped when one event produces several ordered notifications.
    pub fn translate_notification(&mut self, event: &EventEnvelope) -> Option<serde_json::Value> {
        self.translate_notifications(event).into_iter().next()
    }

    /// Translates one internal event into zero or more ordered session updates.
    ///
    /// Updates that belong to a run carry its id in `_meta.querymt.runId`: the
    /// run [`Self::translate_state_update`] last observed for the session.
    pub fn translate_updates(&mut self, event: &EventEnvelope) -> Vec<SessionUpdate> {
        self.translate_event(event)
            .updates
            .into_iter()
            .map(|(_, update)| update)
            .collect()
    }

    fn translate_unstamped_updates(&mut self, event: &EventEnvelope) -> Vec<SessionUpdate> {
        match event.kind() {
            AgentEventKind::UserPromptBlock {
                message_id,
                client_prompt_id,
                block,
                slash_command,
            } => {
                self.structured_user_messages
                    .insert((event.session_id().to_owned(), message_id.clone()));
                vec![user_prompt_update(
                    message_id,
                    client_prompt_id.as_deref(),
                    block.clone(),
                    slash_command.as_ref(),
                )]
            }
            AgentEventKind::PromptReceived {
                message_id: Some(message_id),
                ..
            } => {
                let key = (event.session_id().to_owned(), message_id.clone());
                if self.structured_user_messages.remove(&key) {
                    Vec::new()
                } else {
                    self.translate_live_event(event)
                }
            }
            AgentEventKind::AssistantContentDelta {
                content,
                message_id,
            } => {
                if content.is_empty() {
                    return Vec::new();
                }
                self.streamed_assistant_messages
                    .insert((event.session_id().to_owned(), message_id.clone()));
                vec![SessionUpdate::AgentMessageChunk(
                    ContentChunk::new(ContentBlock::Text(TextContent::new(content.clone())))
                        .message_id(MessageId::from(message_id.clone())),
                )]
            }
            AgentEventKind::AssistantMessageStored {
                content,
                message_id: Some(message_id),
                ..
            } => {
                if content.is_empty() {
                    return Vec::new();
                }
                let key = (event.session_id().to_owned(), message_id.clone());
                if self.streamed_assistant_messages.remove(&key) {
                    Vec::new()
                } else {
                    vec![SessionUpdate::AgentMessageChunk(
                        ContentChunk::new(ContentBlock::Text(TextContent::new(content.clone())))
                            .message_id(MessageId::from(message_id.clone())),
                    )]
                }
            }
            _ => self.translate_live_event(event),
        }
    }

    /// Single-update adapter over [`Self::translate_updates`].
    ///
    /// Prefer the plural form; one event may produce several ordered updates
    /// (for example a terminal compaction followed by a usage snapshot).
    pub fn translate_update(&mut self, event: &EventEnvelope) -> Option<SessionUpdate> {
        self.translate_updates(event).into_iter().next()
    }

    /// Live-only projection for stateful session updates plus fallthrough to
    /// the shared stateless translation.
    #[expect(clippy::too_many_lines, reason = "baseline debt; split, do not copy")]
    fn translate_live_event(&mut self, event: &EventEnvelope) -> Vec<SessionUpdate> {
        let session_id = event.session_id().to_owned();
        match event.kind() {
            AgentEventKind::SessionModeChanged { mode } => {
                self.config
                    .entry(session_id)
                    .or_default()
                    .observe(event.kind());
                vec![SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(
                    SessionModeId::from(mode.as_str().to_string()),
                ))]
            }
            AgentEventKind::SessionConfigChanged { .. } => {
                let config = self.config.entry(session_id).or_default();
                config.observe(event.kind());
                config
                    .snapshot()
                    .map(|options| {
                        vec![SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(
                            options,
                        ))]
                    })
                    .unwrap_or_default()
            }
            AgentEventKind::SessionMetadataUpdated { title, updated_at } => {
                let mut update = SessionInfoUpdate::new();
                if let Some(title) = title {
                    update.title = match title {
                        Some(title) => MaybeUndefined::Value(title.clone()),
                        None => MaybeUndefined::Null,
                    };
                }
                if let Some(updated_at) = updated_at {
                    update.updated_at = MaybeUndefined::Value(updated_at.clone());
                }
                vec![SessionUpdate::SessionInfoUpdate(update)]
            }
            AgentEventKind::ProviderChanged {
                provider,
                model,
                context_limit,
                provider_node_id,
                ..
            } => {
                let usage = self.usage.entry(session_id.clone()).or_default();
                let switched = usage.selects_other_model(event.kind());
                usage.observe(&session_id, event.seq(), event.kind());
                let config = self.config.entry(session_id).or_default();
                config.observe(event.kind());
                // The last context measurement does not describe a different
                // model. A metadata-only `session_info_update` (no title, no
                // timestamp) tells every client, with or without notice
                // support; replay does not repeat it. Selecting the model the
                // session already uses (another configuration or node) keeps
                // the measurement and sends no signal. A translator that has
                // not seen a model yet cannot tell, and sends it.
                let mut updates = Vec::new();
                if switched {
                    updates.push(model_changed_update(
                        provider,
                        model,
                        provider_node_id.as_deref(),
                        *context_limit,
                        usage.compact_at,
                    ));
                }
                if let Some(options) = config.snapshot() {
                    updates.push(SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(
                        options,
                    )));
                }
                updates
            }
            AgentEventKind::LlmRequestEnd { context_tokens, .. } => {
                let usage = self.usage.entry(session_id.clone()).or_default();
                usage.observe(&session_id, event.seq(), event.kind());
                usage
                    .usage_update(*context_tokens)
                    .map(|update| vec![SessionUpdate::UsageUpdate(update)])
                    .unwrap_or_default()
            }
            // An attempt start only updates the reducer: publishing it would
            // flash an incomplete total during every in-flight request.
            AgentEventKind::LlmAttemptStarted { .. } => {
                self.usage.entry(session_id.clone()).or_default().observe(
                    &session_id,
                    event.seq(),
                    event.kind(),
                );
                Vec::new()
            }
            // A settlement changes accounting. Deliver it independently of
            // notice support and of context size.
            AgentEventKind::LlmAttemptSettled { .. } => {
                let usage = self.usage.entry(session_id.clone()).or_default();
                if usage.observe(&session_id, event.seq(), event.kind()) {
                    usage.accounting_update().into_iter().collect()
                } else {
                    Vec::new()
                }
            }
            AgentEventKind::HookNotice {
                event_name,
                message,
                is_error,
            } => {
                if !self.capabilities.notices {
                    return Vec::new();
                }
                let severity = if *is_error {
                    NoticeSeverity::Error
                } else {
                    NoticeSeverity::Info
                };
                let title = if event_name.is_empty() {
                    "Hook notice"
                } else {
                    event_name.as_str()
                };
                vec![SessionUpdate::Notice(
                    Notice::new(severity, title).description(message.clone()),
                )]
            }
            AgentEventKind::SkillProblemsChanged { problems } => {
                if !self.capabilities.notices {
                    return Vec::new();
                }
                vec![SessionUpdate::Notice(skill_problems_notice(problems))]
            }
            AgentEventKind::SlashCommandsChanged { commands } => {
                match serde_json::from_value::<
                    Vec<querymt_agent_kernel::acp::protocol::AvailableCommand>,
                >(commands.clone())
                {
                    Ok(commands) => vec![SessionUpdate::AvailableCommandsUpdate(
                        querymt_agent_kernel::acp::protocol::AvailableCommandsUpdate::new(commands),
                    )],
                    Err(error) => {
                        log::warn!("ignoring malformed slash command list: {error}");
                        Vec::new()
                    }
                }
            }
            AgentEventKind::MiddlewareStopped {
                stop_type, reason, ..
            } => {
                if !self.capabilities.notices {
                    return Vec::new();
                }
                vec![SessionUpdate::Notice(
                    Notice::new(NoticeSeverity::Warning, stop_notice_title(*stop_type))
                        .description(reason.clone()),
                )]
            }
            AgentEventKind::OutputLimitRecovery {
                attempt,
                action,
                from_max_tokens,
                to_max_tokens,
                ..
            } => {
                if !self.capabilities.notices {
                    return Vec::new();
                }
                vec![SessionUpdate::Notice(Notice::new(
                    NoticeSeverity::Info,
                    output_limit_recovery_title(
                        *action,
                        *attempt,
                        *from_max_tokens,
                        *to_max_tokens,
                    ),
                ))]
            }
            todo_call @ AgentEventKind::ToolCallStart { tool_name, .. }
                if is_todo_write_tool(tool_name) =>
            {
                self.translate_todo_updates(&session_id, todo_plan_of(todo_call))
            }
            // A rewind changed the plan without a todowrite.
            restored @ AgentEventKind::TodoPlanRestored { .. } => {
                self.translate_todo_updates(&session_id, todo_plan_of(restored))
            }
            AgentEventKind::CompactionStart {
                compaction_id,
                token_estimate,
                slash_command,
            } => {
                if !self.capabilities.compaction {
                    return Vec::new();
                }
                let id = compaction_identity(compaction_id.as_deref(), event);
                // The last context measurement this session's usage
                // projection holds, or the compaction's own estimate.
                let usage = self.usage.entry(session_id.clone()).or_default();
                let before = querymt_agent_core::replay::compaction_tokens_before(
                    usage.context_used,
                    *token_estimate,
                );
                usage.open_compactions.insert(id.0.to_string(), before);
                let mut update = SessionUpdate::CompactionUpdate(CompactionUpdate::new(
                    id,
                    CompactionStatus::InProgress,
                ));
                querymt_agent_core::replay::stamp_compaction_tokens(
                    &mut update,
                    Some(before),
                    None,
                );
                if let Some(record) = slash_command {
                    querymt_agent_core::replay::stamp_slash_command(&mut update, record, None);
                }
                vec![update]
            }
            AgentEventKind::CompactionSummaryChunk {
                compaction_id,
                content,
            } => {
                if !self.capabilities.compaction || content.is_empty() {
                    return Vec::new();
                }
                vec![SessionUpdate::CompactionSummaryChunk(
                    CompactionSummaryChunk::new(
                        CompactionId::from(compaction_id.clone()),
                        ContentBlock::Text(TextContent::new(content.clone())),
                    ),
                )]
            }
            AgentEventKind::CompactionEnd {
                compaction_id,
                summary,
                context_tokens,
                ..
            } => {
                let mut updates = Vec::new();
                if self.capabilities.compaction {
                    let id = compaction_identity(compaction_id.as_deref(), event);
                    let before = self
                        .usage
                        .entry(session_id.clone())
                        .or_default()
                        .open_compactions
                        .remove(&*id.0);
                    let mut update = CompactionUpdate::new(id, CompactionStatus::Completed);
                    // The whole final summary, as one block, so a client that
                    // received chunks holds what a loaded session holds.
                    if !summary.trim().is_empty() {
                        update = update.summary(Some(vec![ContentBlock::Text(TextContent::new(
                            summary.clone(),
                        ))]));
                    }
                    let mut update = SessionUpdate::CompactionUpdate(update);
                    querymt_agent_core::replay::stamp_compaction_tokens(
                        &mut update,
                        before,
                        *context_tokens,
                    );
                    updates.push(update);
                }
                // Post-compaction usage snapshots are stable, ungated updates.
                if let Some(tokens) = context_tokens {
                    // The same rule as seeding and replay, whether or not
                    // this translator has seen the session's model yet.
                    let usage = self.usage.entry(session_id.clone()).or_default();
                    usage.observe(&session_id, event.seq(), event.kind());
                    if let Some(update) = usage.usage_update(*tokens) {
                        updates.push(SessionUpdate::UsageUpdate(update));
                    }
                }
                updates
            }
            AgentEventKind::CompactionFailed {
                compaction_id,
                reason,
                cancelled,
            } => {
                if !self.capabilities.compaction {
                    return Vec::new();
                }
                let before = self
                    .usage
                    .entry(session_id.clone())
                    .or_default()
                    .open_compactions
                    .remove(compaction_id.as_str());
                let mut update = CompactionUpdate::new(
                    CompactionId::from(compaction_id.clone()),
                    if *cancelled {
                        CompactionStatus::Cancelled
                    } else {
                        CompactionStatus::Failed
                    },
                );
                if !*cancelled {
                    update = update.error(reason.clone());
                }
                let mut update = SessionUpdate::CompactionUpdate(update);
                querymt_agent_core::replay::stamp_compaction_tokens(&mut update, before, None);
                vec![update]
            }
            AgentEventKind::ToolCallProgress {
                tool_call_id,
                tool_name,
                progress,
                total,
                message,
            } => tool_progress_update(
                tool_call_id,
                tool_name,
                *progress,
                *total,
                message.as_deref(),
            )
            .into_iter()
            .collect(),
            _ => translate_replayable_updates(event),
        }
    }

    /// Projects a todowrite snapshot to plan updates. Plan-operations clients
    /// receive item-based `plan_update` replacements with one deterministic
    /// per-session plan ID and a single `plan_removed` for dismissal; legacy
    /// clients retain the full-replacement `plan` update (an empty snapshot
    /// stays an empty replacement because legacy v1 has no removal variant).
    ///
    /// `plan` is the snapshot's entries (`todo_plan_of`): `None` for a
    /// malformed snapshot, which emits nothing, and empty for an
    /// explicitly-dismissed one. Every session update that follows a todowrite
    /// also carries the `querymt/plans` metadata patch, unless this connection
    /// was already told these plans.
    /// Bring this connection's view of a session's plan in line with the
    /// stored plan, after events may have been lost (a lagged stream drops
    /// the ephemeral rewind hint). Nothing is sent when the connection already
    /// has the stored plan, or the session has none and none was announced.
    pub(crate) fn reconcile_todo_plan(
        &mut self,
        session_id: &str,
        stored: Vec<querymt_agent_kernel::acp::protocol::PlanEntry>,
    ) -> Vec<SessionUpdate> {
        match self.announced_plans.get(session_id) {
            Some(announced) if *announced == stored => return Vec::new(),
            None if stored.is_empty() => return Vec::new(),
            _ => {}
        }
        self.translate_todo_updates(session_id, Some(stored))
    }

    fn translate_todo_updates(
        &mut self,
        session_id: &str,
        plan: Option<Vec<querymt_agent_kernel::acp::protocol::PlanEntry>>,
    ) -> Vec<SessionUpdate> {
        let Some(entries) = plan else {
            return Vec::new();
        };
        let previous = self
            .announced_plans
            .insert(session_id.to_owned(), entries.clone());
        let repeats_announced = previous.as_deref() == Some(entries.as_slice());
        let had_plan = previous.is_some_and(|previous| !previous.is_empty());

        let mut updates = Vec::with_capacity(2);
        if !self.capabilities.plan_operations {
            updates.push(SessionUpdate::Plan(Plan::new(entries.clone())));
        } else if !entries.is_empty() {
            updates.push(querymt_agent_core::replay::todo_plan_update(
                entries.clone(),
            ));
        } else if had_plan {
            updates.push(SessionUpdate::PlanRemoved(PlanRemoved::new(PlanId::from(
                QUERYMT_TODO_PLAN_ID.to_string(),
            ))));
        }
        if !repeats_announced {
            updates.push(plans_meta_patch(entries));
        }
        updates
    }
}

/// The `session_info_update` that moves a session's listed plans on a
/// connection: `_meta` sets only the top-level `querymt/plans` key, to the
/// value `session/list` reports, or to `null` when the plan is emptied.
fn plans_meta_patch(entries: Vec<querymt_agent_kernel::acp::protocol::PlanEntry>) -> SessionUpdate {
    let patch = querymt_agent_kernel::acp::protocol::Meta::from_iter([(
        querymt_agent_core::replay::QUERYMT_PLANS_META_KEY.to_owned(),
        querymt_agent_core::replay::todo_plans_meta(entries).unwrap_or(serde_json::Value::Null),
    )]);
    SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new().meta(patch))
}

/// Text shown for an MCP progress report: `"{message} ({pct}%)"`,
/// `"{message}"` or `"{pct}%"`; `None` when there is neither.
///
/// The percentage is floored and clamped to 0-100, and only computed when
/// `total` is positive.
fn progress_text(
    progress: Option<f64>,
    total: Option<f64>,
    message: Option<&str>,
) -> Option<String> {
    let pct = progress.zip(total).filter(|(_, t)| *t > 0.0).map(|(p, t)| {
        // Clamped to 0..=100 first, so the saturating cast is exact.
        (p / t * 100.0).floor().clamp(0.0, 100.0) as u8
    });
    match (message.filter(|m| !m.is_empty()), pct) {
        (Some(m), Some(pct)) => Some(format!("{m} ({pct}%)")),
        (Some(m), None) => Some(m.to_owned()),
        (None, Some(pct)) => Some(format!("{pct}%")),
        (None, None) => None,
    }
}

/// In-progress `tool_call_update` carrying MCP progress text.
fn tool_progress_update(
    tool_call_id: &str,
    tool_name: &str,
    progress: Option<f64>,
    total: Option<f64>,
    message: Option<&str>,
) -> Option<SessionUpdate> {
    let text = progress_text(progress, total, message)?;
    Some(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        ToolCallId::from(tool_call_id.to_owned()),
        ToolCallUpdateFields::new()
            .kind(tool_kind_for_tool(tool_name))
            .status(ToolCallStatus::InProgress)
            .content(vec![ToolCallContent::Content(Content::new(
                ContentBlock::Text(TextContent::new(text)),
            ))]),
    )))
}

/// Translate an internal agent event to a replay JSON-RPC notification.
///
/// Returns `None` if the event should not be sent to the client.
pub fn translate_replay_event_to_notification(event: &EventEnvelope) -> Option<serde_json::Value> {
    // Handle ElicitationRequested specially - it's a custom notification, not a session/update
    if let AgentEventKind::ElicitationRequested {
        elicitation_id,
        session_id,
        message,
        requested_schema,
        source,
    } = event.kind()
    {
        return Some(serde_json::json!({
            "jsonrpc": "2.0",
            "method": "elicitation/requested",
            "params": {
                "elicitationId": elicitation_id,
                "sessionId": session_id,
                "message": message,
                "requestedSchema": requested_schema,
                "source": source,
            }
        }));
    }

    let session_id = event.session_id().to_owned();
    let update = translate_replay_event_to_update(event)?;

    Some(serde_json::json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": update
        }
    }))
}

/// Translate an agent event to a single replay SessionUpdate.
///
/// Returns `None` if the event should not be sent to the client.
pub fn translate_replay_event_to_update(event: &EventEnvelope) -> Option<SessionUpdate> {
    translate_replayable_updates(event).into_iter().next()
}

pub fn translate_replay_event_to_updates(event: &EventEnvelope) -> Vec<SessionUpdate> {
    if let AgentEventKind::AssistantMessageStored {
        content,
        message_id,
        reasoning_parts,
        ..
    } = event.kind()
    {
        return stored_summary_updates(content, message_id.as_deref(), reasoning_parts);
    }
    translate_replayable_updates(event)
}

/// Stateless, replay-safe projection shared by replay translation and the live
/// fallthrough for conversation/tool events.
///
/// Streaming text deltas and per-block user prompts stay live-only (replay
/// reconstructs them from persisted messages), and stateful session updates
/// (mode/config, metadata, usage, notices, capability-gated plans, and
/// compaction) are projected by their owners instead.
fn translate_replayable_updates(event: &EventEnvelope) -> Vec<SessionUpdate> {
    querymt_agent_core::replay::replayable_updates(event.kind())
}

/// Resolves the protocol compaction identity for a compaction event. Live
/// events always carry an explicit ID; legacy persisted records derive a
/// deterministic identity from their stream position.
fn compaction_identity(explicit: Option<&str>, event: &EventEnvelope) -> CompactionId {
    match explicit {
        Some(id) if !id.is_empty() => CompactionId::from(id.to_string()),
        _ => querymt_agent_core::replay::legacy_compaction_id(event.seq()),
    }
}

/// Map tool names to ToolKind enum.
pub use querymt_agent_kernel::agent::utils::tool_kind_for_tool;

/// Check if an event belongs to a specific connection.
///
/// Also handles session forking (delegation) by propagating ownership to child sessions.
pub async fn is_event_owned(
    session_owners: &SessionOwnerMap,
    conn_id: &str,
    event: &EventEnvelope,
) -> bool {
    // Handle session forking - propagate ownership to child sessions
    if let AgentEventKind::SessionForked {
        parent_session_id,
        child_session_id,
        origin,
        ..
    } = event.kind()
        && matches!(origin, ForkOrigin::Delegation)
    {
        let mut owners = session_owners.lock().await;
        if let Some(subscribers) = owners.get(parent_session_id).cloned() {
            owners.insert(child_session_id.clone(), subscribers);
        }
    }

    // Check if this connection owns the session
    let owners = session_owners.lock().await;
    owners
        .get(event.session_id())
        .is_some_and(|subscribers| subscribers.contains(conn_id))
}

/// Re-export from session_registry — the single source of truth for config option shape.
/// Used by the config_option_update projection and by tests in this module.
#[cfg(test)]
use querymt_agent_kernel::agent::session_registry::config_options as session_config_options;

/// Handle an RPC request and return a response.
///
/// This function routes JSON-RPC methods to the appropriate `SendAgent` trait methods.
pub async fn handle_rpc_message<S: SendAgent>(
    agent: &S,
    session_owners: &SessionOwnerMap,
    pending_elicitations: &PendingElicitationMap,
    conn_id: &str,
    req: RpcMessage,
) -> RpcDispatchOutput {
    handle_rpc_message_with_context(
        agent,
        session_owners,
        pending_elicitations,
        conn_id,
        req,
        RpcDispatchContext::default(),
    )
    .await
}

#[expect(
    clippy::excessive_nesting,
    clippy::too_many_lines,
    reason = "baseline debt; split, do not copy"
)]
pub async fn handle_rpc_message_with_context<S: SendAgent>(
    agent: &S,
    session_owners: &SessionOwnerMap,
    pending_elicitations: &PendingElicitationMap,
    conn_id: &str,
    req: RpcMessage,
    context: RpcDispatchContext,
) -> RpcDispatchOutput {
    let rpc_method = req.method.clone();
    let rpc_params = req.params.clone();
    let mut notifications = Vec::new();
    // A `session/load` that answered: its held live events are released once
    // the transport has sent the response.
    let mut load_release: Option<(crate::delivery::LoadHold, Option<crate::delivery::LoadCut>)> =
        None;
    let result: Result<serde_json::Value, Error> =
        run_with_acp_span(&rpc_method, &rpc_params, async {
            let method = req.method.clone();
            match method.as_str() {
                m if m == AGENT_METHOD_NAMES.initialize => {
                    match serde_json::from_value::<querymt_agent_kernel::acp::protocol::InitializeRequest>(
                        req.params,
                    ) {
                        Ok(params) => {
                            let supports_form_elicitation = params
                                .client_capabilities
                                .elicitation
                                .as_ref()
                                .is_some_and(|elicitation| elicitation.form.is_some());
                            let capabilities = AcpSessionUpdateCapabilities::from_client_capabilities(
                                &params.client_capabilities,
                            );
                            let session_load =
                                AcpSessionLoadPreferences::from_client_capabilities(
                                    &params.client_capabilities,
                                );
                            let response = agent.initialize(params).await;
                            if response.is_ok() {
                                // Parse Preview capabilities once per connection
                                // so gating stays isolated to this client.
                                if let Some(translator) = context.translator.as_ref()
                                    && let Ok(mut translator) = translator.lock()
                                {
                                    translator.set_capabilities(capabilities);
                                }
                                if let Some(preferences) = context.session_load.as_ref()
                                    && let Ok(mut preferences) = preferences.lock()
                                {
                                    *preferences = session_load;
                                }
                                if let Some(registry) = context.elicitation_recovery.as_ref() {
                                    registry
                                        .record_client_capabilities(
                                            conn_id,
                                            supports_form_elicitation,
                                        )
                                        .await;
                                }
                            }
                            response.map(|r| serde_json::to_value(r).unwrap())
                        }
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }
                m if m == AGENT_METHOD_NAMES.authenticate => {
                    match serde_json::from_value(req.params) {
                        Ok(params) => agent
                            .authenticate(params)
                            .await
                            .map(|r| serde_json::to_value(r).unwrap()),
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }

                m if m == AGENT_METHOD_NAMES.session_new => {
                    match serde_json::from_value(req.params) {
                        Ok(params) => {
                            // MCP attachments are now resolved internally by the
                            // materializer via the runtime attachment source.
                            let response = agent.new_session(params).await;
                            match response {
                                Ok(r) => {
                                    let session_id = r.session_id.to_string();
                                    if let (Some(translator), Some(options)) = (context.translator.as_ref(), r.config_options.as_ref()) {
                                        translator.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).seed_config_options(&session_id, options);
                                    }
                                    attach_rpc_session(
                                        agent,
                                        session_owners,
                                        conn_id,
                                        &context,
                                        &session_id,
                                        false,
                                    )
                                    .await?;
                                    if let Some(notification) =
                                        available_commands_session_update(agent, &session_id).await
                                    {
                                        notifications.push(notification);
                                    }
                                    Ok(serde_json::to_value(r).unwrap())
                                }
                                Err(e) => Err(e),
                            }
                        }
                        Err(e) => Err(Error::invalid_params().data(serde_json::json!({
                            "error": e.to_string()
                        }))),
                    }
                }
                m if m == AGENT_METHOD_NAMES.session_prompt => {
                    match serde_json::from_value::<querymt_agent_kernel::acp::protocol::PromptRequest>(req.params) {
                        Ok(params) => {
                            let session_id = params.session_id.to_string();
                            attach_rpc_session(
                                agent,
                                session_owners,
                                conn_id,
                                &context,
                                &session_id,
                                true,
                            )
                            .await?;
                            let mut response = agent.prompt(params).await?;
                            // The reply carries the last `session_seq` the run
                            // produced. Hold the response until this connection
                            // delivered every update up to it (bounded; a lost
                            // delivery is logged and the response proceeds). A
                            // missing tip means "no watermark".
                            if let Some(tip) = crate::delivery::take_event_tip(&mut response)
                                && let Some(delivery) = context.delivery.as_ref()
                            {
                                delivery.hold_response_for_updates(&session_id, tip).await;
                            }
                            Ok(serde_json::to_value(response).unwrap())
                        }
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }

                m if m == AGENT_METHOD_NAMES.session_cancel => {
                    match serde_json::from_value(req.params) {
                        Ok(params) => agent.cancel(params).await.map(|_| serde_json::Value::Null),
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }
                m if m == AGENT_METHOD_NAMES.session_fork => {
                    match serde_json::from_value(req.params) {
                        Ok(params) => match agent.fork_session(params).await {
                            Ok(r) => {
                                let fork_id = r.session_id.to_string();
                                if let Some(notification) =
                                    available_commands_session_update(agent, &fork_id).await
                                {
                                    notifications.push(notification);
                                }
                                Ok(serde_json::to_value(r).unwrap())
                            }
                            Err(e) => Err(e),
                        },
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }
                m if m == AGENT_METHOD_NAMES.session_list => {
                    match serde_json::from_value(req.params) {
                        Ok(params) => agent
                            .list_sessions(params)
                            .await
                            .map(|r| serde_json::to_value(r).unwrap()),
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }
                m if m == AGENT_METHOD_NAMES.session_load => {
                    match serde_json::from_value::<querymt_agent_kernel::acp::protocol::LoadSessionRequest>(
                        req.params,
                    ) {
                        Ok(params) => {
                            rpc_session_load(
                                agent,
                                session_owners,
                                conn_id,
                                &context,
                                params,
                                &mut notifications,
                                &mut load_release,
                            )
                            .await
                        }
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }
                m if m == AGENT_METHOD_NAMES.session_resume => {
                    match serde_json::from_value::<querymt_agent_kernel::acp::protocol::ResumeSessionRequest>(
                        req.params,
                    ) {
                        Ok(params) => {
                            let session_id = params.session_id.to_string();
                            let response = agent.resume_session(params).await;
                            match response {
                                Ok(r) => {
                                    attach_rpc_session(
                                        agent,
                                        session_owners,
                                        conn_id,
                                        &context,
                                        &session_id,
                                        false,
                                    )
                                    .await?;
                                    if let Some(notification) =
                                        available_commands_session_update(agent, &session_id).await
                                    {
                                        notifications.push(notification);
                                    }
                                    Ok(serde_json::to_value(r).unwrap())
                                }
                                Err(e) => Err(e),
                            }
                        }
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }
                m if m == AGENT_METHOD_NAMES.session_close => {
                    match serde_json::from_value::<querymt_agent_kernel::acp::protocol::CloseSessionRequest>(req.params)
                    {
                        Ok(params) => {
                            let session_id = params.session_id.to_string();
                            let result = agent.close_session(params).await;
                            if result.is_ok()
                                && let Some(translator) = context.translator.as_ref()
                                && let Ok(mut translator) = translator.lock()
                            {
                                translator.forget_session(&session_id);
                            }
                            result.map(|r| serde_json::to_value(r).unwrap())
                        }
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }
                m if m == AGENT_METHOD_NAMES.session_delete => {
                    match serde_json::from_value(req.params) {
                        Ok(params) => agent
                            .delete_session(params)
                            .await
                            .map(|r| serde_json::to_value(r).unwrap()),
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }
                m if m == AGENT_METHOD_NAMES.session_set_config_option => {
                    match serde_json::from_value(req.params) {
                        Ok(params) => agent
                            .set_session_config_option(params)
                            .await
                            .map(|r| serde_json::to_value(r).unwrap()),
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }
                m if m == AGENT_METHOD_NAMES.session_set_mode => {
                    match serde_json::from_value(req.params) {
                        Ok(params) => agent
                            .set_session_mode(params)
                            .await
                            .map(|r| serde_json::to_value(r).unwrap()),
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }
                m if m == querymt_agent_kernel::acp::protocol::SET_SESSION_MODEL_METHOD_NAME => {
                    match serde_json::from_value(req.params) {
                        Ok(params) => agent
                            .set_session_model(params)
                            .await
                            .map(|r| serde_json::to_value(r).unwrap()),
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }

                "elicitation_result" => {
                    #[derive(Deserialize)]
                    struct ElicitationResultParams {
                        elicitation_id: String,
                        #[serde(default, alias = "sessionId")]
                        session_id: Option<String>,
                        action: String,
                        content: Option<serde_json::Value>,
                    }
                    match serde_json::from_value::<ElicitationResultParams>(req.params) {
                        Ok(params) => {
                            // Parse action string to enum
                            let action_result = match params.action.as_str() {
                                "accept" => Ok(querymt_agent_kernel::elicitation::ElicitationAction::Accept),
                                "decline" => Ok(querymt_agent_kernel::elicitation::ElicitationAction::Decline),
                                "cancel" => Ok(querymt_agent_kernel::elicitation::ElicitationAction::Cancel),
                                _ => Err(Error::invalid_params().data(serde_json::json!({
                                    "error": format!("Invalid action: {}", params.action)
                                }))),
                            };

                            match action_result {
                                Ok(action) => {
                                    let response = querymt_agent_kernel::elicitation::ElicitationResponse {
                                        action,
                                        content: params.content,
                                    };

                                    if let Some(query_agent) =
                                        agent.local()
                                    {
                                        match querymt_agent_kernel::elicitation::resolve_elicitation_from_connection(
                                            query_agent,
                                            params.session_id.as_deref(),
                                            &params.elicitation_id,
                                            conn_id,
                                            response,
                                        )
                                        .await?
                                        {
                                            querymt_agent_kernel::elicitation::ElicitationResolution::Resolved => {
                                                if let (Some(registry), Some(session_id)) = (
                                                    context.elicitation_recovery.as_ref(),
                                                    params.session_id.as_deref(),
                                                ) {
                                                    registry
                                                        .retire_session_if_idle(session_id, query_agent)
                                                        .await;
                                                }
                                                Ok(serde_json::Value::Null)
                                            }
                                            querymt_agent_kernel::elicitation::ElicitationResolution::StaleDelivery => {
                                                Err(crate::elicitation_recovery::elicitation_recovery_denied(
                                                    crate::elicitation_recovery::ElicitationRecoveryDenialReason::Unauthorized,
                                                ))
                                            }
                                            querymt_agent_kernel::elicitation::ElicitationResolution::NotFound => {
                                                Err(Error::internal_error().data(serde_json::json!({
                                                    "message": "No pending elicitation for this elicitation_id",
                                                    "elicitationId": params.elicitation_id,
                                                    "sessionId": params.session_id,
                                                })))
                                            }
                                        }
                                    } else {
                                        let sender = pending_elicitations
                                            .lock()
                                            .await
                                            .remove(&params.elicitation_id)
                                            .map(|entry| entry.sender);
                                        if let Some(sender) = sender {
                                            let _ = sender.send(response);
                                            Ok(serde_json::Value::Null)
                                        } else {
                                            Err(Error::internal_error().data(
                                                "No pending elicitation for this elicitation_id",
                                            ))
                                        }
                                    }
                                }
                                Err(e) => Err(e),
                            }
                        }
                        Err(e) => Err(Error::invalid_params()
                            .data(serde_json::json!({"error": e.to_string()}))),
                    }
                }

                // The two elicitation-recovery methods are served by the ACP
                // extension through the router; this connection's id and
                // recovery registry go into the call's `TypeMap`.
                m if matches!(
                    normalize_querymt_ext_method(m),
                    crate::elicitation_recovery::ELICITATION_RECOVERY_LIST_PENDING_METHOD
                        | crate::elicitation_recovery::ELICITATION_RECOVERY_ATTACH_METHOD
                ) =>
                {
                    let name = normalize_querymt_ext_method(m);
                    let Some(local_agent) = agent.local() else {
                        // A transport double, answered in the old order: a
                        // connection without a registry is denied, then the
                        // parameters are read, then there is no local agent.
                        if context.elicitation_recovery.is_none() {
                            return Err(crate::elicitation_recovery::elicitation_recovery_denied(
                                crate::elicitation_recovery::ElicitationRecoveryDenialReason::InsecureTransport,
                            ));
                        }
                        let invalid = |error: serde_json::Error| {
                            Error::invalid_params().data(serde_json::json!({"error": error.to_string()}))
                        };
                        if name == crate::elicitation_recovery::ELICITATION_RECOVERY_ATTACH_METHOD {
                            serde_json::from_value::<crate::elicitation_recovery::AttachPendingElicitationSessionRequest>(req.params)
                                .map_err(invalid)?;
                        } else {
                            serde_json::from_value::<crate::elicitation_recovery::ListPendingElicitationSessionsRequest>(req.params)
                                .map_err(invalid)?;
                        }
                        return Err(Error::internal_error().data("Recovery requires a local agent"));
                    };
                    let mut extras = querymt_agent_core::type_map::TypeMap::new();
                    if let Some(registry) = context.elicitation_recovery.clone() {
                        extras.insert(crate::extension::ConnectionId(conn_id.to_string()));
                        extras.insert(registry);
                    }
                    let params = serde_json::value::to_raw_value(&req.params)
                        .map_err(Error::into_internal_error)?;
                    let response = local_agent
                        .call_extension_method(name, &params, &extras)
                        .await?;
                    if name
                        == crate::elicitation_recovery::ELICITATION_RECOVERY_ATTACH_METHOD
                    {
                        // The handler authorized the attach, so the parameters
                        // name the session to attach.
                        let session_id = req
                            .params
                            .get("session_id")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        attach_rpc_session(
                            agent,
                            session_owners,
                            conn_id,
                            &context,
                            session_id,
                            true,
                        )
                        .await?;
                    }
                    Ok(response)
                }

                // Forward QueryMT extension methods to the agent's ext_method handler.
                m if m.starts_with("_querymt/") || m.starts_with("querymt/") => {
                    rpc_querymt_ext_method(
                        agent,
                        session_owners,
                        conn_id,
                        &context,
                        m,
                        &req.params,
                        &mut notifications,
                    )
                    .await
                }

                _ => Err(Error::method_not_found()),
            }
        })
        .await;

    let response = match (req.id, result) {
        (Some(id), Ok(res)) => Some(RpcResponse {
            jsonrpc: "2.0".to_string(),
            result: Some(res),
            error: None,
            id,
        }),
        (Some(id), Err(e)) => Some(RpcResponse {
            jsonrpc: "2.0".to_string(),
            result: None,
            error: Some(serde_json::to_value(e).unwrap()),
            id,
        }),
        (None, Ok(_)) => None,
        (None, Err(e)) => {
            log::warn!("JSON-RPC notification '{}' failed: {}", rpc_method, e);
            None
        }
    };

    RpcDispatchOutput {
        notifications,
        response,
        // Only `session/load` replays history through the notification queue;
        // every other method keeps the respond-first ordering.
        notify_before_response: rpc_method == AGENT_METHOD_NAMES.session_load,
        load_release,
    }
}

/// `session/load` of the ACP dispatcher.
///
/// Each large dispatcher arm runs in its own boxed future, so the
/// dispatcher's stack frame does not grow with the sum of all arms
/// (unoptimized builds give every arm's temporaries their own slots).
fn rpc_session_load<'a, S: SendAgent>(
    agent: &'a S,
    session_owners: &'a SessionOwnerMap,
    conn_id: &'a str,
    context: &'a RpcDispatchContext,
    params: querymt_agent_kernel::acp::protocol::LoadSessionRequest,
    notifications: &'a mut Vec<serde_json::Value>,
    load_release: &'a mut Option<(crate::delivery::LoadHold, Option<crate::delivery::LoadCut>)>,
) -> futures_util::future::BoxFuture<'a, Result<serde_json::Value, Error>> {
    Box::pin(async move {
        let session_id = params.session_id.to_string();
        // Live events of the session wait from here until the
        // response is out (see `ConnectionDelivery::begin_load`).
        let hold = context
            .delivery
            .as_ref()
            .map(|delivery| delivery.begin_load(&session_id));
        // MCP attachments are now resolved internally by the
        // materializer via the runtime attachment source.
        let response = agent.load_session(params).await;
        match response {
            Ok(r) => {
                // The cut and the translator seed read the
                // snapshot together, once.
                let snapshot = LoadSnapshotView::from_meta(r.meta.as_ref());
                let mut cut = snapshot.as_ref().map(|snapshot| snapshot.cut);
                if let Some(translator) = context.translator.as_ref() {
                    let recovered = seed_translator_from_load(
                        agent.local(),
                        &session_id,
                        &r,
                        snapshot.as_ref(),
                        translator,
                    )
                    .await;
                    notifications.extend(recovered.into_iter().map(delegation_update_notification));
                }
                let request_lock = session_owners.request_lock(&session_id, conn_id).await;
                let _request_guard = request_lock.lock().await;
                let ownership_inserted = attach_rpc_session_locked(
                    agent,
                    session_owners,
                    conn_id,
                    context,
                    &session_id,
                    false,
                )
                .await?;
                let mut value = serde_json::to_value(r).unwrap();
                let capabilities = context.session_update_capabilities();
                scope_load_cursor_updates(
                    value
                        .get_mut("_meta")
                        .and_then(serde_json::Value::as_object_mut),
                    capabilities,
                );
                let local_agent = agent.local();
                if let (Some(hooks), Some(local_agent)) =
                    (context.session_hooks.as_ref(), local_agent)
                    && let Err(error) = hooks
                        .on_session_loaded(local_agent, &session_id, &mut value)
                        .await
                {
                    if ownership_inserted {
                        unsubscribe_connection(session_owners, &session_id, conn_id).await;
                    }
                    return Err(error);
                }
                if local_agent.is_some() && context.prefers_snapshot_history() {
                    // The client hydrates conversation
                    // history from the load-response
                    // snapshot, so the expensive event and
                    // message reads that only feed replay
                    // are skipped entirely.
                    tracing::debug!(
                        session.id = %session_id,
                        "skipping ACP history replay for snapshot-capable client"
                    );
                } else if let Some(local_agent) = local_agent {
                    let replay = crate::stdio::replay_loaded_session_with_cut(
                        local_agent,
                        &session_id,
                        &capabilities,
                    )
                    .await;
                    let (replay, _, replay_cut) = match replay {
                        Ok(replay) => replay,
                        Err(error) => {
                            if ownership_inserted {
                                unsubscribe_connection(session_owners, &session_id, conn_id).await;
                            }
                            return Err(error);
                        }
                    };
                    cut = Some(replay_cut);
                    for notification in replay {
                        let mut params = serde_json::to_value(notification)
                            .map_err(Error::into_internal_error)?;
                        params["_meta"]["querymtReplay"] = serde_json::Value::Bool(true);
                        notifications.push(serde_json::json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": params,
                        }));
                    }
                }
                if let Some(notification) =
                    available_commands_session_update(agent, &session_id).await
                {
                    notifications.push(notification);
                }
                if let Some(hold) = hold {
                    // More live events than the connection can
                    // buffer arrived: answering would leave a
                    // gap, so the load fails and can be retried.
                    if hold.check().is_err() {
                        if ownership_inserted {
                            unsubscribe_connection(session_owners, &session_id, conn_id).await;
                        }
                        return Err(Error::internal_error().data(
                                serde_json::json!({
                                    "message": "Too many live events arrived while loading the session; retry the load",
                                    "sessionId": session_id,
                                }),
                            ));
                    }
                    *load_release = Some((hold, cut));
                }
                Ok(value)
            }

            Err(e) => Err(e),
        }
    })
}

/// A QueryMT extension method of the ACP dispatcher (see
/// [`rpc_session_load`]). ACP extension methods carry a leading underscore
/// on the wire and the SDK keeps it; WebSocket clients may send either
/// shape, so `method` is normalized here (stdio does the same via
/// `normalize_querymt_ext_request`).
#[expect(
    clippy::excessive_nesting,
    reason = "baseline debt; split, do not copy"
)]
fn rpc_querymt_ext_method<'a, S: SendAgent>(
    agent: &'a S,
    session_owners: &'a SessionOwnerMap,
    conn_id: &'a str,
    context: &'a RpcDispatchContext,
    method: &'a str,
    params: &'a serde_json::Value,
    notifications: &'a mut Vec<serde_json::Value>,
) -> futures_util::future::BoxFuture<'a, Result<serde_json::Value, Error>> {
    Box::pin(async move {
        let ext_method = normalize_querymt_ext_method(method);
        let raw_params = serde_json::value::RawValue::from_string(
            serde_json::to_string(params).unwrap_or_else(|_| "null".to_string()),
        )
        .unwrap_or_else(|_| serde_json::value::RawValue::from_string("null".to_string()).unwrap());
        // Where the session is and whether it is attached first: the method's
        // registration says (design D4).
        let scope = agent.ext_method_scope(ext_method, &raw_params);
        let session_id_for_owner = scope.as_ref().map(|scope| scope.session_id.clone());
        let ext_req = querymt_agent_kernel::acp::protocol::ExtRequest::new(
            ext_method,
            std::sync::Arc::from(raw_params),
        );
        let attached_before_request = scope.as_ref().is_some_and(|scope| scope.attach_first);
        let _ownership_request_guard = if attached_before_request {
            if let Some(session_id) = session_id_for_owner.as_deref() {
                Some(
                    session_owners
                        .request_lock(session_id, conn_id)
                        .await
                        .lock_owned()
                        .await,
                )
            } else {
                None
            }
        } else {
            None
        };
        let ownership_inserted = if attached_before_request {
            if let Some(session_id) = session_id_for_owner.as_deref() {
                attach_rpc_session_locked(
                    agent,
                    session_owners,
                    conn_id,
                    context,
                    session_id,
                    matches!(
                        ext_method,
                        "querymt/session/steer" | "querymt/session/queue"
                    ),
                )
                .await?
            } else {
                false
            }
        } else {
            false
        };
        let response = agent
            .ext_method(ext_req)
            .await
            .map(|r| serde_json::from_str(r.0.get()).unwrap_or(serde_json::Value::Null));
        match response {
            Ok(mut value) => {
                scope_ext_response_cursor_updates(
                    ext_method,
                    &mut value,
                    context.session_update_capabilities(),
                );
                let session_id = session_id_for_owner
                    .clone()
                    .or_else(|| querymt_session_id_from_response(ext_method, &value));
                if let Some(session_id) = session_id {
                    let mut post_attach_guard = None;
                    let mut post_attach_inserted = false;
                    if !attached_before_request {
                        let request_lock = session_owners.request_lock(&session_id, conn_id).await;
                        post_attach_guard = Some(request_lock.lock_owned().await);
                        post_attach_inserted = attach_rpc_session_locked(
                            agent,
                            session_owners,
                            conn_id,
                            context,
                            &session_id,
                            false,
                        )
                        .await?;
                    }

                    // `createSession` with `attach: false` returns a session that
                    // exists only on the owner host; there is nothing attached to
                    // post-process until the client attaches it.
                    let attached = !(normalize_querymt_ext_method(ext_method)
                        == "querymt/remote/createSession"
                        && value.get("attached").and_then(serde_json::Value::as_bool)
                            == Some(false));
                    if attached
                        && let (Some(hooks), Some(local_agent)) =
                            (context.session_hooks.as_ref(), agent.local())
                        && let Err(error) = hooks
                            .on_remote_session_attached(local_agent, &session_id, &mut value)
                            .await
                    {
                        if ownership_inserted || post_attach_inserted {
                            unsubscribe_connection(session_owners, &session_id, conn_id).await;
                        }
                        return Err(error);
                    }
                    drop(post_attach_guard);
                    if ext_method == "querymt/session/runtimeState"
                        && params["wait_for_updates"] == true
                        && value["phase"] == "idle"
                        && let Some(delivery) = context.delivery.as_ref()
                        && let Some(local) = agent.local()
                    {
                        use crate::delivery::{PROMPT_WAIT_LIMIT, WaitOutcome};
                        let runtime = serde_json::from_value(value.clone())
                            .map_err(Error::into_internal_error)?;
                        let synced = tokio::time::timeout(PROMPT_WAIT_LIMIT, async {
                            let marker =
                                querymt_agent_kernel::agent::handle::ext_methods::session_delivery_barrier(local, &session_id, runtime).await?;
                            if marker.tip > 0
                                && marker.runtime.phase
                                    == querymt_agent_kernel::agent::messages::SessionRuntimePhase::Idle
                                && delivery
                                    .wait_for_tip(&session_id, marker.tip, PROMPT_WAIT_LIMIT)
                                    .await
                                    != WaitOutcome::Delivered
                            {
                                return Err(Error::internal_error()
                                    .data("session update delivery could not be confirmed"));
                            }
                            serde_json::to_value(marker.runtime).map_err(Error::into_internal_error)
                        })
                        .await;
                        match synced {
                            Ok(Ok(observed)) => value = observed,
                            Ok(Err(error)) => return Err(error),
                            _ => {
                                return Err(Error::internal_error()
                                    .data("session update delivery could not be confirmed"));
                            }
                        }
                    }
                    if let Some(attached_id) =
                        remote_attached_session_id(ext_method, params, &value)
                        && let Some(notification) =
                            available_commands_session_update(agent, &attached_id).await
                    {
                        notifications.push(notification);
                    }
                }
                Ok(value)
            }
            Err(e) => {
                if ownership_inserted && let Some(session_id) = session_id_for_owner.as_deref() {
                    unsubscribe_connection(session_owners, session_id, conn_id).await;
                }
                Err(e)
            }
        }
    })
}

async fn available_commands_session_update<S: SendAgent>(
    agent: &S,
    session_id: &str,
) -> Option<serde_json::Value> {
    let notification = agent.available_slash_commands(session_id).await?;
    let params = serde_json::to_value(&notification).ok()?;
    Some(serde_json::json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": params,
    }))
}

/// Create a method-specific ACP span, set remote parent if present, and
/// run the future inside it.
///
/// Core ACP methods get individual span names (e.g. `acp.load_session`);
/// everything else uses the existing `#[instrument]` inside the handler,
/// so we only create a generic context span here.
async fn run_with_acp_span<T, F>(method: &str, params: &serde_json::Value, fut: F) -> T
where
    F: Future<Output = T>,
    T: AcpSpanOutcome,
{
    use tracing::Instrument;
    use tracing_opentelemetry::OpenTelemetrySpanExt;

    let span = acp_method_span(method);

    if let Some(meta) = params.get("_meta")
        && let Some(parent_cx) =
            querymt_agent_kernel::acp::trace_context::extract_acp_trace_context(meta)
    {
        let _ = span.set_parent(parent_cx);
    }

    let output = fut.instrument(span.clone()).await;
    output.record_on(&span);
    output
}

/// What a handled ACP request tells its span when it finishes.
trait AcpSpanOutcome {
    fn record_on(&self, span: &tracing::Span);
}

impl AcpSpanOutcome for () {
    fn record_on(&self, _span: &tracing::Span) {}
}

impl<T> AcpSpanOutcome for Result<T, Error> {
    /// A failed request marks its span as an error with the JSON-RPC code as
    /// `error.type` (`rpc.response.status_code` is the semantic-convention
    /// name for the code itself). The message is not exported: it may carry
    /// user-provided text.
    fn record_on(&self, span: &tracing::Span) {
        use opentelemetry::trace::Status;
        use tracing_opentelemetry::OpenTelemetrySpanExt;
        if let Err(error) = self {
            span.set_attribute("error.type", "rpc_error");
            span.set_attribute("rpc.response.status_code", i64::from(i32::from(error.code)));
            span.set_status(Status::error(""));
        }
    }
}

/// Map an ACP method string to a named tracing span.
///
/// Core ACP methods (defined in `AGENT_METHOD_NAMES`) get individual span
/// names for direct readability in Grafana.  Extension and unknown methods
/// get a single `acp.ext_method` span with the method name as attribute.
fn acp_method_span(method: &str) -> tracing::Span {
    use opentelemetry_semantic_conventions::attribute::{RPC_METHOD, RPC_SYSTEM_NAME};

    let names = &AGENT_METHOD_NAMES;

    match method {
        m if m == names.initialize => tracing::info_span!(
            "acp.initialize",
            { RPC_SYSTEM_NAME } = "jsonrpc",
            { RPC_METHOD } = %method,
        ),
        m if m == names.authenticate => tracing::info_span!(
            "acp.authenticate",
            { RPC_SYSTEM_NAME } = "jsonrpc",
            { RPC_METHOD } = %method,
        ),
        m if m == names.session_new => tracing::info_span!(
            "acp.new_session",
            { RPC_SYSTEM_NAME } = "jsonrpc",
            { RPC_METHOD } = %method,
        ),
        m if m == names.session_prompt => tracing::info_span!(
            "acp.prompt",
            { RPC_SYSTEM_NAME } = "jsonrpc",
            { RPC_METHOD } = %method,
        ),
        m if m == names.session_cancel => tracing::info_span!(
            "acp.cancel",
            { RPC_SYSTEM_NAME } = "jsonrpc",
            { RPC_METHOD } = %method,
        ),
        m if m == names.session_load => tracing::info_span!(
            "acp.load_session",
            { RPC_SYSTEM_NAME } = "jsonrpc",
            { RPC_METHOD } = %method,
        ),
        m if m == names.session_list => tracing::info_span!(
            "acp.list_sessions",
            { RPC_SYSTEM_NAME } = "jsonrpc",
            { RPC_METHOD } = %method,
        ),
        m if m == names.session_close => tracing::info_span!(
            "acp.close_session",
            { RPC_SYSTEM_NAME } = "jsonrpc",
            { RPC_METHOD } = %method,
        ),
        m if m == names.session_resume => tracing::info_span!(
            "acp.resume_session",
            { RPC_SYSTEM_NAME } = "jsonrpc",
            { RPC_METHOD } = %method,
        ),
        // Extension methods and everything else: single acp.ext_method span
        // with the method name as attribute.  The #[instrument] was removed
        // from ext_method so this is the only span for extension requests.
        _ => tracing::info_span!(
            "acp.ext_method",
            { RPC_SYSTEM_NAME } = "jsonrpc",
            { RPC_METHOD } = %method,
        ),
    }
}

#[cfg(test)]
mod cursor_scope_tests {
    use super::*;
    use serde_json::{Value, json};

    fn page() -> Value {
        json!({
            "events": [],
            "cursorUpdates": [
                { "cursorId": "m:a1" },
                { "cursorId": "c:call-1" },
                { "cursorId": "k:cmp-1" },
            ],
        })
    }

    fn ids(page: &Value) -> Vec<&str> {
        page["cursorUpdates"]
            .as_array()
            .map(|updates| {
                updates
                    .iter()
                    .filter_map(|u| u["cursorId"].as_str())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn scoped(method: &str, capabilities: AcpSessionUpdateCapabilities) -> Value {
        let mut response = page();
        scope_ext_response_cursor_updates(method, &mut response, capabilities);
        response
    }

    #[test]
    fn client_without_cursor_support_gets_no_cursor_key() {
        let response = scoped(
            "querymt/session/history",
            AcpSessionUpdateCapabilities::default(),
        );
        assert!(response.get("cursorUpdates").is_none(), "{response}");
        assert!(response.get("events").is_some());
    }

    #[test]
    fn client_with_cursors_and_compaction_keeps_every_cursor() {
        let capabilities = AcpSessionUpdateCapabilities {
            cursors: true,
            compaction: true,
            ..Default::default()
        };
        let response = scoped("querymt/session/history", capabilities);
        assert_eq!(ids(&response), ["m:a1", "c:call-1", "k:cmp-1"]);
    }

    #[test]
    fn client_without_compaction_gets_no_compaction_cursor() {
        let capabilities = AcpSessionUpdateCapabilities {
            cursors: true,
            ..Default::default()
        };
        let response = scoped("querymt/session/history", capabilities);
        assert_eq!(ids(&response), ["m:a1", "c:call-1"]);
    }

    #[test]
    fn only_compaction_cursors_leave_no_empty_key() {
        let mut response = json!({ "cursorUpdates": [{ "cursorId": "k:cmp-1" }] });
        let capabilities = AcpSessionUpdateCapabilities {
            cursors: true,
            ..Default::default()
        };
        scope_ext_response_cursor_updates("_querymt/session/history", &mut response, capabilities);
        assert!(response.get("cursorUpdates").is_none(), "{response}");
    }

    #[test]
    fn other_extension_responses_are_untouched() {
        let response = scoped(
            "querymt/session/toolContent",
            AcpSessionUpdateCapabilities::default(),
        );
        assert_eq!(ids(&response).len(), 3);
    }

    #[test]
    fn load_snapshot_is_scoped_inside_the_response_meta() {
        let mut meta = serde_json::Map::new();
        meta.insert(SESSION_LOAD_SNAPSHOT_RESPONSE_KEY.into(), page());
        scope_load_cursor_updates(Some(&mut meta), AcpSessionUpdateCapabilities::default());
        assert!(
            meta[SESSION_LOAD_SNAPSHOT_RESPONSE_KEY]
                .get("cursorUpdates")
                .is_none()
        );
        // A load without a snapshot has nothing to scope.
        scope_load_cursor_updates(None, AcpSessionUpdateCapabilities::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt_agent_core::events::ReasoningPartStored;
    use querymt_agent_kernel::acp::protocol::{PlanEntryPriority, PlanEntryStatus};
    use querymt_agent_kernel::agent::core::AgentMode;

    #[test]
    fn unknown_session_errors_are_recognized() {
        assert!(is_unknown_session_error(
            &Error::invalid_params().data("unknown session")
        ));
        assert!(is_unknown_session_error(&Error::invalid_params().data(
            serde_json::json!({"message": "unknown session", "sessionId": "s"})
        )));
        assert!(!is_unknown_session_error(
            &Error::invalid_params().data("bad params")
        ));
        assert!(!is_unknown_session_error(
            &Error::internal_error().data("unknown session")
        ));
        assert!(!is_unknown_session_error(&Error::invalid_params()));
    }

    use querymt_agent_core::events::{AgentEventKind, DurableEvent, EventEnvelope, EventOrigin};
    use querymt_agent_kernel::session::backend::StorageBackend;
    use querymt_agent_kernel::session::projection::NewDurableEvent;
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::{Mutex, Notify};
    use tokio::time::{Duration, timeout};

    #[tokio::test]
    async fn session_subscriptions_support_multiple_connections_and_cleanup() {
        let subscriptions = SessionOwnerMap::default();
        subscribe_connection(&subscriptions, "session".to_string(), "conn-a").await;
        subscribe_connection(&subscriptions, "session".to_string(), "conn-b").await;

        let event = EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "event".into(),
            stream_seq: 1,
            session_id: "session".into(),
            timestamp: 1,
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::SessionCreated,
        });
        assert!(is_event_owned(&subscriptions, "conn-a", &event).await);
        assert!(is_event_owned(&subscriptions, "conn-b", &event).await);

        {
            let mut subscriptions = subscriptions.lock().await;
            subscriptions
                .get_mut("session")
                .expect("session subscriptions")
                .remove("conn-b");
        }
        assert!(is_event_owned(&subscriptions, "conn-a", &event).await);
        assert!(!is_event_owned(&subscriptions, "conn-b", &event).await);
        assert_eq!(
            subscriptions.lock().await.get("session"),
            Some(&HashSet::from(["conn-a".to_string()]))
        );
    }

    /// The session scope of an extension method now comes from the router
    /// (task 3.1), not from a list in this file.
    #[tokio::test]
    async fn session_ext_requests_register_session_ownership() {
        let agent = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let scope = |method: &str, params: serde_json::Value| {
            let raw = serde_json::value::RawValue::from_string(params.to_string()).unwrap();
            agent
                .handle
                .extension_method_scope(normalize_querymt_ext_method(method), &raw)
        };
        // `querymt/session/delegateModels` and `setDelegateModel` are the root's since 9.6: `delegate_assignment_methods_of_the_root_register_session_ownership` (querymt-agent, tests/it) covers them.
        for method in [
            "querymt/session/steer",
            "_querymt/session/queue",
            "querymt/session/discardQueuedInput",
            "querymt/session/runtimeState",
            "querymt/session/tools",
        ] {
            assert_eq!(
                scope(method, serde_json::json!({"sessionId": "parent"}))
                    .map(|scope| scope.session_id),
                Some("parent".into()),
                "{method}"
            );
        }
        assert_eq!(scope("querymt/capabilities", serde_json::json!({})), None);
        // The transport attaches the session before a steer, a queue and a
        // discard, and after the other calls.
        for (method, attach_first) in [
            ("querymt/session/steer", true),
            ("querymt/session/queue", true),
            ("querymt/session/discardQueuedInput", true),
            ("querymt/session/runtimeState", false),
            ("querymt/session/tools", false),
        ] {
            assert_eq!(
                scope(method, serde_json::json!({"session_id": "s"}))
                    .map(|scope| scope.attach_first),
                Some(attach_first),
                "{method}"
            );
        }
        // Without a session id there is no scope, so nothing is attached
        // before the handler answers the missing parameter.
        for params in [serde_json::json!({}), serde_json::json!({"session_id": ""})] {
            for method in ["querymt/session/steer", "querymt/session/tools"] {
                assert!(scope(method, params.clone()).is_none(), "{method} {params}");
            }
        }
    }

    #[test]
    fn input_lifecycle_events_translate_to_input_state_notifications() {
        let cases = [
            (
                AgentEventKind::SteeringAccepted {
                    run_id: "run-1".into(),
                    input_id: "input-1".into(),
                    position: 2,
                    blocks: vec![ContentBlock::Text(TextContent::new("steer"))],
                    accepted_at_ms: Some(10),
                },
                serde_json::json!({
                    "version": 1,
                    "session_id": "s-1",
                    "input_id": "input-1",
                    "delivery": "steer",
                    "state": "accepted",
                    "run_id": "run-1",
                    "position": 2
                }),
            ),
            (
                AgentEventKind::SteeringApplied {
                    run_id: "run-1".into(),
                    input_id: "input-1".into(),
                    boundary: "after_tools".into(),
                    latency_ms: 25,
                },
                serde_json::json!({
                    "version": 1,
                    "session_id": "s-1",
                    "input_id": "input-1",
                    "delivery": "steer",
                    "state": "applied",
                    "run_id": "run-1",
                    "boundary": "after_tools",
                    "latency_ms": 25
                }),
            ),
            (
                AgentEventKind::SteeringDiscarded {
                    run_id: "run-1".into(),
                    input_id: "input-1".into(),
                    reason: "run_completed".into(),
                },
                serde_json::json!({
                    "version": 1,
                    "session_id": "s-1",
                    "input_id": "input-1",
                    "delivery": "steer",
                    "state": "discarded",
                    "run_id": "run-1",
                    "reason": "run_completed"
                }),
            ),
            (
                AgentEventKind::InputQueued {
                    input_id: "input-2".into(),
                    position: 1,
                    blocks: vec![ContentBlock::Text(TextContent::new("queue"))],
                    accepted_at_ms: Some(20),
                },
                serde_json::json!({
                    "version": 1,
                    "session_id": "s-1",
                    "input_id": "input-2",
                    "delivery": "queue",
                    "state": "queued",
                    "position": 1
                }),
            ),
            (
                AgentEventKind::QueuedInputStarted {
                    input_id: "input-2".into(),
                    run_id: "run-2".into(),
                },
                serde_json::json!({
                    "version": 1,
                    "session_id": "s-1",
                    "input_id": "input-2",
                    "delivery": "queue",
                    "state": "started",
                    "run_id": "run-2"
                }),
            ),
            (
                AgentEventKind::QueuedInputDiscarded {
                    input_id: "input-3".into(),
                    reason: "removed_by_user".into(),
                },
                serde_json::json!({
                    "version": 1,
                    "session_id": "s-1",
                    "input_id": "input-3",
                    "delivery": "queue",
                    "state": "discarded",
                    "reason": "removed_by_user"
                }),
            ),
        ];

        for (index, (kind, expected)) in cases.into_iter().enumerate() {
            let event = EventEnvelope::Durable(DurableEvent {
                session_seq: 0,
                event_id: format!("input-event-{index}"),
                stream_seq: index as i64 + 1,
                session_id: "s-1".into(),
                timestamp: index as i64,
                origin: EventOrigin::Local,
                source_node: None,
                kind,
            });
            let notification = AcpLiveEventTranslator::new()
                .translate_notification(&event)
                .expect("input lifecycle notification");
            assert_eq!(notification["method"], QMT_NOTIFICATION_INPUT_STATE);
            assert_eq!(notification["params"], expected);
            assert!(translate_replay_event_to_notification(&event).is_none());
        }
    }

    #[test]
    fn elicitation_request_rejects_unknown_property_types() {
        let result = create_elicitation_request(
            "e-1",
            "s-1".to_string(),
            "Invalid".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {"nested": {"type": "object"}}
            }),
            "test",
        );

        assert!(result.is_err());
    }

    #[test]
    fn elicitation_request_accepts_supported_property_types() {
        let result = create_elicitation_request(
            "e-1",
            "s-1".to_string(),
            "Supported".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "score": {"type": "number"},
                    "count": {"type": "integer"},
                    "enabled": {"type": "boolean"},
                    "choices": {
                        "type": "array",
                        "items": {"type": "string", "enum": ["a", "b"]}
                    }
                }
            }),
            "test",
        );

        assert!(result.is_ok());
    }

    fn tool_start_event(tool_name: &str, arguments: &serde_json::Value) -> EventEnvelope {
        EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "evt-1".into(),
            stream_seq: 1,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::ToolCallStart {
                tool_call_id: "tc-1".to_string(),
                tool_name: tool_name.to_string(),
                arguments: arguments.to_string(),
            },
        })
    }

    fn tool_end_event(tool_name: &str) -> EventEnvelope {
        EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "evt-2".into(),
            stream_seq: 2,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::ToolCallEnd {
                tool_call_id: "tc-1".to_string(),
                tool_name: tool_name.to_string(),
                result: "{}".to_string(),
                is_error: false,
                image_preview: None,
            },
        })
    }

    #[test]
    fn progress_text_formats() {
        assert_eq!(
            progress_text(Some(3.0), Some(10.0), Some("indexing")).as_deref(),
            Some("indexing (30%)")
        );
        assert_eq!(
            progress_text(Some(1.0), Some(3.0), None).as_deref(),
            Some("33%")
        );
        // No total, or a non-positive total: no percentage.
        assert_eq!(
            progress_text(Some(3.0), None, Some("indexing")).as_deref(),
            Some("indexing")
        );
        assert_eq!(
            progress_text(Some(3.0), Some(0.0), Some("indexing")).as_deref(),
            Some("indexing")
        );
        assert_eq!(progress_text(Some(3.0), Some(0.0), None), None);
        assert_eq!(progress_text(Some(3.0), None, None), None);
        // Over- and under-shoot are clamped.
        assert_eq!(
            progress_text(Some(30.0), Some(10.0), None).as_deref(),
            Some("100%")
        );
        assert_eq!(
            progress_text(Some(-1.0), Some(10.0), None).as_deref(),
            Some("0%")
        );
    }

    #[test]
    fn tool_call_progress_maps_to_in_progress_update_and_is_not_replayed() {
        let event = EventEnvelope::Ephemeral(querymt_agent_core::events::EphemeralEvent {
            session_seq: 0,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::ToolCallProgress {
                tool_call_id: "tc-1".into(),
                tool_name: "mcp_tool".into(),
                progress: Some(3.0),
                total: Some(10.0),
                message: Some("indexing".into()),
            },
        });
        let update =
            tool_progress_update("tc-1", "mcp_tool", Some(3.0), Some(10.0), Some("indexing"))
                .expect("update");
        let SessionUpdate::ToolCallUpdate(u) = update else {
            panic!("expected tool call update");
        };
        assert_eq!(u.fields.status, Some(ToolCallStatus::InProgress));
        // Replay projection ignores it.
        assert!(translate_replay_event_to_updates(&event).is_empty());
    }

    #[test]
    fn elicitation_resolved_produces_no_acp_notification_or_replay_update() {
        let event = EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "evt-resolved".into(),
            stream_seq: 1,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::ElicitationResolved {
                elicitation_id: "e-1".into(),
                session_id: "s-1".into(),
                outcome: querymt_agent_core::events::ElicitationOutcome::Accepted,
                selection: Some(vec!["Allow".into()]),
            },
        });
        let mut translator = AcpLiveEventTranslator::new();
        assert!(translator.translate_notifications(&event).is_empty());
        assert!(translator.translate_updates(&event).is_empty());
        assert!(translate_replay_event_to_notification(&event).is_none());
        assert!(translate_replay_event_to_updates(&event).is_empty());
    }

    #[test]
    fn prompt_received_preserves_message_id() {
        let event = EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "evt-prompt".into(),
            stream_seq: 1,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::PromptReceived {
                slash_command: None,
                content: "hello".to_string(),
                message_id: Some("u-1".to_string()),
            },
        });

        let Some(SessionUpdate::UserMessageChunk(chunk)) = translate_replay_event_to_update(&event)
        else {
            panic!("expected user message chunk");
        };

        assert_eq!(
            chunk.message_id.as_ref().map(|id| id.0.as_ref()),
            Some("u-1")
        );
        assert!(chunk.meta.is_none());
    }

    #[test]
    fn replayed_prompt_command_keeps_its_record() {
        let record = querymt_agent_core::events::SlashCommandRecord {
            name: "explain".into(),
            arguments: "closures".into(),
            source: querymt_agent_core::events::SlashCommandSource::Project,
            effect: querymt_agent_core::events::SlashCommandEffect::Prompt,
            client_prompt_id: Some("c1".into()),
        };
        let event = |slash_command| AgentEvent {
            seq: 1,
            session_seq: 1,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::PromptReceived {
                slash_command,
                content: "The user invoked the slash command `/explain`.".to_string(),
                message_id: Some("u-1".to_string()),
            },
        };
        let prompts = HashMap::from([(
            "u-1".to_string(),
            vec![
                ContentBlock::Text(TextContent::new("expansion")),
                ContentBlock::Image(querymt_agent_kernel::acp::protocol::ImageContent::new(
                    "AQID",
                    "image/png",
                )),
            ],
        )]);

        // Structured replay: every chunk of the message carries the record.
        let wire =
            |notifications: Vec<querymt_agent_kernel::acp::protocol::SessionNotification>| {
                notifications
                    .into_iter()
                    .map(|n| serde_json::to_value(n.update).unwrap())
                    .collect::<Vec<_>>()
            };
        let chunks = wire(replay_agent_events_with_user_prompts(
            "s-1",
            [event(Some(record.clone()))],
            &prompts,
        ));
        assert_eq!(chunks.len(), 2, "{chunks:?}");
        for chunk in &chunks {
            assert_eq!(
                chunk["_meta"]["querymt"]["slashCommand"],
                serde_json::json!({
                    "name": "explain",
                    "arguments": "closures",
                    "source": "project",
                    "effect": "prompt",
                    "clientPromptId": "c1",
                })
            );
        }

        // Text-only replay of the same event keeps it too.
        let text_only = wire(replay_agent_events_with_user_prompts(
            "s-1",
            [event(Some(record))],
            &HashMap::new(),
        ));
        assert_eq!(text_only.len(), 1, "{text_only:?}");
        assert_eq!(
            text_only[0]["_meta"]["querymt"]["slashCommand"]["name"],
            "explain"
        );

        // An ordinary prompt carries none.
        let plain = wire(replay_agent_events_with_user_prompts(
            "s-1",
            [event(None)],
            &prompts,
        ));
        assert!(
            plain
                .iter()
                .all(|chunk| chunk["_meta"]["querymt"].get("slashCommand").is_none()),
            "{plain:?}"
        );
    }

    #[test]
    fn live_prompt_blocks_preserve_order_and_share_message_id() {
        let blocks = vec![
            ContentBlock::Text(TextContent::new("before")),
            ContentBlock::Image(querymt_agent_kernel::acp::protocol::ImageContent::new(
                "AQID",
                "image/png",
            )),
            ContentBlock::Text(TextContent::new("after")),
        ];
        let mut translator = AcpLiveEventTranslator::new();
        let updates = blocks
            .into_iter()
            .enumerate()
            .map(|(index, block)| {
                translator
                    .translate_update(&EventEnvelope::Ephemeral(
                        querymt_agent_core::events::EphemeralEvent {
                            session_seq: 0,
                            session_id: "s-1".to_string(),
                            timestamp: index as i64,
                            origin: EventOrigin::Local,
                            source_node: None,
                            kind: AgentEventKind::UserPromptBlock {
                                slash_command: None,
                                message_id: "u-1".to_string(),
                                client_prompt_id: Some("client-1".to_string()),
                                block,
                            },
                        },
                    ))
                    .expect("prompt block should translate")
            })
            .collect::<Vec<_>>();

        assert_eq!(updates.len(), 3);
        for update in &updates {
            let SessionUpdate::UserMessageChunk(chunk) = update else {
                panic!("expected user message chunk");
            };
            assert_eq!(
                chunk.message_id.as_ref().map(|id| id.0.as_ref()),
                Some("u-1")
            );
            assert_eq!(
                chunk
                    .meta
                    .as_ref()
                    .and_then(|meta| meta.get("querymt"))
                    .and_then(|querymt| querymt.get("client_prompt_id"))
                    .and_then(serde_json::Value::as_str),
                Some("client-1")
            );
            let wire = serde_json::to_value(update).expect("serialize user message chunk");
            assert_eq!(wire["sessionUpdate"], "user_message_chunk");
            assert_eq!(wire["_meta"]["querymt"]["client_prompt_id"], "client-1");
        }
        assert!(matches!(
            &updates[1],
            SessionUpdate::UserMessageChunk(chunk)
                if matches!(chunk.content, ContentBlock::Image(_))
        ));

        let summary = EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "evt-prompt".into(),
            stream_seq: 4,
            timestamp: 4,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::PromptReceived {
                slash_command: None,
                content: "before\n\nafter".to_string(),
                message_id: Some("u-1".to_string()),
            },
        });
        assert!(translator.translate_update(&summary).is_none());
    }

    #[test]
    fn rpc_error_response_omits_result_field() {
        let response = RpcResponse {
            jsonrpc: "2.0".to_string(),
            result: None,
            error: Some(serde_json::json!({
                "code": -32602,
                "message": "invalid params"
            })),
            id: serde_json::json!(10),
        };

        let value = serde_json::to_value(response).expect("serialize rpc response");
        assert!(value.get("result").is_none());
        assert_eq!(value["error"]["code"], serde_json::json!(-32602));
    }

    #[test]
    fn rpc_message_deserializes_notification_without_id() {
        let message: RpcMessage = serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {"sessionId": "s-1"}
        }))
        .expect("notification envelope should deserialize without id");

        assert_eq!(message.method, AGENT_METHOD_NAMES.session_cancel);
        assert!(message.id.is_none());
    }

    #[test]
    fn mesh_notification_builders_use_expected_methods() {
        let nodes_changed = mesh_nodes_changed_notification("peer-1", "discovered");
        assert_eq!(
            nodes_changed["method"],
            serde_json::json!(QMT_NOTIFICATION_MESH_NODES_CHANGED)
        );
        assert_eq!(
            nodes_changed["params"]["peer_id"],
            serde_json::json!("peer-1")
        );
        assert_eq!(
            nodes_changed["params"]["change"],
            serde_json::json!("discovered")
        );

        let peer_expired = mesh_peer_expired_notification("peer-2");
        assert_eq!(
            peer_expired["method"],
            serde_json::json!(QMT_NOTIFICATION_MESH_PEER_EXPIRED)
        );
        assert_eq!(
            peer_expired["params"]["peer_id"],
            serde_json::json!("peer-2")
        );
    }

    #[test]
    fn assistant_updates_preserve_message_id() {
        let stored = EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "evt-stored".into(),
            stream_seq: 1,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::AssistantMessageStored {
                content: "answer".to_string(),
                thinking: None,
                reasoning_parts: Vec::new(),
                message_id: Some("a-1".to_string()),
            },
        });
        let delta = EventEnvelope::Ephemeral(querymt_agent_core::events::EphemeralEvent {
            session_seq: 0,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::AssistantContentDelta {
                content: "ans".to_string(),
                message_id: "a-1".to_string(),
            },
        });

        let Some(SessionUpdate::AgentMessageChunk(stored_chunk)) =
            translate_replay_event_to_update(&stored)
        else {
            panic!("expected stored assistant chunk");
        };
        let Some(SessionUpdate::AgentMessageChunk(delta_chunk)) =
            AcpLiveEventTranslator::new().translate_update(&delta)
        else {
            panic!("expected delta assistant chunk");
        };

        assert_eq!(
            stored_chunk.message_id.as_ref().map(|id| id.0.as_ref()),
            Some("a-1")
        );
        assert_eq!(
            delta_chunk.message_id.as_ref().map(|id| id.0.as_ref()),
            Some("a-1")
        );
    }

    #[test]
    fn live_translator_suppresses_stored_message_after_streaming_delta() {
        let delta = EventEnvelope::Ephemeral(querymt_agent_core::events::EphemeralEvent {
            session_seq: 0,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::AssistantContentDelta {
                content: "ans".to_string(),
                message_id: "a-1".to_string(),
            },
        });
        let stored = EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "evt-stored".into(),
            stream_seq: 1,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::AssistantMessageStored {
                content: "answer".to_string(),
                thinking: None,
                reasoning_parts: Vec::new(),
                message_id: Some("a-1".to_string()),
            },
        });

        let mut translator = AcpLiveEventTranslator::new();
        assert!(matches!(
            translator.translate_update(&delta),
            Some(SessionUpdate::AgentMessageChunk(_))
        ));
        assert!(translator.translate_update(&stored).is_none());
    }

    #[test]
    fn live_translator_forwards_non_streaming_stored_message() {
        let stored = EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "evt-stored".into(),
            stream_seq: 1,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::AssistantMessageStored {
                content: "answer".to_string(),
                thinking: None,
                reasoning_parts: Vec::new(),
                message_id: Some("a-1".to_string()),
            },
        });

        let mut translator = AcpLiveEventTranslator::new();
        let Some(SessionUpdate::AgentMessageChunk(chunk)) = translator.translate_update(&stored)
        else {
            panic!("expected stored assistant chunk for non-streaming provider");
        };
        let ContentBlock::Text(text) = chunk.content else {
            panic!("expected text content");
        };
        assert_eq!(text.text, "answer");
        assert_eq!(
            chunk.message_id.as_ref().map(|id| id.0.as_ref()),
            Some("a-1")
        );
    }

    #[test]
    fn replay_translation_skips_streaming_deltas() {
        let delta = EventEnvelope::Ephemeral(querymt_agent_core::events::EphemeralEvent {
            session_seq: 0,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::AssistantContentDelta {
                content: "ans".to_string(),
                message_id: "a-1".to_string(),
            },
        });

        assert!(translate_replay_event_to_update(&delta).is_none());
    }

    fn thought_text(chunk: &ContentChunk) -> &str {
        let ContentBlock::Text(text) = &chunk.content else {
            panic!("expected text content");
        };
        text.text.as_str()
    }

    fn reasoning_part_id(chunk: &ContentChunk) -> Option<&str> {
        chunk
            .meta
            .as_ref()
            .and_then(|meta| meta.get("querymt"))
            .and_then(|querymt| querymt.get("reasoning_part_id"))
            .and_then(serde_json::Value::as_str)
    }

    #[test]
    fn live_translator_forwards_thinking_delta_as_agent_thought_chunk() {
        let delta = EventEnvelope::Ephemeral(querymt_agent_core::events::EphemeralEvent {
            session_seq: 0,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::AssistantThinkingDelta {
                content: "thinking".to_string(),
                message_id: "a-1".to_string(),
                part_id: Some("rs_1:summary:0".to_string()),
            },
        });

        let Some(SessionUpdate::AgentThoughtChunk(chunk)) =
            AcpLiveEventTranslator::new().translate_update(&delta)
        else {
            panic!("expected thought chunk");
        };
        let ContentBlock::Text(text) = chunk.content else {
            panic!("expected text content");
        };
        assert_eq!(text.text, "thinking");
        assert_eq!(
            chunk.message_id.as_ref().map(|id| id.0.as_ref()),
            Some("a-1")
        );
        assert_eq!(
            chunk
                .meta
                .as_ref()
                .and_then(|meta| meta.get("querymt"))
                .and_then(|querymt| querymt.get("reasoning_part_id"))
                .and_then(serde_json::Value::as_str),
            Some("rs_1:summary:0")
        );
    }

    #[test]
    fn replay_projects_each_summary_part_as_its_own_thought_chunk() {
        let stored = EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "evt-stored".into(),
            stream_seq: 1,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::AssistantMessageStored {
                content: "answer".to_string(),
                thinking: Some("one\n\ntwo".to_string()),
                reasoning_parts: vec![
                    ReasoningPartStored {
                        id: "rs_1:summary:0".to_string(),
                        text: "one".to_string(),
                    },
                    ReasoningPartStored {
                        id: "rs_1:summary:1".to_string(),
                        text: "two".to_string(),
                    },
                ],
                message_id: Some("a-1".to_string()),
            },
        });

        let updates = translate_replay_event_to_updates(&stored);
        assert_eq!(updates.len(), 3);
        let SessionUpdate::AgentThoughtChunk(first) = &updates[0] else {
            panic!("expected first summary");
        };
        let SessionUpdate::AgentThoughtChunk(second) = &updates[1] else {
            panic!("expected second summary");
        };
        let SessionUpdate::AgentMessageChunk(answer) = &updates[2] else {
            panic!("expected answer");
        };
        assert_eq!(thought_text(first), "one");
        assert_eq!(thought_text(second), "two");
        assert_eq!(reasoning_part_id(first), Some("rs_1:summary:0"));
        assert_eq!(reasoning_part_id(second), Some("rs_1:summary:1"));
        let ContentBlock::Text(text) = &answer.content else {
            panic!("expected answer text");
        };
        assert_eq!(text.text, "answer");
    }

    #[test]
    fn live_translator_skips_empty_thinking_delta() {
        let delta = EventEnvelope::Ephemeral(querymt_agent_core::events::EphemeralEvent {
            session_seq: 0,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::AssistantThinkingDelta {
                content: String::new(),
                message_id: "a-1".to_string(),
                part_id: None,
            },
        });

        assert!(
            AcpLiveEventTranslator::new()
                .translate_update(&delta)
                .is_none()
        );
    }

    #[test]
    fn replay_agent_events_emit_session_notifications() {
        let notifications = replay_agent_events_to_session_notifications(
            "s-1",
            vec![
                AgentEvent {
                    session_seq: 0,
                    seq: 1,
                    timestamp: 1,
                    session_id: "s-1".to_string(),
                    origin: EventOrigin::Local,
                    source_node: None,
                    kind: AgentEventKind::PromptReceived {
                        slash_command: None,
                        content: "hello".to_string(),
                        message_id: Some("u-1".to_string()),
                    },
                },
                AgentEvent {
                    session_seq: 0,
                    seq: 2,
                    timestamp: 2,
                    session_id: "s-1".to_string(),
                    origin: EventOrigin::Local,
                    source_node: None,
                    kind: AgentEventKind::AssistantMessageStored {
                        content: "hi".to_string(),
                        thinking: None,
                        reasoning_parts: Vec::new(),
                        message_id: Some("a-1".to_string()),
                    },
                },
                AgentEvent {
                    session_seq: 0,
                    seq: 3,
                    timestamp: 3,
                    session_id: "s-1".to_string(),
                    origin: EventOrigin::Local,
                    source_node: None,
                    kind: AgentEventKind::AssistantContentDelta {
                        content: "ignored".to_string(),
                        message_id: "a-1".to_string(),
                    },
                },
            ],
        );

        assert_eq!(notifications.len(), 2);
        assert!(matches!(
            notifications[0].update,
            SessionUpdate::UserMessageChunk(_)
        ));
        assert!(matches!(
            notifications[1].update,
            SessionUpdate::AgentMessageChunk(_)
        ));
    }

    #[test]
    fn replay_uses_persisted_structured_prompt_blocks_when_available() {
        let event = AgentEvent {
            session_seq: 0,
            seq: 1,
            timestamp: 1,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::PromptReceived {
                slash_command: None,
                content: "compact summary".to_string(),
                message_id: Some("u-1".to_string()),
            },
        };
        let prompt_blocks = HashMap::from([(
            "u-1".to_string(),
            vec![
                ContentBlock::Image(querymt_agent_kernel::acp::protocol::ImageContent::new(
                    "AQID",
                    "image/png",
                )),
                ContentBlock::Text(TextContent::new("describe this")),
            ],
        )]);
        let notifications =
            replay_agent_events_with_user_prompts("s-1", vec![event], &prompt_blocks);

        assert_eq!(notifications.len(), 2);
        assert!(matches!(
            notifications[0].update,
            SessionUpdate::UserMessageChunk(ref chunk)
                if matches!(chunk.content, ContentBlock::Image(_))
        ));
        for notification in notifications {
            let SessionUpdate::UserMessageChunk(chunk) = notification.update else {
                panic!("expected user message chunk");
            };
            assert_eq!(
                chunk.message_id.as_ref().map(|id| id.0.as_ref()),
                Some("u-1")
            );
        }
    }

    #[test]
    fn todo_tool_start_translates_to_plan_update() {
        let event = tool_start_event(
            "todowrite",
            &serde_json::json!({
                "todos": [
                    {"id": "a", "content": "task a", "status": "pending", "priority": "high"},
                    {"id": "b", "content": "task b", "status": "in_progress", "priority": "medium"},
                    {"id": "c", "content": "task c", "status": "completed", "priority": "low"}
                ]
            }),
        );

        let update = translate_replay_event_to_update(&event);
        let Some(SessionUpdate::Plan(plan)) = update else {
            panic!("expected plan update");
        };

        assert_eq!(plan.entries.len(), 3);
        assert_eq!(plan.entries[0].content, "task a");
        assert_eq!(plan.entries[0].status, PlanEntryStatus::Pending);
        assert_eq!(plan.entries[0].priority, PlanEntryPriority::High);
    }

    #[test]
    fn cancelled_todos_are_omitted_from_plan() {
        let event = tool_start_event(
            "mcp_todowrite",
            &serde_json::json!({
                "todos": [
                    {"id": "a", "content": "task a", "status": "cancelled", "priority": "high"},
                    {"id": "b", "content": "task b", "status": "pending", "priority": "low"}
                ]
            }),
        );

        let update = translate_replay_event_to_update(&event);
        let Some(SessionUpdate::Plan(plan)) = update else {
            panic!("expected plan update");
        };

        assert_eq!(plan.entries.len(), 1);
        assert_eq!(plan.entries[0].content, "task b");
        assert_eq!(plan.entries[0].status, PlanEntryStatus::Pending);
    }

    #[test]
    fn malformed_todowrite_arguments_do_not_emit_update() {
        let event = EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "evt-3".into(),
            stream_seq: 1,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::ToolCallStart {
                tool_call_id: "tc-1".to_string(),
                tool_name: "todowrite".to_string(),
                arguments: "{ not-json".to_string(),
            },
        });

        assert!(translate_replay_event_to_update(&event).is_none());
    }

    #[test]
    fn todo_tools_do_not_emit_tool_call_end_updates() {
        assert!(translate_replay_event_to_update(&tool_end_event("todowrite")).is_none());
        assert!(translate_replay_event_to_update(&tool_end_event("mcp_todowrite")).is_none());
    }

    #[test]
    fn non_todo_tools_still_emit_tool_call_updates() {
        let start = tool_start_event("read_tool", &serde_json::json!({"path": "src/main.rs"}));
        let end = tool_end_event("read_tool");

        assert!(matches!(
            translate_replay_event_to_update(&start),
            Some(SessionUpdate::ToolCall(_))
        ));
        assert!(matches!(
            translate_replay_event_to_update(&end),
            Some(SessionUpdate::ToolCallUpdate(_))
        ));
    }

    #[test]
    fn mode_config_option_contains_expected_shape() {
        use querymt_agent_kernel::acp::protocol::SessionConfigOptionCategory;
        let options = session_config_options(AgentMode::Plan, None);
        assert_eq!(options.len(), 2);
        assert_eq!(options[0].id.0.as_ref(), "mode");
        assert_eq!(options[0].category, Some(SessionConfigOptionCategory::Mode));

        let select = match &options[0].kind {
            querymt_agent_kernel::acp::protocol::SessionConfigKind::Select(select) => select,
            _ => panic!("expected select config option"),
        };
        assert_eq!(select.current_value.0.as_ref(), "plan");
    }

    #[test]
    fn reasoning_effort_config_option_contains_expected_shape() {
        use querymt_agent_kernel::acp::protocol::SessionConfigOptionCategory;
        let options =
            session_config_options(AgentMode::Build, Some(querymt::chat::ReasoningEffort::High));
        assert_eq!(options.len(), 2);
        assert_eq!(options[1].id.0.as_ref(), "reasoning_effort");
        assert_eq!(
            options[1].category,
            Some(SessionConfigOptionCategory::ThoughtLevel)
        );

        let select = match &options[1].kind {
            querymt_agent_kernel::acp::protocol::SessionConfigKind::Select(select) => select,
            _ => panic!("expected select config option"),
        };
        assert_eq!(select.current_value.0.as_ref(), "high");
    }

    #[test]
    fn reasoning_effort_config_option_auto_when_none() {
        let options = session_config_options(AgentMode::Build, None);
        let select = match &options[1].kind {
            querymt_agent_kernel::acp::protocol::SessionConfigKind::Select(select) => select,
            _ => panic!("expected select config option"),
        };
        assert_eq!(select.current_value.0.as_ref(), "auto");
    }

    /// The session scope the doubles answer: the methods the transport
    /// treated as session-scoped before the router (task 3.1).
    fn double_scope(
        method: &str,
        params: &serde_json::value::RawValue,
    ) -> Option<querymt_agent_kernel::extension::MethodScope> {
        let params: serde_json::Value = serde_json::from_str(params.get()).ok()?;
        let attach_first = matches!(
            method,
            "querymt/session/steer"
                | "querymt/session/queue"
                | "querymt/session/discardQueuedInput"
        );
        matches!(
            method,
            "querymt/session/steer"
                | "querymt/session/queue"
                | "querymt/session/discardQueuedInput"
                | "querymt/session/runtimeState"
                | "querymt/session/tools"
                | "querymt/session/delegateModels"
                | "querymt/session/setDelegateModel"
                | "querymt/remote/attachSession"
        )
        .then(|| {
            let session_id = params
                .get("session_id")
                .or_else(|| params.get("sessionId"))?
                .as_str()?
                .to_owned();
            Some(querymt_agent_kernel::extension::MethodScope::new(
                session_id,
                attach_first,
            ))
        })
        .flatten()
    }

    struct CancelTestAgent {
        cancelled_session: Arc<Mutex<Option<String>>>,
        prompt_started: Option<Arc<Notify>>,
        release_prompt: Option<Arc<Notify>>,
        cancel_seen: Option<Arc<Notify>>,
        local_handle: Option<Arc<AgentHandle>>,
        reject_ext_method: bool,
        ext_method_control: Option<Arc<ExtMethodControl>>,
    }

    struct ExtMethodControl {
        calls: AtomicUsize,
        first_started: Notify,
        second_started: Notify,
        release_first: Notify,
    }

    struct RejectPostAttachmentHooks {
        session_load: bool,
        remote_session: bool,
    }

    #[async_trait::async_trait]
    impl AcpSessionHooks for RejectPostAttachmentHooks {
        async fn on_session_loaded(
            &self,
            _: &AgentHandle,
            _: &str,
            _: &mut serde_json::Value,
        ) -> Result<(), Error> {
            if self.session_load {
                Err(Error::invalid_params().data("session load hook rejected"))
            } else {
                Ok(())
            }
        }

        async fn on_remote_session_attached(
            &self,
            _: &AgentHandle,
            _: &str,
            _: &mut serde_json::Value,
        ) -> Result<(), Error> {
            if self.remote_session {
                Err(Error::invalid_params().data("remote session hook rejected"))
            } else {
                Ok(())
            }
        }
    }

    #[async_trait::async_trait]
    impl SendAgent for CancelTestAgent {
        fn ext_method_scope(
            &self,
            method: &str,
            params: &serde_json::value::RawValue,
        ) -> Option<querymt_agent_kernel::extension::MethodScope> {
            double_scope(method, params)
        }
        async fn initialize(
            &self,
            _: querymt_agent_kernel::acp::protocol::InitializeRequest,
        ) -> Result<querymt_agent_kernel::acp::protocol::InitializeResponse, Error> {
            unreachable!()
        }
        async fn authenticate(
            &self,
            _: querymt_agent_kernel::acp::protocol::AuthenticateRequest,
        ) -> Result<querymt_agent_kernel::acp::protocol::AuthenticateResponse, Error> {
            unreachable!()
        }
        async fn new_session(
            &self,
            _: querymt_agent_kernel::acp::protocol::NewSessionRequest,
        ) -> Result<querymt_agent_kernel::acp::protocol::NewSessionResponse, Error> {
            Ok(querymt_agent_kernel::acp::protocol::NewSessionResponse::new("s-lifecycle"))
        }
        async fn prompt(
            &self,
            _: querymt_agent_kernel::acp::protocol::PromptRequest,
        ) -> Result<querymt_agent_kernel::acp::protocol::PromptResponse, Error> {
            if let Some(prompt_started) = &self.prompt_started {
                prompt_started.notify_one();
            }
            if let Some(release_prompt) = &self.release_prompt {
                release_prompt.notified().await;
            }
            Ok(querymt_agent_kernel::acp::protocol::PromptResponse::new(
                querymt_agent_kernel::acp::protocol::StopReason::Cancelled,
            ))
        }
        async fn cancel(
            &self,
            notif: querymt_agent_kernel::acp::protocol::CancelNotification,
        ) -> Result<(), Error> {
            *self.cancelled_session.lock().await = Some(notif.session_id.to_string());
            if let Some(cancel_seen) = &self.cancel_seen {
                cancel_seen.notify_one();
            }
            Ok(())
        }
        async fn load_session(
            &self,
            _: querymt_agent_kernel::acp::protocol::LoadSessionRequest,
        ) -> Result<querymt_agent_kernel::acp::protocol::LoadSessionResponse, Error> {
            Ok(querymt_agent_kernel::acp::protocol::LoadSessionResponse::new())
        }
        async fn list_sessions(
            &self,
            _: querymt_agent_kernel::acp::protocol::ListSessionsRequest,
        ) -> Result<querymt_agent_kernel::acp::protocol::ListSessionsResponse, Error> {
            unreachable!()
        }
        async fn fork_session(
            &self,
            _: querymt_agent_kernel::acp::protocol::ForkSessionRequest,
        ) -> Result<querymt_agent_kernel::acp::protocol::ForkSessionResponse, Error> {
            unreachable!()
        }
        async fn resume_session(
            &self,
            _: querymt_agent_kernel::acp::protocol::ResumeSessionRequest,
        ) -> Result<querymt_agent_kernel::acp::protocol::ResumeSessionResponse, Error> {
            unreachable!()
        }
        async fn close_session(
            &self,
            _: querymt_agent_kernel::acp::protocol::CloseSessionRequest,
        ) -> Result<querymt_agent_kernel::acp::protocol::CloseSessionResponse, Error> {
            unreachable!()
        }
        async fn delete_session(
            &self,
            _: querymt_agent_kernel::acp::protocol::DeleteSessionRequest,
        ) -> Result<querymt_agent_kernel::acp::protocol::DeleteSessionResponse, Error> {
            unreachable!()
        }
        async fn set_session_model(
            &self,
            _: querymt_agent_kernel::acp::protocol::SetSessionModelRequest,
        ) -> Result<querymt_agent_kernel::acp::protocol::SetSessionModelResponse, Error> {
            unreachable!()
        }
        async fn ext_method(
            &self,
            req: querymt_agent_kernel::acp::protocol::ExtRequest,
        ) -> Result<querymt_agent_kernel::acp::protocol::ExtResponse, Error> {
            if let Some(control) = &self.ext_method_control {
                if control.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    control.first_started.notify_one();
                    control.release_first.notified().await;
                    return Err(Error::invalid_params().data("rejected extension request"));
                }
                control.second_started.notify_one();
                let raw = serde_json::value::RawValue::from_string("null".to_string()).unwrap();
                return Ok(querymt_agent_kernel::acp::protocol::ExtResponse::new(
                    Arc::from(raw),
                ));
            }
            if self.reject_ext_method {
                return Err(Error::invalid_params().data("rejected extension request"));
            }
            let response = if req.method.as_ref() == "querymt/remote/createSession" {
                // Mirror the real handler: `attach` defaults to true.
                let attach = serde_json::from_str::<serde_json::Value>(req.params.get())
                    .ok()
                    .and_then(|params| params.get("attach").and_then(serde_json::Value::as_bool))
                    .unwrap_or(true);
                serde_json::json!({
                    "session_id": "s-remote-created",
                    "node_id": "n-1",
                    "attached": attach,
                    "config_options": []
                })
            } else {
                serde_json::json!({"attached": true})
            };
            let raw = serde_json::value::RawValue::from_string(response.to_string()).unwrap();
            Ok(querymt_agent_kernel::acp::protocol::ExtResponse::new(
                Arc::from(raw),
            ))
        }
        async fn ext_notification(
            &self,
            _: querymt_agent_kernel::acp::protocol::ExtNotification,
        ) -> Result<(), Error> {
            unreachable!()
        }
        fn local(&self) -> Option<&AgentHandle> {
            self.local_handle.as_deref()
        }
    }

    fn cancel_test_agent() -> (CancelTestAgent, Arc<Mutex<Option<String>>>) {
        let cancelled_session = Arc::new(Mutex::new(None));
        (
            CancelTestAgent {
                cancelled_session: cancelled_session.clone(),
                prompt_started: None,
                release_prompt: None,
                cancel_seen: None,
                local_handle: None,
                reject_ext_method: false,
                ext_method_control: None,
            },
            cancelled_session,
        )
    }

    fn rpc_cancel_message(id: Option<serde_json::Value>, params: serde_json::Value) -> RpcMessage {
        RpcMessage {
            jsonrpc: "2.0".to_string(),
            method: AGENT_METHOD_NAMES.session_cancel.to_string(),
            params,
            id,
        }
    }

    #[tokio::test]
    async fn concurrent_dispatch_keeps_cancel_unblocked_by_prompt() {
        let prompt_started = Arc::new(Notify::new());
        let release_prompt = Arc::new(Notify::new());
        let cancel_seen = Arc::new(Notify::new());
        let cancelled_session = Arc::new(Mutex::new(None));
        let agent = Arc::new(CancelTestAgent {
            prompt_started: Some(prompt_started.clone()),
            release_prompt: Some(release_prompt.clone()),
            cancel_seen: Some(cancel_seen.clone()),
            cancelled_session: cancelled_session.clone(),
            local_handle: None,
            reject_ext_method: false,
            ext_method_control: None,
        });
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));
        let (tx, mut rx) = mpsc::channel(2);

        let prompt_task = tokio::spawn(dispatch_rpc_message(
            agent.clone(),
            session_owners.clone(),
            pending_elicitations.clone(),
            "conn-1".to_string(),
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: AGENT_METHOD_NAMES.session_prompt.to_string(),
                params: serde_json::json!({
                    "sessionId": "s-cancel",
                    "prompt": [{"type": "text", "text": "long task"}]
                }),
                id: Some(serde_json::json!(1)),
            },
            tx.clone(),
        ));

        timeout(Duration::from_secs(2), prompt_started.notified())
            .await
            .expect("prompt should start");

        let cancel_task = tokio::spawn(dispatch_rpc_message(
            agent,
            session_owners,
            pending_elicitations,
            "conn-1".to_string(),
            rpc_cancel_message(None, serde_json::json!({"sessionId": "s-cancel"})),
            tx,
        ));

        timeout(Duration::from_secs(2), cancel_seen.notified())
            .await
            .expect("cancel should be dispatched before prompt completes");
        assert_eq!(cancelled_session.lock().await.as_deref(), Some("s-cancel"));
        assert!(
            timeout(Duration::from_millis(50), rx.recv()).await.is_err(),
            "cancel notification must not emit a response"
        );

        release_prompt.notify_one();
        let response = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("prompt response should arrive")
            .expect("response channel should remain open");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&response).expect("response should be JSON")
                ["id"],
            serde_json::json!(1)
        );

        prompt_task.await.expect("prompt task should finish");
        cancel_task.await.expect("cancel task should finish");
    }

    #[tokio::test]
    async fn session_cancel_notification_dispatches_without_response() {
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));
        let (agent, cancelled_session) = cancel_test_agent();

        let output = handle_rpc_message(
            &agent,
            &session_owners,
            &pending_elicitations,
            "conn-1",
            rpc_cancel_message(None, serde_json::json!({"sessionId": "s-cancel"})),
        )
        .await;

        assert!(output.response.is_none());
        assert_eq!(cancelled_session.lock().await.as_deref(), Some("s-cancel"));
    }

    #[tokio::test]
    async fn rejected_input_extension_rolls_back_only_new_session_ownership() {
        let session_owners = SessionOwnerMap::default();
        session_owners.lock().await.insert(
            "s-existing".to_string(),
            HashSet::from(["conn-ext".to_string(), "conn-other".to_string()]),
        );
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));
        let agent = CancelTestAgent {
            cancelled_session: Arc::new(Mutex::new(None)),
            prompt_started: None,
            release_prompt: None,
            cancel_seen: None,
            local_handle: None,
            reject_ext_method: true,
            ext_method_control: None,
        };

        for (method, session_id) in [
            ("querymt/session/steer", "s-steer"),
            ("querymt/session/queue", "s-queue"),
            ("querymt/session/discardQueuedInput", "s-discard"),
            ("querymt/session/queue", "s-existing"),
        ] {
            let output = handle_rpc_message(
                &agent,
                &session_owners,
                &pending_elicitations,
                "conn-ext",
                RpcMessage {
                    jsonrpc: "2.0".to_string(),
                    method: method.to_string(),
                    params: serde_json::json!({
                        "session_id": session_id,
                        "client_input_id": "input-1",
                        "input_id": "input-1",
                        "prompt": [{"type": "text", "text": "queued"}]
                    }),
                    id: Some(serde_json::json!(1)),
                },
            )
            .await;
            assert!(
                output
                    .response
                    .expect("request should produce response")
                    .error
                    .is_some()
            );
        }

        let owners = session_owners.lock().await;
        for session_id in ["s-steer", "s-queue", "s-discard"] {
            assert!(!owners.contains_key(session_id));
        }
        assert_eq!(
            owners.get("s-existing"),
            Some(&HashSet::from([
                "conn-ext".to_string(),
                "conn-other".to_string()
            ]))
        );
    }

    #[tokio::test]
    async fn concurrent_input_extensions_keep_successful_session_ownership() {
        let control = Arc::new(ExtMethodControl {
            calls: AtomicUsize::new(0),
            first_started: Notify::new(),
            second_started: Notify::new(),
            release_first: Notify::new(),
        });
        let agent = Arc::new(CancelTestAgent {
            cancelled_session: Arc::new(Mutex::new(None)),
            prompt_started: None,
            release_prompt: None,
            cancel_seen: None,
            local_handle: None,
            reject_ext_method: false,
            ext_method_control: Some(control.clone()),
        });
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));

        let spawn_request = |id| {
            let agent = agent.clone();
            let session_owners = session_owners.clone();
            let pending_elicitations = pending_elicitations.clone();
            tokio::spawn(async move {
                handle_rpc_message(
                    agent.as_ref(),
                    &session_owners,
                    &pending_elicitations,
                    "conn-ext",
                    RpcMessage {
                        jsonrpc: "2.0".to_string(),
                        method: "querymt/session/queue".to_string(),
                        params: serde_json::json!({
                            "session_id": "s-concurrent",
                            "client_input_id": format!("input-{id}"),
                            "prompt": [{"type": "text", "text": "queued"}]
                        }),
                        id: Some(serde_json::json!(id)),
                    },
                )
                .await
            })
        };

        let rejected = spawn_request(1);
        timeout(Duration::from_secs(2), control.first_started.notified())
            .await
            .expect("first extension should start");
        let accepted = spawn_request(2);
        assert!(
            timeout(Duration::from_millis(50), control.second_started.notified())
                .await
                .is_err(),
            "second extension must wait for the first ownership decision"
        );

        control.release_first.notify_one();
        let rejected = rejected.await.expect("rejected request should finish");
        assert!(
            rejected
                .response
                .expect("rejected request should produce response")
                .error
                .is_some()
        );
        timeout(Duration::from_secs(2), control.second_started.notified())
            .await
            .expect("second extension should start after rollback");
        let accepted = accepted.await.expect("accepted request should finish");
        assert!(
            accepted
                .response
                .expect("accepted request should produce response")
                .error
                .is_none()
        );
        assert_eq!(
            session_owners.lock().await.get("s-concurrent").cloned(),
            Some(HashSet::from(["conn-ext".to_string()]))
        );
    }

    #[tokio::test]
    async fn failed_session_load_hook_rolls_back_only_new_ownership() {
        let local_fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let agent = CancelTestAgent {
            cancelled_session: Arc::new(Mutex::new(None)),
            prompt_started: None,
            release_prompt: None,
            cancel_seen: None,
            local_handle: Some(local_fixture.handle),
            reject_ext_method: false,
            ext_method_control: None,
        };
        let session_owners = SessionOwnerMap::default();
        session_owners.lock().await.insert(
            "s-load-existing".to_string(),
            HashSet::from(["conn-hook".to_string(), "conn-other".to_string()]),
        );
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));
        let context = RpcDispatchContext {
            session_hooks: Some(Arc::new(RejectPostAttachmentHooks {
                session_load: true,
                remote_session: false,
            })),
            session_bridge: None,
            elicitation_recovery: None,
            translator: None,
            session_load: None,
            delivery: None,
        };

        for session_id in ["s-load-new", "s-load-existing"] {
            let output = handle_rpc_message_with_context(
                &agent,
                &session_owners,
                &pending_elicitations,
                "conn-hook",
                RpcMessage {
                    jsonrpc: "2.0".to_string(),
                    method: AGENT_METHOD_NAMES.session_load.to_string(),
                    params: serde_json::json!({
                        "sessionId": session_id,
                        "cwd": "/tmp",
                        "mcpServers": []
                    }),
                    id: Some(serde_json::json!(1)),
                },
                context.clone(),
            )
            .await;
            assert!(
                output
                    .response
                    .expect("request should produce response")
                    .error
                    .is_some()
            );
        }

        let owners = session_owners.lock().await;
        assert!(!owners.contains_key("s-load-new"));
        assert_eq!(
            owners.get("s-load-existing"),
            Some(&HashSet::from([
                "conn-hook".to_string(),
                "conn-other".to_string()
            ]))
        );
    }

    #[tokio::test]
    async fn failed_remote_attachment_hook_rolls_back_only_new_ownership() {
        let local_fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let agent = CancelTestAgent {
            cancelled_session: Arc::new(Mutex::new(None)),
            prompt_started: None,
            release_prompt: None,
            cancel_seen: None,
            local_handle: Some(local_fixture.handle),
            reject_ext_method: false,
            ext_method_control: None,
        };
        let session_owners = SessionOwnerMap::default();
        session_owners.lock().await.insert(
            "s-remote-existing".to_string(),
            HashSet::from(["conn-hook".to_string(), "conn-other".to_string()]),
        );
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));
        let context = RpcDispatchContext {
            session_hooks: Some(Arc::new(RejectPostAttachmentHooks {
                session_load: false,
                remote_session: true,
            })),
            session_bridge: None,
            elicitation_recovery: None,
            translator: None,
            session_load: None,
            delivery: None,
        };

        for (method, params) in [
            (
                "querymt/remote/attachSession",
                serde_json::json!({"session_id": "s-remote-new", "node_id": "n-1"}),
            ),
            (
                "querymt/remote/attachSession",
                serde_json::json!({"session_id": "s-remote-existing", "node_id": "n-1"}),
            ),
            (
                "querymt/remote/createSession",
                serde_json::json!({"node_id": "n-1"}),
            ),
        ] {
            let output = handle_rpc_message_with_context(
                &agent,
                &session_owners,
                &pending_elicitations,
                "conn-hook",
                RpcMessage {
                    jsonrpc: "2.0".to_string(),
                    method: method.to_string(),
                    params,
                    id: Some(serde_json::json!(1)),
                },
                context.clone(),
            )
            .await;
            assert!(
                output
                    .response
                    .expect("request should produce response")
                    .error
                    .is_some()
            );
        }

        let owners = session_owners.lock().await;
        for session_id in ["s-remote-new", "s-remote-created"] {
            assert!(!owners.contains_key(session_id));
        }
        assert_eq!(
            owners.get("s-remote-existing"),
            Some(&HashSet::from([
                "conn-hook".to_string(),
                "conn-other".to_string()
            ]))
        );
    }

    /// `createSession` with `attach: false` must return the host's session id
    /// without running the remote-attach hook: the session exists only on the
    /// owner, so a local snapshot fallback would fail with "no rows".
    #[tokio::test]
    async fn remote_create_without_attach_skips_remote_attach_hook() {
        let local_fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let agent = CancelTestAgent {
            cancelled_session: Arc::new(Mutex::new(None)),
            prompt_started: None,
            release_prompt: None,
            cancel_seen: None,
            local_handle: Some(local_fixture.handle),
            reject_ext_method: false,
            ext_method_control: None,
        };
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));
        let context = RpcDispatchContext {
            session_hooks: Some(Arc::new(RejectPostAttachmentHooks {
                session_load: false,
                remote_session: true,
            })),
            session_bridge: None,
            elicitation_recovery: None,
            translator: None,
            session_load: None,
            delivery: None,
        };

        let output = handle_rpc_message_with_context(
            &agent,
            &session_owners,
            &pending_elicitations,
            "conn-create",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: "querymt/remote/createSession".to_string(),
                params: serde_json::json!({"node_id": "n-1", "attach": false}),
                id: Some(serde_json::json!(1)),
            },
            context,
        )
        .await;

        let response = output.response.expect("request should produce response");
        assert!(response.error.is_none(), "{:?}", response.error);
        let result = response.result.expect("create result");
        assert_eq!(result["session_id"], "s-remote-created");
        assert_eq!(result["attached"], false);
        assert!(result.get("snapshot").is_none());
    }

    #[tokio::test]
    async fn lifecycle_response_survives_bridge_attachment_failure() {
        let local_fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let (bridge_tx, _bridge_rx) = mpsc::channel(1);
        let agent = CancelTestAgent {
            cancelled_session: Arc::new(Mutex::new(None)),
            prompt_started: None,
            release_prompt: None,
            cancel_seen: None,
            local_handle: Some(local_fixture.handle),
            reject_ext_method: false,
            ext_method_control: None,
        };
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));
        let output = handle_rpc_message_with_context(
            &agent,
            &session_owners,
            &pending_elicitations,
            "conn-lifecycle",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: AGENT_METHOD_NAMES.session_new.to_string(),
                params: serde_json::json!({"cwd": "/tmp", "mcpServers": []}),
                id: Some(serde_json::json!(1)),
            },
            RpcDispatchContext {
                session_hooks: None,
                session_bridge: Some(
                    querymt_agent_kernel::acp::client_bridge::ClientBridgeSender::for_connection(
                        bridge_tx,
                        "conn-lifecycle",
                    ),
                ),
                elicitation_recovery: None,
                translator: None,
                session_load: None,
                delivery: None,
            },
        )
        .await;

        let response = output.response.expect("request should produce response");
        assert!(response.error.is_none());
        assert_eq!(
            response.result,
            Some(serde_json::json!({"sessionId": "s-lifecycle"}))
        );
        assert_eq!(
            session_owners.lock().await.get("s-lifecycle").cloned(),
            Some(HashSet::from(["conn-lifecycle".to_string()]))
        );
    }

    #[tokio::test]
    async fn prompt_rejects_bridge_attachment_failure_before_execution() {
        let local_fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let prompt_started = Arc::new(Notify::new());
        let (bridge_tx, _bridge_rx) = mpsc::channel(1);
        let agent = CancelTestAgent {
            cancelled_session: Arc::new(Mutex::new(None)),
            prompt_started: Some(prompt_started.clone()),
            release_prompt: None,
            cancel_seen: None,
            local_handle: Some(local_fixture.handle),
            reject_ext_method: false,
            ext_method_control: None,
        };
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));
        let output = handle_rpc_message_with_context(
            &agent,
            &session_owners,
            &pending_elicitations,
            "conn-prompt",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: AGENT_METHOD_NAMES.session_prompt.to_string(),
                params: serde_json::json!({
                    "sessionId": "s-missing",
                    "prompt": [{"type": "text", "text": "must not run"}]
                }),
                id: Some(serde_json::json!(1)),
            },
            RpcDispatchContext {
                session_hooks: None,
                session_bridge: Some(
                    querymt_agent_kernel::acp::client_bridge::ClientBridgeSender::for_connection(
                        bridge_tx,
                        "conn-prompt",
                    ),
                ),
                elicitation_recovery: None,
                translator: None,
                session_load: None,
                delivery: None,
            },
        )
        .await;

        let response = output.response.expect("request should produce response");
        assert!(response.result.is_none());
        assert!(response.error.is_some());
        assert!(!session_owners.lock().await.contains_key("s-missing"));
        assert!(
            timeout(Duration::from_millis(50), prompt_started.notified())
                .await
                .is_err(),
            "prompt must not execute after bridge attachment fails"
        );
    }

    #[tokio::test]
    async fn session_new_rpc_dispatches_to_agent_new_session() {
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));

        struct Dummy;

        #[async_trait::async_trait]
        impl SendAgent for Dummy {
            async fn initialize(
                &self,
                _: querymt_agent_kernel::acp::protocol::InitializeRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::InitializeResponse, Error>
            {
                unreachable!()
            }
            async fn authenticate(
                &self,
                _: querymt_agent_kernel::acp::protocol::AuthenticateRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::AuthenticateResponse, Error>
            {
                unreachable!()
            }
            async fn new_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::NewSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::NewSessionResponse, Error>
            {
                Ok(querymt_agent_kernel::acp::protocol::NewSessionResponse::new("s-plain"))
            }
            async fn prompt(
                &self,
                _: querymt_agent_kernel::acp::protocol::PromptRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::PromptResponse, Error> {
                unreachable!()
            }
            async fn cancel(
                &self,
                _: querymt_agent_kernel::acp::protocol::CancelNotification,
            ) -> Result<(), Error> {
                unreachable!()
            }
            async fn load_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::LoadSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::LoadSessionResponse, Error>
            {
                unreachable!()
            }
            async fn list_sessions(
                &self,
                _: querymt_agent_kernel::acp::protocol::ListSessionsRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ListSessionsResponse, Error>
            {
                unreachable!()
            }
            async fn fork_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::ForkSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ForkSessionResponse, Error>
            {
                unreachable!()
            }
            async fn resume_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::ResumeSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ResumeSessionResponse, Error>
            {
                unreachable!()
            }
            async fn close_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::CloseSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::CloseSessionResponse, Error>
            {
                unreachable!()
            }
            async fn delete_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::DeleteSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::DeleteSessionResponse, Error>
            {
                unreachable!()
            }
            async fn set_session_model(
                &self,
                _: querymt_agent_kernel::acp::protocol::SetSessionModelRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::SetSessionModelResponse, Error>
            {
                unreachable!()
            }
            async fn ext_method(
                &self,
                _: querymt_agent_kernel::acp::protocol::ExtRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ExtResponse, Error> {
                unreachable!()
            }
            async fn ext_notification(
                &self,
                _: querymt_agent_kernel::acp::protocol::ExtNotification,
            ) -> Result<(), Error> {
                unreachable!()
            }
        }

        let output = handle_rpc_message_with_context(
            &Dummy,
            &session_owners,
            &pending_elicitations,
            "conn-1",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: AGENT_METHOD_NAMES.session_new.to_string(),
                params: serde_json::json!({"cwd": "/tmp", "mcpServers": []}),
                id: Some(serde_json::json!(1)),
            },
            RpcDispatchContext {
                session_hooks: None,
                session_bridge: None,
                elicitation_recovery: None,
                translator: None,
                session_load: None,
                delivery: None,
            },
        )
        .await;

        let response = output.response.expect("request should produce response");
        assert!(response.error.is_none());
        assert_eq!(
            response.result,
            Some(serde_json::json!({"sessionId": "s-plain"}))
        );
        assert!(output.notifications.is_empty());
    }

    fn docs_scripted_commands()
    -> Arc<querymt_agent_kernel::extension::scripted_commands_tests::ScriptedCommands> {
        querymt_agent_kernel::extension::scripted_commands_tests::ScriptedCommands::new(&[(
            "docs",
            "Read the docs",
        )])
    }

    fn assert_docs_catalog(notification: &serde_json::Value, session_id: &str) {
        assert_eq!(notification["jsonrpc"], "2.0");
        assert_eq!(notification["method"], "session/update");
        assert_eq!(notification["params"]["sessionId"], session_id);
        assert_eq!(
            notification["params"]["update"]["sessionUpdate"],
            "available_commands_update"
        );
        assert_eq!(
            notification["params"]["update"]["availableCommands"][0]["name"],
            "docs"
        );
    }

    async fn dispatch_session_rpc(
        agent: &querymt_agent_kernel::agent::AgentRuntime,
        method: &str,
        params: serde_json::Value,
    ) -> RpcDispatchOutput {
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));
        handle_rpc_message_with_context(
            agent,
            &session_owners,
            &pending_elicitations,
            "conn-1",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: method.to_string(),
                params,
                id: Some(serde_json::json!(1)),
            },
            RpcDispatchContext {
                session_hooks: None,
                session_bridge: None,
                elicitation_recovery: None,
                translator: None,
                session_load: None,
                delivery: None,
            },
        )
        .await
    }

    async fn dispatch_session_load_with_capabilities(
        agent: &querymt_agent_kernel::agent::AgentRuntime,
        session_id: &str,
        capabilities: AcpSessionUpdateCapabilities,
    ) -> RpcDispatchOutput {
        dispatch_session_load_with_preferences(
            agent,
            session_id,
            capabilities,
            AcpSessionLoadPreferences::default(),
        )
        .await
    }

    async fn dispatch_session_load_with_preferences(
        agent: &querymt_agent_kernel::agent::AgentRuntime,
        session_id: &str,
        capabilities: AcpSessionUpdateCapabilities,
        preferences: AcpSessionLoadPreferences,
    ) -> RpcDispatchOutput {
        let translator = Arc::new(std::sync::Mutex::new(AcpLiveEventTranslator::new()));
        translator.lock().unwrap().set_capabilities(capabilities);
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));
        handle_rpc_message_with_context(
            agent,
            &session_owners,
            &pending_elicitations,
            "conn-1",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: AGENT_METHOD_NAMES.session_load.to_string(),
                params: serde_json::json!({
                    "sessionId": session_id,
                    "cwd": "/tmp",
                    "mcpServers": [],
                }),
                id: Some(serde_json::json!(1)),
            },
            RpcDispatchContext {
                session_hooks: None,
                session_bridge: None,
                elicitation_recovery: None,
                translator: Some(translator),
                session_load: Some(Arc::new(std::sync::Mutex::new(preferences))),
                delivery: None,
            },
        )
        .await
    }

    /// A skill problem notice is live-only: even when the event is found in
    /// a stored journal, loading the session replays no `skillProblems`.
    #[tokio::test]
    async fn skill_problem_notice_is_not_replayed_on_session_load() {
        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let session_id = fixture.create_session().await;
        let journal = fixture.storage.event_journal();
        for kind in [
            AgentEventKind::SkillProblemsChanged {
                problems: vec![querymt_agent_core::events::SkillProblemInfo {
                    path: "/ws/.agents/skills/bad/SKILL.md".to_string(),
                    source: "/ws/.agents/skills".to_string(),
                    kind: "invalid_definition".to_string(),
                    message: "missing description".to_string(),
                }],
            },
            AgentEventKind::CompactionStart {
                slash_command: None,
                token_estimate: 10,
                compaction_id: Some("compaction-1".to_string()),
            },
            AgentEventKind::CompactionEnd {
                summary: "final summary".to_string(),
                summary_len: 13,
                compaction_id: Some("compaction-1".to_string()),
                context_tokens: Some(5),
            },
        ] {
            journal
                .append_durable(&NewDurableEvent {
                    session_seq: None,
                    session_id: session_id.clone(),
                    origin: EventOrigin::Local,
                    source_node: None,
                    source_node_id: None,
                    source_seq: None,
                    kind,
                })
                .await
                .expect("persist replay event");
        }

        let loaded = dispatch_session_load_with_capabilities(
            fixture.handle.as_ref(),
            &session_id,
            AcpSessionUpdateCapabilities {
                notices: true,
                compaction: true,
                ..Default::default()
            },
        )
        .await;
        assert!(loaded.response.unwrap().error.is_none());
        let updates: Vec<&serde_json::Value> = loaded
            .notifications
            .iter()
            .filter_map(|notification| notification["params"].get("update"))
            .collect();
        // The replay ran: the compaction after the problem event came back.
        assert!(
            updates
                .iter()
                .any(|update| update["sessionUpdate"] == "compaction_update"),
            "{updates:?}"
        );
        assert!(
            updates
                .iter()
                .all(|update| update["_meta"]["querymt"].get("skillProblems").is_none()),
            "{updates:?}"
        );
        assert!(
            updates
                .iter()
                .all(|update| update["sessionUpdate"] != "notice"),
            "{updates:?}"
        );
    }

    #[tokio::test]
    async fn session_load_replays_materialized_updates_for_connection_capabilities() {
        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let session_id = fixture.create_session().await;
        let journal = fixture.storage.event_journal();
        for kind in [
            AgentEventKind::ToolCallStart {
                tool_call_id: "todo-1".to_string(),
                tool_name: "todowrite".to_string(),
                arguments: serde_json::json!({
                    "todos": [{
                        "content": "ship replay",
                        "status": "in_progress",
                        "priority": "high"
                    }]
                })
                .to_string(),
            },
            AgentEventKind::CompactionStart {
                slash_command: None,
                token_estimate: 10,
                compaction_id: Some("compaction-1".to_string()),
            },
            AgentEventKind::CompactionSummaryChunk {
                compaction_id: "compaction-1".to_string(),
                content: "streamed summary".to_string(),
            },
            AgentEventKind::CompactionEnd {
                summary: "final summary".to_string(),
                summary_len: 13,
                compaction_id: Some("compaction-1".to_string()),
                context_tokens: Some(5),
            },
            AgentEventKind::HookNotice {
                event_name: "post_tool".to_string(),
                message: "live only".to_string(),
                is_error: false,
            },
        ] {
            journal
                .append_durable(&NewDurableEvent {
                    session_seq: None,
                    session_id: session_id.clone(),
                    origin: EventOrigin::Local,
                    source_node: None,
                    source_node_id: None,
                    source_seq: None,
                    kind,
                })
                .await
                .expect("persist replay event");
        }

        let capable = dispatch_session_load_with_capabilities(
            fixture.handle.as_ref(),
            &session_id,
            AcpSessionUpdateCapabilities {
                plan_operations: true,
                notices: true,
                compaction: true,
                ..Default::default()
            },
        )
        .await;
        assert!(capable.response.unwrap().error.is_none());
        let capable_updates: Vec<&serde_json::Value> = capable
            .notifications
            .iter()
            .filter_map(|notification| notification["params"].get("update"))
            .collect();
        assert!(capable_updates.iter().any(|update| {
            update["sessionUpdate"] == "plan_update"
                && update["plan"]["planId"] == QUERYMT_TODO_PLAN_ID
        }));
        assert!(capable_updates.iter().any(|update| {
            update["sessionUpdate"] == "compaction_update"
                && update["compactionId"] == "compaction-1"
                && update["status"] == "completed"
        }));
        assert!(capable_updates.iter().all(|update| {
            !matches!(
                update["sessionUpdate"].as_str(),
                Some("notice" | "compaction_summary_chunk")
            )
        }));

        let legacy = dispatch_session_load_with_capabilities(
            fixture.handle.as_ref(),
            &session_id,
            AcpSessionUpdateCapabilities::default(),
        )
        .await;
        assert!(legacy.response.unwrap().error.is_none());
        let legacy_updates: Vec<&serde_json::Value> = legacy
            .notifications
            .iter()
            .filter_map(|notification| notification["params"].get("update"))
            .collect();
        assert!(
            legacy_updates
                .iter()
                .any(|update| update["sessionUpdate"] == "plan")
        );
        assert!(legacy_updates.iter().all(|update| {
            !matches!(
                update["sessionUpdate"].as_str(),
                Some(
                    "plan_update"
                        | "plan_removed"
                        | "notice"
                        | "compaction_update"
                        | "compaction_summary_chunk"
                )
            )
        }));
    }

    #[tokio::test]
    async fn session_new_load_and_resume_advertise_slash_commands() {
        let fixture = querymt_agent_kernel::test_utils::TestAgent::with_scripted_commands(
            docs_scripted_commands(),
        )
        .await;

        let created = dispatch_session_rpc(
            fixture.handle.as_ref(),
            AGENT_METHOD_NAMES.session_new,
            serde_json::json!({"cwd": "/tmp", "mcpServers": []}),
        )
        .await;
        let response = created.response.expect("session/new should respond");
        assert!(response.error.is_none());
        let session_id = response.result.as_ref().unwrap()["sessionId"]
            .as_str()
            .expect("sessionId")
            .to_string();
        assert_eq!(created.notifications.len(), 1);
        assert_docs_catalog(&created.notifications[0], &session_id);

        let loaded = dispatch_session_rpc(
            fixture.handle.as_ref(),
            AGENT_METHOD_NAMES.session_load,
            serde_json::json!({"sessionId": session_id, "cwd": "/tmp", "mcpServers": []}),
        )
        .await;
        assert!(
            loaded
                .response
                .expect("session/load should respond")
                .error
                .is_none()
        );
        assert_eq!(loaded.notifications.len(), 2);
        assert_docs_catalog(
            loaded
                .notifications
                .iter()
                .find(|notification| {
                    notification["params"]["update"]["sessionUpdate"] == "available_commands_update"
                })
                .unwrap(),
            &session_id,
        );

        let resumed = dispatch_session_rpc(
            fixture.handle.as_ref(),
            AGENT_METHOD_NAMES.session_resume,
            serde_json::json!({"sessionId": session_id, "cwd": "/tmp"}),
        )
        .await;
        assert!(
            resumed
                .response
                .expect("session/resume should respond")
                .error
                .is_none()
        );
        assert_eq!(resumed.notifications.len(), 1);
        assert_docs_catalog(&resumed.notifications[0], &session_id);
    }

    #[tokio::test]
    async fn session_fork_advertises_slash_commands_for_the_new_session() {
        let fixture = querymt_agent_kernel::test_utils::TestAgent::with_scripted_commands(
            docs_scripted_commands(),
        )
        .await;

        let created = dispatch_session_rpc(
            fixture.handle.as_ref(),
            AGENT_METHOD_NAMES.session_new,
            serde_json::json!({"cwd": "/tmp", "mcpServers": []}),
        )
        .await;
        let source_id = created
            .response
            .expect("session/new responds")
            .result
            .unwrap()["sessionId"]
            .as_str()
            .expect("sessionId")
            .to_string();
        fixture
            .config
            .provider
            .history_store()
            .add_message(
                &source_id,
                querymt_agent_core::model::AgentMessage {
                    id: "m1".into(),
                    session_id: source_id.clone(),
                    role: querymt::chat::ChatRole::User,
                    parts: vec![querymt_agent_core::model::MessagePart::Prompt {
                        blocks: vec![querymt_agent_kernel::acp::protocol::ContentBlock::Text(
                            querymt_agent_kernel::acp::protocol::TextContent::new("hello"),
                        )],
                    }],
                    created_at: 1,
                    parent_message_id: None,
                    source_provider: None,
                    source_model: None,
                },
            )
            .await
            .expect("seed history");

        let forked = dispatch_session_rpc(
            fixture.handle.as_ref(),
            AGENT_METHOD_NAMES.session_fork,
            serde_json::json!({"sessionId": source_id, "cwd": "/tmp"}),
        )
        .await;
        let response = forked.response.expect("session/fork responds");
        assert!(response.error.is_none(), "{:?}", response.error);
        let fork_id = response.result.unwrap()["sessionId"]
            .as_str()
            .expect("fork sessionId")
            .to_string();
        assert_ne!(fork_id, source_id);
        assert_eq!(forked.notifications.len(), 1);
        assert_docs_catalog(&forked.notifications[0], &fork_id);
    }

    #[tokio::test]
    async fn dispatch_rpc_message_sends_slash_catalog_after_response() {
        let fixture = querymt_agent_kernel::test_utils::TestAgent::with_scripted_commands(
            docs_scripted_commands(),
        )
        .await;
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));
        let (tx, mut rx) = mpsc::channel(8);

        dispatch_rpc_message(
            fixture.handle.clone(),
            session_owners,
            pending_elicitations,
            "conn-1".to_string(),
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: AGENT_METHOD_NAMES.session_new.to_string(),
                params: serde_json::json!({"cwd": "/tmp", "mcpServers": []}),
                id: Some(serde_json::json!(1)),
            },
            tx,
        )
        .await;

        let response: serde_json::Value =
            serde_json::from_str(&rx.recv().await.expect("session/new response"))
                .expect("response json");
        assert_eq!(response["id"], 1);
        let session_id = response["result"]["sessionId"]
            .as_str()
            .expect("sessionId")
            .to_string();

        let notification: serde_json::Value =
            serde_json::from_str(&rx.recv().await.expect("catalog notification"))
                .expect("notification json");
        assert_docs_catalog(&notification, &session_id);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn idle_runtime_reply_waits_for_ordered_session_updates() {
        use crate::delivery::ConnectionDelivery;
        use tokio_util::sync::CancellationToken;

        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let session_id = fixture
            .handle
            .new_session(querymt_agent_kernel::acp::protocol::NewSessionRequest::new(
                fixture._tempdir.path().to_path_buf(),
            ))
            .await
            .unwrap()
            .session_id
            .to_string();
        let mut events = fixture.config.event_sink.fanout().subscribe();
        let delivery = ConnectionDelivery::new(None, CancellationToken::new());
        let owners = SessionOwnerMap::default();
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let request = handle_rpc_message_with_context(
            fixture.handle.as_ref(),
            &owners,
            &pending,
            "conn-order",
            RpcMessage {
                jsonrpc: "2.0".into(),
                method: "querymt/session/runtimeState".into(),
                params: serde_json::json!({"session_id": session_id, "wait_for_updates": true}),
                id: Some(serde_json::json!(1)),
            },
            RpcDispatchContext {
                delivery: Some(delivery.clone()),
                ..Default::default()
            },
        );
        tokio::pin!(request);
        let marker = tokio::select! {
            response = &mut request => panic!("idle response before marker: {:?}", response.response.map(|r| r.error)),
            event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv()) => event.unwrap().unwrap(),
        };
        assert_eq!(marker.session_id(), session_id);
        assert!(matches!(
            marker.kind(),
            AgentEventKind::RuntimeChanged { .. }
        ));
        let admitted = delivery.admit(marker).await;
        assert_eq!(admitted.len(), 1);
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(
                request.as_mut().poll(cx).is_pending()
            ))
            .await,
            "admission is not delivery"
        );
        drop(admitted);
        let response = tokio::time::timeout(std::time::Duration::from_secs(5), request)
            .await
            .unwrap()
            .response
            .unwrap();
        assert!(response.error.is_none(), "{:?}", response.error);
        assert_eq!(response.result.unwrap()["phase"], "idle");
    }

    #[tokio::test]
    async fn dispatch_rpc_message_replays_load_history_before_response() {
        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let session_id = fixture.create_session().await;
        let journal = fixture.storage.event_journal();
        journal
            .append_durable(&NewDurableEvent {
                session_seq: None,
                session_id: session_id.clone(),
                origin: EventOrigin::Local,
                source_node: None,
                source_node_id: None,
                source_seq: None,
                kind: AgentEventKind::ToolCallStart {
                    tool_call_id: "replay-order-1".to_string(),
                    tool_name: "todowrite".to_string(),
                    arguments: serde_json::json!({
                        "todos": [{
                            "content": "verify wire ordering",
                            "status": "in_progress",
                            "priority": "high"
                        }]
                    })
                    .to_string(),
                },
            })
            .await
            .expect("persist replay event");

        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));
        let (tx, mut rx) = mpsc::channel(64);

        dispatch_rpc_message_with_context(
            RpcDispatchState {
                agent: fixture.handle.clone(),
                session_owners,
                pending_elicitations,
                conn_id: "conn-order".to_string(),
                tx,
            },
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: AGENT_METHOD_NAMES.session_load.to_string(),
                params: serde_json::json!({
                    "sessionId": session_id,
                    "cwd": "/tmp",
                    "mcpServers": [],
                }),
                id: Some(serde_json::json!(1)),
            },
            RpcDispatchContext::default(),
        )
        .await;

        // The replayed `session/update` notifications must reach the wire
        // before the load response so the client applies history first.
        let mut saw_replay_update = false;
        loop {
            let wire = rx.recv().await.expect("wire message");
            let value: serde_json::Value = serde_json::from_str(&wire).expect("json message");
            if value.get("method").is_some() {
                assert_eq!(value["method"], "session/update");
                saw_replay_update |= value["params"]["_meta"]["querymtReplay"] == true;
            } else {
                assert_eq!(value["id"], 1);
                assert!(value.get("error").is_none(), "load failed: {value}");
                break;
            }
        }
        assert!(
            saw_replay_update,
            "load must replay at least one session/update before responding"
        );
        assert!(
            rx.try_recv().is_err(),
            "load response must be the final wire message"
        );
    }

    #[tokio::test]
    async fn remote_attach_extension_records_session_owner_with_snake_case_payload() {
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));

        struct Dummy;

        #[async_trait::async_trait]
        impl SendAgent for Dummy {
            fn ext_method_scope(
                &self,
                method: &str,
                params: &serde_json::value::RawValue,
            ) -> Option<querymt_agent_kernel::extension::MethodScope> {
                double_scope(method, params)
            }
            async fn initialize(
                &self,
                _: querymt_agent_kernel::acp::protocol::InitializeRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::InitializeResponse, Error>
            {
                unreachable!()
            }
            async fn authenticate(
                &self,
                _: querymt_agent_kernel::acp::protocol::AuthenticateRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::AuthenticateResponse, Error>
            {
                unreachable!()
            }
            async fn new_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::NewSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::NewSessionResponse, Error>
            {
                unreachable!()
            }
            async fn prompt(
                &self,
                _: querymt_agent_kernel::acp::protocol::PromptRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::PromptResponse, Error> {
                unreachable!()
            }
            async fn cancel(
                &self,
                _: querymt_agent_kernel::acp::protocol::CancelNotification,
            ) -> Result<(), Error> {
                unreachable!()
            }
            async fn load_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::LoadSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::LoadSessionResponse, Error>
            {
                unreachable!()
            }
            async fn list_sessions(
                &self,
                _: querymt_agent_kernel::acp::protocol::ListSessionsRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ListSessionsResponse, Error>
            {
                unreachable!()
            }
            async fn fork_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::ForkSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ForkSessionResponse, Error>
            {
                unreachable!()
            }
            async fn resume_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::ResumeSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ResumeSessionResponse, Error>
            {
                unreachable!()
            }
            async fn close_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::CloseSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::CloseSessionResponse, Error>
            {
                unreachable!()
            }
            async fn delete_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::DeleteSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::DeleteSessionResponse, Error>
            {
                unreachable!()
            }
            async fn set_session_model(
                &self,
                _: querymt_agent_kernel::acp::protocol::SetSessionModelRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::SetSessionModelResponse, Error>
            {
                unreachable!()
            }
            async fn ext_method(
                &self,
                req: querymt_agent_kernel::acp::protocol::ExtRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ExtResponse, Error> {
                assert_eq!(req.method.as_ref(), "querymt/remote/attachSession");
                let raw = serde_json::value::RawValue::from_string(
                    serde_json::json!({"attached": true}).to_string(),
                )
                .unwrap();
                Ok(querymt_agent_kernel::acp::protocol::ExtResponse::new(
                    Arc::from(raw),
                ))
            }
            async fn ext_notification(
                &self,
                _: querymt_agent_kernel::acp::protocol::ExtNotification,
            ) -> Result<(), Error> {
                unreachable!()
            }
            async fn available_slash_commands(
                &self,
                session_id: &str,
            ) -> Option<querymt_agent_kernel::acp::protocol::SessionNotification> {
                Some(
                    querymt_agent_kernel::acp::protocol::SessionNotification::new(
                        session_id.to_owned(),
                        querymt_agent_kernel::acp::protocol::SessionUpdate::AvailableCommandsUpdate(
                            querymt_agent_kernel::acp::protocol::AvailableCommandsUpdate::new(
                                vec![querymt_agent_kernel::acp::protocol::AvailableCommand::new(
                                    "compact", "Compact",
                                )],
                            ),
                        ),
                    ),
                )
            }
        }

        let output = handle_rpc_message_with_context(
            &Dummy,
            &session_owners,
            &pending_elicitations,
            "conn-9",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: "_querymt/remote/attachSession".to_string(),
                params: serde_json::json!({"session_id": "s-remote", "node_id": "n-1"}),
                id: Some(serde_json::json!(1)),
            },
            RpcDispatchContext::default(),
        )
        .await;

        let response = output.response.expect("request should produce response");
        assert!(response.error.is_none());
        assert_eq!(
            session_owners.lock().await.get("s-remote").cloned(),
            Some(HashSet::from(["conn-9".to_string()]))
        );
        // The attached session must get its slash-command catalog, like
        // session/new, session/load and session/resume do.
        let advertised = output
            .notifications
            .iter()
            .find(|n| {
                n["method"] == "session/update"
                    && n["params"]["update"]["sessionUpdate"] == "available_commands_update"
            })
            .expect("remote attach advertises the command catalog");
        assert_eq!(advertised["params"]["sessionId"], "s-remote");
    }

    #[test]
    fn querymt_ext_request_drops_the_wire_underscore_only_for_querymt() {
        let request = |method: &str| {
            querymt_agent_kernel::acp::protocol::ExtRequest::new(
                method,
                Arc::from(serde_json::value::RawValue::from_string("{}".to_string()).unwrap()),
            )
        };
        let method = |method: &str| {
            normalize_querymt_ext_request(request(method))
                .method
                .to_string()
        };

        assert_eq!(method("_querymt/models"), "querymt/models");
        assert_eq!(method("querymt/models"), "querymt/models");
        assert_eq!(
            method("_querymt/session/history"),
            "querymt/session/history"
        );
        // Other extension namespaces keep their wire name.
        assert_eq!(method("_workspace/query"), "_workspace/query");
    }

    #[test]
    fn querymt_ext_request_keeps_params() {
        let params = Arc::from(
            serde_json::value::RawValue::from_string(r#"{"session_id":"s-1"}"#.to_string())
                .unwrap(),
        );
        let normalized =
            normalize_querymt_ext_request(querymt_agent_kernel::acp::protocol::ExtRequest::new(
                "_querymt/session/history",
                params,
            ));

        assert_eq!(normalized.params.get(), r#"{"session_id":"s-1"}"#);
    }

    #[test]
    fn remote_attached_session_id_covers_attach_and_attached_create_only() {
        let attach = serde_json::json!({"session_id": "s-1", "node_id": "n-1"});
        let response = serde_json::json!({"session_id": "s-2", "node_id": "n-1", "attached": true, "config_options": []});
        assert_eq!(
            remote_attached_session_id(
                "_querymt/remote/attachSession",
                &attach,
                &serde_json::json!({})
            ),
            Some("s-1".to_string())
        );
        assert_eq!(
            remote_attached_session_id(
                "querymt/remote/createSession",
                &serde_json::json!({}),
                &response
            ),
            Some("s-2".to_string())
        );
        let detached = serde_json::json!({"session_id": "s-2", "node_id": "n-1", "attached": false, "config_options": []});
        assert_eq!(
            remote_attached_session_id(
                "querymt/remote/createSession",
                &serde_json::json!({}),
                &detached
            ),
            None
        );
        assert_eq!(
            remote_attached_session_id(
                "querymt/session/steer",
                &serde_json::json!({"session_id": "s-3"}),
                &response
            ),
            None
        );
    }

    #[tokio::test]
    async fn remote_create_session_records_session_owner_from_snake_case_response() {
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));

        struct Dummy;

        #[async_trait::async_trait]
        impl SendAgent for Dummy {
            async fn initialize(
                &self,
                _: querymt_agent_kernel::acp::protocol::InitializeRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::InitializeResponse, Error>
            {
                unreachable!()
            }
            async fn authenticate(
                &self,
                _: querymt_agent_kernel::acp::protocol::AuthenticateRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::AuthenticateResponse, Error>
            {
                unreachable!()
            }
            async fn new_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::NewSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::NewSessionResponse, Error>
            {
                unreachable!()
            }
            async fn prompt(
                &self,
                _: querymt_agent_kernel::acp::protocol::PromptRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::PromptResponse, Error> {
                unreachable!()
            }
            async fn cancel(
                &self,
                _: querymt_agent_kernel::acp::protocol::CancelNotification,
            ) -> Result<(), Error> {
                unreachable!()
            }
            async fn load_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::LoadSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::LoadSessionResponse, Error>
            {
                unreachable!()
            }
            async fn list_sessions(
                &self,
                _: querymt_agent_kernel::acp::protocol::ListSessionsRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ListSessionsResponse, Error>
            {
                unreachable!()
            }
            async fn fork_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::ForkSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ForkSessionResponse, Error>
            {
                unreachable!()
            }
            async fn resume_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::ResumeSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ResumeSessionResponse, Error>
            {
                unreachable!()
            }
            async fn close_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::CloseSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::CloseSessionResponse, Error>
            {
                unreachable!()
            }
            async fn delete_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::DeleteSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::DeleteSessionResponse, Error>
            {
                unreachable!()
            }
            async fn set_session_model(
                &self,
                _: querymt_agent_kernel::acp::protocol::SetSessionModelRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::SetSessionModelResponse, Error>
            {
                unreachable!()
            }
            async fn ext_method(
                &self,
                _: querymt_agent_kernel::acp::protocol::ExtRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ExtResponse, Error> {
                let raw = serde_json::value::RawValue::from_string(
                    serde_json::json!({"session_id": "s-cr","node_id": "n-1","attached":false,"config_options":[]}).to_string(),
                )
                .unwrap();
                Ok(querymt_agent_kernel::acp::protocol::ExtResponse::new(
                    Arc::from(raw),
                ))
            }
            async fn ext_notification(
                &self,
                _: querymt_agent_kernel::acp::protocol::ExtNotification,
            ) -> Result<(), Error> {
                unreachable!()
            }
        }

        let output = handle_rpc_message_with_context(
            &Dummy,
            &session_owners,
            &pending_elicitations,
            "conn-9",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: "querymt/remote/createSession".to_string(),
                params: serde_json::json!({"node_id": "n-1"}),
                id: Some(serde_json::json!(1)),
            },
            RpcDispatchContext::default(),
        )
        .await;

        let response = output.response.expect("request should produce response");
        assert!(response.error.is_none());
        assert_eq!(
            session_owners.lock().await.get("s-cr").cloned(),
            Some(HashSet::from(["conn-9".to_string()]))
        );
    }

    #[tokio::test]
    async fn session_load_records_session_owner_for_live_updates() {
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));

        struct Dummy;

        #[async_trait::async_trait]
        impl SendAgent for Dummy {
            async fn initialize(
                &self,
                _: querymt_agent_kernel::acp::protocol::InitializeRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::InitializeResponse, Error>
            {
                unreachable!()
            }
            async fn authenticate(
                &self,
                _: querymt_agent_kernel::acp::protocol::AuthenticateRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::AuthenticateResponse, Error>
            {
                unreachable!()
            }
            async fn new_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::NewSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::NewSessionResponse, Error>
            {
                unreachable!()
            }
            async fn prompt(
                &self,
                _: querymt_agent_kernel::acp::protocol::PromptRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::PromptResponse, Error> {
                unreachable!()
            }
            async fn cancel(
                &self,
                _: querymt_agent_kernel::acp::protocol::CancelNotification,
            ) -> Result<(), Error> {
                unreachable!()
            }
            async fn load_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::LoadSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::LoadSessionResponse, Error>
            {
                Ok(querymt_agent_kernel::acp::protocol::LoadSessionResponse::new())
            }
            async fn list_sessions(
                &self,
                _: querymt_agent_kernel::acp::protocol::ListSessionsRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ListSessionsResponse, Error>
            {
                unreachable!()
            }
            async fn fork_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::ForkSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ForkSessionResponse, Error>
            {
                unreachable!()
            }
            async fn resume_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::ResumeSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ResumeSessionResponse, Error>
            {
                unreachable!()
            }
            async fn close_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::CloseSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::CloseSessionResponse, Error>
            {
                unreachable!()
            }
            async fn delete_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::DeleteSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::DeleteSessionResponse, Error>
            {
                unreachable!()
            }
            async fn set_session_model(
                &self,
                _: querymt_agent_kernel::acp::protocol::SetSessionModelRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::SetSessionModelResponse, Error>
            {
                unreachable!()
            }
            async fn ext_method(
                &self,
                _: querymt_agent_kernel::acp::protocol::ExtRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ExtResponse, Error> {
                unreachable!()
            }
            async fn ext_notification(
                &self,
                _: querymt_agent_kernel::acp::protocol::ExtNotification,
            ) -> Result<(), Error> {
                unreachable!()
            }
        }

        let output = handle_rpc_message_with_context(
            &Dummy,
            &session_owners,
            &pending_elicitations,
            "conn-load",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: AGENT_METHOD_NAMES.session_load.to_string(),
                params: serde_json::json!({
                    "sessionId": "s-load",
                    "cwd": "/tmp",
                    "mcpServers": []
                }),
                id: Some(serde_json::json!(1)),
            },
            RpcDispatchContext::default(),
        )
        .await;

        let response = output.response.expect("request should produce response");
        assert!(response.error.is_none());
        assert_eq!(
            session_owners.lock().await.get("s-load").cloned(),
            Some(HashSet::from(["conn-load".to_string()]))
        );
    }

    #[tokio::test]
    async fn session_close_rpc_forwards_to_send_agent() {
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));

        struct Dummy;

        #[async_trait::async_trait]
        impl SendAgent for Dummy {
            async fn initialize(
                &self,
                _: querymt_agent_kernel::acp::protocol::InitializeRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::InitializeResponse, Error>
            {
                unreachable!()
            }
            async fn authenticate(
                &self,
                _: querymt_agent_kernel::acp::protocol::AuthenticateRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::AuthenticateResponse, Error>
            {
                unreachable!()
            }
            async fn new_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::NewSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::NewSessionResponse, Error>
            {
                unreachable!()
            }
            async fn prompt(
                &self,
                _: querymt_agent_kernel::acp::protocol::PromptRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::PromptResponse, Error> {
                unreachable!()
            }
            async fn cancel(
                &self,
                _: querymt_agent_kernel::acp::protocol::CancelNotification,
            ) -> Result<(), Error> {
                unreachable!()
            }
            async fn load_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::LoadSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::LoadSessionResponse, Error>
            {
                unreachable!()
            }
            async fn list_sessions(
                &self,
                _: querymt_agent_kernel::acp::protocol::ListSessionsRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ListSessionsResponse, Error>
            {
                unreachable!()
            }
            async fn fork_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::ForkSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ForkSessionResponse, Error>
            {
                unreachable!()
            }
            async fn resume_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::ResumeSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ResumeSessionResponse, Error>
            {
                unreachable!()
            }
            async fn close_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::CloseSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::CloseSessionResponse, Error>
            {
                Ok(querymt_agent_kernel::acp::protocol::CloseSessionResponse::new())
            }
            async fn delete_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::DeleteSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::DeleteSessionResponse, Error>
            {
                Ok(querymt_agent_kernel::acp::protocol::DeleteSessionResponse::new())
            }
            async fn set_session_model(
                &self,
                _: querymt_agent_kernel::acp::protocol::SetSessionModelRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::SetSessionModelResponse, Error>
            {
                unreachable!()
            }
            async fn ext_method(
                &self,
                _: querymt_agent_kernel::acp::protocol::ExtRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ExtResponse, Error> {
                unreachable!()
            }
            async fn ext_notification(
                &self,
                _: querymt_agent_kernel::acp::protocol::ExtNotification,
            ) -> Result<(), Error> {
                unreachable!()
            }
        }

        let output = handle_rpc_message(
            &Dummy,
            &session_owners,
            &pending_elicitations,
            "conn-1",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: AGENT_METHOD_NAMES.session_close.to_string(),
                params: serde_json::json!({
                    "sessionId": "s-1"
                }),
                id: Some(serde_json::json!(1)),
            },
        )
        .await;
        let response = output.response.expect("request should produce response");

        assert!(
            response.error.is_none(),
            "expected successful close response"
        );
        assert_eq!(response.result, Some(serde_json::json!({})));
    }

    /// Verify that the RPC dispatcher correctly forwards set_session_config_option
    /// to the SendAgent trait method (default impl returns method_not_found).
    #[tokio::test]
    async fn set_config_option_rpc_forwards_to_send_agent() {
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));

        // Minimal SendAgent that returns method_not_found for set_session_config_option
        // (the default impl). This proves the dispatcher forwards correctly.
        struct Dummy;

        #[async_trait::async_trait]
        impl SendAgent for Dummy {
            async fn initialize(
                &self,
                _: querymt_agent_kernel::acp::protocol::InitializeRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::InitializeResponse, Error>
            {
                unreachable!()
            }
            async fn authenticate(
                &self,
                _: querymt_agent_kernel::acp::protocol::AuthenticateRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::AuthenticateResponse, Error>
            {
                unreachable!()
            }
            async fn new_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::NewSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::NewSessionResponse, Error>
            {
                unreachable!()
            }
            async fn prompt(
                &self,
                _: querymt_agent_kernel::acp::protocol::PromptRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::PromptResponse, Error> {
                unreachable!()
            }
            async fn cancel(
                &self,
                _: querymt_agent_kernel::acp::protocol::CancelNotification,
            ) -> Result<(), Error> {
                unreachable!()
            }
            async fn load_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::LoadSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::LoadSessionResponse, Error>
            {
                unreachable!()
            }
            async fn list_sessions(
                &self,
                _: querymt_agent_kernel::acp::protocol::ListSessionsRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ListSessionsResponse, Error>
            {
                unreachable!()
            }
            async fn fork_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::ForkSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ForkSessionResponse, Error>
            {
                unreachable!()
            }
            async fn resume_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::ResumeSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ResumeSessionResponse, Error>
            {
                unreachable!()
            }
            async fn close_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::CloseSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::CloseSessionResponse, Error>
            {
                unreachable!()
            }
            async fn delete_session(
                &self,
                _: querymt_agent_kernel::acp::protocol::DeleteSessionRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::DeleteSessionResponse, Error>
            {
                unreachable!()
            }
            async fn set_session_model(
                &self,
                _: querymt_agent_kernel::acp::protocol::SetSessionModelRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::SetSessionModelResponse, Error>
            {
                unreachable!()
            }
            async fn ext_method(
                &self,
                _: querymt_agent_kernel::acp::protocol::ExtRequest,
            ) -> Result<querymt_agent_kernel::acp::protocol::ExtResponse, Error> {
                unreachable!()
            }
            async fn ext_notification(
                &self,
                _: querymt_agent_kernel::acp::protocol::ExtNotification,
            ) -> Result<(), Error> {
                unreachable!()
            }
        }

        let output = handle_rpc_message(
            &Dummy,
            &session_owners,
            &pending_elicitations,
            "conn-1",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: "session/set_config_option".to_string(),
                params: serde_json::json!({
                    "sessionId": "s-1",
                    "configId": "mode",
                    "value": "plan"
                }),
                id: Some(serde_json::json!(1)),
            },
        )
        .await;
        let response = output.response.expect("request should produce response");

        // Default SendAgent impl returns method_not_found
        assert!(response.error.is_some(), "expected error from default impl");
        let err: agent_client_protocol::Error =
            serde_json::from_value(response.error.unwrap()).unwrap();
        assert_eq!(err.code, agent_client_protocol::ErrorCode::METHOD_NOT_FOUND);
    }

    // ─── OTel in-memory test harness ──────────────────────────────────────────

    mod otel_trace_tests {
        use super::*;
        use opentelemetry::trace::TracerProvider as _;
        use opentelemetry_sdk::error::OTelSdkResult;
        use opentelemetry_sdk::trace::{SdkTracerProvider, SpanData, SpanExporter};
        use std::sync::{Arc, Mutex};
        use tracing::Subscriber;
        use tracing_subscriber::prelude::*;

        #[derive(Clone, Default, Debug)]
        struct TestExporter(Arc<Mutex<Vec<SpanData>>>);

        impl SpanExporter for TestExporter {
            async fn export(&self, mut batch: Vec<SpanData>) -> OTelSdkResult {
                self.0.lock().unwrap().append(&mut batch);
                Ok(())
            }
        }

        fn test_tracer() -> (SdkTracerProvider, TestExporter, impl Subscriber) {
            let exporter = TestExporter::default();
            let provider = SdkTracerProvider::builder()
                .with_simple_exporter(exporter.clone())
                .build();
            let tracer = provider.tracer("acp-test");
            let subscriber = tracing_subscriber::registry()
                .with(tracing_opentelemetry::layer().with_tracer(tracer));
            (provider, exporter, subscriber)
        }

        /// Helper: run a closure with the test subscriber, flush, return exported spans.
        fn with_test_spans<F, T>(f: F) -> Vec<SpanData>
        where
            F: FnOnce() -> T,
        {
            let (_provider, exporter, subscriber) = test_tracer();
            tracing::subscriber::with_default(subscriber, f);
            drop(_provider); // flush
            exporter.0.lock().unwrap().clone()
        }

        // ─── Tests ──────────────────────────────────────────────────────────

        #[test]
        fn run_with_acp_span_load_session() {
            let spans = with_test_spans(|| {
                let rt = tokio::runtime::Runtime::new().unwrap();
                rt.block_on(async {
                    let params = serde_json::json!({});
                    run_with_acp_span(AGENT_METHOD_NAMES.session_load, &params, async {}).await
                });
            });

            assert_eq!(
                spans.len(),
                1,
                "expected exactly one span, got {}",
                spans.len()
            );
            assert_eq!(spans[0].name, "acp.load_session");
        }

        #[test]
        fn run_with_acp_span_new_session() {
            let spans = with_test_spans(|| {
                let rt = tokio::runtime::Runtime::new().unwrap();
                rt.block_on(async {
                    let params = serde_json::json!({});
                    run_with_acp_span(AGENT_METHOD_NAMES.session_new, &params, async {}).await
                });
            });

            assert_eq!(spans.len(), 1);
            assert_eq!(spans[0].name, "acp.new_session");
        }

        #[test]
        fn run_with_acp_span_extension() {
            let spans = with_test_spans(|| {
                let rt = tokio::runtime::Runtime::new().unwrap();
                rt.block_on(async {
                    let params = serde_json::json!({});
                    run_with_acp_span("querymt/models", &params, async {}).await
                });
            });

            assert_eq!(spans.len(), 1);
            assert_eq!(spans[0].name, "acp.ext_method");
        }

        #[test]
        fn run_with_acp_span_marks_failed_requests() {
            let spans = with_test_spans(|| {
                let rt = tokio::runtime::Runtime::new().unwrap();
                rt.block_on(async {
                    let params = serde_json::json!({});
                    let failed: Result<(), Error> =
                        run_with_acp_span("querymt/auth/start", &params, async {
                            Err(Error::internal_error().data("SECRET_ERROR"))
                        })
                        .await;
                    assert!(failed.is_err());
                    let ok: Result<(), Error> =
                        run_with_acp_span("querymt/models", &params, async { Ok(()) }).await;
                    assert!(ok.is_ok());
                });
            });

            assert_eq!(spans.len(), 2);
            let failed = &spans[0];
            assert!(matches!(
                failed.status,
                opentelemetry::trace::Status::Error { .. }
            ));
            assert!(
                failed
                    .attributes
                    .iter()
                    .any(|a| a.key.as_str() == "error.type" && a.value.to_string() == "rpc_error")
            );
            // The error text is not exported.
            assert!(!format!("{failed:?}").contains("SECRET_ERROR"));
            assert!(matches!(
                spans[1].status,
                opentelemetry::trace::Status::Unset
            ));
        }

        #[test]
        fn run_with_acp_span_traceparent_sets_parent() {
            let spans = with_test_spans(|| {
                let rt = tokio::runtime::Runtime::new().unwrap();
                rt.block_on(async {
                    let params = serde_json::json!({
                        "_meta": {
                            "traceparent": "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"
                        }
                    });
                    run_with_acp_span(AGENT_METHOD_NAMES.session_load, &params, async {}).await
                });
            });

            assert_eq!(spans.len(), 1, "expected exactly one span");
            let span = &spans[0];

            // Trace ID must match the remote parent.
            assert_eq!(
                span.span_context.trace_id().to_string(),
                "0af7651916cd43dd8448eb211c80319c",
                "trace ID should match remote parent"
            );

            // Parent span ID must match the remote parent's span ID.
            assert_eq!(
                span.parent_span_id.to_string(),
                "b7ad6b7169203331",
                "parent span ID should match remote parent"
            );
        }

        #[test]
        fn run_with_acp_span_no_traceparent_creates_root_span() {
            let spans = with_test_spans(|| {
                let rt = tokio::runtime::Runtime::new().unwrap();
                rt.block_on(async {
                    let params = serde_json::json!({});
                    run_with_acp_span(AGENT_METHOD_NAMES.session_new, &params, async {}).await
                });
            });

            assert_eq!(spans.len(), 1);
            let span = &spans[0];
            assert_eq!(span.name, "acp.new_session");

            // Parent span ID should be all zeros (root).
            let parent_id = span.parent_span_id.to_string();
            let all_zeros = parent_id.chars().all(|c| c == '0');
            assert!(
                all_zeros,
                "expected zero parent span ID for root span, got {parent_id}"
            );
        }

        #[test]
        fn run_with_acp_span_has_rpc_attributes() {
            let spans = with_test_spans(|| {
                let rt = tokio::runtime::Runtime::new().unwrap();
                rt.block_on(async {
                    let params = serde_json::json!({});
                    run_with_acp_span(AGENT_METHOD_NAMES.session_prompt, &params, async {}).await
                });
            });

            assert_eq!(spans.len(), 1);
            let span = &spans[0];

            let attrs: std::collections::HashMap<&str, &opentelemetry::Value> = span
                .attributes
                .iter()
                .map(|kv| (kv.key.as_str(), &kv.value))
                .collect();

            assert!(
                attrs.contains_key("rpc.system.name"),
                "missing rpc.system.name"
            );
            assert!(attrs.contains_key("rpc.method"), "missing rpc.method");

            assert_eq!(attrs["rpc.system.name"].as_str(), "jsonrpc");
            assert_eq!(
                attrs["rpc.method"].as_str(),
                AGENT_METHOD_NAMES.session_prompt
            );
        }
    }

    mod session_load_snapshot_capability {
        use super::*;
        use querymt_agent_kernel::acp::protocol::ClientCapabilities;

        fn capabilities_with_epoch(epoch: Option<serde_json::Value>) -> ClientCapabilities {
            let mut capabilities = ClientCapabilities::default();
            let mut querymt = serde_json::Map::new();
            if let Some(epoch) = epoch {
                let mut entry = serde_json::Map::new();
                entry.insert("epoch".to_string(), epoch);
                querymt.insert(
                    QUERYMT_SESSION_LOAD_SNAPSHOT_META_KEY.to_string(),
                    serde_json::Value::Object(entry),
                );
            }
            let mut meta = serde_json::Map::new();
            meta.insert(
                QUERYMT_META_NAMESPACE.to_string(),
                serde_json::Value::Object(querymt),
            );
            capabilities.meta = Some(meta);
            capabilities
        }

        #[test]
        fn omitted_capability_defaults_to_replay() {
            let preferences =
                AcpSessionLoadPreferences::from_client_capabilities(&ClientCapabilities::default());
            assert!(!preferences.snapshot_history);
            assert!(preferences.replays_history());
        }

        #[test]
        fn supported_epoch_opts_into_snapshot_history() {
            let capabilities = capabilities_with_epoch(Some(serde_json::json!(
                QUERYMT_SESSION_LOAD_SNAPSHOT_EPOCH
            )));
            let preferences = AcpSessionLoadPreferences::from_client_capabilities(&capabilities);
            assert!(preferences.snapshot_history);
            assert!(!preferences.replays_history());
        }

        #[test]
        fn unknown_or_malformed_epochs_fall_back_to_replay() {
            for epoch in [
                serde_json::json!(QUERYMT_SESSION_LOAD_SNAPSHOT_EPOCH + 1),
                serde_json::json!(0),
                serde_json::json!("1"),
                serde_json::json!(null),
            ] {
                let capabilities = capabilities_with_epoch(Some(epoch.clone()));
                let preferences =
                    AcpSessionLoadPreferences::from_client_capabilities(&capabilities);
                assert!(
                    !preferences.snapshot_history,
                    "epoch {epoch} must not opt into snapshot history"
                );
            }

            // Capability namespace present but entry missing.
            let capabilities = capabilities_with_epoch(None);
            let preferences = AcpSessionLoadPreferences::from_client_capabilities(&capabilities);
            assert!(!preferences.snapshot_history);
        }

        #[test]
        fn legacy_version_key_is_accepted() {
            let mut capabilities = ClientCapabilities::default();
            let mut meta = serde_json::Map::new();
            meta.insert(
                QUERYMT_META_NAMESPACE.to_string(),
                serde_json::json!({
                    QUERYMT_SESSION_LOAD_SNAPSHOT_META_KEY: { "version": QUERYMT_SESSION_LOAD_SNAPSHOT_EPOCH }
                }),
            );
            capabilities.meta = Some(meta);
            let preferences = AcpSessionLoadPreferences::from_client_capabilities(&capabilities);
            assert!(preferences.snapshot_history);
        }

        #[tokio::test]
        async fn snapshot_capable_load_skips_history_replay_and_returns_snapshot() {
            let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
            let session_id = fixture.create_session().await;
            let journal = fixture.storage.event_journal();
            for _ in 0..10_001 {
                journal
                    .append_durable(&NewDurableEvent {
                        session_seq: None,
                        session_id: session_id.clone(),
                        origin: EventOrigin::Local,
                        source_node: None,
                        source_node_id: None,
                        source_seq: None,
                        kind: AgentEventKind::SessionCreated,
                    })
                    .await
                    .expect("persist long history");
            }
            journal
                .append_durable(&NewDurableEvent {
                    session_seq: None,
                    session_id: session_id.clone(),
                    origin: EventOrigin::Local,
                    source_node: None,
                    source_node_id: None,
                    source_seq: None,
                    kind: AgentEventKind::ToolCallStart {
                        tool_call_id: "todo-1".to_string(),
                        tool_name: "todowrite".to_string(),
                        arguments: serde_json::json!({
                            "todos": [{
                                "content": "ship replay",
                                "status": "in_progress",
                                "priority": "high"
                            }]
                        })
                        .to_string(),
                    },
                })
                .await
                .expect("persist replay event");
            journal
                .append_durable(&NewDurableEvent {
                    session_seq: None,
                    session_id: session_id.clone(),
                    origin: EventOrigin::Local,
                    source_node: None,
                    source_node_id: None,
                    source_seq: None,
                    kind: AgentEventKind::AssistantMessageStored {
                        content: "late assistant reply".into(),
                        thinking: None,
                        reasoning_parts: Vec::new(),
                        message_id: Some("late-reply".into()),
                    },
                })
                .await
                .expect("persist late assistant reply");

            let snapshot_capable = dispatch_session_load_with_preferences(
                fixture.handle.as_ref(),
                &session_id,
                AcpSessionUpdateCapabilities::default(),
                AcpSessionLoadPreferences {
                    snapshot_history: true,
                },
            )
            .await;

            let response = snapshot_capable.response.expect("load response");
            assert!(response.error.is_none());
            let result = response.result.as_ref().expect("load result");
            let events = result["_meta"]["querymt/sessionLoadSnapshot.v1"]["audit"]["events"]
                .as_array()
                .expect("snapshot events");
            assert!(events.len() > 10_001);
            assert!(
                events
                    .iter()
                    .any(|event| event["kind"]["type"] == "tool_call_start")
            );
            assert!(
                events
                    .iter()
                    .any(|event| event["kind"]["data"]["content"] == "late assistant reply")
            );
            // No historical notifications: the client hydrates from the snapshot.
            // The command catalog advertisement (always includes `/compact`) is
            // not history.
            let replayed: Vec<_> = snapshot_capable
                .notifications
                .iter()
                .filter(|n| n["params"]["update"]["sessionUpdate"] != "available_commands_update")
                .collect();
            assert!(
                replayed.is_empty(),
                "snapshot-capable load must not emit historical replay: {replayed:?}"
            );
            // Replay is still ordered before the response for clients that need it.
            assert!(snapshot_capable.notify_before_response);

            let replaying = dispatch_session_load_with_preferences(
                fixture.handle.as_ref(),
                &session_id,
                AcpSessionUpdateCapabilities::default(),
                AcpSessionLoadPreferences::default(),
            )
            .await;
            assert!(
                !replaying.notifications.is_empty(),
                "standard clients must still receive historical replay"
            );
            assert!(replaying.notifications.iter().any(|notification| {
                notification["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
                    && notification["params"]["update"]["content"]["text"] == "late assistant reply"
            }));
        }
    }

    mod prompt_response_json {
        use querymt_agent_kernel::acp::protocol::{PromptResponse, StopReason};

        #[test]
        fn end_turn_serializes_to_acp_json() {
            let response = PromptResponse::new(StopReason::EndTurn);
            let json = serde_json::to_value(&response).unwrap();
            assert_eq!(
                json.get("stopReason").and_then(|v| v.as_str()),
                Some("end_turn"),
                "expected camelCase stopReason in ACP PromptResponse"
            );
        }

        #[test]
        fn cancelled_serializes_to_acp_json() {
            let response = PromptResponse::new(StopReason::Cancelled);
            let json = serde_json::to_value(&response).unwrap();
            assert_eq!(
                json.get("stopReason").and_then(|v| v.as_str()),
                Some("cancelled"),
                "expected camelCase stopReason for cancelled"
            );
        }

        #[test]
        fn max_tokens_serializes_to_acp_json() {
            let response = PromptResponse::new(StopReason::MaxTokens);
            let json = serde_json::to_value(&response).unwrap();
            assert_eq!(
                json.get("stopReason").and_then(|v| v.as_str()),
                Some("max_tokens")
            );
        }

        #[test]
        fn max_turn_requests_serializes_to_acp_json() {
            let response = PromptResponse::new(StopReason::MaxTurnRequests);
            let json = serde_json::to_value(&response).unwrap();
            assert_eq!(
                json.get("stopReason").and_then(|v| v.as_str()),
                Some("max_turn_requests")
            );
        }

        #[test]
        fn refusal_serializes_to_acp_json() {
            let response = PromptResponse::new(StopReason::Refusal);
            let json = serde_json::to_value(&response).unwrap();
            assert_eq!(
                json.get("stopReason").and_then(|v| v.as_str()),
                Some("refusal")
            );
        }
    }
}

#[cfg(test)]
mod session_update_tests {
    use super::*;
    use querymt_agent_core::events::{AgentEventKind, DurableEvent, EventEnvelope, EventOrigin};
    use querymt_agent_kernel::acp::protocol::PlanUpdateContent;
    use querymt_agent_kernel::agent::core::AgentMode;
    use std::collections::HashMap;

    // ── Helpers ────────────────────────────────────────────────────────────

    fn envelope(seq: i64, kind: AgentEventKind) -> EventEnvelope {
        EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: format!("evt-{seq}"),
            stream_seq: seq,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind,
        })
    }

    fn agent_event(seq: i64, kind: AgentEventKind) -> AgentEvent {
        AgentEvent {
            session_seq: 0,
            seq,
            timestamp: 0,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind,
        }
    }

    fn plan_ops() -> AcpSessionUpdateCapabilities {
        AcpSessionUpdateCapabilities {
            plan_operations: true,
            notices: true,
            compaction: true,
            ..Default::default()
        }
    }

    fn todo_args(entries: &[(&str, &str)]) -> String {
        let todos: Vec<serde_json::Value> = entries
            .iter()
            .map(|(content, status)| {
                serde_json::json!({"content": content, "status": status, "priority": "medium"})
            })
            .collect();
        serde_json::json!({"todos": todos}).to_string()
    }

    fn todo_start(args: &str) -> EventEnvelope {
        envelope(
            1,
            AgentEventKind::ToolCallStart {
                tool_call_id: "tc-1".to_string(),
                tool_name: "todowrite".to_string(),
                arguments: args.to_string(),
            },
        )
    }

    fn usage_end(seq: i64, context_tokens: u64, cumulative_cost: Option<f64>) -> EventEnvelope {
        envelope(
            seq,
            AgentEventKind::LlmRequestEnd {
                usage: None,
                tool_calls: 0,
                finish_reason: None,
                cost_usd: None,
                cumulative_cost_usd: cumulative_cost,
                context_tokens,
                metrics: Default::default(),
                accounting: None,
                prefix_change: None,
                idle_secs: None,
            },
        )
    }

    /// A request end that carries accounting (not a legacy generation record).
    fn accounted_end(seq: i64, context_tokens: u64) -> EventEnvelope {
        envelope(seq, accounted_end_kind(context_tokens))
    }

    fn accounted_end_accounting() -> Option<querymt_agent_services::accounting::RequestAccounting> {
        Some(querymt_agent_services::accounting::RequestAccounting {
            operation_id: "op-1".into(),
            attempt_ids: vec![],
            known_subtotal_usd: 0.0,
            complete: true,
            reasons: vec![],
        })
    }

    fn accounted_end_kind(context_tokens: u64) -> AgentEventKind {
        AgentEventKind::LlmRequestEnd {
            usage: None,
            tool_calls: 0,
            finish_reason: None,
            cost_usd: None,
            // Never read: money comes from the reducer.
            cumulative_cost_usd: Some(999.0),
            context_tokens,
            metrics: Default::default(),
            accounting: accounted_end_accounting(),
            prefix_change: None,
            idle_secs: None,
        }
    }

    /// Cost of one complete `sample_settlement` attempt.
    fn sample_cost() -> f64 {
        (100.0 * 3.0 + 15.0 * 15.0 + 50.0 * 0.3 + 20.0 * 3.75) / 1e6
    }

    /// Settled main-response attempt (start + settlement events) for `cycle`.
    fn attempt_events(
        seq: i64,
        id: &str,
        cycle: &str,
        purpose: querymt_agent_services::accounting::AttemptPurpose,
        complete: bool,
    ) -> Vec<EventEnvelope> {
        use querymt_agent_core::accounting::samples::{
            sample_pricing, sample_settlement, sample_start,
        };
        let mut start = sample_start();
        start.attempt.attempt_id = id.into();
        start.attempt.session_id = "s-1".into();
        start.attempt.cycle_id = cycle.into();
        start.attempt.purpose = purpose;
        let mut settlement = sample_settlement();
        settlement.attempt = start.attempt.clone();
        if !complete {
            let mut pricing = sample_pricing();
            pricing.cache_write = None;
            settlement.valuation =
                querymt::providers::value_usage(Some(&pricing), settlement.usage.as_ref());
            settlement.pricing = Some(pricing);
        }
        vec![
            envelope(seq, AgentEventKind::LlmAttemptStarted { start }),
            envelope(seq + 1, AgentEventKind::LlmAttemptSettled { settlement }),
        ]
    }

    fn provider_changed(seq: i64, limit: Option<u64>) -> EventEnvelope {
        envelope(
            seq,
            AgentEventKind::ProviderChanged {
                provider: "local".to_string(),
                model: "m".to_string(),
                config_id: 1,
                context_limit: limit,
                provider_node_id: None,
                model_id: None,
                compact_at: None,
            },
        )
    }

    // ── 1.2 Capability snapshot ────────────────────────────────────────────

    #[test]
    fn capability_snapshot_covers_every_combination() {
        let none = AcpSessionUpdateCapabilities::from_client_capabilities(
            &querymt_agent_kernel::acp::protocol::ClientCapabilities::new(),
        );
        assert_eq!(none, AcpSessionUpdateCapabilities::default());

        // Top-level plan capability.
        let plan_only = AcpSessionUpdateCapabilities::from_client_capabilities(
            &querymt_agent_kernel::acp::protocol::ClientCapabilities::new()
                .plan(querymt_agent_kernel::acp::protocol::PlanCapabilities::default()),
        );
        assert!(plan_only.plan_operations && !plan_only.notices && !plan_only.compaction);

        // Session-scoped notices and compaction.
        let session_scoped = AcpSessionUpdateCapabilities::from_client_capabilities(
            &querymt_agent_kernel::acp::protocol::ClientCapabilities::new().session(
                querymt_agent_kernel::acp::protocol::ClientSessionCapabilities::new()
                    .notices(querymt_agent_kernel::acp::protocol::NoticeCapabilities::new())
                    .compaction(querymt_agent_kernel::acp::protocol::CompactionCapabilities::new()),
            ),
        );
        assert!(!session_scoped.plan_operations);
        assert!(session_scoped.notices && session_scoped.compaction);
    }

    #[test]
    fn capability_snapshot_treats_omitted_and_null_as_unsupported() {
        let omitted = AcpSessionUpdateCapabilities::from_client_capabilities(
            &querymt_agent_kernel::acp::protocol::ClientCapabilities::new(),
        );
        assert_eq!(omitted, AcpSessionUpdateCapabilities::default());

        let null_session = AcpSessionUpdateCapabilities::from_client_capabilities(
            &querymt_agent_kernel::acp::protocol::ClientCapabilities::new().session(None),
        );
        assert!(!null_session.notices && !null_session.compaction);
    }

    fn capabilities_from_json(value: serde_json::Value) -> AcpSessionUpdateCapabilities {
        let capabilities: querymt_agent_kernel::acp::protocol::ClientCapabilities =
            serde_json::from_value(value).expect("client capabilities deserialize");
        AcpSessionUpdateCapabilities::from_client_capabilities(&capabilities)
    }

    #[test]
    fn clients_advertise_different_preview_capabilities() {
        let cursors_only = capabilities_from_json(serde_json::json!({
            "session": {"cursors": {}}
        }));
        let subagents_only = capabilities_from_json(serde_json::json!({
            "subagents": {}
        }));
        let everything = capabilities_from_json(serde_json::json!({
            "plan": {},
            "subagents": {},
            "session": {"notices": {}, "compaction": {}, "cursors": {}}
        }));

        // Each capability is parsed independently of the others.
        assert_eq!(
            cursors_only,
            AcpSessionUpdateCapabilities {
                cursors: true,
                ..Default::default()
            }
        );
        assert_eq!(
            subagents_only,
            AcpSessionUpdateCapabilities {
                subagents: true,
                ..Default::default()
            }
        );
        assert_eq!(
            everything,
            AcpSessionUpdateCapabilities {
                plan_operations: true,
                notices: true,
                compaction: true,
                cursors: true,
                subagents: true,
            }
        );

        // Two translators with different capabilities over the same events:
        // each receives only the variants it advertised.
        let mut full = AcpLiveEventTranslator::new();
        full.set_capabilities(everything);
        let mut narrow = AcpLiveEventTranslator::new();
        narrow.set_capabilities(cursors_only);
        assert_eq!(full.capabilities(), everything);
        assert_eq!(narrow.capabilities(), cursors_only);

        let notice = envelope(
            1,
            AgentEventKind::HookNotice {
                event_name: "hook".to_string(),
                message: "m".to_string(),
                is_error: false,
            },
        );
        assert!(matches!(
            full.translate_updates(&notice).as_slice(),
            [SessionUpdate::Notice(_)]
        ));
        assert!(narrow.translate_updates(&notice).is_empty());

        let plan = todo_start(&todo_args(&[("a", "pending")]));
        assert!(matches!(
            plans_patch_removed(full.translate_updates(&plan)).as_slice(),
            [SessionUpdate::PlanUpdate(_)]
        ));
        assert!(matches!(
            plans_patch_removed(narrow.translate_updates(&plan)).as_slice(),
            [SessionUpdate::Plan(_)]
        ));
    }

    fn skill_problem_infos(count: usize) -> Vec<querymt_agent_core::events::SkillProblemInfo> {
        (0..count)
            .map(|index| querymt_agent_core::events::SkillProblemInfo {
                path: format!("/ws/.agents/skills/skill-{index:02}/SKILL.md"),
                source: "/ws/.agents/skills".to_string(),
                kind: "invalid_definition".to_string(),
                message: format!("problem {index}"),
            })
            .collect()
    }

    fn skill_notice_json(
        translator: &mut AcpLiveEventTranslator,
        problems: Vec<querymt_agent_core::events::SkillProblemInfo>,
    ) -> Option<serde_json::Value> {
        let updates = translator.translate_updates(&envelope(
            1,
            AgentEventKind::SkillProblemsChanged { problems },
        ));
        match updates.as_slice() {
            [] => None,
            [update @ SessionUpdate::Notice(_)] => Some(serde_json::to_value(update).unwrap()),
            other => panic!("expected at most one notice, got {other:?}"),
        }
    }

    #[test]
    fn slash_commands_changed_becomes_available_commands_update() {
        let mut translator = AcpLiveEventTranslator::new();
        let commands = serde_json::json!([
            {"name": "standup", "description": "Daily standup"},
            {"name": "compact", "description": "Compact the conversation"},
        ]);
        let updates = translator.translate_updates(&envelope(
            1,
            AgentEventKind::SlashCommandsChanged { commands },
        ));
        match updates.as_slice() {
            [SessionUpdate::AvailableCommandsUpdate(update)] => {
                let names: Vec<&str> = update
                    .available_commands
                    .iter()
                    .map(|command| command.name.as_str())
                    .collect();
                assert_eq!(names, ["standup", "compact"]);
            }
            other => panic!("expected one available_commands_update, got {other:?}"),
        }
    }

    fn notice_translator(notices: bool) -> AcpLiveEventTranslator {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(AcpSessionUpdateCapabilities {
            notices,
            ..Default::default()
        });
        translator
    }

    #[test]
    fn client_without_notice_support_receives_no_skill_notice() {
        let mut translator = notice_translator(false);
        assert!(skill_notice_json(&mut translator, skill_problem_infos(2)).is_none());
        assert!(skill_notice_json(&mut translator, Vec::new()).is_none());
    }

    #[test]
    fn skill_notice_carries_severity_and_the_complete_list() {
        let mut translator = notice_translator(true);

        let warning = skill_notice_json(&mut translator, skill_problem_infos(1)).unwrap();
        assert_eq!(warning["sessionUpdate"], "notice");
        assert_eq!(warning["severity"], "warning");
        let items = warning["_meta"]["querymt"]["skillProblems"]
            .as_array()
            .unwrap();
        assert_eq!(items.len(), 1);
        for field in ["path", "source", "kind", "message"] {
            assert!(items[0][field].is_string(), "{field}: {warning}");
        }

        let cleared = skill_notice_json(&mut translator, Vec::new()).unwrap();
        assert_eq!(cleared["severity"], "info");
        assert_eq!(
            cleared["_meta"]["querymt"]["skillProblems"],
            serde_json::json!([])
        );
    }

    #[test]
    fn notice_text_names_each_problem_path() {
        let mut translator = notice_translator(true);
        let notice = skill_notice_json(&mut translator, skill_problem_infos(2)).unwrap();

        assert!(notice["title"].as_str().unwrap().contains('2'), "{notice}");
        let description = notice["description"].as_str().unwrap();
        assert!(description.contains("/ws/.agents/skills/skill-00/SKILL.md: problem 0"));
        assert!(description.contains("/ws/.agents/skills/skill-01/SKILL.md: problem 1"));
        assert!(!description.contains("more"), "{description}");
    }

    #[test]
    fn long_problem_list_is_shortened_in_the_description_only() {
        let mut translator = notice_translator(true);
        let notice = skill_notice_json(&mut translator, skill_problem_infos(12)).unwrap();

        let description = notice["description"].as_str().unwrap();
        let lines: Vec<&str> = description.lines().collect();
        assert_eq!(lines.len(), 11, "{description}");
        assert!(lines[..10].iter().all(|line| line.contains("SKILL.md")));
        assert_eq!(lines[10], "and 2 more");
        assert_eq!(
            notice["_meta"]["querymt"]["skillProblems"]
                .as_array()
                .unwrap()
                .len(),
            12
        );
    }

    fn cursor_json(entity: &querymt_agent_core::replay::CursorEntity) -> serde_json::Value {
        let update = querymt_agent_core::replay::cursor_update(entity);
        serde_json::to_value(update).expect("cursor update serializes")
    }

    #[test]
    fn message_cursors_are_forkable() {
        use querymt_agent_core::replay::CursorEntity;
        for (entity, kind) in [
            (CursorEntity::UserMessage("u1".into()), "user_message"),
            (CursorEntity::AgentMessage("a1".into()), "agent_message"),
        ] {
            let json = cursor_json(&entity);
            assert_eq!(json["sessionUpdate"], "cursor_update");
            assert_eq!(json["cursorId"], entity.cursor_id());
            assert_eq!(json["anchor"]["type"], kind);
            assert_eq!(json["anchor"]["position"], "after");
            assert!(
                json["capabilities"]["fork"].is_object(),
                "message cursor must advertise fork: {json}"
            );
        }
    }

    #[test]
    fn tool_call_cursors_are_not_forkable() {
        use querymt_agent_core::replay::CursorEntity;
        for (entity, kind) in [
            (CursorEntity::ToolCall("call-1".into()), "tool_call"),
            (CursorEntity::AgentThought("m1".into()), "agent_thought"),
            (CursorEntity::Compaction("k1".into()), "compaction"),
        ] {
            let json = cursor_json(&entity);
            assert_eq!(json["anchor"]["type"], kind);
            assert!(
                json.get("capabilities").is_none(),
                "{kind} cursor must carry no fork capability: {json}"
            );
        }
    }

    #[test]
    fn capability_is_omitted_or_null() {
        let omitted = capabilities_from_json(serde_json::json!({}));
        assert!(!omitted.cursors && !omitted.subagents);

        let null = capabilities_from_json(serde_json::json!({
            "subagents": null,
            "session": {"cursors": null}
        }));
        assert!(!null.cursors && !null.subagents);

        let null_session = capabilities_from_json(serde_json::json!({"session": null}));
        assert!(!null_session.cursors && !null_session.subagents);

        // An empty object advertises support.
        let supplied = capabilities_from_json(serde_json::json!({
            "subagents": {},
            "session": {"cursors": {}}
        }));
        assert!(supplied.cursors && supplied.subagents);
    }

    #[test]
    fn capability_snapshot_matches_documented_client_capabilities_json() {
        // Mirrors the JSON advertised in the ACP documentation.
        let capabilities: querymt_agent_kernel::acp::protocol::ClientCapabilities =
            serde_json::from_value(serde_json::json!({
                "plan": {},
                "session": {"notices": {}, "compaction": {}}
            }))
            .expect("documented capabilities deserialize");

        let snapshot = AcpSessionUpdateCapabilities::from_client_capabilities(&capabilities);
        assert_eq!(snapshot, plan_ops());
    }

    #[test]
    fn capability_snapshot_is_isolated_between_connections() {
        let mut capable = AcpLiveEventTranslator::new();
        capable.set_capabilities(plan_ops());
        let mut legacy = AcpLiveEventTranslator::new();
        legacy.set_capabilities(AcpSessionUpdateCapabilities::default());

        let args = todo_args(&[("a", "pending")]);
        assert!(matches!(
            plans_patch_removed(capable.translate_updates(&todo_start(&args))).as_slice(),
            [SessionUpdate::PlanUpdate(_)]
        ));
        assert!(matches!(
            plans_patch_removed(legacy.translate_updates(&todo_start(&args))).as_slice(),
            [SessionUpdate::Plan(_)]
        ));
    }

    #[test]
    fn mixed_capability_clients_receive_only_supported_preview_variants() {
        let mut full = AcpLiveEventTranslator::new();
        full.set_capabilities(plan_ops());
        let mut compaction_only = AcpLiveEventTranslator::new();
        compaction_only.set_capabilities(AcpSessionUpdateCapabilities {
            plan_operations: false,
            notices: false,
            compaction: true,
            ..Default::default()
        });
        let mut legacy = AcpLiveEventTranslator::new();

        let notice = envelope(
            1,
            AgentEventKind::HookNotice {
                event_name: "hook".to_string(),
                message: "m".to_string(),
                is_error: false,
            },
        );
        assert!(matches!(
            full.translate_updates(&notice).as_slice(),
            [SessionUpdate::Notice(_)]
        ));
        assert!(compaction_only.translate_updates(&notice).is_empty());
        assert!(legacy.translate_updates(&notice).is_empty());

        let plan = todo_start(&todo_args(&[("a", "pending")]));
        assert!(matches!(
            plans_patch_removed(full.translate_updates(&plan)).as_slice(),
            [SessionUpdate::PlanUpdate(_)]
        ));
        // Compaction-only clients fall back to the legacy plan replacement.
        assert!(matches!(
            plans_patch_removed(compaction_only.translate_updates(&plan)).as_slice(),
            [SessionUpdate::Plan(_)]
        ));

        let compaction = envelope(
            3,
            AgentEventKind::CompactionStart {
                slash_command: None,
                token_estimate: 1,
                compaction_id: Some("c".to_string()),
            },
        );
        assert!(matches!(
            full.translate_updates(&compaction).as_slice(),
            [SessionUpdate::CompactionUpdate(_)]
        ));
        assert!(matches!(
            compaction_only.translate_updates(&compaction).as_slice(),
            [SessionUpdate::CompactionUpdate(_)]
        ));
        assert!(legacy.translate_updates(&compaction).is_empty());

        // Stable configuration updates reach every client regardless of
        // Preview support.
        let config = envelope(
            4,
            AgentEventKind::SessionConfigChanged {
                mode: AgentMode::Build,
                reasoning_effort: None,
            },
        );
        for translator in [&mut full, &mut compaction_only, &mut legacy] {
            translator.translate_updates(&provider_changed(0, None));
            assert!(matches!(
                translator.translate_updates(&config).as_slice(),
                [SessionUpdate::ConfigOptionUpdate(_)]
            ));
        }
    }

    #[test]
    fn model_change_after_a_request() {
        // Every client, with or without notice support.
        for capabilities in [plan_ops(), AcpSessionUpdateCapabilities::default()] {
            let mut translator = AcpLiveEventTranslator::new();
            translator.set_capabilities(capabilities);
            translator.translate_updates(&provider_changed(1, Some(200_000)));
            translator.translate_updates(&accounted_end(2, 12_000));
            let updates = translator.translate_updates(&provider_changed(3, Some(100_000)));
            let Some(SessionUpdate::SessionInfoUpdate(info)) = updates.first() else {
                panic!("expected a session_info_update first: {updates:?}");
            };
            assert!(matches!(info.title, MaybeUndefined::Undefined));
            assert!(matches!(info.updated_at, MaybeUndefined::Undefined));
            let meta = info.meta.as_ref().expect("meta");
            assert_eq!(
                meta[QUERYMT_META_NAMESPACE][QUERYMT_CONTEXT_INVALIDATED_META_KEY],
                true
            );
            assert_eq!(meta.len(), 1);
            // The signal and the model the session switched to, nothing else.
            assert_eq!(meta[QUERYMT_META_NAMESPACE].as_object().unwrap().len(), 2);
            let model = &meta[QUERYMT_META_NAMESPACE][QUERYMT_MODEL_META_KEY];
            assert_eq!(model["provider"], "local");
            assert_eq!(model["model"], "m");
            assert_eq!(model["contextLimit"], 100_000);
        }
    }

    #[test]
    fn selecting_the_same_model_again_keeps_the_measurement() {
        // Another configuration of the model the session already uses: the
        // last measurement still describes it, so no signal is sent.
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        translator.translate_updates(&provider_changed(1, Some(200_000)));
        translator.translate_updates(&accounted_end(2, 12_000));
        let updates = translator.translate_updates(&provider_changed(3, Some(200_000)));
        assert!(
            !updates
                .iter()
                .any(|update| matches!(update, SessionUpdate::SessionInfoUpdate(_))),
            "no signal for the same model: {updates:?}"
        );
        assert_eq!(translator.usage["s-1"].reliable_used(), Some(12_000));

        // Another model, or the same one with another limit, is a switch.
        let other = translator.translate_updates(&provider_changed(5, Some(100_000)));
        assert!(matches!(
            other.first(),
            Some(SessionUpdate::SessionInfoUpdate(_))
        ));
        assert_eq!(translator.usage["s-1"].reliable_used(), None);
    }

    #[test]
    fn replay_keeps_the_measurement_across_the_same_model() {
        let events = vec![
            agent_event(1, provider_changed(1, Some(200_000)).kind().clone()),
            agent_event(2, accounted_end(2, 12_000).kind().clone()),
            agent_event(3, provider_changed(3, Some(200_000)).kind().clone()),
        ];
        let updates = replay_updates(events, plan_ops());
        let used: Vec<u64> = updates
            .iter()
            .filter_map(|update| match update {
                SessionUpdate::UsageUpdate(usage) => Some(usage.used),
                _ => None,
            })
            .collect();
        assert_eq!(used, [12_000]);
    }

    /// Scenario "Repeated announcement keeps the measurement": the journal
    /// holds the window its provider reported, and the same window again (an
    /// older journal, or an older peer; a current run stores no repeat). The
    /// session's last measurement survives it on every path.
    #[test]
    fn repeated_window_announcement_keeps_the_measurement() {
        // Session start announces no limit (a local model has no catalog
        // entry); the first run announces the reported window.
        let history = vec![
            agent_event(1, provider_changed(1, None).kind().clone()),
            agent_event(2, provider_changed(2, Some(24_576)).kind().clone()),
            agent_event(3, accounted_end(3, 12_000).kind().clone()),
            agent_event(4, provider_changed(4, Some(24_576)).kind().clone()),
        ];

        // Live projection.
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        translator.translate_updates(&provider_changed(1, None));
        translator.translate_updates(&provider_changed(2, Some(24_576)));
        translator.translate_updates(&accounted_end(3, 12_000));
        let updates = translator.translate_updates(&provider_changed(4, Some(24_576)));
        assert!(
            !updates
                .iter()
                .any(|update| matches!(update, SessionUpdate::SessionInfoUpdate(_))),
            "no invalidation for the same window: {updates:?}"
        );
        assert_eq!(translator.usage["s-1"].reliable_used(), Some(12_000));

        // History replay.
        let used: Vec<(u64, u64)> = replay_updates(history.clone(), plan_ops())
            .iter()
            .filter_map(|update| match update {
                SessionUpdate::UsageUpdate(usage) => Some((usage.used, usage.size)),
                _ => None,
            })
            .collect();
        assert_eq!(used, [(12_000, 24_576)]);

        // History-window summary: the repeat keeps the position of the
        // selection, so the measurement after it still counts.
        let pass = querymt_agent_kernel::session::history_window::summarize_events(
            "s-1",
            history.iter().map(|event| (event.seq, event)),
        );
        let provider = pass.summary.provider.expect("a model");
        assert_eq!(provider.context_limit, Some(24_576));
        assert_eq!(provider.position, 2, "the repeat keeps the position");
        assert_eq!(pass.summary.usage.context_tokens, Some(12_000));
        assert!(pass.summary.usage.context_position > Some(provider.position));
    }

    fn compaction_end(seq: i64, context_tokens: Option<u64>) -> AgentEvent {
        agent_event(
            seq,
            AgentEventKind::CompactionEnd {
                summary: "summary".to_string(),
                summary_len: 7,
                compaction_id: Some("c-1".to_string()),
                context_tokens,
            },
        )
    }

    #[test]
    fn seeded_history_keeps_the_context_a_compaction_reported() {
        let history = [
            agent_event(1, provider_changed(1, Some(200_000)).kind().clone()),
            agent_event(2, accounted_end(2, 150_000).kind().clone()),
            compaction_end(3, Some(20_000)),
        ];
        // The events of a whole-history load or an attach.
        let mut translator = AcpLiveEventTranslator::new();
        translator.seed_history("s-1", &history);
        assert_eq!(translator.usage["s-1"].reliable_used(), Some(20_000));

        // The same events inside a load snapshot's audit, windowed or not.
        let meta = serde_json::json!({
            "querymt/sessionLoadSnapshot.v1": {
                "audit": { "events": history },
            }
        });
        let meta = meta.as_object().cloned().unwrap();
        let mut from_load = AcpLiveEventTranslator::new();
        from_load.seed_history_from_meta("s-1", Some(&meta));
        assert_eq!(from_load.usage["s-1"].reliable_used(), Some(20_000));

        // A later accounting change reports the post-compaction context, not
        // the measurement from before it.
        let carrier = from_load.usage["s-1"]
            .accounting_update()
            .expect("a usage carrier");
        let SessionUpdate::UsageUpdate(update) = carrier else {
            panic!("expected a usage_update: {carrier:?}");
        };
        assert_eq!(update.used, 20_000);
    }

    #[test]
    fn live_compaction_end_is_a_measurement_without_a_prior_usage_entry() {
        let mut translator = AcpLiveEventTranslator::new();
        assert!(!translator.usage.contains_key("s-1"));
        translator.translate_updates(&envelope(
            2,
            AgentEventKind::CompactionEnd {
                summary: "s".to_string(),
                summary_len: 1,
                compaction_id: Some("c-1".to_string()),
                context_tokens: Some(20_000),
            },
        ));
        assert_eq!(translator.usage["s-1"].reliable_used(), Some(20_000));
    }

    #[test]
    fn replay_does_not_repeat_the_signal() {
        let events = vec![
            agent_event(1, provider_changed(1, Some(200_000)).kind().clone()),
            agent_event(2, accounted_end(2, 12_000).kind().clone()),
            agent_event(3, provider_changed(3, Some(100_000)).kind().clone()),
        ];
        let updates = replay_updates(events, plan_ops());
        assert!(updates.iter().all(|update| match update {
            SessionUpdate::SessionInfoUpdate(info) => info.meta.as_ref().is_none_or(|meta| {
                meta.get(QUERYMT_META_NAMESPACE)
                    .and_then(|q| q.get(QUERYMT_CONTEXT_INVALIDATED_META_KEY))
                    .is_none()
            }),
            _ => true,
        }));
        // No context measurement taken before the change is reported.
        assert!(
            !updates
                .iter()
                .any(|update| matches!(update, SessionUpdate::UsageUpdate(_)))
        );
    }

    #[test]
    fn provider_change_projects_model_identity_to_all_clients() {
        let event = envelope(
            1,
            AgentEventKind::ProviderChanged {
                provider: "codex".into(),
                model: "test-model".into(),
                config_id: 1,
                context_limit: None,
                provider_node_id: Some("provider-node".into()),
                model_id: None,
                compact_at: None,
            },
        );
        let mut translator = AcpLiveEventTranslator::new();
        let config = envelope(
            0,
            AgentEventKind::SessionConfigChanged {
                mode: AgentMode::Plan,
                reasoning_effort: Some("high".into()),
            },
        );
        translator.translate_updates(&config);
        let updates = translator.translate_updates(&event);
        // The model change first invalidates the last context measurement.
        assert!(matches!(updates[0], SessionUpdate::SessionInfoUpdate(_)));
        let SessionUpdate::ConfigOptionUpdate(update) = &updates[1] else {
            panic!("model update");
        };
        let json = serde_json::to_value(update).unwrap();
        let options = json["configOptions"].as_array().unwrap();
        assert_eq!(options.len(), 3);
        let model = options
            .iter()
            .find(|option| option["id"] == "model")
            .unwrap();
        assert_eq!(model["currentValue"], "codex/test-model");
        assert_eq!(
            model["_meta"]["querymt"]["modelEntry"]["node_id"],
            "provider-node"
        );
        assert!(
            options
                .iter()
                .any(|option| option["id"] == "mode" && option["currentValue"] == "plan")
        );
        let changed = envelope(
            2,
            AgentEventKind::SessionConfigChanged {
                mode: AgentMode::Review,
                reasoning_effort: None,
            },
        );
        let updates = translator.translate_updates(&changed);
        let SessionUpdate::ConfigOptionUpdate(update) = &updates[0] else {
            panic!("config snapshot");
        };
        assert_eq!(
            update.config_options.len(),
            3,
            "mode/reasoning changes keep the model selector"
        );
        let replay = replay_agent_events_materialized(
            "s-1",
            vec![
                agent_event(0, config.kind().clone()),
                agent_event(1, event.kind().clone()),
                agent_event(2, changed.kind().clone()),
            ],
            &HashMap::new(),
            &Default::default(),
        );
        let replay_config = replay
            .iter()
            .find_map(|notification| match &notification.update {
                SessionUpdate::ConfigOptionUpdate(update) => Some(update),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            serde_json::to_value(replay_config).unwrap(),
            serde_json::to_value(update).unwrap()
        );
        let mut seeded = AcpLiveEventTranslator::new();
        let mut options = update.config_options.clone();
        options.push(
            querymt_agent_kernel::acp::protocol::SessionConfigOption::select(
                "profile",
                "Profile",
                "alpha",
                vec![
                    querymt_agent_kernel::acp::protocol::SessionConfigSelectOption::new(
                        "alpha", "Alpha",
                    ),
                ],
            ),
        );
        seeded.seed_config_options("s-1", &options);
        let updates = seeded.translate_updates(&event);
        let SessionUpdate::ConfigOptionUpdate(update) = &updates[1] else {
            panic!("seeded snapshot");
        };
        assert_eq!(
            update.config_options.len(),
            4,
            "live snapshots retain the profile selector too"
        );
    }

    // ── 1.3 Zero-to-many ordering ──────────────────────────────────────────

    #[test]
    fn multiple_updates_retain_order() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        translator.translate_updates(&provider_changed(1, Some(200_000)));

        // Terminal compaction plus a reduced usage snapshot in one event.
        let updates = translator.translate_updates(&envelope(
            2,
            AgentEventKind::CompactionEnd {
                summary: "short".to_string(),
                summary_len: 5,
                compaction_id: Some("c-1".to_string()),
                context_tokens: Some(1_000),
            },
        ));
        assert!(matches!(updates[0], SessionUpdate::CompactionUpdate(_)));
        assert!(matches!(updates[1], SessionUpdate::UsageUpdate(_)));
    }

    #[test]
    fn live_terminal_compaction_carries_its_summary() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        translator.translate_updates(&envelope(
            1,
            AgentEventKind::CompactionStart {
                slash_command: None,
                token_estimate: 10,
                compaction_id: Some("c-1".to_string()),
            },
        ));
        let chunk = translator.translate_updates(&envelope(
            2,
            AgentEventKind::CompactionSummaryChunk {
                compaction_id: "c-1".to_string(),
                content: "part".to_string(),
            },
        ));
        assert!(matches!(
            chunk.as_slice(),
            [SessionUpdate::CompactionSummaryChunk(_)]
        ));
        let end = translator.translate_updates(&envelope(
            3,
            AgentEventKind::CompactionEnd {
                summary: "the whole final summary".to_string(),
                summary_len: 23,
                compaction_id: Some("c-1".to_string()),
                context_tokens: None,
            },
        ));
        let [SessionUpdate::CompactionUpdate(update)] = end.as_slice() else {
            panic!("expected one terminal compaction update: {end:?}");
        };
        assert_eq!(update.status, CompactionStatus::Completed);
        let MaybeUndefined::Value(blocks) = &update.summary else {
            panic!("terminal update carries no summary: {update:?}");
        };
        assert_eq!(blocks.len(), 1, "the summary is one block");
        let ContentBlock::Text(text) = &blocks[0] else {
            panic!("expected a text block");
        };
        assert_eq!(text.text, "the whole final summary");

        // An empty summary sends none (omitted leaves the stored value).
        let empty = translator.translate_updates(&envelope(
            4,
            AgentEventKind::CompactionEnd {
                summary: "  ".to_string(),
                summary_len: 2,
                compaction_id: Some("c-2".to_string()),
                context_tokens: None,
            },
        ));
        let [SessionUpdate::CompactionUpdate(update)] = empty.as_slice() else {
            panic!("expected one terminal compaction update");
        };
        assert!(matches!(update.summary, MaybeUndefined::Undefined));
    }

    #[test]
    fn mode_change_orders_current_mode_before_config_replacements() {
        let mut translator = AcpLiveEventTranslator::new();
        let updates = translator.translate_updates(&envelope(
            1,
            AgentEventKind::SessionModeChanged {
                mode: AgentMode::Plan,
            },
        ));
        assert!(matches!(
            updates.as_slice(),
            [SessionUpdate::CurrentModeUpdate(_)]
        ));

        translator.translate_updates(&provider_changed(1, None));
        let updates = translator.translate_updates(&envelope(
            2,
            AgentEventKind::SessionConfigChanged {
                mode: AgentMode::Plan,
                reasoning_effort: Some("high".to_string()),
            },
        ));
        let [SessionUpdate::ConfigOptionUpdate(config)] = updates.as_slice() else {
            panic!("expected config option update");
        };
        let mode = config
            .config_options
            .iter()
            .find(|option| option.id.0.as_ref() == "mode")
            .expect("mode option");
        assert_eq!(
            serde_json::to_value(mode).unwrap()["currentValue"],
            serde_json::json!("plan")
        );
    }

    // ── 1.4 Serialization discriminators ───────────────────────────────────

    #[test]
    fn session_update_discriminators_match_acp_v1_wire_shape() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());

        let mode_json = serde_json::to_value(
            translator
                .translate_updates(&envelope(
                    1,
                    AgentEventKind::SessionModeChanged {
                        mode: AgentMode::Build,
                    },
                ))
                .remove(0),
        )
        .unwrap();
        assert_eq!(mode_json["sessionUpdate"], "current_mode_update");
        assert_eq!(mode_json["currentModeId"], "build");
        translator.translate_updates(&provider_changed(1, None));

        let config_json = serde_json::to_value(
            translator
                .translate_updates(&envelope(
                    2,
                    AgentEventKind::SessionConfigChanged {
                        mode: AgentMode::Build,
                        reasoning_effort: None,
                    },
                ))
                .remove(0),
        )
        .unwrap();
        assert_eq!(config_json["sessionUpdate"], "config_option_update");
        assert!(config_json["configOptions"].is_array());

        let info_json = serde_json::to_value(
            translator
                .translate_updates(&envelope(
                    3,
                    AgentEventKind::SessionMetadataUpdated {
                        title: Some(Some("Renamed".to_string())),
                        updated_at: Some("2026-01-01T00:00:00Z".to_string()),
                    },
                ))
                .remove(0),
        )
        .unwrap();
        assert_eq!(info_json["sessionUpdate"], "session_info_update");
        assert_eq!(info_json["title"], "Renamed");
        assert_eq!(info_json["updatedAt"], "2026-01-01T00:00:00Z");

        translator.translate_updates(&provider_changed(4, Some(100)));
        let usage_json = serde_json::to_value(
            translator
                .translate_updates(&usage_end(5, 42, Some(0.5)))
                .remove(0),
        )
        .unwrap();
        assert_eq!(usage_json["sessionUpdate"], "usage_update");
        assert_eq!(usage_json["used"], 42);
        assert_eq!(usage_json["size"], 100);
        // A legacy request-end cumulative cost is never trusted.
        assert!(usage_json.get("cost").is_none_or(|cost| cost.is_null()));

        let plan_json = serde_json::to_value(
            translator
                .translate_updates(&todo_start(&todo_args(&[("a", "pending")])))
                .remove(0),
        )
        .unwrap();
        assert_eq!(plan_json["sessionUpdate"], "plan_update");
        assert_eq!(plan_json["plan"]["type"], "items");
        assert_eq!(plan_json["plan"]["planId"], QUERYMT_TODO_PLAN_ID);

        // Remove the announced plan so a removal variant is produced.
        let removed_json = serde_json::to_value(
            translator
                .translate_updates(&envelope(
                    7,
                    AgentEventKind::ToolCallStart {
                        tool_call_id: "tc-2".to_string(),
                        tool_name: "todowrite".to_string(),
                        arguments: todo_args(&[]),
                    },
                ))
                .remove(0),
        )
        .unwrap();
        assert_eq!(removed_json["sessionUpdate"], "plan_removed");
        assert_eq!(removed_json["planId"], QUERYMT_TODO_PLAN_ID);

        let notice_json = serde_json::to_value(
            translator
                .translate_updates(&envelope(
                    8,
                    AgentEventKind::HookNotice {
                        event_name: "pre_compaction".to_string(),
                        message: "careful".to_string(),
                        is_error: false,
                    },
                ))
                .remove(0),
        )
        .unwrap();
        assert_eq!(notice_json["sessionUpdate"], "notice");
        assert_eq!(notice_json["severity"], "info");
        assert_eq!(notice_json["title"], "pre_compaction");
        assert_eq!(notice_json["description"], "careful");

        let compaction_json = serde_json::to_value(
            translator
                .translate_updates(&envelope(
                    9,
                    AgentEventKind::CompactionStart {
                        slash_command: None,
                        token_estimate: 10,
                        compaction_id: Some("c-1".to_string()),
                    },
                ))
                .remove(0),
        )
        .unwrap();
        assert_eq!(compaction_json["sessionUpdate"], "compaction_update");
        assert_eq!(compaction_json["compactionId"], "c-1");
        assert_eq!(compaction_json["status"], "in_progress");

        let chunk_json = serde_json::to_value(
            translator
                .translate_updates(&envelope(
                    10,
                    AgentEventKind::CompactionSummaryChunk {
                        compaction_id: "c-1".to_string(),
                        content: "summary text".to_string(),
                    },
                ))
                .remove(0),
        )
        .unwrap();
        assert_eq!(chunk_json["sessionUpdate"], "compaction_summary_chunk");
        assert_eq!(chunk_json["compactionId"], "c-1");
        assert_eq!(chunk_json["content"]["type"], "text");
    }

    // ── 2.4 Metadata patch semantics ───────────────────────────────────────

    #[test]
    fn metadata_patches_cover_title_timestamp_omission_and_clear() {
        let mut translator = AcpLiveEventTranslator::new();

        let title_only = translator.translate_updates(&envelope(
            1,
            AgentEventKind::SessionMetadataUpdated {
                title: Some(Some("T".to_string())),
                updated_at: None,
            },
        ));
        let json = serde_json::to_value(&title_only[0]).unwrap();
        assert_eq!(json["title"], "T");
        assert!(json.get("updatedAt").is_none());

        let timestamp_only = translator.translate_updates(&envelope(
            2,
            AgentEventKind::SessionMetadataUpdated {
                title: None,
                updated_at: Some("2026-02-03T04:05:06Z".to_string()),
            },
        ));
        let json = serde_json::to_value(&timestamp_only[0]).unwrap();
        assert!(json.get("title").is_none());
        assert_eq!(json["updatedAt"], "2026-02-03T04:05:06Z");

        let cleared = translator.translate_updates(&envelope(
            3,
            AgentEventKind::SessionMetadataUpdated {
                title: Some(None),
                updated_at: None,
            },
        ));
        let json = serde_json::to_value(&cleared[0]).unwrap();
        assert!(json["title"].is_null());
    }

    // ── 3.1/3.2 Usage meter ────────────────────────────────────────────────

    fn request_with_tokens(seq: i64) -> EventEnvelope {
        envelope(
            seq,
            AgentEventKind::LlmRequestEnd {
                usage: Some(querymt::Usage {
                    input_tokens: 75,
                    output_tokens: 162,
                    reasoning_tokens: 1024,
                    cache_read: 500,
                    cache_write: 20,
                    cache_write_tiers: None,
                }),
                context_tokens: 1781,
                cumulative_cost_usd: Some(0.5),
                cost_usd: None,
                tool_calls: 0,
                finish_reason: None,
                metrics: Default::default(),
                accounting: None,
                prefix_change: None,
                idle_secs: None,
            },
        )
    }

    #[test]
    fn usage_metadata_separates_normalized_categories_and_replaces_totals() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_updates(&provider_changed(1, Some(100_000)));
        translator.translate_updates(&request_with_tokens(2));
        let updates = translator.translate_updates(&request_with_tokens(3));
        let value = serde_json::to_value(&updates[0]).unwrap();
        let usage = &value["_meta"]["querymt"]["usage"];
        assert_eq!(usage["version"], 1);
        assert_eq!(usage["latestRequest"]["outputTokens"], 162);
        assert_eq!(usage["latestRequest"]["reasoningTokens"], 1024);
        assert_eq!(usage["latestRequest"]["cacheReadTokens"], 500);
        assert_eq!(usage["latestRequest"]["cacheWriteTokens"], 20);
        assert_eq!(usage["sessionTotals"]["outputTokens"], 324);
        assert_eq!(usage["sessionTotals"]["reasoningTokens"], 2048);
        assert_eq!(usage["partial"], false);
        assert_eq!(value["used"], 1781);
        // A repeated event must not increment cumulative counters.
        let duplicate = translator.translate_updates(&request_with_tokens(3));
        assert_eq!(serde_json::to_value(&duplicate[0]).unwrap(), value);
        // Compaction changes occupancy, not the last request or cumulative usage.
        let projection = translator.usage.get("s-1").unwrap();
        let compacted = serde_json::to_value(projection.usage_update(100).unwrap()).unwrap();
        assert_eq!(compacted["used"], 100);
        assert_eq!(compacted["_meta"]["querymt"]["usage"], *usage);
    }

    fn provider_changed_at(
        seq: i64,
        limit: Option<u64>,
        compact_at: Option<querymt_agent_core::events::CompactAtRecord>,
    ) -> EventEnvelope {
        envelope(
            seq,
            AgentEventKind::ProviderChanged {
                provider: "local".to_string(),
                model: "m".to_string(),
                config_id: 1,
                context_limit: limit,
                provider_node_id: None,
                model_id: None,
                compact_at,
            },
        )
    }

    #[test]
    fn usage_update_carries_compact_at_tokens_from_the_selection() {
        use querymt_agent_core::events::CompactAtRecord;
        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_updates(&provider_changed_at(
            1,
            Some(200_000),
            Some(CompactAtRecord::At { tokens: 150_000 }),
        ));
        translator.translate_updates(&request_with_tokens(2));
        let value = serde_json::to_value(&translator.translate_updates(&request_with_tokens(3))[0])
            .unwrap();
        assert_eq!(value["size"], 200_000);
        assert_eq!(value["_meta"]["querymt"]["compactAtTokens"], 150_000);

        let mut translator = AcpLiveEventTranslator::new();
        let model_change = translator.translate_updates(&provider_changed_at(
            1,
            Some(200_000),
            Some(CompactAtRecord::Disabled),
        ));
        let model_change = serde_json::to_value(&model_change[0]).unwrap();
        assert_eq!(model_change["sessionUpdate"], "session_info_update");
        assert_eq!(model_change["_meta"]["querymt"]["contextInvalidated"], true);
        assert_eq!(
            model_change["_meta"]["querymt"].get("compactAtTokens"),
            Some(&serde_json::Value::Null)
        );
        translator.translate_updates(&request_with_tokens(2));
        let value = serde_json::to_value(&translator.translate_updates(&request_with_tokens(3))[0])
            .unwrap();
        assert_eq!(
            value["_meta"]["querymt"].get("compactAtTokens"),
            Some(&serde_json::Value::Null)
        );

        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_updates(&provider_changed(1, Some(200_000)));
        translator.translate_updates(&request_with_tokens(2));
        let value = serde_json::to_value(&translator.translate_updates(&request_with_tokens(3))[0])
            .unwrap();
        assert!(value["_meta"]["querymt"].get("compactAtTokens").is_none());
    }

    #[test]
    fn a_new_window_without_compact_at_does_not_keep_a_stale_mark() {
        use querymt_agent_core::events::CompactAtRecord;
        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_updates(&provider_changed_at(
            1,
            Some(200_000),
            Some(CompactAtRecord::At { tokens: 150_000 }),
        ));
        translator.translate_updates(&request_with_tokens(2));
        let value = serde_json::to_value(&translator.translate_updates(&request_with_tokens(3))[0])
            .unwrap();
        assert_eq!(value["_meta"]["querymt"]["compactAtTokens"], 150_000);

        let model_change = translator.translate_updates(&provider_changed(4, Some(100_000)));
        let model_change = serde_json::to_value(&model_change[0]).unwrap();
        assert_eq!(model_change["_meta"]["querymt"]["contextInvalidated"], true);
        assert!(
            model_change["_meta"]["querymt"]
                .get("compactAtTokens")
                .is_none()
        );
        translator.translate_updates(&request_with_tokens(5));
        let value = serde_json::to_value(&translator.translate_updates(&request_with_tokens(6))[0])
            .unwrap();
        assert!(
            value["_meta"]["querymt"].get("compactAtTokens").is_none(),
            "missing compact_at on a new window is unknown, not the old point: {value}"
        );
        assert_eq!(value["size"], 100_000);
    }

    #[test]
    fn same_model_same_window_without_compact_at_keeps_the_known_point() {
        use querymt_agent_core::events::CompactAtRecord;
        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_updates(&provider_changed_at(
            1,
            Some(200_000),
            Some(CompactAtRecord::At { tokens: 150_000 }),
        ));
        translator.translate_updates(&provider_changed(2, Some(200_000)));
        translator.translate_updates(&request_with_tokens(3));
        let value = serde_json::to_value(&translator.translate_updates(&request_with_tokens(4))[0])
            .unwrap();
        assert_eq!(value["_meta"]["querymt"]["compactAtTokens"], 150_000);
    }

    #[test]
    fn usage_seed_merges_history_and_live_events_without_double_counting() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_updates(&provider_changed(4, Some(200_000)));
        translator.translate_updates(&request_with_tokens(5));
        let history = vec![
            agent_event(1, provider_changed(1, Some(100_000)).kind().clone()),
            agent_event(2, request_with_tokens(2).kind().clone()),
            agent_event(5, request_with_tokens(5).kind().clone()),
        ];
        translator.seed_history("s-1", &history);
        translator.seed_history("s-1", &history);
        let value =
            serde_json::to_value(translator.usage["s-1"].usage_update(100).unwrap()).unwrap();
        assert_eq!(value["size"], 200_000);
        assert_eq!(
            value["_meta"]["querymt"]["usage"]["sessionTotals"]["inputTokens"],
            150
        );
        assert_eq!(value["_meta"]["querymt"]["usage"]["partial"], false);
    }

    #[tokio::test]
    async fn usage_snapshot_includes_requests_beyond_old_journal_cap() {
        use querymt_agent_kernel::session::backend::StorageBackend;
        use querymt_agent_kernel::session::projection::NewDurableEvent;
        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let session_id = fixture.create_session().await;
        let journal = fixture.storage.event_journal();
        let mut kinds = vec![AgentEventKind::SessionCreated; 10_001];
        kinds.push(provider_changed(1, Some(100_000)).kind().clone());
        kinds.push(request_with_tokens(2).kind().clone());
        for kind in kinds {
            journal
                .append_durable(&NewDurableEvent {
                    session_seq: None,
                    session_id: session_id.clone(),
                    origin: EventOrigin::Local,
                    source_node: None,
                    source_node_id: None,
                    source_seq: None,
                    kind,
                })
                .await
                .unwrap();
        }
        let snapshot = querymt_agent_kernel::session::load_session_snapshot(
            fixture.handle.as_ref(),
            fixture.storage.view_store().unwrap(),
            &session_id,
        )
        .await
        .unwrap();
        let meta = serde_json::Map::from_iter([(
            "querymt/sessionLoadSnapshot.v1".into(),
            serde_json::to_value(snapshot).unwrap(),
        )]);
        let mut translator = AcpLiveEventTranslator::new();
        assert!(
            translator
                .seed_history_from_meta(&session_id, Some(&meta))
                .is_some()
        );
        assert!(
            translator
                .seed_history_from_meta(&session_id, Some(&meta))
                .is_some()
        );
        let usage = &translator.usage[&session_id];
        assert!(usage.history_loaded);
        assert!(!usage.partial);
        assert_eq!(usage.context_limit, Some(100_000));
        assert_eq!(usage.session_totals.as_ref().unwrap().output_tokens, 162);
    }

    #[test]
    fn prior_usage_adds_live_requests_inside_the_window_and_excludes_earlier_ones() {
        use querymt_agent_kernel::session::history_window::{
            PriorUsage, SessionHistorySummary, UsageBreakdown,
        };
        let session_id = "s";
        let mut translator = AcpLiveEventTranslator::new();
        {
            let usage = translator.usage.entry(session_id.to_owned()).or_default();
            // Seq 5 precedes the window (already inside the prior totals);
            // seq 12 is inside it and was observed live before seeding.
            usage.observe(session_id, 5, request_with_tokens(5).kind());
            usage.observe(session_id, 12, request_with_tokens(12).kind());
        }
        let mut summary = SessionHistorySummary::default();
        summary.usage.before_window = Some(PriorUsage {
            window_start: Some(10),
            session_totals: Some(UsageBreakdown {
                output_tokens: 1000,
                ..UsageBreakdown::default()
            }),
            partial: false,
            request_count: 4,
            accounting: Default::default(),
        });
        translator.seed_prior_usage(session_id, &summary);

        let usage = &translator.usage[session_id];
        assert_eq!(
            usage.session_totals.as_ref().unwrap().output_tokens,
            1000 + 162,
            "prior totals plus the live request inside the window only"
        );
        assert!(usage.request_seqs.contains_key(&12));
        assert!(
            usage.request_seqs.contains_key(&5),
            "pre-window requests stay known for deduplication"
        );
        // Replaying earlier or in-window events does not count them again.
        let usage = translator.usage.get_mut(session_id).unwrap();
        usage.observe(session_id, 12, request_with_tokens(12).kind());
        usage.observe(session_id, 5, request_with_tokens(5).kind());
        assert_eq!(
            usage.session_totals.as_ref().unwrap().output_tokens,
            1000 + 162
        );
    }

    #[tokio::test]
    async fn windowed_load_seeds_whole_session_usage_and_live_requests_add_to_it() {
        use querymt_agent_kernel::session::backend::StorageBackend;
        use querymt_agent_kernel::session::history_window::LoadWindow;
        use querymt_agent_kernel::session::projection::NewDurableEvent;
        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let session_id = fixture.create_session().await;
        let journal = fixture.storage.event_journal();
        let mut kinds = vec![provider_changed(1, Some(100_000)).kind().clone()];
        for n in 0..30 {
            kinds.push(AgentEventKind::RunStarted {
                run_id: format!("r{n}"),
                origin: "interactive".into(),
            });
            kinds.push(request_with_tokens(2).kind().clone());
        }
        for kind in kinds {
            journal
                .append_durable(&NewDurableEvent {
                    session_seq: None,
                    session_id: session_id.clone(),
                    origin: EventOrigin::Local,
                    source_node: None,
                    source_node_id: None,
                    source_seq: None,
                    kind,
                })
                .await
                .unwrap();
        }
        let load = |window: Option<LoadWindow>| {
            let fixture = &fixture;
            let session_id = session_id.clone();
            async move {
                let snapshot =
                    querymt_agent_kernel::session::load_snapshot::load_session_snapshot_windowed(
                        fixture.handle.as_ref(),
                        fixture.storage.view_store().unwrap(),
                        &session_id,
                        window,
                    )
                    .await
                    .unwrap();
                serde_json::Map::from_iter([(
                    "querymt/sessionLoadSnapshot.v1".to_string(),
                    serde_json::to_value(snapshot).unwrap(),
                )])
            }
        };
        let windowed_meta = load(Some(LoadWindow {
            max_turns: 5,
            ..LoadWindow::default()
        }))
        .await;
        assert_eq!(
            windowed_meta["querymt/sessionLoadSnapshot.v1"]["history"]["complete"],
            false
        );
        let full_meta = load(None).await;

        let mut windowed = AcpLiveEventTranslator::new();
        windowed
            .seed_history_from_meta(&session_id, Some(&windowed_meta))
            .unwrap();
        let mut full = AcpLiveEventTranslator::new();
        full.seed_history_from_meta(&session_id, Some(&full_meta))
            .unwrap();
        let w = &windowed.usage[&session_id];
        let f = &full.usage[&session_id];
        assert_eq!(w.session_totals, f.session_totals);
        assert_eq!(w.session_totals.as_ref().unwrap().output_tokens, 162 * 30);
        assert_eq!(w.context_limit, Some(100_000), "model chosen before window");
        assert_eq!(w.latest_request, f.latest_request);
        assert_eq!(w.reliable_used(), f.reliable_used());

        // A request after the windowed load reports whole-session totals.
        for translator in [&mut windowed, &mut full] {
            translator.usage.get_mut(&session_id).unwrap().observe(
                &session_id,
                10_000,
                request_with_tokens(10_000).kind(),
            );
        }
        let w = &windowed.usage[&session_id];
        let f = &full.usage[&session_id];
        assert_eq!(w.session_totals, f.session_totals);
        assert_eq!(w.session_totals.as_ref().unwrap().output_tokens, 162 * 31);
    }

    #[tokio::test]
    async fn load_snapshot_carries_authoritative_accounting_without_context_or_replay() {
        use querymt_agent_kernel::session::backend::StorageBackend;
        use querymt_agent_kernel::session::projection::NewDurableEvent;
        use querymt_agent_services::accounting::AttemptPurpose::{Compaction, MainResponse};
        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let session_id = fixture.create_session().await;
        let journal = fixture.storage.event_journal();
        // No provider_changed: the context limit is unknown. A complete main
        // attempt, then a compaction attempt with an unpriced category.
        let mut records = attempt_events(1, "a1", "c1", MainResponse, true);
        records.extend(attempt_events(3, "a2", "c1", Compaction, false));
        for record in records {
            let mut kind = record.kind().clone();
            match &mut kind {
                AgentEventKind::LlmAttemptStarted { start } => {
                    start.attempt.session_id = session_id.clone()
                }
                AgentEventKind::LlmAttemptSettled { settlement } => {
                    settlement.attempt.session_id = session_id.clone()
                }
                _ => {}
            }
            journal
                .append_durable(&NewDurableEvent {
                    session_seq: None,
                    session_id: session_id.clone(),
                    origin: EventOrigin::Local,
                    source_node: None,
                    source_node_id: None,
                    source_seq: None,
                    kind,
                })
                .await
                .unwrap();
        }
        let snapshot = querymt_agent_kernel::session::load_session_snapshot(
            fixture.handle.as_ref(),
            fixture.storage.view_store().unwrap(),
            &session_id,
        )
        .await
        .unwrap();
        let json = serde_json::to_value(&snapshot).unwrap();
        let accounting = &json["accounting"];
        assert_eq!(accounting["version"], 1);
        assert!(accounting["session"]["completeTotalUsd"].is_null());
        assert_eq!(accounting["session"]["pricedAttempts"], 2);
        assert_eq!(accounting["session"]["incompleteAttempts"], 1);
        assert_eq!(accounting["cycle"]["cycleId"], "c1");

        // Seeding a connection from that snapshot reproduces the same state
        // and, applied again together with captured-live duplicates, never
        // double counts.
        let meta = serde_json::Map::from_iter([(
            "querymt/sessionLoadSnapshot.v1".to_string(),
            json.clone(),
        )]);
        let mut translator = AcpLiveEventTranslator::new();
        assert!(
            translator
                .seed_history_from_meta(&session_id, Some(&meta))
                .is_some()
        );
        let seeded = translator.usage[&session_id].accounting_snapshot().unwrap();
        assert_eq!(serde_json::to_value(&seeded).unwrap(), *accounting);
        assert!(
            translator
                .seed_history_from_meta(&session_id, Some(&meta))
                .is_some()
        );
        let again = translator.usage[&session_id].accounting_snapshot().unwrap();
        assert_eq!(seeded, again);
    }

    #[test]
    fn older_snapshot_cannot_resurrect_a_cleared_complete_total() {
        use querymt_agent_services::accounting::AttemptPurpose::MainResponse;
        // Live delivery already cleared the total (partial attempt seq 3-4).
        let mut translator = AcpLiveEventTranslator::new();
        settle_all(
            &mut translator,
            attempt_events(1, "a1", "c1", MainResponse, true),
        );
        settle_all(
            &mut translator,
            attempt_events(3, "a2", "c1", MainResponse, false),
        );
        // A stale snapshot taken after only the first (complete) attempt.
        let stale: Vec<AgentEvent> = attempt_events(1, "a1", "c1", MainResponse, true)
            .iter()
            .map(|e| agent_event(e.seq(), e.kind().clone()))
            .collect();
        let meta = serde_json::Map::from_iter([(
            "querymt/sessionLoadSnapshot.v1".to_string(),
            serde_json::json!({ "audit": { "events": stale } }),
        )]);
        assert!(
            translator
                .seed_history_from_meta("s-1", Some(&meta))
                .is_some()
        );
        let snapshot = translator.usage["s-1"].accounting_snapshot().unwrap();
        assert!(snapshot.session.complete_total_usd.is_none());
        assert_eq!(snapshot.session.priced_attempts, 2);
    }

    #[test]
    fn usage_restores_from_load_snapshot_without_resetting_live_state() {
        let events = vec![
            agent_event(1, provider_changed(1, Some(100_000)).kind().clone()),
            agent_event(2, request_with_tokens(2).kind().clone()),
        ];
        let meta = serde_json::Map::from_iter([(
            "querymt/sessionLoadSnapshot.v1".to_string(),
            serde_json::json!({ "audit": { "events": events } }),
        )]);
        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_updates(&usage_end(3, 100, None));
        assert!(
            translator
                .seed_history_from_meta("s-1", Some(&meta))
                .is_some()
        );
        assert!(
            translator
                .seed_history_from_meta("s-1", Some(&meta))
                .is_some()
        );
        let usage = &translator.usage["s-1"];
        assert!(usage.history_loaded);
        assert_eq!(usage.session_totals.as_ref().unwrap().output_tokens, 162);
        assert!(usage.latest_request.is_none());
        assert!(usage.partial);
        // Legacy request-ends carry no accounting basis: their cumulative cost
        // is not trusted and no complete total is claimed.
        let snapshot = usage.accounting_snapshot().expect("legacy disclosure");
        assert!(snapshot.session.complete_total_usd.is_none());
        assert_eq!(snapshot.session.unaccounted_generations, 2);
        assert!(translator.seed_history_from_meta("s-1", None).is_none());
    }

    #[test]
    fn usage_materialized_replay_matches_live_metadata_and_marks_missing_requests() {
        let events = vec![
            agent_event(1, provider_changed(1, Some(100_000)).kind().clone()),
            agent_event(2, request_with_tokens(2).kind().clone()),
            agent_event(3, usage_end(3, 100, None).kind().clone()),
        ];
        let notifications = replay_agent_events_materialized(
            "s-1",
            events.clone(),
            &HashMap::new(),
            &Default::default(),
        );
        let replay_usage = notifications
            .iter()
            .find_map(|notification| match &notification.update {
                SessionUpdate::UsageUpdate(usage) => Some(serde_json::to_value(usage).unwrap()),
                _ => None,
            })
            .unwrap();
        let mut translator = AcpLiveEventTranslator::new();
        translator.seed_history("s-1", &events);
        let live_usage =
            serde_json::to_value(translator.usage["s-1"].usage_update(100).unwrap()).unwrap();
        assert_eq!(replay_usage, live_usage);
        assert!(live_usage["_meta"]["querymt"]["usage"]["latestRequest"].is_null());
        assert_eq!(live_usage["_meta"]["querymt"]["usage"]["partial"], true);
        assert_eq!(
            live_usage["_meta"]["querymt"]["usage"]["sessionTotals"]["outputTokens"],
            162
        );
    }

    #[test]
    fn usage_uses_latest_limit_and_includes_cost_and_cached_tokens() {
        let mut translator = AcpLiveEventTranslator::new();
        use querymt_agent_services::accounting::AttemptPurpose::MainResponse;
        translator.translate_updates(&provider_changed(1, Some(100_000)));
        for event in attempt_events(2, "a1", "c1", MainResponse, true) {
            translator.translate_updates(&event);
        }
        // Cached tokens are already included in context_tokens.
        let updates = translator.translate_updates(&accounted_end(4, 12_345));
        let SessionUpdate::UsageUpdate(usage) = &updates[0] else {
            panic!("expected usage update");
        };
        assert_eq!(usage.used, 12_345);
        assert_eq!(usage.size, 100_000);
        assert!((usage.cost.as_ref().unwrap().amount - sample_cost()).abs() < 1e-12);

        // A different known limit applies to the next snapshot; the complete
        // session total comes from the reducer and is retained.
        translator.translate_updates(&provider_changed(5, Some(50_000)));
        let updates = translator.translate_updates(&accounted_end(6, 100));
        let SessionUpdate::UsageUpdate(usage) = &updates[0] else {
            panic!("expected usage update");
        };
        assert_eq!(usage.size, 50_000);
        assert!((usage.cost.as_ref().unwrap().amount - sample_cost()).abs() < 1e-12);

        // An unpriced nonzero category makes the session partial: standard
        // cost is omitted instead of retaining the previous complete value,
        // and the accounting metadata clears the total with an explicit null.
        let mut last = Vec::new();
        for event in attempt_events(7, "a2", "c1", MainResponse, false) {
            last = translator.translate_updates(&event);
        }
        let partial = serde_json::to_value(&last[0]).unwrap();
        assert!(partial.get("cost").is_none_or(|cost| cost.is_null()));
        let accounting = &partial["_meta"]["querymt"]["accounting"]["session"];
        assert!(accounting["completeTotalUsd"].is_null());
        assert_eq!(accounting["complete"], false);
        assert!(accounting["knownSubtotalUsd"].as_f64().unwrap() > sample_cost());

        // With no accounting observed anywhere, no cost or accounting appears.
        let mut fresh = AcpLiveEventTranslator::new();
        fresh.translate_updates(&provider_changed(1, Some(50_000)));
        let updates = fresh.translate_updates(&usage_end(2, 100, None));
        let SessionUpdate::UsageUpdate(usage) = &updates[0] else {
            panic!("expected usage update");
        };
        assert!(usage.cost.is_none());
    }

    fn settle_all(
        translator: &mut AcpLiveEventTranslator,
        events: Vec<EventEnvelope>,
    ) -> Vec<SessionUpdate> {
        let mut last = Vec::new();
        for event in events {
            last = translator.translate_updates(&event);
        }
        last
    }

    #[test]
    fn attempt_start_alone_publishes_nothing() {
        use querymt_agent_services::accounting::AttemptPurpose::MainResponse;
        let mut translator = AcpLiveEventTranslator::new();
        let start = attempt_events(1, "a1", "c1", MainResponse, true).remove(0);
        assert!(translator.translate_updates(&start).is_empty());
    }

    #[test]
    fn unknown_context_delivers_accounting_through_metadata_only_session_info() {
        use querymt_agent_services::accounting::AttemptPurpose::MainResponse;
        // No notice/compaction capability and no known context limit.
        let mut translator = AcpLiveEventTranslator::new();
        assert!(!translator.capabilities().notices);
        let updates = settle_all(
            &mut translator,
            attempt_events(1, "a1", "c1", MainResponse, true),
        );
        let [SessionUpdate::SessionInfoUpdate(_)] = updates.as_slice() else {
            panic!("expected one metadata-only session_info_update, got {updates:?}");
        };
        let json = serde_json::to_value(&updates[0]).unwrap();
        assert_eq!(json["sessionUpdate"], "session_info_update");
        // No session-summary fields change, and no context is fabricated.
        assert!(json.get("title").is_none());
        assert!(json.get("updatedAt").is_none());
        assert!(json.get("used").is_none());
        let accounting = &json["_meta"]["querymt"]["accounting"];
        assert_eq!(accounting["version"], 1);
        assert_eq!(accounting["session"]["complete"], true);
        assert_eq!(accounting["cycle"]["cycleId"], "c1");
        assert!(json["_meta"]["querymt"].get("usage").is_none());
    }

    #[test]
    fn auxiliary_settlement_reuses_valid_main_context_and_keeps_usage_v1() {
        use querymt_agent_services::accounting::AttemptPurpose::{Compaction, MainResponse};
        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_updates(&provider_changed(1, Some(100_000)));
        settle_all(
            &mut translator,
            attempt_events(2, "a1", "c1", MainResponse, true),
        );
        let main = translator.translate_updates(&request_with_tokens(4));
        let main = serde_json::to_value(&main[0]).unwrap();
        let aux = settle_all(
            &mut translator,
            attempt_events(5, "a2", "c1", Compaction, true),
        );
        let aux = serde_json::to_value(&aux[0]).unwrap();
        assert_eq!(aux["sessionUpdate"], "usage_update");
        // Main-context occupancy is not replaced by auxiliary tokens, and the
        // main-request token telemetry keeps its v1 scope.
        assert_eq!(aux["used"], main["used"]);
        assert_eq!(
            aux["_meta"]["querymt"]["usage"],
            main["_meta"]["querymt"]["usage"]
        );
        assert_eq!(
            aux["_meta"]["querymt"]["accounting"]["session"]["pricedAttempts"],
            2
        );
    }

    #[test]
    fn model_switch_invalidates_prior_context_measurement() {
        use querymt_agent_services::accounting::AttemptPurpose::MainResponse;
        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_updates(&provider_changed(1, Some(100_000)));
        translator.translate_updates(&accounted_end(2, 5_000));
        translator.translate_updates(&provider_changed(3, Some(200_000)));
        // The 5_000 measurement predates the switch; it is not paired with the
        // new limit. Accounting still arrives through the fallback.
        let updates = settle_all(
            &mut translator,
            attempt_events(4, "a1", "c1", MainResponse, true),
        );
        let json = serde_json::to_value(&updates[0]).unwrap();
        assert_eq!(json["sessionUpdate"], "session_info_update");
        assert!(json["_meta"]["querymt"]["accounting"].is_object());
    }

    #[test]
    fn partial_budget_warning_follows_notice_capability_but_accounting_always_arrives() {
        use querymt_agent_services::accounting::AttemptPurpose::MainResponse;
        let notice = envelope(
            9,
            AgentEventKind::HookNotice {
                event_name: "price_limit".to_string(),
                message: "best-effort budget".to_string(),
                is_error: false,
            },
        );
        // Manual budget rates cannot price the used cache-write category.
        let mut events = attempt_events(1, "a1", "c1", MainResponse, true);
        let EventEnvelope::Durable(durable) = &mut events[1] else {
            unreachable!()
        };
        let AgentEventKind::LlmAttemptSettled { settlement } = &mut durable.kind else {
            unreachable!()
        };
        let mut manual = querymt_agent_core::accounting::samples::sample_pricing();
        manual.cache_write = None;
        settlement.budget_valuation = Some(querymt::providers::value_usage(
            Some(&manual),
            settlement.usage.as_ref(),
        ));

        // Capable client: the advisory notice is delivered, not an error.
        let mut capable = AcpLiveEventTranslator::new();
        capable.set_capabilities(plan_ops());
        let delivered = capable.translate_updates(&notice);
        let [SessionUpdate::Notice(n)] = delivered.as_slice() else {
            panic!("capable client must receive the notice");
        };
        assert_eq!(n.severity, NoticeSeverity::Info);

        // Client without notice support: no unsupported notice is sent, yet
        // the best-effort condition is still carried by the accounting
        // metadata, and the API estimate stays complete.
        let mut legacy = AcpLiveEventTranslator::new();
        assert!(legacy.translate_updates(&notice).is_empty());
        let updates = settle_all(&mut legacy, events);
        let json = serde_json::to_value(&updates[0]).unwrap();
        let budget = &json["_meta"]["querymt"]["accounting"]["cycle"]["budget"];
        assert_eq!(budget["bestEffort"], true);
        assert!(budget["completeTotalUsd"].is_null());
        assert_eq!(
            json["_meta"]["querymt"]["accounting"]["session"]["complete"],
            true
        );
    }

    #[test]
    fn duplicate_settlement_delivery_publishes_once() {
        use querymt_agent_services::accounting::AttemptPurpose::MainResponse;
        let mut translator = AcpLiveEventTranslator::new();
        let events = attempt_events(1, "a1", "c1", MainResponse, true);
        let first = settle_all(&mut translator, events.clone());
        assert_eq!(first.len(), 1);
        let again = settle_all(&mut translator, events);
        assert!(again.is_empty(), "identical redelivery changes nothing");
    }

    #[test]
    fn replay_accounting_matches_live_for_the_same_records() {
        use querymt_agent_services::accounting::AttemptPurpose::{Compaction, MainResponse};
        let mut envelopes = vec![provider_changed(1, Some(100_000))];
        envelopes.extend(attempt_events(2, "a1", "c1", MainResponse, true));
        envelopes.push(accounted_end(4, 7_000));
        envelopes.extend(attempt_events(5, "a2", "c1", Compaction, false));

        let mut live = AcpLiveEventTranslator::new();
        let mut live_update = Vec::new();
        for event in &envelopes {
            let updates = live.translate_updates(event);
            if let Some(update) = updates.into_iter().next_back() {
                live_update = vec![update];
            }
        }
        let live_json = serde_json::to_value(&live_update[0]).unwrap();

        let events: Vec<AgentEvent> = envelopes
            .iter()
            .map(|e| agent_event(e.seq(), e.kind().clone()))
            .collect();
        let replay = replay_updates(events, Default::default());
        let replay_json = replay
            .iter()
            .find_map(|u| match u {
                SessionUpdate::UsageUpdate(_) => Some(serde_json::to_value(u).unwrap()),
                _ => None,
            })
            .expect("replayed usage update");
        assert_eq!(
            replay_json["_meta"]["querymt"]["accounting"],
            live_json["_meta"]["querymt"]["accounting"]
        );
        assert_eq!(replay_json["used"], live_json["used"]);
        // The partial compaction attempt clears the standard cost both ways.
        assert!(replay_json.get("cost").is_none_or(|c| c.is_null()));
        assert!(live_json.get("cost").is_none_or(|c| c.is_null()));
    }

    #[test]
    fn replay_without_context_still_carries_accounting() {
        use querymt_agent_services::accounting::AttemptPurpose::MainResponse;
        let events: Vec<AgentEvent> = attempt_events(1, "a1", "c1", MainResponse, true)
            .iter()
            .map(|e| agent_event(e.seq(), e.kind().clone()))
            .collect();
        let replay = replay_updates(events, Default::default());
        let info = replay
            .iter()
            .find_map(|u| match u {
                SessionUpdate::SessionInfoUpdate(_) => Some(serde_json::to_value(u).unwrap()),
                _ => None,
            })
            .expect("metadata-only accounting update");
        assert!(info["_meta"]["querymt"]["accounting"]["session"]["complete"] == true);
        assert!(
            !replay
                .iter()
                .any(|u| matches!(u, SessionUpdate::UsageUpdate(_)))
        );
    }

    #[test]
    fn seeding_from_load_snapshot_restores_reducer_accounting() {
        use querymt_agent_services::accounting::AttemptPurpose::MainResponse;
        let events: Vec<AgentEvent> = attempt_events(1, "a1", "c1", MainResponse, true)
            .iter()
            .map(|e| agent_event(e.seq(), e.kind().clone()))
            .collect();
        let meta = serde_json::Map::from_iter([(
            "querymt/sessionLoadSnapshot.v1".to_string(),
            serde_json::json!({ "audit": { "events": events } }),
        )]);
        let mut translator = AcpLiveEventTranslator::new();
        assert!(
            translator
                .seed_history_from_meta("s-1", Some(&meta))
                .is_some()
        );
        assert!(
            translator
                .seed_history_from_meta("s-1", Some(&meta))
                .is_some()
        );
        let snapshot = translator.usage["s-1"].accounting_snapshot().unwrap();
        assert_eq!(snapshot.session.priced_attempts, 1);
        assert!(snapshot.session.complete);
    }

    #[test]
    fn untransferred_history_limit_survives_live_accounting_updates() {
        use querymt_agent_services::accounting::AttemptPurpose::MainResponse;
        let events: Vec<AgentEvent> = attempt_events(1, "a1", "c1", MainResponse, true)
            .iter()
            .map(|e| agent_event(e.seq(), e.kind().clone()))
            .collect();
        let seed = |reasons: serde_json::Value| {
            serde_json::Map::from_iter([(
                "querymt/sessionLoadSnapshot.v1".to_string(),
                serde_json::json!({
                    "audit": { "events": events },
                    "accounting": { "session": { "reasons": reasons } },
                }),
            )])
        };
        let mut translator = AcpLiveEventTranslator::new();
        translator.seed_history_from_meta(
            "s-1",
            Some(&seed(
                serde_json::json!([{ "kind": "untransferred_history" }]),
            )),
        );
        let snapshot = translator.usage["s-1"].accounting_snapshot().unwrap();
        assert!(!snapshot.session.complete);
        assert!(snapshot.session.complete_total_usd.is_none());
        assert!(
            snapshot.session.reasons.contains(
                &querymt_agent_services::accounting::AccountingReason::UntransferredHistory
            )
        );

        // A later load that reports full history lifts the limit.
        translator.seed_history_from_meta("s-1", Some(&seed(serde_json::json!([]))));
        let snapshot = translator.usage["s-1"].accounting_snapshot().unwrap();
        assert!(snapshot.session.complete);
    }

    #[test]
    fn excluded_only_session_has_no_standard_cost() {
        use querymt_agent_services::accounting::AttemptPurpose::MainResponse;
        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_updates(&provider_changed(1, Some(100_000)));
        let mut events = attempt_events(2, "a1", "c1", MainResponse, true);
        let EventEnvelope::Durable(durable) = &mut events[1] else {
            unreachable!()
        };
        let AgentEventKind::LlmAttemptSettled { settlement } = &mut durable.kind else {
            unreachable!()
        };
        settlement.valuation = querymt::providers::UsageValuation::excluded();
        settle_all(&mut translator, events);
        let update = translator.translate_updates(&accounted_end(4, 100));
        let json = serde_json::to_value(&update[0]).unwrap();
        assert!(json.get("cost").is_none_or(|c| c.is_null()));
        assert_eq!(
            json["_meta"]["querymt"]["accounting"]["session"]["billing"],
            "excluded"
        );
    }

    #[test]
    fn usage_is_suppressed_when_limit_is_unknown() {
        let mut translator = AcpLiveEventTranslator::new();
        assert!(
            translator
                .translate_updates(&usage_end(1, 10, None))
                .is_empty()
        );

        translator.translate_updates(&provider_changed(2, None));
        assert!(
            translator
                .translate_updates(&usage_end(3, 10, None))
                .is_empty()
        );

        // Zero is not a meaningful effective limit.
        translator.translate_updates(&provider_changed(4, Some(0)));
        assert!(
            translator
                .translate_updates(&usage_end(5, 10, None))
                .is_empty()
        );
    }

    #[test]
    fn usage_state_is_cleared_on_session_close() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_updates(&provider_changed(1, Some(1_000)));
        assert!(
            !translator
                .translate_updates(&usage_end(2, 10, None))
                .is_empty()
        );

        translator.forget_session("s-1");
        assert!(
            translator
                .translate_updates(&usage_end(3, 10, None))
                .is_empty()
        );
    }

    // ── 3.3 Compaction reduces context ─────────────────────────────────────

    #[test]
    fn compaction_completion_projects_reduced_usage() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        translator.translate_updates(&provider_changed(1, Some(100_000)));
        for event in attempt_events(
            2,
            "a1",
            "c1",
            querymt_agent_services::accounting::AttemptPurpose::MainResponse,
            true,
        ) {
            translator.translate_updates(&event);
        }
        translator.translate_updates(&accounted_end(4, 90_000));

        let updates = translator.translate_updates(&envelope(
            5,
            AgentEventKind::CompactionEnd {
                summary: "s".to_string(),
                summary_len: 1,
                compaction_id: Some("c-1".to_string()),
                context_tokens: Some(1_000),
            },
        ));
        let SessionUpdate::UsageUpdate(usage) = &updates[1] else {
            panic!("expected usage update after compaction");
        };
        assert_eq!(usage.used, 1_000);
        assert_eq!(usage.size, 100_000);
        assert!((usage.cost.as_ref().unwrap().amount - sample_cost()).abs() < 1e-12);
    }

    /// The updates minus the `querymt/plans` metadata patch a todowrite also
    /// causes, so plan-lifecycle tests keep asserting on the plan updates.
    fn plans_patch_removed(updates: Vec<SessionUpdate>) -> Vec<SessionUpdate> {
        updates
            .into_iter()
            .filter(|update| plans_patch_of(update).is_none())
            .collect()
    }

    /// The `_meta` patch of a `session_info_update` that carries the
    /// `querymt/plans` key, or `None` for any other update.
    fn plans_patch_of(update: &SessionUpdate) -> Option<serde_json::Value> {
        let SessionUpdate::SessionInfoUpdate(_) = update else {
            return None;
        };
        let json = serde_json::to_value(update).ok()?;
        json.get("_meta")?.get("querymt/plans")?;
        Some(json)
    }

    fn plans_patches(updates: &[SessionUpdate]) -> Vec<serde_json::Value> {
        updates.iter().filter_map(plans_patch_of).collect()
    }

    #[test]
    fn todowrite_patches_only_the_plans_key_on_an_active_session() {
        // Both capability kinds get the patch: it is session metadata, not a plan.
        for capabilities in [plan_ops(), AcpSessionUpdateCapabilities::default()] {
            let mut translator = AcpLiveEventTranslator::new();
            translator.set_capabilities(capabilities);
            let updates = translator.translate_updates(&todo_start(&todo_args(&[
                ("a", "completed"),
                ("b", "pending"),
            ])));
            let patches = plans_patches(&updates);
            assert_eq!(patches.len(), 1, "{updates:?}");
            let patch = &patches[0];
            assert_eq!(patch["sessionUpdate"], "session_info_update");
            let meta = patch["_meta"].as_object().unwrap();
            assert_eq!(meta.len(), 1, "only the plans key is patched: {patch}");
            assert!(patch.get("title").is_none());
            assert!(patch.get("updatedAt").is_none());
            let plans = meta["querymt/plans"].as_array().unwrap();
            assert_eq!(plans.len(), 1);
            assert_eq!(plans[0]["planId"], "querymt-todos");
            assert_eq!(plans[0]["entries"].as_array().unwrap().len(), 2);
        }
    }

    #[test]
    fn emptied_todo_plan_patches_plans_to_null_and_unchanged_is_not_repeated() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        let args = todo_args(&[("a", "pending")]);
        assert_eq!(
            plans_patches(&translator.translate_updates(&todo_start(&args))).len(),
            1
        );
        assert!(
            plans_patches(&translator.translate_updates(&todo_start(&args))).is_empty(),
            "the same plan is not patched again"
        );

        let emptied = plans_patches(&translator.translate_updates(&todo_start(&todo_args(&[]))));
        assert_eq!(emptied.len(), 1);
        assert_eq!(
            emptied[0]["_meta"],
            serde_json::json!({ "querymt/plans": null })
        );
        assert!(
            plans_patches(&translator.translate_updates(&todo_start(&todo_args(&[])))).is_empty()
        );
    }

    #[test]
    fn malformed_todowrite_does_not_patch_plans() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        translator.translate_updates(&todo_start(&todo_args(&[("a", "pending")])));
        for bad in ["not json", r#"{"nothing":true}"#, r#"{"todos":"x"}"#] {
            assert!(translator.translate_updates(&todo_start(bad)).is_empty());
        }
    }

    fn plan_restored(seq: i64, args: &str) -> EventEnvelope {
        envelope(
            seq,
            AgentEventKind::TodoPlanRestored {
                entries: querymt_agent_core::replay::todo_entries_from_arguments(args).unwrap(),
            },
        )
    }

    #[test]
    fn rewound_plan_replaces_the_plan_and_patches_plans_like_a_todowrite() {
        for capabilities in [plan_ops(), AcpSessionUpdateCapabilities::default()] {
            let mut translator = AcpLiveEventTranslator::new();
            translator.set_capabilities(capabilities);
            translator.translate_updates(&todo_start(&todo_args(&[
                ("a", "completed"),
                ("b", "pending"),
            ])));

            let updates =
                translator.translate_updates(&plan_restored(2, &todo_args(&[("a", "completed")])));
            let patches = plans_patches(&updates);
            assert_eq!(patches.len(), 1, "{updates:?}");
            let plans = patches[0]["_meta"]["querymt/plans"].as_array().unwrap();
            assert_eq!(plans[0]["entries"].as_array().unwrap().len(), 1);
            let plan_updates = plans_patch_removed(updates);
            assert_eq!(plan_updates.len(), 1, "{plan_updates:?}");
            assert!(matches!(
                plan_updates[0],
                SessionUpdate::PlanUpdate(_) | SessionUpdate::Plan(_)
            ));
        }
    }

    #[test]
    fn rewind_to_no_plan_removes_it_and_clears_the_patch() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        translator.translate_updates(&todo_start(&todo_args(&[("a", "pending")])));

        let updates = translator.translate_updates(&plan_restored(2, &todo_args(&[])));
        assert_eq!(
            plans_patches(&updates)[0]["_meta"],
            serde_json::json!({ "querymt/plans": null })
        );
        assert!(matches!(
            plans_patch_removed(updates).as_slice(),
            [SessionUpdate::PlanRemoved(_)]
        ));
    }

    #[test]
    fn rewind_to_the_plan_the_connection_already_has_is_not_patched_again() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        let args = todo_args(&[("a", "pending")]);
        translator.translate_updates(&todo_start(&args));
        assert!(plans_patches(&translator.translate_updates(&plan_restored(2, &args))).is_empty());
    }

    fn todo_history(seq: i64, args: &str) -> AgentEvent {
        agent_event(
            seq,
            AgentEventKind::ToolCallStart {
                tool_call_id: format!("tc-{seq}"),
                tool_name: "todowrite".to_string(),
                arguments: args.to_string(),
            },
        )
    }

    #[test]
    fn plan_replayed_from_history_is_removed_when_the_list_is_emptied() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        translator.seed_history("s-1", &[todo_history(1, &todo_args(&[("a", "pending")]))]);

        let updates = translator.translate_updates(&todo_start(&todo_args(&[])));
        assert!(matches!(
            plans_patch_removed(updates).as_slice(),
            [SessionUpdate::PlanRemoved(_)]
        ));
    }

    #[test]
    fn history_ending_with_an_emptied_list_has_no_plan_to_remove_or_patch() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        translator.seed_history(
            "s-1",
            &[
                todo_history(1, &todo_args(&[("a", "pending")])),
                todo_history(2, &todo_args(&[])),
            ],
        );

        let updates = translator.translate_updates(&todo_start(&todo_args(&[])));
        assert!(updates.is_empty(), "{updates:?}");
    }

    #[test]
    fn seeding_history_keeps_a_plan_already_observed_live() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        let live = todo_args(&[("live", "pending")]);
        translator.translate_updates(&todo_start(&live));
        translator.seed_history("s-1", &[todo_history(1, &todo_args(&[("old", "pending")]))]);

        assert!(
            plans_patches(&translator.translate_updates(&todo_start(&live))).is_empty(),
            "the live plan is still the announced one"
        );
    }

    #[test]
    fn reconcile_announces_a_changed_plan_and_nothing_else() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        let entries = |items: &[(&str, &str)]| {
            querymt_agent_core::replay::todo_entries_from_arguments(&todo_args(items)).unwrap()
        };
        translator.translate_updates(&todo_start(&todo_args(&[
            ("a", "completed"),
            ("b", "pending"),
        ])));

        // The plan was rewound while the connection lagged.
        let rewound = translator.reconcile_todo_plan("s-1", entries(&[("a", "completed")]));
        assert_eq!(plans_patches(&rewound).len(), 1, "{rewound:?}");
        assert!(matches!(
            plans_patch_removed(rewound).as_slice(),
            [SessionUpdate::PlanUpdate(_)]
        ));
        assert!(
            translator
                .reconcile_todo_plan("s-1", entries(&[("a", "completed")]))
                .is_empty(),
            "an unchanged plan is not announced again"
        );

        let emptied = translator.reconcile_todo_plan("s-1", Vec::new());
        assert_eq!(
            plans_patches(&emptied)[0]["_meta"],
            serde_json::json!({ "querymt/plans": null })
        );
        assert!(matches!(
            plans_patch_removed(emptied).as_slice(),
            [SessionUpdate::PlanRemoved(_)]
        ));
    }

    #[test]
    fn reconcile_says_nothing_for_a_session_without_a_plan() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        assert!(translator.reconcile_todo_plan("s-1", Vec::new()).is_empty());
    }

    // ── 4.1/4.2 Plan lifecycle ─────────────────────────────────────────────

    #[test]
    fn capable_client_plan_lifecycle_create_update_remove_recreate() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());

        let created = plans_patch_removed(
            translator.translate_updates(&todo_start(&todo_args(&[("a", "pending")]))),
        );
        let [SessionUpdate::PlanUpdate(update)] = created.as_slice() else {
            panic!("expected plan update");
        };
        let PlanUpdateContent::Items(items) = &update.plan else {
            panic!("expected item-based plan");
        };
        assert_eq!(items.plan_id.0.as_ref(), QUERYMT_TODO_PLAN_ID);
        assert_eq!(items.entries.len(), 1);

        let updated =
            plans_patch_removed(translator.translate_updates(&todo_start(&todo_args(&[
                ("a", "completed"),
                ("b", "in_progress"),
            ]))));
        let [SessionUpdate::PlanUpdate(update)] = updated.as_slice() else {
            panic!("expected plan update");
        };
        let PlanUpdateContent::Items(items) = &update.plan else {
            panic!("expected item-based plan");
        };
        assert_eq!(items.entries.len(), 2);

        let removed =
            plans_patch_removed(translator.translate_updates(&todo_start(&todo_args(&[]))));
        assert!(matches!(
            removed.as_slice(),
            [SessionUpdate::PlanRemoved(_)]
        ));

        // Repeated empty snapshots do not emit duplicate removals.
        assert!(
            plans_patch_removed(translator.translate_updates(&todo_start(&todo_args(&[]))))
                .is_empty()
        );

        // Recreating the plan works after removal.
        let recreated = plans_patch_removed(
            translator.translate_updates(&todo_start(&todo_args(&[("c", "pending")]))),
        );
        assert!(matches!(
            recreated.as_slice(),
            [SessionUpdate::PlanUpdate(_)]
        ));
    }

    #[test]
    fn legacy_client_keeps_full_replacement_plan_and_empty_plan() {
        let mut translator = AcpLiveEventTranslator::new();

        let created = plans_patch_removed(
            translator.translate_updates(&todo_start(&todo_args(&[("a", "pending")]))),
        );
        let [SessionUpdate::Plan(plan)] = created.as_slice() else {
            panic!("expected legacy plan");
        };
        assert_eq!(plan.entries.len(), 1);

        let emptied =
            plans_patch_removed(translator.translate_updates(&todo_start(&todo_args(&[]))));
        let [SessionUpdate::Plan(plan)] = emptied.as_slice() else {
            panic!("expected legacy empty replacement");
        };
        assert!(plan.entries.is_empty());
    }

    #[test]
    fn malformed_todowrite_emits_nothing() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        assert!(
            translator
                .translate_updates(&todo_start("not json"))
                .is_empty(),
            "neither a plan update nor a plans patch"
        );
    }

    // ── 4.3 Notices ────────────────────────────────────────────────────────

    #[test]
    fn notices_are_gated_and_map_severity() {
        let mut legacy = AcpLiveEventTranslator::new();
        assert!(
            legacy
                .translate_updates(&envelope(
                    1,
                    AgentEventKind::HookNotice {
                        event_name: "hook".to_string(),
                        message: "m".to_string(),
                        is_error: true,
                    },
                ))
                .is_empty()
        );

        let mut capable = AcpLiveEventTranslator::new();
        capable.set_capabilities(plan_ops());
        let error = capable.translate_updates(&envelope(
            1,
            AgentEventKind::HookNotice {
                event_name: "hook".to_string(),
                message: "m".to_string(),
                is_error: true,
            },
        ));
        let SessionUpdate::Notice(notice) = &error[0] else {
            panic!("expected notice");
        };
        assert_eq!(notice.severity, NoticeSeverity::Error);
        assert_eq!(notice.description.as_deref(), Some("m"));

        let info = capable.translate_updates(&envelope(
            2,
            AgentEventKind::HookNotice {
                event_name: String::new(),
                message: "m".to_string(),
                is_error: false,
            },
        ));
        let SessionUpdate::Notice(notice) = &info[0] else {
            panic!("expected notice");
        };
        assert_eq!(notice.severity, NoticeSeverity::Info);
        assert!(!notice.title.is_empty());
    }

    fn stop_event() -> AgentEventKind {
        AgentEventKind::MiddlewareStopped {
            stop_type: querymt_agent_core::events::StopType::ModelTokenLimit,
            reason: "model hit its output limit".to_string(),
            metrics: querymt_agent_core::events::ExecutionMetrics { steps: 1, turns: 1 },
        }
    }

    fn recovery_event() -> AgentEventKind {
        AgentEventKind::OutputLimitRecovery {
            turn: 1,
            attempt: 1,
            action: querymt_agent_core::events::OutputLimitRecoveryAction::Escalate,
            from_max_tokens: Some(32_000),
            to_max_tokens: Some(128_000),
            thinking_only: false,
            discarded_message_id: None,
        }
    }

    #[test]
    fn output_limit_stop_and_recovery_become_live_notices_for_capable_clients() {
        let mut capable = AcpLiveEventTranslator::new();
        capable.set_capabilities(plan_ops());

        let stop = capable.translate_updates(&envelope(1, stop_event()));
        let [SessionUpdate::Notice(notice)] = stop.as_slice() else {
            panic!("expected a stop notice, got {stop:?}");
        };
        assert_eq!(notice.severity, NoticeSeverity::Warning);
        assert!(
            notice.title.contains("Output token limit"),
            "{}",
            notice.title
        );
        assert_eq!(
            notice.description.as_deref(),
            Some("model hit its output limit")
        );

        let recovery = capable.translate_updates(&envelope(2, recovery_event()));
        let [SessionUpdate::Notice(notice)] = recovery.as_slice() else {
            panic!("expected a recovery notice, got {recovery:?}");
        };
        assert_eq!(notice.severity, NoticeSeverity::Info);
        assert!(notice.title.contains("128000"), "{}", notice.title);
    }

    #[test]
    fn clients_without_notice_support_get_no_stop_or_recovery_notice() {
        let mut legacy = AcpLiveEventTranslator::new();
        assert!(
            legacy
                .translate_updates(&envelope(1, stop_event()))
                .is_empty()
        );
        assert!(
            legacy
                .translate_updates(&envelope(2, recovery_event()))
                .is_empty()
        );
    }

    #[test]
    fn stop_and_recovery_notices_are_not_replayed() {
        let events = vec![
            agent_event(1, stop_event()),
            agent_event(2, recovery_event()),
        ];
        let updates = replay_updates(events, plan_ops());
        assert!(
            updates
                .iter()
                .all(|update| !matches!(update, SessionUpdate::Notice(_))),
            "{updates:?}"
        );
    }

    #[test]
    fn output_limit_stop_reports_max_tokens_without_querymt_meta() {
        // Capable and non-capable clients get the same protocol-level reason.
        let response = querymt_agent_kernel::acp::protocol::PromptResponse::new(
            querymt_agent_kernel::acp::protocol::StopReason::from(
                querymt_agent_core::events::StopType::ModelTokenLimit,
            ),
        );
        assert_eq!(
            response.stop_reason,
            querymt_agent_kernel::acp::protocol::StopReason::MaxTokens
        );
        let json = serde_json::to_value(&response).unwrap();
        assert!(
            json.get("_meta")
                .and_then(|meta| meta.get("querymt"))
                .is_none_or(
                    |querymt| querymt.get("stopType").is_none() && querymt.get("reason").is_none()
                ),
            "{json}"
        );
    }

    // ── 5.3 Compaction lifecycle projection ────────────────────────────────

    #[test]
    fn compaction_updates_require_capability_and_valid_ordering() {
        let mut legacy = AcpLiveEventTranslator::new();
        assert!(
            legacy
                .translate_updates(&envelope(
                    1,
                    AgentEventKind::CompactionStart {
                        slash_command: None,
                        token_estimate: 1,
                        compaction_id: Some("c".to_string()),
                    },
                ))
                .is_empty()
        );
        assert!(
            legacy
                .translate_updates(&envelope(
                    2,
                    AgentEventKind::CompactionSummaryChunk {
                        compaction_id: "c".to_string(),
                        content: "x".to_string(),
                    },
                ))
                .is_empty()
        );

        let mut capable = AcpLiveEventTranslator::new();
        capable.set_capabilities(plan_ops());
        let started = capable.translate_updates(&envelope(
            1,
            AgentEventKind::CompactionStart {
                slash_command: None,
                token_estimate: 1,
                compaction_id: Some("c".to_string()),
            },
        ));
        let SessionUpdate::CompactionUpdate(update) = &started[0] else {
            panic!("expected compaction update");
        };
        assert_eq!(update.status, CompactionStatus::InProgress);

        let completed = capable.translate_updates(&envelope(
            2,
            AgentEventKind::CompactionEnd {
                summary: "final".to_string(),
                summary_len: 5,
                compaction_id: Some("c".to_string()),
                context_tokens: None,
            },
        ));
        let SessionUpdate::CompactionUpdate(update) = &completed[0] else {
            panic!("expected compaction update");
        };
        assert_eq!(update.status, CompactionStatus::Completed);
        // The terminal update carries the final summary as one block.
        assert!(matches!(&update.summary, MaybeUndefined::Value(blocks) if blocks.len() == 1));
    }

    #[test]
    fn manual_compaction_record_is_stamped_live_and_on_replay() {
        let record = querymt_agent_core::events::SlashCommandRecord {
            name: "compact".into(),
            arguments: "keep the API decisions".into(),
            source: querymt_agent_core::events::SlashCommandSource::Builtin,
            effect: querymt_agent_core::events::SlashCommandEffect::Action,
            client_prompt_id: Some("c2".into()),
        };
        let start = |slash_command| AgentEventKind::CompactionStart {
            slash_command,
            token_estimate: 1,
            compaction_id: Some("c".to_string()),
        };
        let end = AgentEventKind::CompactionEnd {
            summary: "final".to_string(),
            summary_len: 5,
            compaction_id: Some("c".to_string()),
            context_tokens: None,
        };
        let record_of = |update: &SessionUpdate| {
            serde_json::to_value(update).unwrap()["_meta"]["querymt"]["slashCommand"].clone()
        };

        // Live: the first (in progress) update carries it.
        let mut live = AcpLiveEventTranslator::new();
        live.set_capabilities(plan_ops());
        let started = live.translate_updates(&envelope(1, start(Some(record.clone()))));
        assert_eq!(
            record_of(&started[0])["arguments"],
            "keep the API decisions"
        );
        assert_eq!(record_of(&started[0])["clientPromptId"], "c2");

        // Replay: the one terminal update stands for the whole compaction.
        let updates = replay_updates(
            vec![
                agent_event(1, start(Some(record))),
                agent_event(2, end.clone()),
            ],
            plan_ops(),
        );
        let compactions: Vec<_> = updates
            .iter()
            .filter(|update| matches!(update, SessionUpdate::CompactionUpdate(_)))
            .collect();
        assert_eq!(compactions.len(), 1, "{updates:?}");
        assert_eq!(record_of(compactions[0])["name"], "compact");
        assert_eq!(
            record_of(compactions[0])["arguments"],
            "keep the API decisions"
        );

        // An automatic compaction carries none, live or replayed.
        let mut auto = AcpLiveEventTranslator::new();
        auto.set_capabilities(plan_ops());
        let started = auto.translate_updates(&envelope(1, start(None)));
        assert!(record_of(&started[0]).is_null());
        let updates = replay_updates(
            vec![agent_event(1, start(None)), agent_event(2, end)],
            plan_ops(),
        );
        assert!(
            updates
                .iter()
                .filter(|update| matches!(update, SessionUpdate::CompactionUpdate(_)))
                .all(|update| record_of(update).is_null()),
            "{updates:?}"
        );
    }

    #[test]
    fn failed_and_cancelled_compactions_carry_only_valid_fields() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());

        let failed = translator.translate_updates(&envelope(
            1,
            AgentEventKind::CompactionFailed {
                compaction_id: "c".to_string(),
                reason: "boom".to_string(),
                cancelled: false,
            },
        ));
        let SessionUpdate::CompactionUpdate(update) = &failed[0] else {
            panic!("expected compaction update");
        };
        assert_eq!(update.status, CompactionStatus::Failed);
        assert!(matches!(&update.error, MaybeUndefined::Value(v) if v == "boom"));

        let cancelled = translator.translate_updates(&envelope(
            2,
            AgentEventKind::CompactionFailed {
                compaction_id: "c".to_string(),
                reason: "stop".to_string(),
                cancelled: true,
            },
        ));
        let SessionUpdate::CompactionUpdate(update) = &cancelled[0] else {
            panic!("expected compaction update");
        };
        assert_eq!(update.status, CompactionStatus::Cancelled);
        assert!(!matches!(update.error, MaybeUndefined::Value(_)));
    }

    // ── 5.1 Event round trips (new and legacy) ─────────────────────────────

    #[test]
    fn compaction_events_round_trip_new_and_legacy_records() {
        let new_end = serde_json::json!({
            "type": "compaction_end",
            "data": {
                "summary": "s",
                "summary_len": 1,
                "compaction_id": "c-1",
                "context_tokens": 123
            }
        });
        let parsed: AgentEventKind = serde_json::from_value(new_end).unwrap();
        assert!(matches!(
            parsed,
            AgentEventKind::CompactionEnd {
                context_tokens: Some(123),
                ..
            }
        ));

        // Legacy record: no ID or token count.
        let legacy_end = serde_json::json!({
            "type": "compaction_end",
            "data": {"summary": "s", "summary_len": 1}
        });
        let parsed: AgentEventKind = serde_json::from_value(legacy_end).unwrap();
        assert!(matches!(
            parsed,
            AgentEventKind::CompactionEnd {
                compaction_id: None,
                context_tokens: None,
                ..
            }
        ));

        let legacy_start = serde_json::json!({
            "type": "compaction_start",
            "data": {"token_estimate": 10}
        });
        let parsed: AgentEventKind = serde_json::from_value(legacy_start).unwrap();
        assert!(matches!(
            parsed,
            AgentEventKind::CompactionStart {
                compaction_id: None,
                ..
            }
        ));
    }

    // ── 6.1/6.2 Materialized replay ────────────────────────────────────────

    fn replay_updates(
        events: Vec<AgentEvent>,
        capabilities: AcpSessionUpdateCapabilities,
    ) -> Vec<SessionUpdate> {
        replay_agent_events_materialized("s-1", events, &HashMap::new(), &capabilities)
            .into_iter()
            .map(|notification| notification.update)
            .collect()
    }

    #[test]
    fn replay_materializes_only_current_state_with_stable_ids() {
        let events = vec![
            agent_event(
                1,
                AgentEventKind::SessionModeChanged {
                    mode: AgentMode::Build,
                },
            ),
            agent_event(
                2,
                AgentEventKind::SessionConfigChanged {
                    mode: AgentMode::Plan,
                    reasoning_effort: Some("high".to_string()),
                },
            ),
            agent_event(
                3,
                AgentEventKind::SessionMetadataUpdated {
                    title: Some(Some("First".to_string())),
                    updated_at: None,
                },
            ),
            agent_event(
                4,
                AgentEventKind::SessionMetadataUpdated {
                    title: None,
                    updated_at: Some("2026-05-05T00:00:00Z".to_string()),
                },
            ),
            agent_event(
                5,
                AgentEventKind::ProviderChanged {
                    provider: "local".to_string(),
                    model: "m".to_string(),
                    config_id: 1,
                    context_limit: Some(100),
                    provider_node_id: None,
                    model_id: None,
                    compact_at: None,
                },
            ),
            agent_event(
                6,
                AgentEventKind::LlmRequestEnd {
                    usage: None,
                    tool_calls: 0,
                    finish_reason: None,
                    cost_usd: None,
                    cumulative_cost_usd: Some(3.0),
                    context_tokens: 50,
                    metrics: Default::default(),
                    accounting: accounted_end_accounting(),
                    prefix_change: None,
                    idle_secs: None,
                },
            ),
            agent_event(
                7,
                AgentEventKind::ToolCallStart {
                    tool_call_id: "tc".to_string(),
                    tool_name: "todowrite".to_string(),
                    arguments: todo_args(&[("a", "pending")]),
                },
            ),
            agent_event(
                8,
                AgentEventKind::CompactionStart {
                    slash_command: None,
                    token_estimate: 1,
                    compaction_id: Some("c-1".to_string()),
                },
            ),
            agent_event(
                9,
                AgentEventKind::CompactionSummaryChunk {
                    compaction_id: "c-1".to_string(),
                    content: "chunk".to_string(),
                },
            ),
            agent_event(
                10,
                AgentEventKind::CompactionEnd {
                    summary: "final summary".to_string(),
                    summary_len: 13,
                    compaction_id: Some("c-1".to_string()),
                    context_tokens: Some(5),
                },
            ),
            agent_event(
                11,
                AgentEventKind::HookNotice {
                    event_name: "hook".to_string(),
                    message: "noisy".to_string(),
                    is_error: false,
                },
            ),
            agent_event(
                12,
                AgentEventKind::LlmAttemptStarted {
                    start: {
                        let mut start = querymt_agent_core::accounting::samples::sample_start();
                        start.attempt.session_id = "s-1".into();
                        start
                    },
                },
            ),
            agent_event(
                13,
                AgentEventKind::LlmAttemptSettled {
                    settlement: {
                        let mut settlement =
                            querymt_agent_core::accounting::samples::sample_settlement();
                        settlement.attempt.session_id = "s-1".into();
                        settlement
                    },
                },
            ),
        ];

        let updates = replay_updates(events, plan_ops());

        let mode_updates: Vec<&SessionUpdate> = updates
            .iter()
            .filter(|u| matches!(u, SessionUpdate::CurrentModeUpdate(_)))
            .collect();
        assert_eq!(mode_updates.len(), 1, "one materialized mode update");
        let SessionUpdate::CurrentModeUpdate(update) = mode_updates[0] else {
            unreachable!()
        };
        assert_eq!(update.current_mode_id.0.as_ref(), "plan");

        let config_count = updates
            .iter()
            .filter(|u| matches!(u, SessionUpdate::ConfigOptionUpdate(_)))
            .count();
        assert_eq!(config_count, 1);

        let info: Vec<&SessionUpdate> = updates
            .iter()
            .filter(|u| matches!(u, SessionUpdate::SessionInfoUpdate(_)))
            .collect();
        assert_eq!(info.len(), 1);
        let SessionUpdate::SessionInfoUpdate(update) = info[0] else {
            unreachable!()
        };
        assert!(matches!(&update.title, MaybeUndefined::Value(v) if v == "First"));
        assert!(
            matches!(&update.updated_at, MaybeUndefined::Value(v) if v == "2026-05-05T00:00:00Z")
        );

        let usage: Vec<&SessionUpdate> = updates
            .iter()
            .filter(|u| matches!(u, SessionUpdate::UsageUpdate(_)))
            .collect();
        assert_eq!(usage.len(), 1, "only the latest valid usage snapshot");
        let SessionUpdate::UsageUpdate(usage) = usage[0] else {
            unreachable!()
        };
        assert_eq!(usage.used, 5);
        // Replay prices from the shared reducer, never from the request-end
        // cumulative cost (3.0 here).
        assert!((usage.cost.as_ref().unwrap().amount - sample_cost()).abs() < 1e-12);

        let plans: Vec<&SessionUpdate> = updates
            .iter()
            .filter(|u| matches!(u, SessionUpdate::PlanUpdate(_)))
            .collect();
        assert_eq!(plans.len(), 1);
        let SessionUpdate::PlanUpdate(plan) = plans[0] else {
            unreachable!()
        };
        let PlanUpdateContent::Items(items) = &plan.plan else {
            unreachable!()
        };
        assert_eq!(items.plan_id.0.as_ref(), QUERYMT_TODO_PLAN_ID);

        let compactions: Vec<&SessionUpdate> = updates
            .iter()
            .filter(|u| matches!(u, SessionUpdate::CompactionUpdate(_)))
            .collect();
        assert_eq!(compactions.len(), 1, "one terminal compaction update");
        let SessionUpdate::CompactionUpdate(compaction) = compactions[0] else {
            unreachable!()
        };
        assert_eq!(compaction.compaction_id.0.as_ref(), "c-1");
        assert_eq!(compaction.status, CompactionStatus::Completed);
        assert!(matches!(
            &compaction.summary,
            MaybeUndefined::Value(blocks) if !blocks.is_empty()
        ));

        // No live-only variants in replay.
        assert!(updates.iter().all(|u| !matches!(
            u,
            SessionUpdate::Notice(_) | SessionUpdate::CompactionSummaryChunk(_)
        )));
    }

    #[test]
    fn replay_sends_the_todo_plan_once() {
        let events = vec![
            agent_event(
                1,
                AgentEventKind::ToolCallStart {
                    tool_call_id: "t1".to_string(),
                    tool_name: "todowrite".to_string(),
                    arguments: todo_args(&[("a", "pending")]),
                },
            ),
            agent_event(
                2,
                AgentEventKind::ToolCallStart {
                    tool_call_id: "t2".to_string(),
                    tool_name: "todowrite".to_string(),
                    arguments: todo_args(&[("a", "completed"), ("b", "pending")]),
                },
            ),
        ];
        let updates = replay_updates(events, plan_ops());
        let plan_updates: Vec<&SessionUpdate> = updates
            .iter()
            .filter(|u| matches!(u, SessionUpdate::PlanUpdate(_) | SessionUpdate::Plan(_)))
            .collect();
        let [SessionUpdate::PlanUpdate(update)] = plan_updates.as_slice() else {
            panic!("expected exactly one plan_update and no legacy plan: {plan_updates:?}");
        };
        let PlanUpdateContent::Items(items) = &update.plan else {
            panic!("expected an item-based plan");
        };
        assert_eq!(items.plan_id.0.as_ref(), QUERYMT_TODO_PLAN_ID);
        assert_eq!(items.entries.len(), 2, "the current, complete content");
    }

    #[test]
    fn replay_excludes_unsupported_preview_variants() {
        let events = vec![
            agent_event(0, provider_changed(0, None).kind().clone()),
            agent_event(
                1,
                AgentEventKind::SessionConfigChanged {
                    mode: AgentMode::Build,
                    reasoning_effort: None,
                },
            ),
            agent_event(
                2,
                AgentEventKind::ToolCallStart {
                    tool_call_id: "tc".to_string(),
                    tool_name: "todowrite".to_string(),
                    arguments: todo_args(&[("a", "pending")]),
                },
            ),
            agent_event(
                3,
                AgentEventKind::CompactionEnd {
                    summary: "s".to_string(),
                    summary_len: 1,
                    compaction_id: Some("c-1".to_string()),
                    context_tokens: None,
                },
            ),
            agent_event(
                4,
                AgentEventKind::HookNotice {
                    event_name: "h".to_string(),
                    message: "m".to_string(),
                    is_error: false,
                },
            ),
        ];

        let updates = replay_updates(events, AcpSessionUpdateCapabilities::default());
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, SessionUpdate::ConfigOptionUpdate(_)))
        );
        assert!(updates.iter().any(|u| matches!(u, SessionUpdate::Plan(_))));
        assert!(updates.iter().all(|u| !matches!(
            u,
            SessionUpdate::PlanUpdate(_)
                | SessionUpdate::PlanRemoved(_)
                | SessionUpdate::CompactionUpdate(_)
                | SessionUpdate::CompactionSummaryChunk(_)
                | SessionUpdate::Notice(_)
        )));
    }

    #[test]
    fn compaction_without_an_id() {
        // A session recorded before compactions carried ids: each start and
        // its end are one compaction, replayed once.
        let compaction = |seq, kind| agent_event(seq, kind);
        let events = vec![
            compaction(
                1,
                AgentEventKind::CompactionStart {
                    slash_command: None,
                    token_estimate: 10,
                    compaction_id: None,
                },
            ),
            compaction(
                2,
                AgentEventKind::CompactionEnd {
                    summary: "one".to_string(),
                    summary_len: 3,
                    compaction_id: None,
                    context_tokens: None,
                },
            ),
            compaction(
                3,
                AgentEventKind::CompactionStart {
                    slash_command: None,
                    token_estimate: 20,
                    compaction_id: None,
                },
            ),
            compaction(
                4,
                AgentEventKind::CompactionEnd {
                    summary: "two".to_string(),
                    summary_len: 3,
                    compaction_id: None,
                    context_tokens: None,
                },
            ),
        ];

        let updates = replay_updates(events, plan_ops());
        let ids: Vec<String> = updates
            .iter()
            .filter_map(|update| match update {
                SessionUpdate::CompactionUpdate(compaction) => {
                    Some(compaction.compaction_id.0.to_string())
                }
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), 2, "each compaction is replayed once: {ids:?}");
        assert_ne!(ids[0], ids[1]);
        assert!(
            ids.iter()
                .all(|id| id.starts_with("querymt-compaction-legacy-"))
        );
    }

    #[test]
    fn replay_pairs_legacy_compaction_terminal_with_stable_id() {
        let events = vec![
            agent_event(
                1,
                AgentEventKind::CompactionStart {
                    slash_command: None,
                    token_estimate: 10,
                    compaction_id: None,
                },
            ),
            agent_event(
                2,
                AgentEventKind::CompactionEnd {
                    summary: "legacy".to_string(),
                    summary_len: 6,
                    compaction_id: None,
                    context_tokens: None,
                },
            ),
        ];

        let updates = replay_updates(events, plan_ops());
        let SessionUpdate::CompactionUpdate(compaction) = &updates[0] else {
            panic!("expected compaction update");
        };
        assert!(
            compaction
                .compaction_id
                .0
                .starts_with("querymt-compaction-legacy-")
        );
        assert_eq!(compaction.status, CompactionStatus::Completed);
    }

    #[test]
    fn compaction_between_two_prompts() {
        let prompt = |seq, id: &str| {
            agent_event(
                seq,
                AgentEventKind::PromptReceived {
                    slash_command: None,
                    content: id.to_string(),
                    message_id: Some(id.to_string()),
                },
            )
        };
        let events = vec![
            prompt(1, "u1"),
            agent_event(
                2,
                AgentEventKind::CompactionStart {
                    slash_command: None,
                    token_estimate: 10,
                    compaction_id: Some("c1".to_string()),
                },
            ),
            agent_event(
                3,
                AgentEventKind::CompactionEnd {
                    summary: "done".to_string(),
                    summary_len: 4,
                    compaction_id: Some("c1".to_string()),
                    context_tokens: None,
                },
            ),
            prompt(4, "u2"),
        ];

        let updates = replay_updates(events, plan_ops());
        let order: Vec<&str> = updates
            .iter()
            .filter_map(|update| match update {
                SessionUpdate::UserMessageChunk(_) => Some("user"),
                SessionUpdate::CompactionUpdate(_) => Some("compaction"),
                _ => None,
            })
            .collect();
        // The compaction sits between the prompts around it, not before both.
        assert_eq!(order, ["user", "compaction", "user"]);
    }

    /// `_meta.querymt.compaction` of a compaction update, by status.
    fn compaction_counts(
        updates: &[SessionUpdate],
        status: &CompactionStatus,
    ) -> serde_json::Value {
        updates
            .iter()
            .find_map(|update| match update {
                SessionUpdate::CompactionUpdate(c) if c.status == *status => Some(c),
                _ => None,
            })
            .and_then(|c| match &c.meta {
                MaybeUndefined::Value(meta) => meta
                    .get(QUERYMT_META_NAMESPACE)
                    .and_then(|querymt| querymt.get("compaction"))
                    .cloned(),
                _ => None,
            })
            .unwrap_or(serde_json::Value::Null)
    }

    /// A request reporting 150000 context tokens, then a compaction that
    /// ends at 20000.
    fn counted_compaction_events() -> Vec<AgentEvent> {
        vec![
            agent_event(1, accounted_end_kind(150_000)),
            agent_event(
                2,
                AgentEventKind::CompactionStart {
                    slash_command: None,
                    token_estimate: 90_000,
                    compaction_id: Some("c1".to_string()),
                },
            ),
            agent_event(
                3,
                AgentEventKind::CompactionEnd {
                    summary: "done".to_string(),
                    summary_len: 4,
                    compaction_id: Some("c1".to_string()),
                    context_tokens: Some(20_000),
                },
            ),
        ]
    }

    #[test]
    fn live_compaction_reports_its_counts() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        let mut updates = Vec::new();
        for event in counted_compaction_events() {
            updates.extend(translator.translate_updates(&EventEnvelope::from(event)));
        }
        assert_eq!(
            compaction_counts(&updates, &CompactionStatus::InProgress),
            serde_json::json!({ "tokensBefore": 150_000 })
        );
        assert_eq!(
            compaction_counts(&updates, &CompactionStatus::Completed),
            serde_json::json!({ "tokensBefore": 150_000, "tokensAfter": 20_000 })
        );
    }

    #[test]
    fn replay_reports_the_same_counts() {
        let updates = replay_updates(counted_compaction_events(), plan_ops());
        assert_eq!(
            compaction_counts(&updates, &CompactionStatus::Completed),
            serde_json::json!({ "tokensBefore": 150_000, "tokensAfter": 20_000 })
        );
    }

    #[test]
    fn no_measurement_before_the_compaction() {
        let events = vec![
            agent_event(
                1,
                AgentEventKind::CompactionStart {
                    slash_command: None,
                    token_estimate: 90_000,
                    compaction_id: Some("c1".to_string()),
                },
            ),
            agent_event(
                2,
                AgentEventKind::CompactionEnd {
                    summary: "done".to_string(),
                    summary_len: 4,
                    compaction_id: Some("c1".to_string()),
                    context_tokens: None,
                },
            ),
        ];
        // The estimate stands in; `tokensAfter` is unknown and omitted.
        let expected = serde_json::json!({ "tokensBefore": 90_000 });

        let mut translator = AcpLiveEventTranslator::new();
        translator.set_capabilities(plan_ops());
        let mut live = Vec::new();
        for event in events.clone() {
            live.extend(translator.translate_updates(&EventEnvelope::from(event)));
        }
        assert_eq!(
            compaction_counts(&live, &CompactionStatus::InProgress),
            expected
        );
        assert_eq!(
            compaction_counts(&live, &CompactionStatus::Completed),
            expected
        );
        let replayed = replay_updates(events, plan_ops());
        assert_eq!(
            compaction_counts(&replayed, &CompactionStatus::Completed),
            expected
        );
    }

    #[test]
    fn replay_drops_obsolete_in_progress_compaction() {
        let events = vec![agent_event(
            1,
            AgentEventKind::CompactionStart {
                slash_command: None,
                token_estimate: 1,
                compaction_id: Some("in-flight".to_string()),
            },
        )];
        let updates = replay_updates(events, plan_ops());
        assert!(
            updates
                .iter()
                .all(|u| !matches!(u, SessionUpdate::CompactionUpdate(_)))
        );
    }

    // ── Run state updates ──────────────────────────────────────────────────

    fn run_started(seq: i64, run_id: &str, origin: &str) -> EventEnvelope {
        envelope(
            seq,
            AgentEventKind::RunStarted {
                run_id: run_id.to_string(),
                origin: origin.to_string(),
            },
        )
    }

    fn run_completed(seq: i64, run_id: &str) -> EventEnvelope {
        envelope(
            seq,
            AgentEventKind::RunCompleted {
                run_id: run_id.to_string(),
                outcome: "completed".to_string(),
                stop_type: None,
                reason: None,
            },
        )
    }

    fn permission_requested(seq: i64, id: &str) -> EventEnvelope {
        envelope(
            seq,
            AgentEventKind::PermissionRequested {
                permission_id: id.to_string(),
                task_id: None,
                tool_name: "shell".to_string(),
                reason: "needs approval".to_string(),
                tool_call_id: "call-1".to_string(),
                request: None,
            },
        )
    }

    fn permission_granted(seq: i64, id: &str, granted: bool) -> EventEnvelope {
        envelope(
            seq,
            AgentEventKind::PermissionGranted {
                permission_id: id.to_string(),
                granted,
            },
        )
    }

    fn states(
        translator: &mut AcpLiveEventTranslator,
        events: &[EventEnvelope],
    ) -> Vec<serde_json::Value> {
        events
            .iter()
            .filter_map(|event| translator.translate_state_update(event))
            .map(|update| serde_json::to_value(update).unwrap())
            .collect()
    }

    /// A durable event stamped `timestamp` (whole seconds).
    fn envelope_at(seq: i64, timestamp: i64, kind: AgentEventKind) -> EventEnvelope {
        EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: format!("evt-{seq}"),
            stream_seq: seq,
            timestamp,
            session_id: "s-1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind,
        })
    }

    #[test]
    fn state_updates_carry_the_host_time_of_the_event() {
        let mut translator = AcpLiveEventTranslator::new();
        let started = envelope_at(
            1,
            100,
            AgentEventKind::RunStarted {
                run_id: "r1".into(),
                origin: "interactive".into(),
            },
        );
        let waiting = envelope_at(
            2,
            101,
            AgentEventKind::PermissionRequested {
                permission_id: "p1".into(),
                task_id: None,
                tool_name: "shell".into(),
                reason: "needs approval".into(),
                tool_call_id: "call-1".into(),
                request: None,
            },
        );
        let granted = envelope_at(
            3,
            103,
            AgentEventKind::PermissionGranted {
                permission_id: "p1".into(),
                granted: true,
            },
        );
        let done = envelope_at(
            4,
            110,
            AgentEventKind::RunCompleted {
                run_id: "r1".into(),
                outcome: "completed".into(),
                stop_type: None,
                reason: None,
            },
        );
        let at: Vec<Option<i64>> = [started, waiting, granted, done]
            .iter()
            .map(|event| {
                translator
                    .translate_state_update(event)
                    .and_then(|u| u.at_ms)
            })
            .collect();
        assert_eq!(
            at,
            [Some(100_000), Some(101_000), Some(103_000), Some(110_000)]
        );
        // The sync after a load has no host time of its own.
        translator.seed_run_state("s-1", Some("r2".into()), false);
        let current = translator.current_state_update("s-1").expect("running");
        assert_eq!(current.at_ms, None);
    }

    #[test]
    fn prompted_run_reports_running_and_idle() {
        let mut translator = AcpLiveEventTranslator::new();
        let updates = states(
            &mut translator,
            &[
                run_started(1, "r1", "interactive"),
                envelope(
                    2,
                    AgentEventKind::PromptReceived {
                        slash_command: None,
                        content: "hi".to_string(),
                        message_id: Some("m1".to_string()),
                    },
                ),
                run_completed(3, "r1"),
            ],
        );
        assert_eq!(
            updates,
            [
                serde_json::json!({
                    "sessionId": "s-1", "state": "running", "runId": "r1", "atMs": 0
                }),
                serde_json::json!({
                    "sessionId": "s-1", "state": "idle", "runId": "r1",
                    "stopReason": "end_turn", "atMs": 0
                }),
            ]
        );
        assert_eq!(translator.current_state_update("s-1"), None);
    }

    #[test]
    fn scheduled_run_is_reported() {
        let mut translator = AcpLiveEventTranslator::new();
        let updates = states(
            &mut translator,
            &[
                run_started(1, "r-sched", "scheduled"),
                run_completed(2, "r-sched"),
            ],
        );
        let states: Vec<_> = updates
            .iter()
            .map(|u| u["state"].as_str().unwrap())
            .collect();
        assert_eq!(states, ["running", "idle"]);
        assert!(updates.iter().all(|u| u["runId"] == "r-sched"));
    }

    #[test]
    fn waiting_for_permission() {
        let mut translator = AcpLiveEventTranslator::new();
        let updates = states(
            &mut translator,
            &[
                run_started(1, "r1", "interactive"),
                permission_requested(2, "p1"),
                permission_granted(3, "p1", true),
            ],
        );
        let kinds: Vec<_> = updates
            .iter()
            .map(|u| u["state"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["running", "requires_action", "running"]);
        assert!(updates.iter().all(|u| u["runId"] == "r1"));
    }

    #[test]
    fn overlapping_waits_resolve_to_running_once() {
        let mut translator = AcpLiveEventTranslator::new();
        let updates = states(
            &mut translator,
            &[
                run_started(1, "r1", "interactive"),
                permission_requested(2, "p1"),
                permission_requested(3, "p2"),
                permission_granted(4, "p1", false),
                permission_granted(5, "p2", true),
            ],
        );
        let kinds: Vec<_> = updates
            .iter()
            .map(|u| u["state"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["running", "requires_action", "running"]);
    }

    #[test]
    fn short_run_is_not_coalesced() {
        // Both transitions arrive before anything reads them: the translator
        // still yields one update per transition, in order.
        let mut translator = AcpLiveEventTranslator::new();
        let updates = states(
            &mut translator,
            &[run_started(1, "r1", "interactive"), run_completed(2, "r1")],
        );
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0]["state"], "running");
        assert_eq!(updates[1]["state"], "idle");
    }

    #[test]
    fn cancelled_and_stopped_runs_map_their_stop_reason() {
        let mut translator = AcpLiveEventTranslator::new();
        let cancelled = |run_id: &str, seq| {
            envelope(
                seq,
                AgentEventKind::RunCompleted {
                    run_id: run_id.to_string(),
                    outcome: "cancelled".to_string(),
                    stop_type: None,
                    reason: None,
                },
            )
        };
        let updates = states(
            &mut translator,
            &[run_started(1, "r1", "interactive"), cancelled("r1", 2)],
        );
        assert_eq!(updates[1]["stopReason"], "cancelled");
    }

    // ── Run identity on updates ────────────────────────────────────────────

    fn run_id_of(update: &SessionUpdate) -> Option<String> {
        let meta = match update {
            SessionUpdate::UserMessageChunk(chunk)
            | SessionUpdate::AgentMessageChunk(chunk)
            | SessionUpdate::AgentThoughtChunk(chunk) => chunk.meta.clone(),
            SessionUpdate::ToolCall(call) => call.meta.clone(),
            SessionUpdate::ToolCallUpdate(call) => call.meta.clone(),
            SessionUpdate::CompactionUpdate(update) => match &update.meta {
                MaybeUndefined::Value(meta) => Some(meta.clone()),
                _ => None,
            },
            _ => None,
        }?;
        meta.get("querymt")?
            .get("runId")?
            .as_str()
            .map(str::to_owned)
    }

    fn run_events() -> Vec<EventEnvelope> {
        vec![
            run_started(1, "r1", "interactive"),
            envelope(
                2,
                AgentEventKind::PromptReceived {
                    slash_command: None,
                    content: "go".to_string(),
                    message_id: Some("u1".to_string()),
                },
            ),
            envelope(
                3,
                AgentEventKind::AssistantContentDelta {
                    content: "working".to_string(),
                    message_id: "a1".to_string(),
                },
            ),
            envelope(
                4,
                AgentEventKind::ToolCallStart {
                    tool_call_id: "t1".to_string(),
                    tool_name: "shell".to_string(),
                    arguments: "{}".to_string(),
                },
            ),
            envelope(
                5,
                AgentEventKind::ToolCallEnd {
                    tool_call_id: "t1".to_string(),
                    tool_name: "shell".to_string(),
                    result: "ok".to_string(),
                    is_error: false,
                    image_preview: None,
                },
            ),
            run_completed(6, "r1"),
        ]
    }

    #[test]
    fn live_updates_carry_the_run_id() {
        let mut translator = AcpLiveEventTranslator::new();
        let mut updates = Vec::new();
        for event in run_events() {
            translator.translate_state_update(&event);
            updates.extend(translator.translate_updates(&event));
        }
        // user message, assistant chunk, tool call, tool call update
        assert_eq!(updates.len(), 4);
        for update in &updates {
            assert_eq!(run_id_of(update).as_deref(), Some("r1"), "{update:?}");
        }
    }

    #[test]
    fn live_updates_outside_a_run_carry_no_run_id() {
        let mut translator = AcpLiveEventTranslator::new();
        let events = run_events();
        for event in &events {
            translator.translate_state_update(event);
            translator.translate_updates(event);
        }
        let after = envelope(
            7,
            AgentEventKind::PromptReceived {
                slash_command: None,
                content: "later".to_string(),
                message_id: Some("u2".to_string()),
            },
        );
        translator.translate_state_update(&after);
        let updates = translator.translate_updates(&after);
        assert_eq!(updates.len(), 1);
        assert_eq!(run_id_of(&updates[0]), None);
    }

    #[test]
    fn existing_querymt_meta_keys_survive_the_run_id() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_state_update(&run_started(1, "r1", "interactive"));
        let thought = envelope(
            2,
            AgentEventKind::AssistantThinkingDelta {
                content: "hm".to_string(),
                message_id: "a1".to_string(),
                part_id: Some("p1".to_string()),
            },
        );
        let updates = translator.translate_updates(&thought);
        let SessionUpdate::AgentThoughtChunk(chunk) = &updates[0] else {
            panic!("expected thought chunk");
        };
        let namespace = chunk.meta.as_ref().unwrap().get("querymt").unwrap();
        assert_eq!(namespace["reasoning_part_id"], "p1");
        assert_eq!(namespace["runId"], "r1");
    }

    #[test]
    fn replay_carries_the_same_run_id() {
        let events = vec![
            agent_event(
                1,
                AgentEventKind::RunStarted {
                    run_id: "r1".to_string(),
                    origin: "interactive".to_string(),
                },
            ),
            agent_event(
                2,
                AgentEventKind::PromptReceived {
                    slash_command: None,
                    content: "go".to_string(),
                    message_id: Some("u1".to_string()),
                },
            ),
            agent_event(
                3,
                AgentEventKind::ToolCallStart {
                    tool_call_id: "t1".to_string(),
                    tool_name: "shell".to_string(),
                    arguments: "{}".to_string(),
                },
            ),
            agent_event(
                4,
                AgentEventKind::ToolCallEnd {
                    tool_call_id: "t1".to_string(),
                    tool_name: "shell".to_string(),
                    result: "ok".to_string(),
                    is_error: false,
                    image_preview: None,
                },
            ),
            agent_event(
                5,
                AgentEventKind::RunCompleted {
                    run_id: "r1".to_string(),
                    outcome: "completed".to_string(),
                    stop_type: None,
                    reason: None,
                },
            ),
            agent_event(
                6,
                AgentEventKind::RunStarted {
                    run_id: "r2".to_string(),
                    origin: "interactive".to_string(),
                },
            ),
            agent_event(
                7,
                AgentEventKind::PromptReceived {
                    slash_command: None,
                    content: "again".to_string(),
                    message_id: Some("u2".to_string()),
                },
            ),
        ];
        let updates = replay_updates(events, plan_ops());
        let ids: Vec<Option<String>> = updates
            .iter()
            .filter(|update| {
                matches!(
                    update,
                    SessionUpdate::UserMessageChunk(_)
                        | SessionUpdate::ToolCall(_)
                        | SessionUpdate::ToolCallUpdate(_)
                )
            })
            .map(run_id_of)
            .collect();
        let expected = |id: &str| Some(id.to_string());
        assert_eq!(
            ids,
            [
                expected("r1"),
                expected("r1"),
                expected("r1"),
                expected("r2")
            ]
        );
    }

    #[test]
    fn steering_prompt_joins_the_running_run() {
        let mut translator = AcpLiveEventTranslator::new();
        translator.translate_state_update(&run_started(1, "r1", "interactive"));
        let steering = envelope(
            2,
            AgentEventKind::UserPromptBlock {
                slash_command: None,
                message_id: "steer-1".to_string(),
                client_prompt_id: None,
                block: ContentBlock::Text(TextContent::new("also do x")),
            },
        );
        translator.translate_state_update(&steering);
        let updates = translator.translate_updates(&steering);
        assert_eq!(updates.len(), 1);
        assert!(matches!(updates[0], SessionUpdate::UserMessageChunk(_)));
        assert_eq!(run_id_of(&updates[0]).as_deref(), Some("r1"));
    }

    #[test]
    fn current_state_reflects_a_run_in_progress() {
        let mut translator = AcpLiveEventTranslator::new();
        states(
            &mut translator,
            &[
                run_started(1, "r1", "interactive"),
                permission_requested(2, "p1"),
            ],
        );
        let current = translator.current_state_update("s-1").unwrap();
        assert_eq!(current.run_id, "r1");
        assert_eq!(
            current.state,
            querymt_agent_protocol_types::session::state_update::SessionRunState::RequiresAction
        );
        assert_eq!(translator.current_run_id("s-1"), Some("r1"));
    }
}
