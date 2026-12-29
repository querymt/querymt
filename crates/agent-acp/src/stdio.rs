//! SDK-based stdio server with bidirectional client bridge.
//!
//! This module implements the full bidirectional communication pattern:
//! - Client → Agent: via `AgentSideConnection` calling `Agent` trait methods
//! - Agent → Client: via channel bridge forwarding to `AgentSideConnection` as `Client`
//!
//! ## Architecture
//!
//! ```text
//! ┌─────────────────────┐         ┌─────────────────────────────────────┐
//! │   ACP Connection    │◄────────│             Bridge Task             │
//! │  - Client requests  │         │  - Receives ClientBridgeMessage    │
//! │  - Agent responses  │         │  - Uses ACP-managed spawned tasks  │
//! └──────────┬──────────┘         └──────────────────▲──────────────────┘
//!            │                                        │
//!            │ calls Agent                            │ mpsc::channel
//!            ▼                                        │
//! ┌─────────────────────┐                ┌─────────────┴─────────────┐
//! │  ApcAgentAdapter    │───────────────►│ QueryMTAgent (Send+Sync) │
//! └─────────────────────┘                │ - Holds bridge sender    │
//!                                        └───────────────────────────┘
//! ```

use crate::native_mcp::driver::NativeMcpDriver;
use crate::native_mcp::stdio_transport::NativeStdioTransport;
use crate::shared::{
    AcpLiveEventTranslator, QMT_NOTIFICATION_DELEGATION_UPDATE, QMT_NOTIFICATION_INPUT_STATE,
    convert_elicitation_response, create_elicitation_request, input_state_from_event,
};
use crate::shutdown;
use agent_client_protocol as acp;
use agent_client_protocol::v1::ConnectionTo;
use querymt_agent_kernel::acp::client_bridge::{
    ClientBridgeMessage, ClientBridgeSender, NotificationForwardingState,
};
use querymt_agent_kernel::acp::protocol::{
    AgentRequest, AuthenticateRequest, CancelNotification, ClientNotification, ClientRequest,
    CloseSessionRequest, DeleteSessionRequest, ExtRequest, ForkSessionRequest, InitializeRequest,
    ListSessionsRequest, LoadSessionRequest, LoadSessionResponse, NewSessionRequest, PromptRequest,
    ResumeSessionRequest, SessionId, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionModeRequest, SetSessionModelRequest,
};
use querymt_agent_kernel::agent::native_mcp::NativeMcpScope;
use querymt_agent_kernel::send_agent::SendAgent;
use querymt_agent_services::event_fanout::EventFanout;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, info_span};
use tracing_opentelemetry::OpenTelemetrySpanExt;

/// Result of the native ACP session/load core and history replay preparation.
#[derive(Debug)]
pub struct AcpSessionLoadOutcome {
    pub response: LoadSessionResponse,
    pub notifications: Vec<SessionNotification>,
    pub event_count: usize,
    /// The last event the answer (snapshot or replay) contains.
    #[doc(hidden)]
    pub cut: Option<crate::delivery::LoadCut>,
    /// The response's snapshot, read once for the cut and the translator seed.
    pub(crate) snapshot: Option<crate::snapshot_view::LoadSnapshotView>,
}

fn stored_user_prompt_blocks(
    records: Vec<querymt_agent_kernel::session::load_snapshot::UserPromptRecord>,
) -> HashMap<String, Vec<querymt_agent_kernel::acp::protocol::ContentBlock>> {
    records
        .into_iter()
        .map(|record| (record.message_id, record.blocks))
        .collect()
}

fn session_load_span(req: &LoadSessionRequest) -> tracing::Span {
    let session_id = req.session_id.to_string();
    let span = info_span!(
        "acp.load_session",
        rpc.system.name = "jsonrpc",
        rpc.method = "session/load",
        session.id = %session_id,
        session.load.event_count = tracing::field::Empty,
        session.load.replay_notification_count = tracing::field::Empty,
    );
    if let Some(meta) = req.meta.as_ref()
        && let Some(parent) =
            querymt_agent_kernel::acp::trace_context::extract_acp_trace_context_from_meta(meta)
    {
        let _ = span.set_parent(parent);
    }

    span
}

/// Journal events and stored prompt blocks of a local session that has no
/// loaded actor. `None` when the session is not stored on this node.
async fn actorless_replay_sources(
    agent: &querymt_agent_kernel::agent::AgentRuntime,
    session_id: &str,
) -> Result<
    Option<(
        Vec<querymt_agent_core::events::AgentEvent>,
        HashMap<String, Vec<querymt_agent_kernel::acp::protocol::ContentBlock>>,
    )>,
    acp::Error,
> {
    let internal = |what: &str, err: &dyn std::fmt::Display| {
        tracing::warn!(session.id = %session_id, error = %err, "failed to load actor-less ACP replay {what}");
        acp::Error::internal_error().data(serde_json::json!({
            "message": format!("Failed to replay session {what}: {err}"),
            "sessionId": session_id,
        }))
    };
    let stored = agent
        .config
        .storage
        .session_store()
        .get_session(session_id)
        .await
        .map_err(|err| internal("lookup", &err))?;
    if stored.is_none() {
        return Ok(None);
    }
    // The hosting runtime owns the journal this session's events went to.
    let config = agent
        .hosting_config(session_id)
        .await
        .unwrap_or_else(|| agent.config.clone());
    let events = config
        .event_sink
        .journal()
        .load_session_stream(session_id, None, None)
        .instrument(info_span!("session.event_stream.load", session.id = %session_id))
        .await
        .map_err(|err| internal("events", &err))?
        .into_iter()
        .map(querymt_agent_core::events::AgentEvent::from)
        .collect();
    let history = config
        .provider
        .history_store()
        .get_user_prompts(session_id, None)
        .instrument(info_span!("session.history.load", session.id = %session_id))
        .await
        .map_err(|err| internal("history", &err))?;
    Ok(Some((events, stored_user_prompt_blocks(history))))
}

#[doc(hidden)]
pub async fn replay_loaded_session(
    agent: &querymt_agent_kernel::agent::AgentRuntime,
    session_id: &str,
    capabilities: &crate::shared::AcpSessionUpdateCapabilities,
) -> Result<(Vec<SessionNotification>, usize), acp::Error> {
    replay_loaded_session_with_cut(agent, session_id, capabilities)
        .await
        .map(|(notifications, event_count, _)| (notifications, event_count))
}

/// [`replay_loaded_session`] that also reports the last event it replays.
#[doc(hidden)]
pub async fn replay_loaded_session_with_cut(
    agent: &querymt_agent_kernel::agent::AgentRuntime,
    session_id: &str,
    capabilities: &crate::shared::AcpSessionUpdateCapabilities,
) -> Result<(Vec<SessionNotification>, usize, crate::delivery::LoadCut), acp::Error> {
    // Profile-bound sessions live in their owning runtime's registry.
    let session_ref = agent.owned_session_ref(session_id).await;
    let session_ref_missing = session_ref.is_none();
    let (events, prompt_blocks) = match session_ref {
        Some(session_ref) => {
            match crate::shared::session_events(agent, session_id, &session_ref)
                .instrument(info_span!("session.event_stream.load", session.id = %session_id))
                .await
            {
                Ok(events) => {
                    let history = session_ref
                    .get_user_prompts(None)
                    .instrument(info_span!("session.history.load", session.id = %session_id))
                    .await
                    .map_err(|err| {
                        tracing::warn!(session.id = %session_id, error = %err, "failed to load ACP replay history");
                        acp::Error::internal_error().data(serde_json::json!({
                            "message": format!("Failed to replay session history: {err}"),
                            "sessionId": session_id,
                        }))
                    })?;
                    (events, stored_user_prompt_blocks(history))
                }
                Err(err) => {
                    tracing::warn!(session.id = %session_id, error = %err, "failed to load ACP replay events");
                    return Err(err);
                }
            }
        }
        // A read-only previous owner has no actor: read the journal and the
        // history store directly, as the actor handlers do.
        // Only a read-only session (transferred owner, archived workspace) may
        // replay without an actor; for any other session a missing ref is a
        // real materialization bug.
        None => {
            let sources = if agent
                .session_materializer
                .read_only_reason(session_id)
                .await?
                .is_some()
            {
                actorless_replay_sources(agent, session_id).await?
            } else {
                None
            };
            match sources {
                Some(sources) => sources,
                None => {
                    tracing::warn!(session.id = %session_id, "loaded session has no runtime ref for ACP replay");
                    return Err(acp::Error::internal_error().data(serde_json::json!({
                        "message": "Loaded session has no runtime ref for ACP replay",
                        "sessionId": session_id,
                    })));
                }
            }
        }
    };
    let actorless = session_ref_missing;
    let event_count = events.len();
    let cut = crate::delivery::LoadCut::from_events(&events);
    let title = if events.iter().any(|event| {
        matches!(
            event.kind,
            querymt_agent_core::events::AgentEventKind::SessionMetadataUpdated { .. }
        )
    }) {
        let owner = agent.bound_session_handle(session_id).await?;
        let local = owner.as_ref().map_or(agent, |(handle, _)| handle.as_ref());
        local.persisted_session_title(session_id).await?
    } else {
        None
    };
    let mut notifications = async {
        crate::shared::replay_agent_events_with_title(
            session_id,
            events,
            &prompt_blocks,
            *capabilities,
            title,
        )
    }
    .instrument(info_span!("acp.replay.translate", session.id = %session_id))
    .await;
    if actorless {
        // No actor means no live configuration to report.
        return Ok((notifications, event_count, cut));
    }
    // Historical events do not carry profile selectors. Replay the owner's full
    // current configuration, not a partial historical replacement.
    let options = agent
        .session_config_options(
            Some(session_id),
            querymt_agent_kernel::agent::core::AgentMode::Build,
            None,
        )
        .await?;
    notifications.retain(|notification| {
        !matches!(notification.update, SessionUpdate::ConfigOptionUpdate(_))
    });
    let config_index = notifications
        .iter()
        .position(|notification| matches!(notification.update, SessionUpdate::CurrentModeUpdate(_)))
        .map_or(0, |index| index + 1);
    notifications.insert(
        config_index,
        SessionNotification::new(
            SessionId::from(session_id.to_string()),
            SessionUpdate::ConfigOptionUpdate(
                querymt_agent_kernel::acp::protocol::ConfigOptionUpdate::new(options),
            ),
        ),
    );
    Ok((notifications, event_count, cut))
}

async fn prepare_session_load(
    agent: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
    session_id: &str,
    mut response: LoadSessionResponse,
    capabilities: &crate::shared::AcpSessionUpdateCapabilities,
    preferences: &crate::shared::AcpSessionLoadPreferences,
) -> Result<AcpSessionLoadOutcome, acp::Error> {
    // The snapshot carries the session's cursors only for a client that
    // advertised them.
    crate::shared::scope_load_cursor_updates(response.meta.as_mut(), *capabilities);
    let snapshot = crate::snapshot_view::LoadSnapshotView::from_meta(response.meta.as_ref());
    // Snapshot-capable clients hydrate history from the load-response snapshot.
    // Skipping replay here also avoids the redundant event-stream and message
    // reads that only exist to produce historical notifications.
    let (notifications, event_count, cut) = if preferences.replays_history() {
        let (notifications, event_count, cut) =
            replay_loaded_session_with_cut(agent.as_ref(), session_id, capabilities).await?;
        (notifications, event_count, Some(cut))
    } else {
        (
            Vec::new(),
            0,
            snapshot.as_ref().map(|snapshot| snapshot.cut),
        )
    };
    tracing::Span::current().record("session.load.event_count", event_count as i64);
    tracing::Span::current().record(
        "session.load.replay_notification_count",
        notifications.len() as i64,
    );
    Ok(AcpSessionLoadOutcome {
        response,
        notifications,
        event_count,
        cut,
        snapshot,
    })
}

/// Execute the same load and replay preparation used by the native ACP stdio route.
pub async fn load_session_with_replay(
    agent: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
    req: LoadSessionRequest,
) -> Result<AcpSessionLoadOutcome, acp::Error> {
    let span = session_load_span(&req);
    async {
        let session_id = req.session_id.to_string();
        let response = agent.load_session(req).await?;
        prepare_session_load(
            agent,
            &session_id,
            response,
            &crate::shared::AcpSessionUpdateCapabilities::default(),
            &crate::shared::AcpSessionLoadPreferences::default(),
        )
        .await
    }
    .instrument(span)
    .await
}

async fn advertise_available_commands(
    agent: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
    bridge_sender: &ClientBridgeSender,
    session_id: &str,
) {
    let Some(notification) = agent.available_slash_commands(session_id).await else {
        return;
    };
    if let Err(e) = bridge_sender.notify(notification).await {
        log::debug!("Failed to advertise slash commands for session {session_id}: {e}");
    }
}

#[cfg(test)]
type ReplayBarrier = Arc<dyn Fn(&str, &crate::delivery::ConnectionDelivery) + Send + Sync>;

struct StdioLoadContext<'a> {
    delivery: &'a Arc<crate::delivery::ConnectionDelivery>,
    translator: &'a Arc<Mutex<AcpLiveEventTranslator>>,
    session_load: &'a Mutex<crate::shared::AcpSessionLoadPreferences>,
    #[cfg(test)]
    replay_barrier: Option<&'a ReplayBarrier>,
}

async fn load_session_and_enqueue_replay(
    agent: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
    bridge_sender: &ClientBridgeSender,
    req: LoadSessionRequest,
    context: StdioLoadContext<'_>,
    scope: Option<&NativeMcpScope>,
) -> Result<
    (
        LoadSessionResponse,
        crate::delivery::LoadHold,
        Option<crate::delivery::LoadCut>,
    ),
    acp::Error,
> {
    let StdioLoadContext {
        delivery,
        translator,
        session_load,
        #[cfg(test)]
        replay_barrier,
    } = context;
    let span = session_load_span(&req);
    async {
        let capabilities = {
            let translator = translator
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            translator.capabilities()
        };
        let preferences = {
            *session_load
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        };
        let session_id = req.session_id.to_string();
        // Hold a running session's updates across its load cut. A cold native
        // setup can wait on discovery before it has an actor or replay to hold.
        let cold_native = scope.is_some()
            && req.mcp_servers.iter().any(|server| {
                matches!(
                    server,
                    querymt_agent_kernel::acp::protocol::McpServer::Acp(_)
                )
            })
            && !agent.session_has_actor(&session_id).await;
        let hold = (!cold_native).then(|| delivery.begin_load(&session_id));
        let response = agent
            .load_session_scoped(req, scope)
            .instrument(info_span!("agent.session_load", session.id = %session_id))
            .await?;
        let hold = hold.unwrap_or_else(|| delivery.begin_load(&session_id));
        let outcome =
            prepare_session_load(agent, &session_id, response, &capabilities, &preferences).await?;
        let recovered = crate::shared::seed_translator_from_load(
            Some(agent.as_ref()),
            &session_id,
            &outcome.response,
            outcome.snapshot.as_ref(),
            translator,
        )
        .await;
        let enqueue_span = info_span!(
            "acp.replay.enqueue",
            event_count = outcome.event_count,
            notification_count = outcome.notifications.len(),
        );
        async {
            for notification in outcome.notifications {
                bridge_sender.notify(notification).await?;
            }
            crate::shared::send_recovered_delegations(bridge_sender, recovered).await?;
            bridge_sender
                .flush()
                .instrument(info_span!("acp.replay.flush"))
                .await?;
            Ok::<_, acp::Error>(())
        }
        .instrument(enqueue_span)
        .await?;
        #[cfg(test)]
        if let Some(barrier) = replay_barrier {
            barrier(&session_id, delivery);
        }
        // More live events than the connection can buffer arrived: answering
        // would leave a gap, so the load fails and can be retried.
        hold.check().map_err(|_| {
            acp::Error::internal_error().data(serde_json::json!({
                "message": "Too many live events arrived while loading the session; retry the load",
                "sessionId": session_id,
            }))
        })?;
        Ok((outcome.response, hold, outcome.cut))
    }
    .instrument(span)
    .await
}

/// Run one client extension request against the agent and return its JSON
/// result.
///
/// ACP keeps the leading `_` of an extension method (`_querymt/models`), while
/// the agent's `ext_method` handler matches the bare name (`querymt/models`):
/// normalize first, as the WebSocket dispatcher does, or every QueryMT
/// extension method fails with "Method not found".
///
/// Question recovery needs the per-connection registry that only the
/// WebSocket server keeps, so it is denied here exactly as a WebSocket
/// connection without a registry would.
#[doc(hidden)]
pub async fn call_ext_method<A: SendAgent + ?Sized>(
    agent: &A,
    req: ExtRequest,
) -> Result<serde_json::Value, acp::Error> {
    use crate::elicitation_recovery::{
        ELICITATION_RECOVERY_ATTACH_METHOD, ELICITATION_RECOVERY_LIST_PENDING_METHOD,
        ElicitationRecoveryDenialReason, elicitation_recovery_denied,
    };
    let req = crate::shared::normalize_querymt_ext_request(req);
    if matches!(
        req.method.as_ref(),
        ELICITATION_RECOVERY_LIST_PENDING_METHOD | ELICITATION_RECOVERY_ATTACH_METHOD
    ) {
        return Err(elicitation_recovery_denied(
            ElicitationRecoveryDenialReason::InsecureTransport,
        ));
    }
    let response = agent.ext_method(req).await?;
    serde_json::from_str(response.0.get())
        .map_err(|e| acp::Error::internal_error().data(e.to_string()))
}

fn agent_ext_request(
    method: &'static str,
    params: impl serde::Serialize,
) -> Result<AgentRequest, acp::Error> {
    let params_json = serde_json::to_string(&params).map_err(acp::Error::into_internal_error)?;
    let raw_value = serde_json::value::RawValue::from_string(params_json)
        .map_err(acp::Error::into_internal_error)?;
    Ok(AgentRequest::ExtMethodRequest(ExtRequest::new(
        method,
        Arc::from(raw_value),
    )))
}

/// Run the client bridge task for the active ACP connection.
///
/// This task receives messages from agent tasks via an mpsc channel and forwards
/// them through the connection. Long-lived response waits use `ConnectionTo::spawn`
/// so the bridge can continue handling other messages.
///
/// # Message Handling
///
/// - **Notification**: Fire-and-forget, just call `connection.session_notification()`
/// - **RequestPermission**: Request-response, send result back via oneshot channel
async fn run_bridge_task(
    mut rx: mpsc::Receiver<ClientBridgeMessage>,
    connection: ConnectionTo<acp::Client>,
) {
    log::info!("Client bridge task started");
    let mut notification_forwarding = NotificationForwardingState::default();

    // The connection future (`connect_with`) runs until this task returns;
    // the library does not end it when the client goes away. So stop when
    // stdin reaches EOF (the client quit, or closed the pipe) or the
    // connection ends otherwise. Without this, `qmtcode --acp` outlives the
    // app that started it.
    let incoming_closed = connection.incoming_closed();
    let terminated = connection.terminated();
    tokio::pin!(incoming_closed, terminated);

    loop {
        let msg = tokio::select! {
            msg = rx.recv() => match msg {
                Some(msg) => msg,
                None => break,
            },
            () = &mut incoming_closed => {
                log::info!("Client closed stdin; ending the ACP stdio connection");
                break;
            }
            termination = &mut terminated => {
                log::info!("ACP stdio connection terminated: {termination:?}");
                break;
            }
        };
        match msg {
            ClientBridgeMessage::Notification(notif) => {
                let _span = info_span!("acp.notification").entered();
                log::debug!("Bridge: forwarding session notification");
                let result = connection.send_notification(notif);
                if let Err(e) = &result {
                    log::error!("Bridge: session_notification failed: {:?}", e);
                }
                notification_forwarding.record_result(result);
            }
            ClientBridgeMessage::Flush { response_tx } => {
                let _ = response_tx.send(notification_forwarding.take_flush_result());
            }
            ClientBridgeMessage::ExtNotification(notif) => {
                let _span = info_span!("acp.ext_notification").entered();
                log::debug!("Bridge: forwarding ext notification");
                if let Err(e) =
                    connection.send_notification(ClientNotification::ExtNotification(notif))
                {
                    log::error!("Bridge: ext_notification failed: {:?}", e);
                }
            }
            ClientBridgeMessage::RequestPermission {
                request,
                response_tx,
            } => {
                let _span = info_span!("acp.permission_request").entered();
                log::debug!("Bridge: forwarding permission request");
                let result = connection.send_request(request).block_task().await;

                if response_tx.send(result).is_err() {
                    log::error!("Bridge: failed to send permission response (receiver dropped)");
                }
            }
            ClientBridgeMessage::Elicit {
                elicitation_id,
                session_id,
                message,
                requested_schema,
                source,
                response_tx,
            } => {
                log::debug!(
                    "Bridge: forwarding native ACP elicitation request: {}",
                    elicitation_id
                );
                let task_connection = connection.clone();
                let response_tx = Arc::new(Mutex::new(Some(response_tx)));
                let task_response_tx = response_tx.clone();
                let spawn_result = connection.spawn(async move {
                    let result = match create_elicitation_request(
                        &elicitation_id,
                        session_id,
                        message,
                        requested_schema,
                        &source,
                    ) {
                        Ok(request) => task_connection
                            .send_request(request)
                            .block_task()
                            .await
                            .and_then(convert_elicitation_response),
                        Err(err) => Err(err),
                    };

                    let response_tx = task_response_tx
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .take();
                    if response_tx.is_some_and(|tx| tx.send(result).is_err()) {
                        log::error!(
                            "Bridge: failed to send elicitation response (receiver dropped)"
                        );
                    }
                    Ok(())
                });

                if let Err(err) = spawn_result {
                    let response_tx = response_tx
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .take();
                    if response_tx.is_some_and(|tx| tx.send(Err(err)).is_err()) {
                        log::error!(
                            "Bridge: failed to report elicitation task spawn failure (receiver dropped)"
                        );
                    }
                }
            }
            ClientBridgeMessage::WorkspaceQuery { query, response_tx } => {
                let _span = info_span!("acp.workspace_query").entered();
                log::debug!("Bridge: forwarding workspace query: {:?}", query);

                // Send a wire-form ACP extension request to the client.
                let result = match agent_ext_request("_workspace/query", &query) {
                    Ok(ext_req) => connection.send_request(ext_req).block_task().await,
                    Err(err) => Err(err),
                };

                let parsed = match result {
                    Ok(ext_resp) => serde_json::from_value(ext_resp).map_err(|e| {
                        acp::Error::internal_error()
                            .data(format!("Failed to parse workspace query response: {}", e))
                    }),
                    Err(e) => Err(e),
                };

                if response_tx.send(parsed).is_err() {
                    log::error!(
                        "Bridge: failed to send workspace query response (receiver dropped)"
                    );
                }
            }
        }
    }

    log::info!("Client bridge task ended (channel closed)");
}

/// Deliver one pending permission interaction to the stdio client as a
/// standard `session/request_permission` request.
///
/// Only an explicitly selected option resolves the interaction. A transport
/// error, a client-side `cancelled` outcome or a malformed answer leaves it
/// pending so it can be delivered again (never a grant, never a rejection).
async fn deliver_stdio_permission(
    agent: Arc<querymt_agent_kernel::agent::AgentRuntime>,
    bridge: ClientBridgeSender,
    session_id: String,
    permission_id: String,
    request: querymt_agent_kernel::acp::protocol::RequestPermissionRequest,
) {
    const CONNECTION_ID: &str = "stdio";
    let Some(claim) = querymt_agent_kernel::elicitation::claim_live_elicitation_delivery(
        agent.as_ref(),
        &session_id,
        &permission_id,
        CONNECTION_ID,
    )
    .await
    else {
        return;
    };
    let response = match bridge.request_permission(request).await {
        Ok(response) => response,
        Err(err) => {
            log::warn!(
                "Native ACP permission {permission_id} ended without an answer, staying pending: {err}"
            );
            return;
        }
    };
    let answer = match response.outcome {
        querymt_agent_kernel::acp::protocol::RequestPermissionOutcome::Selected(selected) => {
            querymt_agent_kernel::elicitation::ElicitationResponse::permission_selected(
                selected.option_id.0.as_ref(),
            )
        }
        _ => {
            log::debug!("Native ACP permission {permission_id} dismissed, staying pending");
            return;
        }
    };
    match querymt_agent_kernel::elicitation::resolve_claimed_elicitation(
        agent.as_ref(),
        &session_id,
        &permission_id,
        CONNECTION_ID,
        claim.delivery_generation,
        answer,
    )
    .await
    {
        Ok(querymt_agent_kernel::elicitation::ElicitationResolution::Resolved) => {}
        Ok(resolution) => log::warn!(
            "Permission answer not applied ({resolution:?}): session_id={session_id} permission_id={permission_id}"
        ),
        Err(error) => log::warn!(
            "Permission answer rejected, request stays pending: session_id={session_id} permission_id={permission_id} error={}",
            error.message
        ),
    }
}

/// Outcome of handling one live event in the stdio forwarder.
enum StdioFlow {
    /// The event was delivered to the client.
    Forwarded,
    /// The event produced nothing for this client.
    Skipped,
    /// The bridge is gone; stop forwarding.
    Stop,
}

/// Send one `querymt/session/stateUpdate` notification.
pub(crate) async fn notify_state_update(
    bridge: &ClientBridgeSender,
    update: &crate::shared::SessionStateUpdate,
) -> Result<(), acp::Error> {
    let params = serde_json::value::RawValue::from_string(
        serde_json::to_string(update).map_err(acp::Error::into_internal_error)?,
    )
    .map_err(acp::Error::into_internal_error)?;
    bridge
        .notify_ext(querymt_agent_kernel::acp::protocol::ExtNotification::new(
            crate::shared::SESSION_STATE_UPDATE_METHOD,
            Arc::from(params),
        ))
        .await
}

/// Handle one live event: elicitations, permissions and session updates.
#[expect(clippy::too_many_lines, reason = "baseline debt; split, do not copy")]
async fn forward_stdio_event(
    agent: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
    bridge: &ClientBridgeSender,
    forwarded_elicitations: &Arc<Mutex<HashSet<(String, String)>>>,
    translator: &Arc<Mutex<AcpLiveEventTranslator>>,
    event: &querymt_agent_core::events::EventEnvelope,
) -> StdioFlow {
    // Run state first: it is derived from every event (including the waits
    // handled below) and orders with the session updates of the same run.
    let state_update = translator
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .translate_state_update(event);
    if let Some(update) = state_update
        && let Err(error) = notify_state_update(bridge, &update).await
    {
        log::info!("Bridge closed, stopping forwarder: {}", error);
        return StdioFlow::Stop;
    }

    if let querymt_agent_core::events::AgentEventKind::ElicitationRequested {
        elicitation_id,
        session_id,
        message,
        requested_schema,
        source,
    } = event.kind()
    {
        let key = (session_id.clone(), elicitation_id.clone());
        let should_forward = forwarded_elicitations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key);
        if should_forward {
            let agent = agent.clone();
            let bridge = bridge.clone();
            let elicitation_id = elicitation_id.clone();
            let session_id = session_id.clone();
            let message = message.clone();
            let requested_schema = requested_schema.clone();
            let source = source.clone();
            tokio::spawn(async move {
                let response = match bridge
                    .elicit(
                        elicitation_id.clone(),
                        session_id.clone(),
                        message,
                        requested_schema,
                        source,
                    )
                    .await
                {
                    Ok(response) => response,
                    Err(err) => {
                        log::warn!(
                            "Native ACP elicitation {} ended without a user response: {}",
                            elicitation_id,
                            err
                        );
                        // Transport failure is not user cancellation. Leave the
                        // shared waiter available for an authorized re-delivery.
                        return;
                    }
                };

                match querymt_agent_kernel::elicitation::resolve_elicitation_from_connection(
                    &agent,
                    Some(&session_id),
                    &elicitation_id,
                    "stdio",
                    response,
                )
                .await
                {
                    Ok(querymt_agent_kernel::elicitation::ElicitationResolution::Resolved) => {
                        log::debug!(
                            "Elicitation response delivered: session_id={} elicitation_id={}",
                            session_id,
                            elicitation_id
                        );
                    }
                    Ok(resolution) => {
                        log::warn!(
                            "Elicitation response not applied ({:?}): session_id={} elicitation_id={}",
                            resolution,
                            session_id,
                            elicitation_id
                        );
                    }
                    Err(error) => {
                        log::warn!(
                            "Elicitation response rejected: session_id={} elicitation_id={} error={}",
                            session_id,
                            elicitation_id,
                            error.message
                        );
                    }
                }
            });
        }
        return StdioFlow::Skipped;
    }

    if let querymt_agent_core::events::AgentEventKind::PermissionRequested {
        permission_id,
        request: Some(request),
        ..
    } = event.kind()
    {
        let session_id = event.session_id().to_string();
        let key = (session_id.clone(), permission_id.clone());
        let should_forward = forwarded_elicitations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key);
        if should_forward {
            let agent = agent.clone();
            let bridge = bridge.clone();
            let permission_id = permission_id.clone();
            let request = request.clone();
            tokio::spawn(async move {
                deliver_stdio_permission(agent, bridge, session_id, permission_id, request).await;
            });
        }
        return StdioFlow::Skipped;
    }

    let input_state = input_state_from_event(event);
    let (delegation_update, session_updates) = {
        let mut translator = translator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let translated = translator.translate_event(event);
        (translated.delegation, translated.updates)
    };
    let result = if let querymt_agent_core::events::AgentEventKind::RuntimeChanged { runtime } =
        event.kind()
    {
        match serde_json::value::RawValue::from_string(
            serde_json::json!({
                "version": 1, "session_id": event.session_id(), "runtime": runtime
            })
            .to_string(),
        ) {
            Ok(params) => {
                bridge
                    .notify_ext(querymt_agent_kernel::acp::protocol::ExtNotification::new(
                        querymt_agent_protocol_types::names::QMT_NOTIFICATION_RUNTIME_CHANGED,
                        Arc::from(params),
                    ))
                    .await
            }
            Err(error) => Err(acp::Error::into_internal_error(error)),
        }
    } else if let querymt_agent_core::events::AgentEventKind::DelegateModelsChanged { revision } =
        event.kind()
    {
        let notification =
            crate::shared::delegate_models_changed_notification(event.session_id(), *revision);
        let params = serde_json::value::RawValue::from_string(notification["params"].to_string())
            .map(Arc::from)
            .map_err(acp::Error::into_internal_error);
        match params {
            Ok(params) => bridge
                .notify_ext(querymt_agent_kernel::acp::protocol::ExtNotification::new(
                    querymt_agent_protocol_types::names::QMT_NOTIFICATION_DELEGATE_MODELS_CHANGED,
                    params,
                ))
                .await,
            Err(error) => Err(error),
        }
    } else if let querymt_agent_core::events::AgentEventKind::McpServerAuthRequired {
        server_name,
        provider_id,
        error,
        kind,
    } = event.kind()
    {
        let notification = crate::shared::mcp_auth_required_notification(
            event.session_id(),
            server_name,
            provider_id,
            error.as_deref(),
            *kind,
        );
        match serde_json::value::RawValue::from_string(notification["params"].to_string()) {
            Ok(params) => {
                bridge
                    .notify_ext(querymt_agent_kernel::acp::protocol::ExtNotification::new(
                        querymt_agent_protocol_types::names::QMT_NOTIFICATION_MCP_AUTH_REQUIRED,
                        Arc::from(params),
                    ))
                    .await
            }
            Err(error) => Err(acp::Error::into_internal_error(error)),
        }
    } else if let querymt_agent_core::events::AgentEventKind::ToolsChanged = event.kind() {
        let notification = crate::shared::tools_changed_notification(event.session_id());
        match serde_json::value::RawValue::from_string(notification["params"].to_string()) {
            Ok(params) => {
                bridge
                    .notify_ext(querymt_agent_kernel::acp::protocol::ExtNotification::new(
                        querymt_agent_protocol_types::names::QMT_NOTIFICATION_TOOLS_CHANGED,
                        Arc::from(params),
                    ))
                    .await
            }
            Err(error) => Err(acp::Error::into_internal_error(error)),
        }
    } else if let Some(update) = input_state {
        let params = serde_json::value::RawValue::from_string(
            serde_json::to_string(&update).unwrap_or_else(|_| "null".to_string()),
        )
        .map(Arc::from)
        .map_err(acp::Error::into_internal_error);
        match params {
            Ok(params) => {
                bridge
                    .notify_ext(querymt_agent_kernel::acp::protocol::ExtNotification::new(
                        QMT_NOTIFICATION_INPUT_STATE,
                        params,
                    ))
                    .await
            }
            Err(err) => Err(err),
        }
    } else if let Some(update) = delegation_update {
        let params = serde_json::value::RawValue::from_string(
            serde_json::to_string(&update).unwrap_or_else(|_| "null".to_string()),
        )
        .map(Arc::from)
        .map_err(acp::Error::into_internal_error);
        let mut result = match params {
            Ok(params) => {
                bridge
                    .notify_ext(querymt_agent_kernel::acp::protocol::ExtNotification::new(
                        QMT_NOTIFICATION_DELEGATION_UPDATE,
                        params,
                    ))
                    .await
            }
            Err(err) => Err(err),
        };
        // The subagent update follows the extension notification, on the
        // parent session the delegation belongs to.
        for (session_id, update) in session_updates {
            if result.is_err() {
                break;
            }
            result = bridge
                .notify(SessionNotification::new(
                    SessionId::from(session_id),
                    update,
                ))
                .await;
        }
        result
    } else if !session_updates.is_empty() {
        let mut result = Ok(());
        for (session_id, update) in session_updates {
            result = bridge
                .notify(SessionNotification::new(
                    SessionId::from(session_id),
                    update,
                ))
                .await;
            if result.is_err() {
                break;
            }
        }
        result
    } else {
        return StdioFlow::Skipped;
    };

    if let Err(e) = result {
        log::info!("Bridge closed, stopping forwarder: {}", e);
        return StdioFlow::Stop;
    }

    StdioFlow::Forwarded
}

/// Handle admitted events in order. The delivered position of each event
/// advances once it was handled.
async fn forward_stdio_admitted(
    agent: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
    bridge: &ClientBridgeSender,
    forwarded_elicitations: &Arc<Mutex<HashSet<(String, String)>>>,
    translator: &Arc<Mutex<AcpLiveEventTranslator>>,
    delivery: &Arc<crate::delivery::ConnectionDelivery>,
    batch: Vec<crate::delivery::Admitted>,
    forwarded_count: &mut u64,
) -> bool {
    for admitted in batch {
        // A load in progress holds the event; a finished load's answer may
        // already contain it.
        let Some(admitted) = delivery.intercept(admitted) else {
            continue;
        };
        let crate::delivery::Admitted { event, guard } = admitted;
        let flow =
            forward_stdio_event(agent, bridge, forwarded_elicitations, translator, &event).await;
        drop(guard);
        match flow {
            StdioFlow::Stop => return false,
            StdioFlow::Skipped => {}
            StdioFlow::Forwarded => {
                *forwarded_count += 1;
                log::trace!(
                    "Forwarded event {} for session {}",
                    forwarded_count,
                    event.session_id()
                );
            }
        }
    }
    true
}

/// Deliver what finished loads held back: the current run state and the
/// in-flight text first, then the held events the load's answer does not
/// contain, in order.
async fn forward_stdio_released(
    agent: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
    bridge: &ClientBridgeSender,
    forwarded_elicitations: &Arc<Mutex<HashSet<(String, String)>>>,
    translator: &Arc<Mutex<AcpLiveEventTranslator>>,
    delivery: &Arc<crate::delivery::ConnectionDelivery>,
    forwarded_count: &mut u64,
) -> bool {
    for released in delivery.take_released() {
        let (state, updates) = translator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .released_load_prelude(&released.session_id, released.inflight.as_ref());
        if let Some(state) = state
            && notify_state_update(bridge, &state).await.is_err()
        {
            return false;
        }
        for update in updates {
            let notification =
                SessionNotification::new(SessionId::from(released.session_id.clone()), update);
            if bridge.notify(notification).await.is_err() {
                return false;
            }
        }
        if !forward_stdio_admitted(
            agent,
            bridge,
            forwarded_elicitations,
            translator,
            delivery,
            released.events,
            forwarded_count,
        )
        .await
        {
            return false;
        }
    }
    true
}

/// Forwards events from EventFanout to the client bridge.
///
/// This task subscribes to the EventFanout and forwards all events to the ACP client
/// via the bridge. Unlike the WebSocket server, this does not filter events by
/// session ownership because the SDK stdio server serves a single client (Zed).
///
/// The forwarder automatically stops when:
/// - The EventFanout is shut down (recv returns error)
/// - The bridge channel closes (notify returns error)
fn spawn_event_bridge_forwarder(
    event_fanout: Arc<EventFanout>,
    bridge: ClientBridgeSender,
    agent: Arc<querymt_agent_kernel::agent::AgentRuntime>,
    forwarded_elicitations: Arc<Mutex<HashSet<(String, String)>>>,
    translator: Arc<Mutex<AcpLiveEventTranslator>>,
    delivery: Arc<crate::delivery::ConnectionDelivery>,
    shutdown_tx: tokio::sync::mpsc::Sender<()>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        log::info!("Event bridge forwarder started");
        let mut events = event_fanout.subscribe();

        let mut forwarded_count = 0u64;

        loop {
            let received = tokio::select! {
                _ = delivery.released_load() => {
                    if forward_stdio_released(
                        &agent,
                        &bridge,
                        &forwarded_elicitations,
                        &translator,
                        &delivery,
                        &mut forwarded_count,
                    )
                    .await
                    {
                        continue;
                    }
                    break;
                }
                received = events.recv() => received,
            };
            match received {
                Ok(event) => {
                    let batch = delivery.admit(event).await;
                    if !forward_stdio_admitted(
                        &agent,
                        &bridge,
                        &forwarded_elicitations,
                        &translator,
                        &delivery,
                        batch,
                        &mut forwarded_count,
                    )
                    .await
                    {
                        log::info!(
                            "Bridge closed after forwarding {} events, stopping forwarder",
                            forwarded_count
                        );
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    log::info!(
                        "EventFanout closed after forwarding {} events, stopping forwarder",
                        forwarded_count
                    );
                    break;
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    log::warn!(
                        "Event forwarder lagged, skipped {} events (total forwarded: {})",
                        skipped,
                        forwarded_count
                    );
                    // Recover the missed durable events from the journal and
                    // keep forwarding; one lag must not drop session updates.
                    let recovered = delivery.recover_after_lag().await;
                    let keep_going = forward_stdio_admitted(
                        &agent,
                        &bridge,
                        &forwarded_elicitations,
                        &translator,
                        &delivery,
                        recovered,
                        &mut forwarded_count,
                    )
                    .await;
                    delivery.finish_lag_recovery();
                    if !keep_going {
                        break;
                    }
                    let ids = delivery.observed_sessions();
                    let (mut notifications, updates) = crate::shared::current_session_observations(
                        &agent,
                        &ids,
                        agent.config.event_sink.fanout(),
                    )
                    .await;
                    let stage_updates = translator
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .restore_delegation_observations(&updates);
                    notifications.extend(
                        updates
                            .into_iter()
                            .map(crate::shared::delegation_update_notification),
                    );
                    let mut closed = false;
                    for notification in notifications {
                        let Ok(notification) = serde_json::from_value::<
                            querymt_agent_kernel::acp::protocol::ExtNotification,
                        >(serde_json::json!({
                            "method": notification["method"], "params": notification["params"]
                        })) else {
                            continue;
                        };
                        if bridge.notify_ext(notification).await.is_err() {
                            closed = true;
                            break;
                        }
                    }
                    if closed {
                        break;
                    }
                    // A lagged stream also drops the ephemeral rewind hint;
                    // the stored plans say what the connection missed. The
                    // pre-child stages changed meanwhile go first.
                    let plans =
                        crate::shared::reconcile_session_plans(&agent, &ids, &translator).await;
                    for (session_id, update) in stage_updates.into_iter().chain(plans) {
                        if bridge
                            .notify(SessionNotification::new(
                                SessionId::from(session_id),
                                update,
                            ))
                            .await
                            .is_err()
                        {
                            closed = true;
                            break;
                        }
                    }
                    if closed {
                        break;
                    }
                }
            }
        }

        // Signal that this forwarder has stopped (for graceful shutdown coordination)
        let _ = shutdown_tx.send(()).await;
        log::info!(
            "Event bridge forwarder stopped (forwarded {} total events)",
            forwarded_count
        );
    })
}

async fn forward_mesh_access_updates(
    mut updates: tokio::sync::broadcast::Receiver<
        querymt_agent_kernel::acp::protocol::ExtNotification,
    >,
    bridge: ClientBridgeSender,
) {
    loop {
        match updates.recv().await {
            Ok(notification)
                if notification.method.as_ref()
                    == querymt_agent_protocol_types::names::QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED =>
            {
                if bridge.notify_ext(notification).await.is_err() {
                    break;
                }
            }
            Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// Run an ACP stdio server with a QueryMTAgent.
///
/// This is a convenience function for running QueryMTAgent over stdio with the ACP protocol.
/// It sets up the bidirectional bridge, configures the agent, and handles graceful shutdown.
///
/// # Example
///
/// ```rust,ignore
/// // `Agent` is defined in the `querymt-agent` facade crate.
/// use querymt_agent::api::Agent;
/// use querymt_agent::acp::serve_stdio;
///
/// #[tokio::main]
/// async fn main() -> anyhow::Result<()> {
///     let agent = Agent::builder()
///         .provider("anthropic", "claude-sonnet-4-20250514")
///         .cwd("/tmp")
///         .build()
///         .await?;
///     
///     serve_stdio(agent.inner()).await
/// }
/// ```
///
/// # Graceful Shutdown
///
/// The server handles SIGTERM and SIGINT (Ctrl+C) for graceful shutdown.
/// Current operations are allowed to complete before exit.
pub async fn serve_stdio(
    agent: Arc<querymt_agent_kernel::agent::AgentRuntime>,
) -> anyhow::Result<()> {
    serve_stdio_with_io(
        agent,
        tokio::io::stdin(),
        tokio::io::stdout(),
        #[cfg(test)]
        None,
    )
    .await
}

#[expect(clippy::too_many_lines, reason = "baseline debt; split, do not copy")]
async fn serve_stdio_with_io(
    agent: Arc<querymt_agent_kernel::agent::AgentRuntime>,
    reader: impl tokio::io::AsyncRead + Unpin + Send + 'static,
    writer: impl tokio::io::AsyncWrite + Unpin + Send + 'static,
    #[cfg(test)] replay_barrier: Option<ReplayBarrier>,
) -> anyhow::Result<()> {
    log::info!("Starting ACP stdio server for QueryMTAgent");

    // 1. Create the channel for agent→client communication
    let (tx, rx) = mpsc::channel::<ClientBridgeMessage>(100);
    let bridge_sender = ClientBridgeSender::new(tx);
    log::debug!("Created bridge channel");

    // 2. Set the bridge on the agent
    agent.set_bridge(bridge_sender.clone()).await;
    log::debug!("Set bridge on agent");

    // 3. Every member is built on the root's event stream, so the root's
    // fanout is the only source to forward.
    let event_fanout = agent.config.event_sink.fanout().clone();

    // 4. Create shutdown coordination channel
    let (shutdown_tx, mut shutdown_rx) = mpsc::channel::<()>(1);

    // 5. Spawn the event bridge forwarder
    let forwarded_elicitations = Arc::new(Mutex::new(HashSet::new()));
    let translator = Arc::new(Mutex::new(AcpLiveEventTranslator::new()));
    // One session-load preference per connection: parsed from the client's
    // advertised capabilities at initialize and consulted by session/load.
    let session_load = Arc::new(Mutex::new(
        crate::shared::AcpSessionLoadPreferences::default(),
    ));
    let session_load_forwarders = session_load.clone();
    // One delivery position per connection, shared by every forwarder: it
    // recovers lag/gaps from the journal and backs the prompt-response wait.
    let delivery = crate::delivery::ConnectionDelivery::new(
        Some(agent.config.event_sink.journal().clone()),
        tokio_util::sync::CancellationToken::new(),
    );
    let forwarder_handle = spawn_event_bridge_forwarder(
        event_fanout,
        bridge_sender.clone(),
        agent.clone(),
        forwarded_elicitations.clone(),
        translator.clone(),
        delivery.clone(),
        shutdown_tx,
    );
    log::info!("Spawned event forwarder");
    let mesh_access_forwarder = tokio::spawn(forward_mesh_access_updates(
        agent.subscribe_ext_notifications(),
        bridge_sender.clone(),
    ));
    // Plan changes of sessions this client does not follow (session list).
    let plans_announcer = tokio::spawn(crate::plans::announce_session_plans(
        agent.config.event_sink.fanout().subscribe(),
        tokio_util::sync::CancellationToken::new(),
        agent.config.storage.view_store(),
        {
            let bridge = bridge_sender.clone();
            move |notification| {
                let bridge = bridge.clone();
                async move {
                    bridge
                        .notify_ext(notification)
                        .await
                        .inspect_err(|error| {
                            tracing::warn!(%error, "failed to send the plansChanged notification");
                        })
                        .is_ok()
                }
            }
        },
    ));

    // The SDK handles duplex dispatch; the transport owns physical frame
    // admission, setup response ordering, and withdrawal before write.
    let lifetime = CancellationToken::new();
    let (transport, channel, link) = NativeStdioTransport::new(lifetime.clone());
    let native = Arc::new(OnceLock::<(Arc<NativeMcpDriver>, NativeMcpScope)>::new());
    let native_scope = {
        let native = native.clone();
        let link = link.clone();
        move || {
            if link.is_initialized() {
                native.get().map(|(_, scope)| scope.begin_setup()).unzip()
            } else {
                (None, None)
            }
        }
    };

    let serve_fut = acp::Agent
        .v1()
        .on_receive_request(
            {
                let agent = agent.clone();
                let translator = translator.clone();
                let session_load = session_load.clone();
                let native = native.clone();
                let lifetime = lifetime.clone();
                let link = link.clone();
                async move |req: InitializeRequest, responder, cx| {
                    let capabilities =
                        crate::shared::AcpSessionUpdateCapabilities::from_client_capabilities(
                            &req.client_capabilities,
                        );
                    let preferences =
                        crate::shared::AcpSessionLoadPreferences::from_client_capabilities(
                            &req.client_capabilities,
                        );
                    let mut result = agent.initialize(req).await;
                    if let Ok(response) = &mut result {
                        let (_, scope) = native.get_or_init(|| {
                            let driver = Arc::new(NativeMcpDriver::new(Arc::new(link.clone().bind(cx)), lifetime.clone()));
                            let scope = NativeMcpScope::new(driver.clone(), lifetime.clone());
                            (driver, scope)
                        });
                        if scope.is_live() {
                            crate::native_mcp::advertise_v1(response);
                        }
                    }
                    if result.is_ok()
                        && let Ok(mut translator) = translator.lock()
                    {
                        translator.set_capabilities(capabilities);
                    }
                    if result.is_ok()
                        && let Ok(mut current) = session_load.lock()
                    {
                        *current = preferences;
                    }
                    responder.respond_with_result(result)
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let agent = agent.clone();
                async move |req: AuthenticateRequest, responder, _cx| {
                    responder.respond_with_result(agent.authenticate(req).await)
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let agent = agent.clone();
                let bridge_sender = bridge_sender.clone();
                let translator = translator.clone();
                let native_scope = native_scope.clone();
                let link = link.clone();
                async move |req: NewSessionRequest, responder, cx| {
                    let agent = agent.clone();
                    let bridge_sender = bridge_sender.clone();
                    let translator = translator.clone();
                    let (scope, provisional) = native_scope();
                    let link = link.clone();
                    cx.spawn(async move {
                    let result = agent.new_session_scoped(req, scope.as_ref()).await;
                    if let Ok(response) = &result
                        && let Some(options) = response.config_options.as_ref() {
                        translator.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).seed_config_options(&response.session_id.to_string(), options);
                    }
                    let session_id = result.as_ref().ok().map(|r| r.session_id.to_string());
                    let send_result = link.respond_setup(&agent, session_id.as_deref(), responder, result, provisional).await;
                    if let Some(session_id) = session_id {
                        advertise_available_commands(&agent, &bridge_sender, &session_id).await;
                    }
                    send_result
                    })
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let agent = agent.clone();
                let delivery = delivery.clone();
                let bridge_sender = bridge_sender.clone();
                async move |req: PromptRequest, responder, cx| {
                    // Prompt execution can run for a long time, so spawn it and
                    // return immediately to keep ACP able to process cancel.
                    let agent = agent.clone();
                    let delivery = delivery.clone();
                    let bridge_sender = bridge_sender.clone();
                    let session_id = req.session_id.to_string();
                    cx.spawn(async move {
                        let result = agent.prompt(req).await.map(|mut response| {
                            let tip = crate::delivery::take_event_tip(&mut response);
                            (response, tip)
                        });
                        let result = match result {
                            Ok((response, Some(tip))) => {
                                // Hold the response until this connection has
                                // delivered the prompt's updates, then flush the
                                // bridge so they are on the wire first.
                                delivery.hold_response_for_updates(&session_id, tip).await;
                                if let Err(error) = bridge_sender.flush().await {
                                    log::warn!(
                                        "session {session_id}: bridge flush before prompt response failed: {error:?}"
                                    );
                                }
                                Ok(response)
                            }
                            Ok((response, None)) => Ok(response),
                            Err(error) => Err(error),
                        };
                        responder.respond_with_result(result)
                    })?;
                    Ok(())
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_notification(
            {
                let agent = agent.clone();
                async move |notif: CancelNotification, _cx| agent.cancel(notif).await
            },
            acp::on_receive_notification!(),
        )
        .on_receive_request(
            {
                let agent = agent.clone();
                let bridge_sender = bridge_sender.clone();
                let translator = translator.clone();
                let session_load = session_load_forwarders.clone();
                let delivery = delivery.clone();
                let native_scope = native_scope.clone();
                let link = link.clone();
                async move |req: LoadSessionRequest, responder, cx| {
                    let agent = agent.clone();
                    let bridge_sender = bridge_sender.clone();
                    let translator = translator.clone();
                    let session_load = session_load.clone();
                    let delivery = delivery.clone();
                    #[cfg(test)]
                    let replay_barrier = replay_barrier.clone();
                    let (scope, provisional) = native_scope();
                    let link = link.clone();
                    cx.spawn(async move {
                    let session_id = req.session_id.to_string();
                    let result = load_session_and_enqueue_replay(
                        &agent,
                        &bridge_sender,
                        req,
                        StdioLoadContext {
                            delivery: &delivery,
                            translator: &translator,
                            session_load: &session_load,
                            #[cfg(test)]
                            replay_barrier: replay_barrier.as_ref(),
                        },
                        scope.as_ref(),
                    )
                    .await;
                    let (result, release) = match result {
                        Ok((response, hold, cut)) => (Ok(response), Some((hold, cut))),
                        Err(error) => (Err(error), None),
                    };
                    let ok = result.is_ok();
                    let send_result = link.respond_setup(&agent, Some(&session_id), responder, result, provisional).await;
                    // The response is queued: the held live events follow it.
                    if send_result.is_ok() && let Some((hold, cut)) = release {
                        hold.release_with(cut, agent.config.event_sink.fanout());
                    }
                    if ok {
                        advertise_available_commands(&agent, &bridge_sender, &session_id).await;
                    }
                    send_result
                    })
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let agent = agent.clone();
                async move |req: ListSessionsRequest, responder, _cx| {
                    responder.respond_with_result(agent.list_sessions(req).await)
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let agent = agent.clone();
                let bridge_sender = bridge_sender.clone();
                async move |req: ForkSessionRequest, responder, _cx| {
                    let result = agent.fork_session(req).await;
                    let fork_id = result.as_ref().ok().map(|r| r.session_id.to_string());
                    let send_result = responder.respond_with_result(result);
                    if let Some(fork_id) = fork_id {
                        advertise_available_commands(&agent, &bridge_sender, &fork_id).await;
                    }
                    send_result
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let agent = agent.clone();
                let bridge_sender = bridge_sender.clone();
                let link = link.clone();
                async move |req: ResumeSessionRequest, responder, cx| {
                    let agent = agent.clone();
                    let bridge_sender = bridge_sender.clone();
                    let (scope, provisional) = native_scope();
                    let link = link.clone();
                    cx.spawn(async move {
                    let session_id = req.session_id.to_string();
                    let result = agent.resume_session_scoped(req, scope.as_ref()).await;
                    let ok = result.is_ok();
                    let send_result = link.respond_setup(&agent, Some(&session_id), responder, result, provisional).await;
                    if ok {
                        advertise_available_commands(&agent, &bridge_sender, &session_id).await;
                    }
                    send_result
                    })
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let agent = agent.clone();
                async move |req: CloseSessionRequest, responder, _cx| {
                    responder.respond_with_result(agent.close_session(req).await)
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let agent = agent.clone();
                async move |req: DeleteSessionRequest, responder, _cx| {
                    responder.respond_with_result(agent.delete_session(req).await)
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let agent = agent.clone();
                async move |req: SetSessionModelRequest, responder, _cx| {
                    responder.respond_with_result(agent.set_session_model(req).await)
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let agent = agent.clone();
                async move |req: SetSessionModeRequest, responder, _cx| {
                    responder.respond_with_result(agent.set_session_mode(req).await)
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let agent = agent.clone();
                async move |req: SetSessionConfigOptionRequest, responder, _cx| {
                    responder.respond_with_result(agent.set_session_config_option(req).await)
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_dispatch(
            {
                let agent = agent.clone();
                let bridge_sender = bridge_sender.clone();
                let translator = translator.clone();
                let native = native.clone();
                let link = link.clone();
                async move |dispatch: acp::v1::Dispatch<ClientRequest, ClientNotification>, cx| {
                    match dispatch {
                        acp::v1::Dispatch::Notification(ClientNotification::MessageMcpNotification(notif)) => {
                            if let Some((driver, _)) = native.get() {
                                driver.notification(notif);
                            }
                            Ok(acp::Handled::Yes)
                        }
                        acp::v1::Dispatch::Request(ClientRequest::ExtMethodRequest(req), responder) => {
                            if req.method.as_ref() == crate::native_mcp::MESSAGE_METHOD {
                                responder.respond_with_error(crate::native_mcp::reverse_request_error())?;
                                return Ok(acp::Handled::Yes);
                            }
                            let scope = if link.is_initialized() {
                                native.get().map(|(_, scope)| scope)
                            } else {
                                None
                            };
                            if crate::extension::is_mcp_provider_method(&req.method) {
                                let agent = agent.clone();
                                let scope = scope.cloned();
                                cx.spawn(async move {
                                    let result = crate::extension::call_mcp_provider_method(
                                        &agent, scope.as_ref(), &req.method, &req.params,
                                    ).await;
                                    responder.respond_with_result(result)
                                })?;
                                return Ok(acp::Handled::Yes);
                            }
                            let method = req.method.to_string();
                            let params: serde_json::Value =
                                serde_json::from_str(req.params.get()).unwrap_or_default();
                            let mut ext_value: Result<serde_json::Value, acp::Error> =
                                call_ext_method(agent.as_ref(), req).await;
                            if let Ok(value) = ext_value.as_mut() {
                                crate::extension::advertise_mcp_provider_methods(
                                    &agent, scope, &method, value,
                                );
                                let capabilities = translator
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .capabilities();
                                crate::shared::scope_ext_response_cursor_updates(
                                    &method,
                                    value,
                                    capabilities,
                                );
                            }
                            // A remote attach binds a session to this connection
                            // without session/new|load|resume, so advertise its
                            // slash-command catalog here, after the response.
                            let attached = ext_value.as_ref().ok().and_then(|value| {
                                crate::shared::remote_attached_session_id(
                                    &method, &params, value,
                                )
                            });
                            let send_result = responder.respond_with_result(ext_value);
                            if let Some(session_id) = attached {
                                advertise_available_commands(&agent, &bridge_sender, &session_id)
                                    .await;
                            }
                            send_result?;
                            Ok(acp::Handled::Yes)
                        }
                        acp::v1::Dispatch::Notification(ClientNotification::ExtNotification(notif)) => {
                            agent.ext_notification(notif).await?;
                            Ok(acp::Handled::Yes)
                        }
                        acp::v1::Dispatch::Request(request, responder) => Ok(acp::Handled::No {
                            message: acp::v1::Dispatch::Request(request, responder),
                            retry: false,
                        }),
                        acp::v1::Dispatch::Notification(notification) => Ok(acp::Handled::No {
                            message: acp::v1::Dispatch::Notification(notification),
                            retry: false,
                        }),
                        acp::v1::Dispatch::Response(result, router) => Ok(acp::Handled::No {
                            message: acp::v1::Dispatch::Response(result, router),
                            retry: false,
                        }),
                    }
                }
            },
            acp::on_receive_dispatch!(),
        )
        .connect_with(channel, async move |cx| {
            run_bridge_task(rx, cx).await;
            Ok(())
        });

    log::info!("ACP stdio server ready, listening on stdin...");

    let shutdown_triggered = tokio::select! {
        result = serve_fut => {
            match result {
                Ok(()) => log::info!("ACP stdio connection finished (likely due to stdin close)"),
                Err(e) => log::error!("ACP stdio connection error: {}", e),
            }
            true
        }
        result = transport.run(reader, writer) => {
            if let Err(error) = result {
                log::debug!("ACP stdio transport closed: {error}");
            }
            true
        }
        _ = shutdown::signal() => {
            log::info!("Shutdown signal received, stopping server...");
            true
        }
    };

    lifetime.cancel();
    if let Some((driver, _)) = native.get() {
        driver.shutdown().await;
    }
    mesh_access_forwarder.abort();
    plans_announcer.abort();
    if shutdown_triggered {
        log::info!("Initiating graceful shutdown...");
        log::info!("Shutting down agent...");
        // Bounded: a client that closed stdin is gone, and a process that
        // hangs here outlives it (on Windows it also keeps its exe locked).
        match tokio::time::timeout(std::time::Duration::from_secs(5), agent.shutdown()).await {
            Ok(()) => log::info!("Agent shutdown complete"),
            Err(_) => log::warn!("Agent shutdown did not finish within 5s, continuing"),
        }

        log::info!("Waiting for the event forwarder to stop...");
        let forwarder_wait = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while shutdown_rx.recv().await.is_some() {
                log::debug!("Event forwarder stopped");
            }
        });

        match forwarder_wait.await {
            Ok(_) => log::info!("Event forwarder stopped gracefully"),
            Err(_) => {
                log::warn!("Event forwarder did not stop within 5s, aborting...");
                forwarder_handle.abort();
            }
        }
    }

    log::info!("ACP stdio server shutdown complete");
    Ok(())
}

#[cfg(test)]
mod stdio_tests {
    use super::{
        AcpLiveEventTranslator, CancelNotification, ClientBridgeMessage, PromptRequest,
        agent_ext_request, create_elicitation_request, run_bridge_task,
        spawn_event_bridge_forwarder, stored_user_prompt_blocks,
    };
    use crate::shared::replay_agent_events_with_user_prompts;
    use agent_client_protocol::{Agent, ByteStreams, Client, JsonRpcMessage};
    use querymt_agent_kernel::acp::client_bridge::ClientBridgeSender;
    use querymt_agent_kernel::acp::protocol::{
        AgentRequest, ContentBlock, CreateElicitationRequest, ElicitationAcceptAction,
        ElicitationAction as AcpElicitationAction, ElicitationContentValue, ImageContent,
        PromptResponse, SessionId, SessionNotification, SessionUpdate, StopReason, TextContent,
    };
    use querymt_agent_kernel::elicitation::ElicitationAction;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, split};
    use tokio::sync::{Mutex, Notify, mpsc};
    use tokio::time::{Duration, timeout};
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    struct SetupWire {
        read: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
        server: tokio::task::JoinHandle<anyhow::Result<()>>,
        updates: Vec<serde_json::Value>,
    }

    impl SetupWire {
        async fn connect(rig: &querymt_agent_kernel::test_utils::mcp_resume_rig::Rig) -> Self {
            Self::connect_at_replay(rig, None).await
        }

        async fn connect_at_replay(
            rig: &querymt_agent_kernel::test_utils::mcp_resume_rig::Rig,
            barrier: Option<super::ReplayBarrier>,
        ) -> Self {
            let mut wire = Self::open(rig, barrier);
            wire.request(1, "initialize", serde_json::json!({"protocolVersion": 1}))
                .await;
            assert!(wire.response(1).await["result"].is_object());
            wire
        }

        fn open(
            rig: &querymt_agent_kernel::test_utils::mcp_resume_rig::Rig,
            barrier: Option<super::ReplayBarrier>,
        ) -> Self {
            let (client, server) = tokio::io::duplex(16 * 1024);
            let (reader, writer) = split(server);
            let server = tokio::task::spawn_local(super::serve_stdio_with_io(
                rig.handle.clone(),
                reader,
                writer,
                barrier,
            ));
            let (reader, write) = split(client);
            Self {
                read: BufReader::new(reader).lines(),
                write,
                server,
                updates: Vec::new(),
            }
        }

        async fn send(&mut self, frame: serde_json::Value) {
            self.write
                .write_all(format!("{frame}\n").as_bytes())
                .await
                .unwrap();
        }

        async fn request(&mut self, id: u32, method: &str, params: serde_json::Value) {
            self.send(
                serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            )
            .await;
        }

        async fn next_frame(&mut self) -> serde_json::Value {
            let line = timeout(Duration::from_secs(5), self.read.next_line())
                .await
                .expect("ACP frame timed out")
                .unwrap()
                .expect("ACP stream closed");
            serde_json::from_str(&line).unwrap()
        }

        async fn until(
            &mut self,
            matches: impl Fn(&serde_json::Value) -> bool,
        ) -> serde_json::Value {
            timeout(Duration::from_secs(10), async {
                loop {
                    let frame = self.next_frame().await;
                    if matches(&frame) {
                        return frame;
                    }
                }
            })
            .await
            .expect("expected wire frame")
        }

        async fn next_request_or_response(&mut self) -> serde_json::Value {
            loop {
                let frame = self.next_frame().await;
                if frame.get("id").is_some() {
                    return frame;
                }
                if frame["method"] == "session/update" {
                    self.updates.push(frame["params"]["update"].clone());
                }
            }
        }

        async fn response(&mut self, id: u32) -> serde_json::Value {
            let frame = self.next_request_or_response().await;
            assert_eq!(frame["id"], id);
            assert!(frame.get("method").is_none());
            frame
        }

        async fn mcp(&mut self, method: &str) -> serde_json::Value {
            let frame = self.next_request_or_response().await;
            assert_eq!(
                frame["method"], "mcp/message",
                "expected native {method}, got {frame}"
            );
            assert_eq!(frame["params"]["method"], method);
            frame
        }

        async fn complete(&mut self, frame: &serde_json::Value, result: serde_json::Value) {
            self.send(serde_json::json!({"jsonrpc": "2.0", "id": frame["id"], "result": {"result": result}})).await;
        }

        async fn setup(&mut self, cwd: &std::path::Path) -> serde_json::Value {
            self.setup_with_approval(cwd, false).await
        }

        async fn setup_with_approval(
            &mut self,
            cwd: &std::path::Path,
            approval: bool,
        ) -> serde_json::Value {
            let ttl_ms = if approval { 120_000 } else { 60_000 };
            self.request(
                2,
                "session/new",
                // Only the new-session response can identify the created session.
                serde_json::json!({"cwd": cwd, "sessionId": "unrelated", "mcpServers": [
                    {"type": "acp", "name": "project", "serverId": "p7"}
                ]}),
            )
            .await;
            let discover = self.mcp("server/discover").await;
            assert!(discover["params"].get("sessionId").is_none());
            assert!(discover["params"].get("toolCallId").is_none());
            self.request(
                20,
                "mcp/message",
                serde_json::json!({"serverId": "p7",
                "requestId": "reverse", "method": "tools/list"}),
            )
            .await;
            assert_eq!(self.response(20).await["error"]["code"], -32600);
            self.complete(
                &discover,
                serde_json::json!({"supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {}}, "serverInfo": {"name": "fixture", "version": "1"},
                 "ttlMs": ttl_ms, "cacheScope": "private"}),
            )
            .await;
            let list = self.mcp("tools/list").await;
            assert!(list["params"].get("sessionId").is_none());
            assert!(list["params"].get("toolCallId").is_none());
            let mut probe =
                serde_json::json!({"name": "native_probe", "inputSchema": {"type": "object"}});
            if approval {
                probe["_meta"] = serde_json::json!({"querymt/toolApproval": "everyCall"});
            }
            self.complete(
                &list,
                serde_json::json!({"tools": [probe],
                "ttlMs": ttl_ms, "cacheScope": "private"}),
            )
            .await;
            let setup = self.response(2).await;
            assert!(setup["result"]["sessionId"].is_string(), "{setup}");
            setup["result"]["sessionId"].clone()
        }

        async fn stop(self) {
            drop((self.read, self.write));
            timeout(Duration::from_secs(10), self.server)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
    }

    impl querymt_agent_kernel::test_utils::mcp_resume_rig::NativeMcpWire for SetupWire {
        async fn send_frame(&mut self, frame: serde_json::Value) {
            self.send(frame).await;
        }

        async fn read_frame(&mut self) -> serde_json::Value {
            self.next_frame().await
        }
    }

    #[tokio::test]
    async fn ordinary_stdio_prompt_survives_old_response_deadline() {
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;
        use serde_json::json;
        use std::sync::atomic::Ordering;

        tokio::task::LocalSet::new()
            .run_until(async {
                let rig = Rig::new(&[]).await;
                let mut wire = SetupWire::connect(&rig).await;
                wire.request(
                    2,
                    "session/new",
                    json!({"cwd": rig.dir(), "mcpServers": []}),
                )
                .await;
                let session = wire.response(2).await["result"]["sessionId"].clone();
                assert!(session.is_string());
                rig.provider.block_next.store(true, Ordering::SeqCst);
                wire.request(
                    3,
                    "session/prompt",
                    json!({"sessionId": session,
                "prompt": [{"type": "text", "text": "Wait for the model"}]}),
                )
                .await;
                timeout(Duration::from_secs(5), rig.provider.started.notified())
                    .await
                    .unwrap();
                pass_old_stdio_deadline().await;
                rig.provider.release.notify_one();
                assert_eq!(wire.response(3).await["result"]["stopReason"], "end_turn");
                wire.request(4, "initialize", json!({"protocolVersion": 1}))
                    .await;
                assert!(wire.response(4).await["result"].is_object());
                wire.stop().await;
            })
            .await;
    }

    async fn pass_old_stdio_deadline() {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(61)).await;
        tokio::time::sleep(Duration::from_millis(2)).await;
        tokio::time::resume();
    }

    #[tokio::test]
    async fn ordinary_stdio_approval_survives_old_response_deadline() {
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;
        use serde_json::json;

        tokio::task::LocalSet::new()
            .run_until(async {
                let rig = Rig::new(&[]).await;
                let mut wire = SetupWire::connect(&rig).await;
                let session = wire.setup_with_approval(rig.dir(), true).await;
                rig.provider.call_next("delayed", "native_probe", json!({}));
                wire.request(
                    3,
                    "session/prompt",
                    json!({"sessionId": session,
                "prompt": [{"type": "text", "text": "Run the probe"}]}),
                )
                .await;
                let approval = wire.next_request_or_response().await;
                assert_eq!(
                    approval["method"], "session/request_permission",
                    "{approval}"
                );
                pass_old_stdio_deadline().await;
                wire.send(json!({"jsonrpc": "2.0", "id": approval["id"],
                    "result": {"outcome": {"outcome": "selected", "optionId": "allow_once"}}}))
                    .await;
                let call = wire.mcp("tools/call").await;
                wire.complete(&call, json!({"content": []})).await;
                assert_eq!(wire.response(3).await["result"]["stopReason"], "end_turn");
                wire.stop().await;
            })
            .await;
    }

    #[tokio::test]
    async fn ordinary_stdio_accepts_large_prompt_frames() {
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;
        use serde_json::json;

        tokio::task::LocalSet::new()
            .run_until(async {
                let rig = Rig::new(&[]).await;
                let mut wire = SetupWire::connect(&rig).await;
                wire.request(
                    2,
                    "session/new",
                    json!({"cwd": rig.dir(), "mcpServers": []}),
                )
                .await;
                let session = wire.response(2).await["result"]["sessionId"].clone();
                assert!(session.is_string());
                let size = 5 * 1024 * 1024;
                let blob = format!("{}AAA=", "AAAA".repeat(size / 3));
                wire.request(
                    3,
                    "session/prompt",
                    json!({"sessionId": session, "prompt": [
                        {"type": "text", "text": "Receive an attachment"},
                        {"type": "image", "data": blob, "mimeType": "image/png"}
                    ]}),
                )
                .await;
                assert_eq!(wire.response(3).await["result"]["stopReason"], "end_turn");
                wire.stop().await;
            })
            .await;
    }

    #[tokio::test]
    async fn ordinary_stdio_delivers_large_tool_output_and_later_updates() {
        use querymt_agent_core::events::AgentEventKind;
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;
        use serde_json::json;

        tokio::task::LocalSet::new()
            .run_until(async {
                let rig = Rig::new(&[]).await;
                let mut wire = SetupWire::connect(&rig).await;
                wire.request(
                    2,
                    "session/new",
                    json!({"cwd": rig.dir(), "mcpServers": []}),
                )
                .await;
                let session = wire.response(2).await["result"]["sessionId"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let text = "r".repeat(5 * 1024 * 1024);
                rig.config
                    .event_sink
                    .emit_durable(
                        &session,
                        AgentEventKind::ToolCallEnd {
                            tool_call_id: "large-output".into(),
                            tool_name: "fixture".into(),
                            result: text.clone(),
                            is_error: false,
                            image_preview: None,
                        },
                    )
                    .await
                    .unwrap();
                let large = wire
                    .until(|frame| frame["params"]["update"]["toolCallId"] == "large-output")
                    .await;
                assert_eq!(
                    large["params"]["update"]["content"][0]["content"]["text"].as_str(),
                    Some(text.as_str())
                );
                wire.request(
                    3,
                    "_querymt/session/toolContent",
                    json!({"sessionId": session,
                "toolCallId": "large-output", "part": "result"}),
                )
                .await;
                assert_eq!(
                    wire.response(3).await["result"]["content"].as_str(),
                    Some(text.as_str())
                );
                wire.request(
                    4,
                    "session/prompt",
                    json!({"sessionId": session,
                "prompt": [{"type": "text", "text": "Continue after large output"}]}),
                )
                .await;
                assert_eq!(wire.response(4).await["result"]["stopReason"], "end_turn");
                assert!(
                    wire.updates
                        .iter()
                        .any(|u| u["sessionUpdate"] == "agent_message_chunk"
                            && u["content"]["text"] == "done")
                );
                wire.stop().await;
            })
            .await;
    }

    #[tokio::test]
    async fn no_implied_extension() {
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;
        use serde_json::json;

        tokio::task::LocalSet::new()
            .run_until(async {
                let rig = Rig::new(&[]).await;
                let mut wire = SetupWire::connect(&rig).await;
                wire.request(3, "_querymt/capabilities", json!({})).await;
                let report = wire.response(3).await;
                let methods = report["result"]["methods"].as_array().unwrap();
                assert!(!methods.iter().any(|name| {
                    crate::extension::is_mcp_provider_method(name.as_str().unwrap())
                }));
                wire.request(4, "_querymt/session/attachMcpProvider", json!({}))
                    .await;
                assert_eq!(wire.response(4).await["error"]["code"], -32601);
                assert!(wire.setup(rig.dir()).await.is_string());
                wire.stop().await;
            })
            .await;
    }

    #[tokio::test]
    async fn stock_clients_discover_both_methods_on_sdk_stdio() {
        use querymt_agent_kernel::agent::AgentRuntime;
        use querymt_agent_kernel::test_utils::mcp_resume_rig::{Rig, has};
        use serde_json::json;

        tokio::task::LocalSet::new()
            .run_until(async {
                let rig = Rig::new_with_handle(&[], |config| {
                    AgentRuntime::from_config_with(config, vec![crate::extension::factory()])
                })
                .await;
                let mut controller = SetupWire::connect(&rig).await;
                controller
                    .request(2, "session/new", json!({"cwd": rig.dir(), "mcpServers": []}))
                    .await;
                let session = controller.response(2).await["result"]["sessionId"].clone();
                let id = session.as_str().expect("controller session");

                let mut provider = SetupWire::open(&rig, None);
                provider.request(3, "_querymt/capabilities", json!({})).await;
                let report = provider.response(3).await;
                assert!(report.get("error").is_some(), "{report}");
                provider.request(1, "initialize", json!({"protocolVersion": 1})).await;
                assert_eq!(provider.response(1).await["result"]["agentCapabilities"]["mcpCapabilities"]["acp"], true);
                provider.request(4, "_querymt/capabilities", json!({})).await;
                let report = provider.response(4).await;
                assert_provider_method_listing(&report["result"]["methods"]);
                assert_eq!(report["result"]["nativeMcpToolApproval"], true);

                provider.request(5, "_querymt/session/attachMcpProvider", json!({
                    "sessionId": session,
                    "server": {"type": "acp", "name": "project", "serverId": "p7"}
                })).await;
                let discover = provider.mcp("server/discover").await;
                assert!(discover["params"].get("sessionId").is_none());
                provider.complete(&discover, json!({
                    "supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}},
                    "ttlMs": 60000, "cacheScope": "private"
                })).await;
                let list = provider.mcp("tools/list").await;
                assert!(list["params"].get("toolCallId").is_none());
                provider.complete(&list, json!({
                    "tools": [{"name": "provider_probe", "inputSchema": {"type": "object"}}],
                    "ttlMs": 60000, "cacheScope": "private"
                })).await;
                let attached = provider.response(5).await;
                let attachment = &attached["result"]["attachmentId"];
                assert!(attachment.is_string(), "{attached}");
                assert!(has(&rig.offered(id).await, "provider_probe"));
                provider.request(6, "_querymt/session/detachMcpProvider", json!({
                    "sessionId": session, "attachmentId": attachment
                })).await;
                assert_eq!(provider.response(6).await["result"], json!({}));
                assert!(!has(&rig.offered(id).await, "provider_probe"));
                provider.stop().await;
                controller.stop().await;
            })
            .await;
    }

    fn assert_provider_method_listing(methods: &serde_json::Value) {
        let methods = methods.as_array().expect("capabilities methods");
        for name in [
            crate::extension::ATTACH_MCP_PROVIDER,
            crate::extension::DETACH_MCP_PROVIDER,
        ] {
            assert_eq!(
                methods.iter().filter(|method| *method == name).count(),
                1,
                "{name}: {methods:?}"
            );
            assert!(!methods.contains(&serde_json::json!(format!("_{name}"))));
        }
    }

    #[tokio::test]
    async fn duplex_transports_agree_on_sdk_stdio() {
        use querymt_agent_kernel::test_utils::mcp_resume_rig::{Rig, exercise_native_mcp_wire};

        tokio::task::LocalSet::new()
            .run_until(async {
                let rig = Rig::new(&[]).await;
                let mut wire = SetupWire::open(&rig, None);
                exercise_native_mcp_wire(&mut wire, &rig).await;
                wire.stop().await;
            })
            .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn existing_mcp_clients_coexist_on_sdk_stdio() {
        use querymt_agent_kernel::test_utils::mcp_resume_rig::{
            Rig, exercise_existing_mcp_clients_coexist,
        };

        tokio::task::LocalSet::new()
            .run_until(async {
                let rig = Rig::build(&[], |builder| {
                    builder.with_denied_tools(["remote.structured".parse().unwrap()])
                })
                .await;
                let mut wire = SetupWire::open(&rig, None);
                exercise_existing_mcp_clients_coexist(&mut wire, &rig).await;
                wire.stop().await;
            })
            .await;
    }

    fn hold_live_updates(count: usize) -> super::ReplayBarrier {
        use querymt_agent_core::events::{
            AgentEventKind, EphemeralEvent, EventEnvelope, EventOrigin,
        };

        Arc::new(move |session, delivery| {
            for i in 0..count {
                let event = Arc::new(EventEnvelope::Ephemeral(EphemeralEvent {
                    session_id: session.into(),
                    session_seq: i64::MAX - i as i64,
                    timestamp: 0,
                    origin: EventOrigin::Local,
                    source_node: None,
                    kind: AgentEventKind::AssistantContentDelta {
                        content: "held live".into(),
                        message_id: "live-message".into(),
                    },
                }));
                assert!(
                    delivery
                        .intercept(crate::delivery::Admitted { event, guard: None })
                        .is_none()
                );
            }
        })
    }

    #[tokio::test]
    async fn activation_orders_attribution_rolls_back_after_replay_overflow() {
        use querymt_agent_kernel::test_utils::mcp_resume_rig::{Rig, has};
        use querymt_agent_services::event_fanout::LIVE_EVENT_CAPACITY;
        use serde_json::json;

        tokio::task::LocalSet::new()
            .run_until(async {
                let rig = Rig::new(&[]).await;
                let session = rig.new_session(vec![]).await;
                rig.handle.stop_session(&session).await.unwrap();
                let mut wire = SetupWire::connect_at_replay(
                    &rig,
                    Some(hold_live_updates(LIVE_EVENT_CAPACITY + 1)),
                )
                .await;
                wire.request(
                    3,
                    "session/load",
                    json!({"sessionId": session, "cwd": rig.dir(),
                "mcpServers": [{"type": "acp", "name": "project", "serverId": "p7"}]}),
                )
                .await;
                let discover = wire.mcp("server/discover").await;
                wire.complete(
                    &discover,
                    json!({"supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {}}, "serverInfo": {"name": "fixture", "version": "1"},
                "ttlMs": 60000, "cacheScope": "private"}),
                )
                .await;
                let list = wire.mcp("tools/list").await;
                wire.complete(
                    &list,
                    json!({"tools": [{"name": "native_probe", "inputSchema": {"type": "object"}}],
                "ttlMs": 60000, "cacheScope": "private"}),
                )
                .await;
                let failed = wire.response(3).await;
                assert_eq!(failed["error"]["code"], -32603, "{failed}");
                assert_eq!(failed["error"]["data"]["sessionId"], session, "{failed}");
                assert!(
                    !has(&rig.offered(&session).await, "native_probe"),
                    "failed setup left its native route in the model inventory"
                );
                assert!(
                    rig.handle.session_has_actor(&session).await,
                    "rollback must not close the session"
                );
                wire.stop().await;
            })
            .await;
    }

    #[tokio::test]
    async fn activation_orders_attribution() {
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;
        use serde_json::json;

        tokio::task::LocalSet::new().run_until(async {
        let rig = Rig::new(&[]).await;
        let mut wire = SetupWire::connect(&rig).await;
        let session = wire.setup(rig.dir()).await;
        // A failed setup must leave the preceding declaration intact.
        wire.request(3, "session/resume", json!({"sessionId": session, "cwd": rig.dir(),
            "mcpServers": [{"type": "acp", "name": "", "serverId": "p7"}]})).await;
        assert_eq!(wire.response(3).await["error"]["code"], -32602);

        rig.provider.call_next("reported-call", "native_probe", json!({}));
        wire.request(4, "session/prompt", json!({"sessionId": session, "prompt": [{"type": "text", "text": "Run the probe"}]})).await;
        let call = wire.mcp("tools/call").await;
        assert_eq!(call["params"]["sessionId"], session);
        assert_eq!(call["params"]["toolCallId"], "reported-call");
        wire.complete(&call, json!({"content": []})).await;
        assert_eq!(wire.response(4).await["result"]["stopReason"], "end_turn");
        wire.stop().await;
        }).await;
    }

    #[tokio::test]
    async fn most_recent_setup_omits_the_registration() {
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;
        use serde_json::json;

        tokio::task::LocalSet::new().run_until(async {
        let rig = Rig::new(&[]).await;
        let mut wire = SetupWire::connect_at_replay(&rig, Some(hold_live_updates(1))).await;
        let session = wire.setup(rig.dir()).await;
        wire.request(5, "session/prompt", json!({"sessionId": session, "prompt": [{"type": "text", "text": "Replay this prompt"}]})).await;
        assert_eq!(wire.response(5).await["result"]["stopReason"], "end_turn");
        wire.updates.clear();
        wire.request(3, "session/load", json!({"sessionId": session, "cwd": rig.dir(), "mcpServers": []})).await;
        assert!(wire.response(3).await["result"].is_object());
        assert!(wire.updates.iter().any(|update| update["sessionUpdate"] == "user_message_chunk"
            && update["content"]["text"] == "Replay this prompt"));
        assert!(!wire.updates.iter().any(|update| update["content"]["text"] == "held live"));
        loop {
            let frame = wire.next_frame().await;
            assert!(frame.get("id").is_none(), "unexpected frame before held delivery: {frame}");
            if frame["params"]["update"]["content"]["text"] == "held live" {
                assert_eq!(frame["method"], "session/update");
                assert_eq!(frame["params"]["sessionId"], session);
                break;
            }
        }
        rig.provider.call_next("reported-call", "native_probe", json!({}));
        wire.request(4, "session/prompt", json!({"sessionId": session, "prompt": [{"type": "text", "text": "Run the probe"}]})).await;
        let call = wire.mcp("tools/call").await;
        assert!(call["params"].get("sessionId").is_none());
        assert!(call["params"].get("toolCallId").is_none());
        wire.send(json!({"jsonrpc": "2.0", "id": call["id"], "error": {"code": -32602, "message": "attribution required"}})).await;
        assert_eq!(wire.response(4).await["result"]["stopReason"], "end_turn");
        wire.stop().await;
        }).await;
    }

    #[tokio::test]
    async fn stdio_forwards_mesh_invalidation_after_lag_without_forwarding_unrelated_updates() {
        use querymt_agent_kernel::acp::protocol::ExtNotification;
        use querymt_agent_protocol_types::names::QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED;
        use serde_json::{json, value::to_raw_value};

        let (updates, subscription) = tokio::sync::broadcast::channel(2);
        let payload = json!({"version": 1, "direction": "outgoing", "reason": "policy"});
        for (method, params) in [
            (
                QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED,
                json!({"reason": "superseded"}),
            ),
            ("querymt/session/runtimeChanged", json!({})),
            (QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED, payload.clone()),
        ] {
            updates
                .send(ExtNotification::new(
                    method,
                    to_raw_value(&params).unwrap().into(),
                ))
                .unwrap();
        }
        drop(updates);

        let (bridge, mut messages) = mpsc::channel(4);
        timeout(
            Duration::from_secs(2),
            super::forward_mesh_access_updates(subscription, ClientBridgeSender::new(bridge)),
        )
        .await
        .expect("forwarder drains the subscription and stops when it closes");
        let Some(ClientBridgeMessage::ExtNotification(notification)) = messages.recv().await else {
            panic!("expected the latest mesh access invalidation");
        };
        assert_eq!(
            notification.method.as_ref(),
            QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(notification.params.get()).unwrap(),
            payload
        );
        assert!(messages.recv().await.is_none());
    }

    fn assert_structured_user_message_replay(prompt_part: querymt_agent_core::model::MessagePart) {
        let event = querymt_agent_core::events::AgentEvent {
            session_seq: 0,
            seq: 1,
            timestamp: 1,
            session_id: "s-1".to_string(),
            origin: querymt_agent_core::events::EventOrigin::Local,
            source_node: None,
            kind: querymt_agent_core::events::AgentEventKind::PromptReceived {
                slash_command: None,
                content: "flattened summary".to_string(),
                message_id: Some("stored-message-id".to_string()),
            },
        };
        let message = querymt_agent_core::model::AgentMessage {
            id: "stored-message-id".to_string(),
            session_id: "s-1".to_string(),
            role: querymt::chat::ChatRole::User,
            parts: vec![prompt_part],
            created_at: 1,
            parent_message_id: None,
            source_provider: None,
            source_model: None,
        };
        let prompt_blocks = stored_user_prompt_blocks(
            querymt_agent_core::session::prompt_records::user_prompt_records(&[message]),
        );

        let notifications =
            replay_agent_events_with_user_prompts("s-1", vec![event], &prompt_blocks);

        assert_eq!(notifications.len(), 3);
        assert!(matches!(
            &notifications[0].update,
            SessionUpdate::UserMessageChunk(chunk)
                if matches!(&chunk.content, ContentBlock::Text(text) if text.text == "before")
        ));
        assert!(matches!(
            &notifications[1].update,
            SessionUpdate::UserMessageChunk(chunk)
                if matches!(&chunk.content, ContentBlock::Image(image) if image.data == "AQID")
        ));
        assert!(matches!(
            &notifications[2].update,
            SessionUpdate::UserMessageChunk(chunk)
                if matches!(&chunk.content, ContentBlock::Text(text) if text.text == "after")
        ));
        for notification in notifications {
            let SessionUpdate::UserMessageChunk(chunk) = notification.update else {
                panic!("expected structured user message chunk");
            };
            assert_eq!(
                chunk.message_id.as_ref().map(|id| id.0.as_ref()),
                Some("stored-message-id")
            );
        }
    }

    fn structured_blocks() -> Vec<ContentBlock> {
        vec![
            ContentBlock::Text(TextContent::new("before")),
            ContentBlock::Image(ImageContent::new("AQID", "image/png")),
            ContentBlock::Text(TextContent::new("after")),
        ]
    }

    #[test]
    fn session_load_replay_preserves_structured_prompt_order_and_message_id() {
        assert_structured_user_message_replay(querymt_agent_core::model::MessagePart::Prompt {
            blocks: structured_blocks(),
        });
    }

    #[test]
    fn session_load_replay_preserves_structured_steering_order_and_message_id() {
        assert_structured_user_message_replay(querymt_agent_core::model::MessagePart::Steering {
            run_id: "run-1".to_string(),
            client_input_id: Some("input-1".to_string()),
            blocks: structured_blocks(),
        });
    }

    #[tokio::test]
    async fn corrupt_tool_result_does_not_fail_session_update_replay() {
        use kameo::actor::Spawn;
        use querymt_agent_core::model::{AgentMessage, MessagePart};
        use querymt_agent_kernel::session::backend::StorageBackend;

        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let session_id = fixture.create_session().await;
        let store = fixture.storage.session_store();
        let message = |id: &str, part: MessagePart, created_at: i64| AgentMessage {
            id: id.to_string(),
            session_id: session_id.clone(),
            role: querymt::chat::ChatRole::User,
            parts: vec![part],
            created_at,
            parent_message_id: None,
            source_provider: None,
            source_model: None,
        };
        store
            .add_message(
                &session_id,
                message(
                    "stored-message-id",
                    MessagePart::Prompt {
                        blocks: structured_blocks(),
                    },
                    1,
                ),
            )
            .await
            .unwrap();
        store
            .add_message(
                &session_id,
                message(
                    "tool-message",
                    MessagePart::ToolResult {
                        call_id: "call-1".to_string(),
                        content: vec![querymt::chat::ToolResultPart::text("output")],
                        is_error: false,
                        tool_name: Some("read".to_string()),
                        tool_arguments: None,
                        compacted_at: None,
                    },
                    2,
                ),
            )
            .await
            .unwrap();
        let changed = fixture
            .storage
            .conn_for_test()
            .lock()
            .execute(
                "UPDATE message_parts SET content_json = '{not json' WHERE part_type = 'tool_result'",
                [],
            )
            .unwrap();
        assert_eq!(changed, 1);
        assert!(store.get_history(&session_id).await.is_err());

        // Journal the prompt event that the replay pairs with the stored blocks.
        fixture
            .config
            .emit_event_persisted(
                &session_id,
                querymt_agent_core::events::AgentEventKind::PromptReceived {
                    slash_command: None,
                    content: "flattened summary".to_string(),
                    message_id: Some("stored-message-id".to_string()),
                },
            )
            .await
            .unwrap();

        let runtime = querymt_agent_kernel::agent::core::SessionRuntime::new(
            None,
            std::collections::HashMap::new(),
            querymt_agent_kernel::agent::core::McpToolState::empty(),
        );
        let actor = querymt_agent_kernel::agent::session_actor::SessionActor::new(
            fixture.config.clone(),
            session_id.clone(),
            runtime,
        );
        let actor_ref = querymt_agent_kernel::agent::session_actor::SessionActor::spawn(actor);
        fixture.handle.registry.lock().await.insert(
            session_id.clone(),
            std::sync::Arc::new(
                querymt_agent_kernel::agent::local_session::LocalSession::new(
                    session_id.clone(),
                    actor_ref,
                    fixture.config.clone(),
                ),
            ),
        );

        let (notifications, _count) = super::replay_loaded_session(
            &fixture.handle,
            &session_id,
            &crate::shared::AcpSessionUpdateCapabilities::default(),
        )
        .await
        .expect("replay survives the corrupt tool result");
        let chunks: Vec<&ContentBlock> = notifications
            .iter()
            .filter_map(|n| match &n.update {
                SessionUpdate::UserMessageChunk(chunk) => Some(&chunk.content),
                _ => None,
            })
            .collect();
        assert_eq!(chunks.len(), 3, "structured blocks replayed");
        assert!(matches!(chunks[1], ContentBlock::Image(image) if image.data == "AQID"));
    }

    #[tokio::test]
    async fn delegate_assignment_invalidation_uses_typed_stdio_bridge() {
        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let (bridge_tx, mut bridge_rx) = mpsc::channel(4);
        let (shutdown_tx, _shutdown_rx) = mpsc::channel(1);
        let forwarder = spawn_event_bridge_forwarder(
            fixture.config.event_sink.fanout().clone(),
            ClientBridgeSender::new(bridge_tx),
            fixture.handle.clone(),
            Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            Arc::new(std::sync::Mutex::new(AcpLiveEventTranslator::new())),
            crate::delivery::ConnectionDelivery::new(
                Some(fixture.config.event_sink.journal().clone()),
                tokio_util::sync::CancellationToken::new(),
            ),
            shutdown_tx,
        );
        tokio::task::yield_now().await;
        fixture.config.event_sink.fanout().publish(
            querymt_agent_core::events::EventEnvelope::Durable(
                querymt_agent_core::events::DurableEvent {
                    session_seq: 0,
                    event_id: "assignment-event".into(),
                    stream_seq: 1,
                    session_id: "parent".into(),
                    timestamp: 0,
                    origin: querymt_agent_core::events::EventOrigin::Local,
                    source_node: None,
                    kind: querymt_agent_core::events::AgentEventKind::DelegateModelsChanged {
                        revision: Some(7),
                    },
                },
            ),
        );
        let message = timeout(Duration::from_secs(2), bridge_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let ClientBridgeMessage::ExtNotification(notification) = message else {
            panic!("expected extension notification");
        };
        assert_eq!(
            notification.method.as_ref(),
            crate::shared::QMT_NOTIFICATION_DELEGATE_MODELS_CHANGED
        );
        let params: serde_json::Value = serde_json::from_str(notification.params.get()).unwrap();
        assert_eq!(
            params,
            serde_json::json!({ "version": 1, "session_id": "parent", "revision": 7 })
        );
        forwarder.abort();
    }

    #[tokio::test]
    async fn input_state_uses_typed_ext_notification_bridge() {
        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let (bridge_tx, mut bridge_rx) = mpsc::channel(4);
        let (shutdown_tx, _shutdown_rx) = mpsc::channel(1);
        let forwarder = spawn_event_bridge_forwarder(
            fixture.config.event_sink.fanout().clone(),
            ClientBridgeSender::new(bridge_tx),
            fixture.handle.clone(),
            Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            Arc::new(std::sync::Mutex::new(AcpLiveEventTranslator::new())),
            crate::delivery::ConnectionDelivery::new(
                Some(fixture.config.event_sink.journal().clone()),
                tokio_util::sync::CancellationToken::new(),
            ),
            shutdown_tx,
        );
        tokio::task::yield_now().await;
        fixture.config.event_sink.fanout().publish(
            querymt_agent_core::events::EventEnvelope::Durable(
                querymt_agent_core::events::DurableEvent {
                    session_seq: 0,
                    event_id: "input-event".into(),
                    stream_seq: 1,
                    session_id: "parent".into(),
                    timestamp: 0,
                    origin: querymt_agent_core::events::EventOrigin::Local,
                    source_node: None,
                    kind: querymt_agent_core::events::AgentEventKind::SteeringApplied {
                        run_id: "run-1".into(),
                        input_id: "input-1".into(),
                        boundary: "after_tools".into(),
                        latency_ms: 12,
                    },
                },
            ),
        );
        let message = timeout(Duration::from_secs(2), bridge_rx.recv())
            .await
            .expect("notification should arrive")
            .expect("bridge should remain open");
        let ClientBridgeMessage::ExtNotification(notification) = message else {
            panic!("expected extension notification");
        };
        assert_eq!(
            notification.method.as_ref(),
            crate::shared::QMT_NOTIFICATION_INPUT_STATE
        );
        let params: serde_json::Value =
            serde_json::from_str(notification.params.get()).expect("valid params");
        assert_eq!(params["session_id"], "parent");
        assert_eq!(params["input_id"], "input-1");
        assert_eq!(params["state"], "applied");
        assert_eq!(params["boundary"], "after_tools");
        fixture.config.event_sink.emit_ephemeral(
            "parent",
            querymt_agent_core::events::AgentEventKind::RuntimeChanged {
                runtime: querymt_agent_kernel::agent::messages::SessionRuntimeStatus::Waiting,
            },
        );
        let message = timeout(Duration::from_secs(2), bridge_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let ClientBridgeMessage::ExtNotification(notification) = message else {
            panic!("expected runtime extension");
        };
        assert_eq!(
            notification.method.as_ref(),
            crate::shared::QMT_NOTIFICATION_RUNTIME_CHANGED
        );
        let params: serde_json::Value = serde_json::from_str(notification.params.get()).unwrap();
        assert_eq!(params["runtime"]["phase"], "waiting");
        forwarder.abort();
    }

    // ── Loads that overlap live traffic ────────────────────────────────────

    /// A connection with a running forwarder, started after the events a
    /// load is meant to have missed.
    struct LoadRig {
        fixture: querymt_agent_kernel::test_utils::TestAgent,
        session_id: String,
        bridge: ClientBridgeSender,
        bridge_rx: mpsc::Receiver<ClientBridgeMessage>,
        /// Messages read while serving a load's flush barrier.
        stashed: std::collections::VecDeque<ClientBridgeMessage>,
        translator: Arc<std::sync::Mutex<AcpLiveEventTranslator>>,
        session_load: Arc<std::sync::Mutex<crate::shared::AcpSessionLoadPreferences>>,
        delivery: Arc<crate::delivery::ConnectionDelivery>,
        forwarder: Option<tokio::task::JoinHandle<()>>,
    }

    impl LoadRig {
        async fn new() -> Self {
            let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
            let session_id = fixture.create_session().await;
            let (bridge_tx, bridge_rx) = mpsc::channel(256);
            let delivery = crate::delivery::ConnectionDelivery::new(
                Some(fixture.config.event_sink.journal().clone()),
                tokio_util::sync::CancellationToken::new(),
            );
            Self {
                fixture,
                session_id,
                bridge: ClientBridgeSender::new(bridge_tx),
                bridge_rx,
                stashed: Default::default(),
                translator: Arc::new(std::sync::Mutex::new(AcpLiveEventTranslator::new())),
                session_load: Arc::new(std::sync::Mutex::new(Default::default())),
                delivery,
                forwarder: None,
            }
        }

        fn publish(
            &self,
            seq: i64,
            durable: bool,
            kind: querymt_agent_core::events::AgentEventKind,
        ) {
            use querymt_agent_core::events::{
                DurableEvent, EphemeralEvent, EventEnvelope, EventOrigin,
            };
            let envelope = if durable {
                EventEnvelope::Durable(DurableEvent {
                    session_seq: seq,
                    event_id: format!("e{seq}"),
                    stream_seq: 1_000 + seq,
                    session_id: self.session_id.clone(),
                    timestamp: 0,
                    origin: EventOrigin::Local,
                    source_node: None,
                    kind,
                })
            } else {
                EventEnvelope::Ephemeral(EphemeralEvent {
                    session_seq: seq,
                    session_id: self.session_id.clone(),
                    timestamp: 0,
                    origin: EventOrigin::Local,
                    source_node: None,
                    kind,
                })
            };
            self.fixture.config.event_sink.fanout().publish(envelope);
        }

        fn delta(&self, seq: i64, message_id: &str, text: &str) {
            self.publish(
                seq,
                false,
                querymt_agent_core::events::AgentEventKind::AssistantContentDelta {
                    content: text.to_string(),
                    message_id: message_id.to_string(),
                },
            );
        }

        fn start_forwarder(&mut self) {
            let (shutdown_tx, _shutdown_rx) = mpsc::channel(1);
            self.forwarder = Some(spawn_event_bridge_forwarder(
                self.fixture.config.event_sink.fanout().clone(),
                self.bridge.clone(),
                self.fixture.handle.clone(),
                Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
                self.translator.clone(),
                self.delivery.clone(),
                shutdown_tx,
            ));
        }

        /// Everything the client receives until a title update `marker`
        /// shows up: state updates (as `state:<state>`), message and thought
        /// chunk texts (as `message:<text>` / `thought:<text>`).
        async fn received_until(&mut self, marker: &str) -> Vec<String> {
            let mut seen = Vec::new();
            loop {
                let message = match self.stashed.pop_front() {
                    Some(message) => message,
                    None => timeout(Duration::from_secs(5), self.bridge_rx.recv())
                        .await
                        .expect("the marker should arrive")
                        .expect("bridge stays open"),
                };
                match message {
                    ClientBridgeMessage::ExtNotification(notification)
                        if notification.method.as_ref()
                            == crate::shared::SESSION_STATE_UPDATE_METHOD =>
                    {
                        let params: serde_json::Value =
                            serde_json::from_str(notification.params.get()).unwrap();
                        seen.push(format!("state:{}", params["state"].as_str().unwrap()));
                    }
                    ClientBridgeMessage::Notification(notification) => match notification.update {
                        SessionUpdate::AgentMessageChunk(chunk) => {
                            if let ContentBlock::Text(text) = chunk.content {
                                seen.push(format!("message:{}", text.text));
                            }
                        }
                        SessionUpdate::AgentThoughtChunk(chunk) => {
                            if let ContentBlock::Text(text) = chunk.content {
                                seen.push(format!("thought:{}", text.text));
                            }
                        }
                        SessionUpdate::SessionInfoUpdate(info)
                            if info.title
                                == querymt_agent_kernel::acp::protocol::MaybeUndefined::Value(
                                    marker.to_string(),
                                ) =>
                        {
                            return seen;
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }

        fn marker(&self, seq: i64, title: &str) {
            self.publish(
                seq,
                true,
                querymt_agent_core::events::AgentEventKind::SessionMetadataUpdated {
                    title: Some(Some(title.to_string())),
                    updated_at: None,
                },
            );
        }

        async fn load(
            &mut self,
        ) -> (
            querymt_agent_kernel::acp::protocol::LoadSessionResponse,
            crate::delivery::LoadHold,
            Option<crate::delivery::LoadCut>,
        ) {
            let load = super::load_session_and_enqueue_replay(
                &self.fixture.handle,
                &self.bridge,
                querymt_agent_kernel::acp::protocol::LoadSessionRequest::new(
                    self.session_id.clone(),
                    std::path::PathBuf::new(),
                ),
                super::StdioLoadContext {
                    delivery: &self.delivery,
                    translator: &self.translator,
                    session_load: &self.session_load,
                    replay_barrier: None,
                },
                None,
            );
            tokio::pin!(load);
            // The load flushes the bridge before answering: serve the barrier.
            loop {
                tokio::select! {
                    result = &mut load => return result.expect("the load answers"),
                    message = self.bridge_rx.recv() => match message {
                        Some(ClientBridgeMessage::Flush { response_tx }) => {
                            let _ = response_tx.send(Ok(()));
                        }
                        Some(other) => self.stashed.push_back(other),
                        None => {}
                    },
                }
            }
        }
    }

    #[tokio::test]
    #[expect(
        clippy::excessive_nesting,
        reason = "baseline debt; split, do not copy"
    )]
    async fn live_and_replayed_metadata_agree_with_persisted_titles() {
        use querymt_agent_kernel::acp::protocol::{ListSessionsRequest, MaybeUndefined};
        use querymt_agent_kernel::send_agent::SendAgent;

        for fallback in [None, Some("Build a scheduler")] {
            let mut rig = LoadRig::new().await;
            let agent = rig.fixture.handle.clone();
            let id = rig.session_id.clone();
            let store = rig.fixture.config.provider.history_store();
            if let Some(summary) = fallback {
                let session = store.get_session(&id).await.unwrap().unwrap();
                store
                    .create_intent_snapshot(querymt_agent_kernel::session::domain::IntentSnapshot {
                        id: 0,
                        session_id: session.id,
                        task_id: None,
                        summary: summary.into(),
                        constraints: None,
                        next_step_hint: None,
                        revision: 1,
                        source: "user_prompt".into(),
                        source_ref: None,
                        created_at: time::OffsetDateTime::now_utc(),
                    })
                    .await
                    .unwrap();
            }
            rig.start_forwarder();
            let (_, hold, cut) = rig.load().await;
            hold.release_with(cut, rig.fixture.config.event_sink.fanout());
            rig.stashed.clear();

            for (name, effective) in [
                (Some("Manual title"), Some("Manual title")),
                (None, fallback),
            ] {
                let updated_at = agent
                    .set_session_title(&id, name.map(str::to_owned))
                    .await
                    .unwrap();
                let expected_title = effective.map_or(MaybeUndefined::Null, |value| {
                    MaybeUndefined::Value(value.to_owned())
                });
                let live = timeout(Duration::from_secs(5), async {
                    loop {
                        if let ClientBridgeMessage::Notification(notice) =
                            rig.bridge_rx.recv().await.unwrap()
                            && let SessionUpdate::SessionInfoUpdate(info) = notice.update
                        {
                            break info;
                        }
                    }
                })
                .await
                .unwrap();
                assert_eq!(live.title, expected_title);
                assert_eq!(live.updated_at, MaybeUndefined::Value(updated_at.clone()));

                let list = agent
                    .list_sessions(ListSessionsRequest::new())
                    .await
                    .unwrap();
                let row = list
                    .sessions
                    .iter()
                    .find(|row| row.session_id.to_string() == id)
                    .unwrap();
                assert_eq!(row.title.as_deref(), effective);
                assert_eq!(row.updated_at.as_deref(), Some(updated_at.as_str()));
                let (response, hold, cut) = rig.load().await;
                hold.release_with(cut, rig.fixture.config.event_sink.fanout());
                let meta = response.meta.unwrap();
                assert_eq!(meta.get("title"), Some(&serde_json::json!(effective)));
                assert_eq!(meta["updatedAt"], updated_at);
                rig.stashed.clear();
            }

            let fanout = rig.fixture.config.event_sink.fanout();
            let mut events = fanout.subscribe();
            assert!(
                agent
                    .set_session_title("missing-session", Some("Must not publish".into()))
                    .await
                    .is_err()
            );
            assert!(
                timeout(Duration::from_millis(100), async {
                    while let Ok(event) = events.recv().await {
                        if event.session_id() == "missing-session" {
                            return;
                        }
                    }
                })
                .await
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn replay_corrects_stale_metadata_without_adding_patches() {
        use querymt_agent_core::events::AgentEventKind;
        use querymt_agent_kernel::acp::protocol::MaybeUndefined;

        let mut rig = LoadRig::new().await;
        let store = rig.fixture.config.provider.history_store();
        store
            .set_session_name_with_title(&rig.session_id, Some("Persisted title".into()))
            .await
            .unwrap();
        for with_patch in [false, true] {
            if with_patch {
                rig.fixture
                    .config
                    .emit_event_persisted(
                        &rig.session_id,
                        AgentEventKind::SessionMetadataUpdated {
                            title: Some(Some("Stale journal title".into())),
                            updated_at: Some("2000-01-01T00:00:00Z".into()),
                        },
                    )
                    .await
                    .unwrap();
            }
            let (response, hold, cut) = rig.load().await;
            hold.release_with(cut, rig.fixture.config.event_sink.fanout());
            let meta = response.meta.unwrap();
            assert_eq!(meta["title"], "Persisted title");
            // Materializing a session can advance its activity independently of naming.
            let committed = store
                .get_session_title(&rig.session_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(meta["updatedAt"], committed.updated_at);
            let patches: Vec<_> = rig
                .stashed
                .drain(..)
                .filter_map(|message| match message {
                    ClientBridgeMessage::Notification(notice) => match notice.update {
                        SessionUpdate::SessionInfoUpdate(info) => Some(info),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            assert_eq!(patches.len(), usize::from(with_patch));
            if let Some(info) = patches.first() {
                assert_eq!(info.title, MaybeUndefined::Value("Persisted title".into()));
                assert_eq!(
                    info.updated_at,
                    MaybeUndefined::Value(committed.updated_at.clone())
                );
            }
        }
    }

    impl Drop for LoadRig {
        fn drop(&mut self) {
            if let Some(forwarder) = self.forwarder.take() {
                forwarder.abort();
            }
        }
    }

    #[tokio::test]
    async fn message_streaming_at_the_load_arrives_in_full() {
        let mut rig = LoadRig::new().await;
        // 400 characters streamed before this connection looked at the session.
        for (seq, chunk) in [(2, "a"), (3, "b"), (4, "c"), (5, "d")] {
            rig.delta(seq, "m1", &chunk.repeat(100));
        }
        rig.start_forwarder();
        tokio::task::yield_now().await;

        let (_response, hold, cut) = rig.load().await;
        // More text streams while the load is being answered.
        rig.delta(6, "m1", &"e".repeat(50));
        hold.release_with(cut, rig.fixture.config.event_sink.fanout());
        // The rest of the message, then its stored form.
        rig.delta(7, "m1", &"f".repeat(300));
        rig.publish(
            8,
            true,
            querymt_agent_core::events::AgentEventKind::AssistantMessageStored {
                content: format!(
                    "{}{}{}{}{}{}",
                    "a".repeat(100),
                    "b".repeat(100),
                    "c".repeat(100),
                    "d".repeat(100),
                    "e".repeat(50),
                    "f".repeat(300)
                ),
                thinking: None,
                reasoning_parts: Vec::new(),
                message_id: Some("m1".into()),
            },
        );
        rig.marker(9, "after-stored");

        let seen = rig.received_until("after-stored").await;
        let messages: Vec<&str> = seen
            .iter()
            .filter_map(|entry| entry.strip_prefix("message:"))
            .collect();
        // The text up to the answer is one chunk, the rest follows, and the
        // stored message adds nothing: the client holds the message once.
        assert_eq!(messages.len(), 2, "{seen:?}");
        assert_eq!(messages[0].len(), 450);
        assert!(messages[0].starts_with(&"a".repeat(100)));
        assert_eq!(messages[1], "f".repeat(300));
    }

    #[tokio::test]
    async fn reasoning_streaming_at_the_load_arrives_in_full() {
        let mut rig = LoadRig::new().await;
        rig.publish(
            2,
            false,
            querymt_agent_core::events::AgentEventKind::AssistantThinkingDelta {
                content: "considering ".into(),
                message_id: "m1".into(),
                part_id: Some("p1".into()),
            },
        );
        rig.publish(
            3,
            false,
            querymt_agent_core::events::AgentEventKind::AssistantThinkingDelta {
                content: "options".into(),
                message_id: "m1".into(),
                part_id: Some("p1".into()),
            },
        );
        rig.start_forwarder();
        tokio::task::yield_now().await;

        let (_response, hold, cut) = rig.load().await;
        hold.release_with(cut, rig.fixture.config.event_sink.fanout());
        rig.publish(
            4,
            false,
            querymt_agent_core::events::AgentEventKind::AssistantThinkingDelta {
                content: " and more".into(),
                message_id: "m1".into(),
                part_id: Some("p1".into()),
            },
        );
        rig.marker(5, "after-reasoning");

        let seen = rig.received_until("after-reasoning").await;
        let thoughts: Vec<&str> = seen
            .iter()
            .filter_map(|entry| entry.strip_prefix("thought:"))
            .collect();
        assert_eq!(thoughts, ["considering options", " and more"], "{seen:?}");
    }

    #[expect(
        clippy::multiple_inherent_impl,
        reason = "baseline debt; split, do not copy"
    )]
    impl LoadRig {
        /// Publish one generated envelope through the agent's event sink:
        /// durable events are journaled, ephemeral ones only streamed.
        async fn emit_envelope(&self, envelope: &querymt_agent_core::events::EventEnvelope) {
            let mut kind = envelope.kind().clone();
            // Attempts are charged to the session that journals them.
            querymt_agent_session_core::testing::charge_to_session(&mut kind, &self.session_id);
            let sink = &self.fixture.config.event_sink;
            match envelope {
                querymt_agent_core::events::EventEnvelope::Durable(_) => {
                    sink.emit_durable(&self.session_id, kind)
                        .await
                        .expect("the event is journaled");
                }
                querymt_agent_core::events::EventEnvelope::Ephemeral(_) => {
                    sink.emit_ephemeral(&self.session_id, kind);
                }
            }
        }

        /// What the client received, as reducer inputs, until the session
        /// reports `idle` for `run_id`.
        async fn received_inputs_until_idle(
            &mut self,
            run_id: &str,
        ) -> Vec<querymt_agent_session_core::input::SessionInput> {
            use querymt_agent_session_core::input::SessionInput;
            let mut inputs = Vec::new();
            loop {
                let message = match self.stashed.pop_front() {
                    Some(message) => message,
                    None => timeout(Duration::from_secs(5), self.bridge_rx.recv())
                        .await
                        .expect("the run should report idle")
                        .expect("bridge stays open"),
                };
                match message {
                    ClientBridgeMessage::ExtNotification(notification)
                        if notification.method.as_ref()
                            == crate::shared::SESSION_STATE_UPDATE_METHOD =>
                    {
                        let params: serde_json::Value =
                            serde_json::from_str(notification.params.get()).unwrap();
                        let done = params["state"] == "idle" && params["runId"] == run_id;
                        inputs.push(SessionInput::StateUpdate {
                            notification: params,
                            at_ms: 0,
                        });
                        if done {
                            return inputs;
                        }
                    }
                    ClientBridgeMessage::Notification(notification) => {
                        inputs.push(SessionInput::AcpNotification {
                            notification: serde_json::to_value(&notification).unwrap(),
                            replayed: false,
                            at_ms: 0,
                        });
                    }
                    _ => {}
                }
            }
        }
    }

    /// A client attaches while an assistant message is streaming (spec:
    /// Load during a run). The snapshot holds everything journaled, the
    /// load hands over the text streamed so far, and the rest arrives live;
    /// the view must equal the one of a client that saw the whole stream.
    #[tokio::test]
    async fn load_during_a_run_continues_seamlessly() {
        use crate::session_core_conformance::{
            comparable, gpui_capabilities, journal, live_envelopes, live_stream,
        };
        use querymt_agent_core::events::{AgentEventKind, EventEnvelope};
        use querymt_agent_session_core::SessionCore;
        use querymt_agent_session_core::input::SessionInput;
        use querymt_agent_session_core::testing::TraceSpec;

        let events = journal(TraceSpec::small(3));
        let reference = {
            let mut core = SessionCore::new("s1");
            let report = core.apply(&live_stream(&events));
            assert!(report.errors.is_empty(), "{report:?}");
            comparable(&core)
        };

        // The envelopes the agent publishes, and the cut: inside the third
        // reply, after its first streamed piece.
        let mut blocked = std::collections::HashSet::new();
        let envelopes: Vec<EventEnvelope> = events
            .iter()
            .flat_map(|event| live_envelopes(event, &mut blocked))
            .collect();
        let first_piece = envelopes
            .iter()
            .position(|envelope| {
                matches!(
                    envelope.kind(),
                    AgentEventKind::AssistantContentDelta { message_id, .. } if message_id == "a2"
                )
            })
            .expect("the third reply streams");
        let (before_cut, after_cut) = envelopes.split_at(first_piece + 1);
        let (during_load, rest) = after_cut.split_at(1);
        assert!(
            matches!(
                during_load[0].kind(),
                AgentEventKind::AssistantContentDelta { .. }
            ),
            "the load answers between two pieces of the message"
        );
        let last_run = events
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                AgentEventKind::RunCompleted { run_id, .. } => Some(run_id.clone()),
                _ => None,
            })
            .expect("the trace ends a run");

        let mut rig = LoadRig::new().await;
        rig.session_load.lock().unwrap().snapshot_history = true;
        rig.translator
            .lock()
            .unwrap()
            .set_capabilities(gpui_capabilities());
        for envelope in before_cut {
            rig.emit_envelope(envelope).await;
        }
        rig.start_forwarder();
        tokio::task::yield_now().await;

        let (response, hold, cut) = rig.load().await;
        // What the load found: the run in progress (the test agent has no
        // actor running it, so it is set as the runtime status would).
        rig.translator
            .lock()
            .unwrap()
            .seed_run_state(&rig.session_id, Some("r2".into()), false);
        for envelope in during_load {
            rig.emit_envelope(envelope).await;
        }
        hold.release_with(cut, rig.fixture.config.event_sink.fanout());
        for envelope in rest {
            rig.emit_envelope(envelope).await;
        }

        let mut inputs = vec![SessionInput::SnapshotLoaded {
            response: serde_json::to_value(&response).unwrap(),
        }];
        inputs.extend(rig.received_inputs_until_idle(&last_run).await);
        let mut core = SessionCore::new(rig.session_id.clone());
        let report = core.apply(&inputs);
        assert!(report.errors.is_empty(), "{report:?}");
        crate::session_core_conformance::assert_same_view(
            "load during a run",
            &comparable(&core),
            &reference,
        );
    }

    #[tokio::test]
    async fn current_state_after_a_load() {
        let mut rig = LoadRig::new().await;
        rig.start_forwarder();
        tokio::task::yield_now().await;

        // The load finds a run in progress; a delta arrives while it answers.
        let hold = rig.delivery.begin_load(&rig.session_id);
        rig.translator
            .lock()
            .unwrap()
            .seed_run_state(&rig.session_id, Some("run-7".into()), false);
        rig.delta(3, "m1", "live");
        hold.release(crate::delivery::LoadCut::default(), None);
        rig.marker(4, "after-load");

        let seen = rig.received_until("after-load").await;
        // One state update first, then the held update; no historical state.
        assert_eq!(seen, ["state:running", "message:live"]);
    }

    #[tokio::test]
    async fn a_held_event_before_the_cut_is_not_sent() {
        let mut rig = LoadRig::new().await;
        rig.start_forwarder();
        tokio::task::yield_now().await;

        let hold = rig.delivery.begin_load(&rig.session_id);
        rig.delta(2, "m1", "inside the snapshot");
        rig.delta(5, "m2", "after the cut");
        // The answer contains everything up to session_seq 3.
        hold.release(
            crate::delivery::LoadCut {
                session_seq: 3,
                local_stream_seq: 0,
            },
            None,
        );
        rig.marker(6, "after-cut");

        let seen = rig.received_until("after-cut").await;
        assert_eq!(seen, ["message:after the cut"]);
    }

    #[tokio::test]
    async fn run_state_updates_arrive_in_order_through_the_bridge() {
        use querymt_agent_core::events::{
            AgentEventKind, DurableEvent, EventEnvelope, EventOrigin,
        };
        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let (bridge_tx, mut bridge_rx) = mpsc::channel(16);
        let (shutdown_tx, _shutdown_rx) = mpsc::channel(1);
        let forwarder = spawn_event_bridge_forwarder(
            fixture.config.event_sink.fanout().clone(),
            ClientBridgeSender::new(bridge_tx),
            fixture.handle.clone(),
            Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            Arc::new(std::sync::Mutex::new(AcpLiveEventTranslator::new())),
            crate::delivery::ConnectionDelivery::new(
                Some(fixture.config.event_sink.journal().clone()),
                tokio_util::sync::CancellationToken::new(),
            ),
            shutdown_tx,
        );
        tokio::task::yield_now().await;
        let event = |seq: i64, kind: AgentEventKind| {
            EventEnvelope::Durable(DurableEvent {
                session_seq: seq,
                event_id: format!("e{seq}"),
                stream_seq: seq,
                session_id: "parent".into(),
                timestamp: 0,
                origin: EventOrigin::Local,
                source_node: None,
                kind,
            })
        };
        // A run that starts and ends back to back, with a wait in between.
        let fanout = fixture.config.event_sink.fanout();
        fanout.publish(event(
            1,
            AgentEventKind::RunStarted {
                run_id: "run-1".into(),
                origin: "interactive".into(),
            },
        ));
        fanout.publish(event(
            2,
            AgentEventKind::PermissionRequested {
                permission_id: "perm-1".into(),
                task_id: None,
                tool_name: "shell".into(),
                reason: "approval".into(),
                tool_call_id: "call-1".into(),
                request: None,
            },
        ));
        fanout.publish(event(
            3,
            AgentEventKind::PermissionGranted {
                permission_id: "perm-1".into(),
                granted: true,
            },
        ));
        fanout.publish(event(
            4,
            AgentEventKind::RunCompleted {
                run_id: "run-1".into(),
                outcome: "completed".into(),
                stop_type: None,
                reason: None,
            },
        ));

        let mut seen = Vec::new();
        while seen.len() < 4 {
            let message = timeout(Duration::from_secs(2), bridge_rx.recv())
                .await
                .expect("state update should arrive")
                .expect("bridge should remain open");
            let ClientBridgeMessage::ExtNotification(notification) = message else {
                continue;
            };
            if notification.method.as_ref() != crate::shared::SESSION_STATE_UPDATE_METHOD {
                continue;
            }
            let params: serde_json::Value =
                serde_json::from_str(notification.params.get()).expect("valid params");
            assert_eq!(params["sessionId"], "parent");
            assert_eq!(params["runId"], "run-1");
            seen.push(params["state"].as_str().unwrap().to_string());
        }
        assert_eq!(seen, ["running", "requires_action", "running", "idle"]);
        forwarder.abort();
    }

    #[tokio::test]
    async fn delegation_update_uses_typed_ext_notification_bridge() {
        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let (bridge_tx, mut bridge_rx) = mpsc::channel(4);
        let (shutdown_tx, _shutdown_rx) = mpsc::channel(1);
        let forwarder = spawn_event_bridge_forwarder(
            fixture.config.event_sink.fanout().clone(),
            ClientBridgeSender::new(bridge_tx),
            fixture.handle.clone(),
            Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            Arc::new(std::sync::Mutex::new(AcpLiveEventTranslator::new())),
            crate::delivery::ConnectionDelivery::new(
                Some(fixture.config.event_sink.journal().clone()),
                tokio_util::sync::CancellationToken::new(),
            ),
            shutdown_tx,
        );
        tokio::task::yield_now().await;
        let delegation = querymt_agent_kernel::session::domain::Delegation {
            isolation: Default::default(),
            id: 0,
            public_id: "delegation-1".into(),
            session_id: 0,
            task_id: None,
            target_agent_id: "coder".into(),
            objective: "Implement it".into(),
            objective_hash: querymt_agent_core::hash::RapidHash::default(),
            context: None,
            constraints: None,
            expected_output: None,
            verification_spec: None,
            planning_summary: None,
            status: querymt_agent_kernel::session::domain::DelegationStatus::Requested,
            retry_count: 0,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            completed_at: None,
        };
        fixture.config.event_sink.fanout().publish(
            querymt_agent_core::events::EventEnvelope::Durable(
                querymt_agent_core::events::DurableEvent {
                    session_seq: 0,
                    event_id: "event-1".into(),
                    stream_seq: 1,
                    session_id: "parent-1".into(),
                    timestamp: 10,
                    origin: querymt_agent_core::events::EventOrigin::Local,
                    source_node: None,
                    kind: querymt_agent_core::events::AgentEventKind::DelegationRequested {
                        delegation,
                        tool_call_id: Some("call-1".into()),
                        batch_id: None,
                        cycle_id: None,
                        handoff_from: None,
                    },
                },
            ),
        );

        let message = timeout(Duration::from_secs(2), bridge_rx.recv())
            .await
            .expect("notification should arrive")
            .expect("bridge should remain open");
        match message {
            ClientBridgeMessage::ExtNotification(notification) => {
                assert_eq!(
                    notification.method.as_ref(),
                    crate::shared::QMT_NOTIFICATION_DELEGATION_UPDATE
                );
                let params: serde_json::Value =
                    serde_json::from_str(notification.params.get()).expect("valid params");
                assert_eq!(params["delegationId"], "delegation-1");
                assert_eq!(params["toolCallId"], "call-1");
            }
            _ => panic!("expected extension notification"),
        }
        forwarder.abort();
    }

    #[test]
    fn outbound_workspace_query_preserves_wire_extension_method() {
        let request = agent_ext_request(
            "_workspace/query",
            serde_json::json!({ "sessionId": "s-1" }),
        )
        .expect("agent ext request");

        assert_eq!(request.method(), "_workspace/query");
        match &request {
            AgentRequest::ExtMethodRequest(ext) => {
                assert_eq!(ext.method.as_ref(), "_workspace/query");
            }
            other => panic!("expected ext request, got {other:?}"),
        }

        let untyped = request.to_untyped_message().expect("untyped ext request");
        assert_eq!(untyped.method, "_workspace/query");
    }

    #[test]
    fn native_elicitation_request_preserves_scope_schema_and_metadata() {
        let request = create_elicitation_request(
            "e-1",
            "s-1".to_string(),
            "Please answer 2 questions.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "q0": {
                        "type": "string",
                        "title": "First",
                        "oneOf": [{"const": "A", "title": "A"}]
                    },
                    "q1": {
                        "type": "array",
                        "title": "Second",
                        "items": {"anyOf": [{"const": "B", "title": "B"}]}
                    }
                },
                "required": ["q0", "q1"]
            }),
            "builtin:question",
        )
        .expect("native elicitation request");

        let value = serde_json::to_value(&request).expect("serialize request");
        assert_eq!(value["mode"], "form");
        assert_eq!(value["sessionId"], "s-1");
        assert_eq!(value["message"], "Please answer 2 questions.");
        assert_eq!(
            value["requestedSchema"]["properties"]["q0"]["oneOf"][0]["const"],
            "A"
        );
        assert_eq!(
            value["requestedSchema"]["properties"]["q1"]["items"]["anyOf"][0]["const"],
            "B"
        );
        let keys: Vec<&String> = value["requestedSchema"]["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .collect();
        assert_eq!(keys, ["q0", "q1"], "question order is kept");
        assert_eq!(
            value["requestedSchema"]["required"],
            serde_json::json!(["q0", "q1"])
        );
        assert_eq!(value["_meta"]["querymt"]["elicitation_id"], "e-1");
        assert_eq!(value["_meta"]["querymt"]["source"], "builtin:question");
        assert_eq!(request.method(), "elicitation/create");
    }

    #[test]
    fn native_elicitation_rejects_invalid_schema() {
        let result = create_elicitation_request(
            "e-1",
            "s-1".to_string(),
            "Invalid".to_string(),
            serde_json::json!({"type": "object", "properties": {"nested": {"type": "object"}}}),
            "test",
        );

        assert!(result.is_err());
    }

    #[test]
    fn native_elicitation_preserves_decline_and_cancel_actions() {
        let declined = super::convert_elicitation_response(
            querymt_agent_kernel::acp::protocol::CreateElicitationResponse::new(
                AcpElicitationAction::Decline,
            ),
        )
        .expect("decline response");
        let cancelled = super::convert_elicitation_response(
            querymt_agent_kernel::acp::protocol::CreateElicitationResponse::new(
                AcpElicitationAction::Cancel,
            ),
        )
        .expect("cancel response");

        assert_eq!(declined.action, ElicitationAction::Decline);
        assert_eq!(cancelled.action, ElicitationAction::Cancel);
        assert_eq!(declined.content, None);
        assert_eq!(cancelled.content, None);
    }

    /// A stdio forwarder that falls behind the live buffer recovers the missed
    /// durable updates from the journal and keeps forwarding, in order.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stdio_forwarder_recovers_from_broadcast_lag_in_order() {
        const TOTAL: usize = 1_400; // more than the 1024-slot live buffer

        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let session_id = "stdio-lagging-session";
        // A one-slot bridge that nobody drains yet stalls the forwarder while
        // the session keeps producing events.
        let (bridge_tx, mut bridge_rx) = mpsc::channel(1);
        let (shutdown_tx, _shutdown_rx) = mpsc::channel(1);
        let forwarder = spawn_event_bridge_forwarder(
            fixture.config.event_sink.fanout().clone(),
            ClientBridgeSender::new(bridge_tx),
            fixture.handle.clone(),
            Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            Arc::new(std::sync::Mutex::new(AcpLiveEventTranslator::new())),
            crate::delivery::ConnectionDelivery::new(
                Some(fixture.config.event_sink.journal().clone()),
                tokio_util::sync::CancellationToken::new(),
            ),
            shutdown_tx,
        );
        tokio::task::yield_now().await;

        let stream = fixture.config.event_sink.session_stream(session_id);
        let stored =
            |content: String| querymt_agent_core::events::AgentEventKind::AssistantMessageStored {
                content,
                thinking: None,
                reasoning_parts: Vec::new(),
                message_id: None,
            };
        for n in 1..=TOTAL {
            stream.emit(stored(format!("m{n}")));
        }
        timeout(Duration::from_secs(20), async {
            while stream.published_tip() < TOTAL as i64 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("all events published");

        async fn next_text(
            bridge_rx: &mut mpsc::Receiver<ClientBridgeMessage>,
            wait: Duration,
        ) -> Option<String> {
            loop {
                let message = timeout(wait, bridge_rx.recv()).await.ok()??;
                if let ClientBridgeMessage::Notification(notification) = message {
                    let json = serde_json::to_value(&notification).unwrap();
                    return json["update"]["content"]["text"]
                        .as_str()
                        .map(str::to_string);
                }
            }
        }

        let mut received = Vec::with_capacity(TOTAL);
        while received.len() < TOTAL {
            let text = next_text(&mut bridge_rx, Duration::from_secs(20))
                .await
                .unwrap_or_else(|| {
                    panic!(
                        "forwarder stopped after {} of {TOTAL} updates",
                        received.len()
                    )
                });
            received.push(text);
        }
        let expected: Vec<String> = (1..=TOTAL).map(|n| format!("m{n}")).collect();
        assert_eq!(
            received, expected,
            "every durable update arrives once, in production order"
        );

        stream.emit(stored("after-lag".to_string()));
        let text = next_text(&mut bridge_rx, Duration::from_secs(5))
            .await
            .expect("update after recovery");
        assert_eq!(text, "after-lag");
        forwarder.abort();
    }

    #[tokio::test]
    async fn stdio_transport_error_keeps_original_elicitation_waiter_pending() {
        let fixture = querymt_agent_kernel::test_utils::TestAgent::new().await;
        let session_id = "stdio-recoverable-session";
        let elicitation_id = "stdio-recoverable-elicitation";
        let (waiter_tx, mut waiter_rx) = tokio::sync::oneshot::channel();
        querymt_agent_kernel::elicitation::insert_pending_elicitation(
            &fixture.handle.pending_elicitations(),
            elicitation_id.to_string(),
            session_id.to_string(),
            waiter_tx,
        )
        .await;

        let (bridge_tx, mut bridge_rx) = mpsc::channel(4);
        let (shutdown_tx, _shutdown_rx) = mpsc::channel(1);
        let forwarder = spawn_event_bridge_forwarder(
            fixture.config.event_sink.fanout().clone(),
            ClientBridgeSender::new(bridge_tx),
            fixture.handle.clone(),
            Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            Arc::new(std::sync::Mutex::new(AcpLiveEventTranslator::new())),
            crate::delivery::ConnectionDelivery::new(
                Some(fixture.config.event_sink.journal().clone()),
                tokio_util::sync::CancellationToken::new(),
            ),
            shutdown_tx,
        );
        tokio::task::yield_now().await;
        fixture.config.event_sink.fanout().publish(
            querymt_agent_core::events::EventEnvelope::Ephemeral(
                querymt_agent_core::events::EphemeralEvent {
                    session_seq: 0,
                    session_id: session_id.to_string(),
                    timestamp: 0,
                    origin: querymt_agent_core::events::EventOrigin::Local,
                    source_node: None,
                    kind: querymt_agent_core::events::AgentEventKind::ElicitationRequested {
                        elicitation_id: elicitation_id.to_string(),
                        session_id: session_id.to_string(),
                        message: "Choose".to_string(),
                        requested_schema: serde_json::json!({"type": "object"}),
                        source: "builtin:question".to_string(),
                    },
                },
            ),
        );

        let message = timeout(Duration::from_secs(2), bridge_rx.recv())
            .await
            .expect("elicitation should reach stdio bridge")
            .expect("bridge channel should remain open");
        let ClientBridgeMessage::Elicit { response_tx, .. } = message else {
            panic!("expected elicitation bridge message");
        };
        response_tx
            .send(Err(
                agent_client_protocol::Error::internal_error().data("disconnected")
            ))
            .expect("forwarder should await the result");
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }

        assert!(
            fixture
                .handle
                .pending_elicitations()
                .lock()
                .await
                .contains_key(elicitation_id)
        );
        assert!(matches!(
            waiter_rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        forwarder.abort();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn native_elicitation_round_trip_uses_typed_acp_request() {
        let (client_stream, server_stream) = tokio::io::duplex(8192);
        let (client_read, client_write) = split(client_stream);
        let (server_read, server_write) = split(server_stream);
        let seen_request = Arc::new(Mutex::new(None::<CreateElicitationRequest>));
        let seen_request_for_handler = seen_request.clone();

        let client_task = tokio::spawn(async move {
            Client
                .v1()
                .on_receive_request(
                    async move |request: CreateElicitationRequest, responder, _cx| {
                        *seen_request_for_handler.lock().await = Some(request);
                        let content = BTreeMap::from([
                            (
                                "q0".to_string(),
                                ElicitationContentValue::String("Production".to_string()),
                            ),
                            (
                                "q1".to_string(),
                                ElicitationContentValue::StringArray(vec![
                                    "Linux".to_string(),
                                    "typed answer".to_string(),
                                ]),
                            ),
                        ]);
                        responder.respond(
                            querymt_agent_kernel::acp::protocol::CreateElicitationResponse::new(
                                AcpElicitationAction::Accept(
                                    ElicitationAcceptAction::new().content(content),
                                ),
                            ),
                        )
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_to(ByteStreams::new(
                    client_write.compat_write(),
                    client_read.compat(),
                ))
                .await
                .expect("client should run")
        });

        let (bridge_tx, bridge_rx) = mpsc::channel::<ClientBridgeMessage>(4);
        let bridge = ClientBridgeSender::new(bridge_tx);
        let server = Agent.v1().connect_with(
            ByteStreams::new(server_write.compat_write(), server_read.compat()),
            async move |connection| {
                run_bridge_task(bridge_rx, connection).await;
                Ok(())
            },
        );
        let interaction = async move {
            let response = bridge
                .elicit(
                    "e-2".to_string(),
                    "s-2".to_string(),
                    "Pick a target".to_string(),
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "q0": {
                                "type": "string",
                                "oneOf": [{"const": "Production", "title": "Production"}]
                            },
                            "q1": {
                                "type": "array",
                                "items": {"anyOf": [{"const": "Linux", "title": "Linux"}]}
                            }
                        },
                        "required": ["q0", "q1"]
                    }),
                    "builtin:question".to_string(),
                )
                .await
                .expect("elicitation should succeed");

            assert_eq!(response.action, ElicitationAction::Accept);
            assert_eq!(
                response.content,
                Some(serde_json::json!({
                    "q0": "Production",
                    "q1": ["Linux", "typed answer"]
                }))
            );

            let invalid_result = bridge
                .elicit(
                    "e-invalid".to_string(),
                    "s-2".to_string(),
                    "Invalid schema".to_string(),
                    serde_json::json!({
                        "type": "object",
                        "properties": {"nested": {"type": "object"}}
                    }),
                    "test".to_string(),
                )
                .await;
            assert!(invalid_result.is_err());

            bridge
                .notify(SessionNotification::new(
                    SessionId::from("s-2"),
                    querymt_agent_kernel::acp::protocol::SessionUpdate::AgentMessageChunk(
                        querymt_agent_kernel::acp::protocol::ContentChunk::new(
                            querymt_agent_kernel::acp::protocol::ContentBlock::Text(
                                querymt_agent_kernel::acp::protocol::TextContent::new(
                                    "still alive",
                                ),
                            ),
                        ),
                    ),
                ))
                .await
                .expect("bridge should remain alive after elicitation failure");
        };

        let (server_result, ()) = timeout(Duration::from_secs(2), async {
            tokio::join!(server, interaction)
        })
        .await
        .expect("ordinary-runtime elicitation round trip should finish");
        server_result.expect("server should stop cleanly after bridge closes");

        let request = seen_request
            .lock()
            .await
            .clone()
            .expect("client should receive request");
        let request_value = serde_json::to_value(request).expect("serialize captured request");
        assert_eq!(request_value["sessionId"], "s-2");
        assert_eq!(request_value["_meta"]["querymt"]["elicitation_id"], "e-2");

        client_task.abort();
        let _ = client_task.await;
    }

    /// A client that goes away (its app quit: stdin reaches EOF) ends the
    /// connection, even though the agent still holds the bridge sender.
    /// Otherwise `qmtcode --acp` would outlive the app that started it.
    #[tokio::test(flavor = "multi_thread")]
    async fn stdin_eof_ends_the_connection_while_the_bridge_is_open() {
        let (client_stream, server_stream) = tokio::io::duplex(4096);
        let (server_read, server_write) = split(server_stream);
        let (bridge_tx, bridge_rx) = mpsc::channel::<ClientBridgeMessage>(4);
        let server = Agent.v1().connect_with(
            ByteStreams::new(server_write.compat_write(), server_read.compat()),
            async move |connection| {
                run_bridge_task(bridge_rx, connection).await;
                Ok(())
            },
        );
        // The client end closes: the server's read side sees EOF.
        drop(client_stream);
        timeout(Duration::from_secs(5), server)
            .await
            .expect("the connection should end when stdin closes")
            .expect("the connection should end cleanly");
        // Held until here: the bridge closing is not what ended it.
        drop(bridge_tx);
    }

    #[tokio::test]
    async fn spawned_prompt_handler_keeps_cancel_unblocked() {
        let prompt_started = Arc::new(Notify::new());
        let release_prompt = Arc::new(Notify::new());
        let cancel_seen = Arc::new(Notify::new());
        let cancel_flag = Arc::new(Mutex::new(false));

        let prompt_started_for_handler = prompt_started.clone();
        let release_prompt_for_handler = release_prompt.clone();
        let cancel_seen_for_handler = cancel_seen.clone();
        let cancel_flag_for_handler = cancel_flag.clone();

        let (client, server) = tokio::io::duplex(4096);
        let (client_read, mut client_write) = split(client);
        let (server_read, server_write) = split(server);

        let server_task = tokio::spawn(async move {
            Agent
                .v1()
                .on_receive_request(
                    async move |_req: PromptRequest, responder, cx| {
                        let prompt_started = prompt_started_for_handler.clone();
                        let release_prompt = release_prompt_for_handler.clone();
                        cx.spawn(async move {
                            prompt_started.notify_one();
                            release_prompt.notified().await;
                            responder.respond(PromptResponse::new(StopReason::Cancelled))
                        })?;
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_notification(
                    async move |_notif: CancelNotification, _cx| {
                        *cancel_flag_for_handler.lock().await = true;
                        cancel_seen_for_handler.notify_one();
                        Ok(())
                    },
                    agent_client_protocol::on_receive_notification!(),
                )
                .connect_to(ByteStreams::new(
                    server_write.compat_write(),
                    server_read.compat(),
                ))
                .await
                .expect("server should run")
        });

        let mut reader = BufReader::new(client_read);

        client_write
            .write_all(
                br#"{"jsonrpc":"2.0","id":1,"method":"session/prompt","params":{"sessionId":"s-1","prompt":[{"type":"text","text":"long task"}]}}
{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s-1"}}
"#,
            )
            .await
            .expect("requests should write");

        timeout(Duration::from_secs(2), prompt_started.notified())
            .await
            .expect("prompt handler should start");
        timeout(Duration::from_secs(2), cancel_seen.notified())
            .await
            .expect("cancel should be processed while prompt is blocked");
        assert!(
            *cancel_flag.lock().await,
            "cancel should be processed before the prompt is released"
        );

        release_prompt.notify_one();

        let mut response = String::new();
        timeout(Duration::from_secs(2), reader.read_line(&mut response))
            .await
            .expect("response should arrive")
            .expect("response should read");
        assert!(response.contains("\"stopReason\":\"cancelled\""));

        drop(reader);
        drop(client_write);
        server_task.abort();
        let _ = server_task.await;
    }
}
