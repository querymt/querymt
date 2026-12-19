use super::ext_methods::Sessions;
use super::utils::{ext_json_response, format_prefixed_error_chain};
use super::*;
use crate::error::AgentError;
use crate::session::error::SessionError;
use crate::session::location::{SessionLocation, resolve_session_location};
use serde::Deserialize;
use typeshare::typeshare;

#[derive(Debug, serde::Deserialize)]
struct UndoSessionRequest {
    session_id: String,
    message_id: String,
}

#[derive(Debug, serde::Deserialize)]
struct SessionIdRequest {
    session_id: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GetSessionLifecycleRequest {
    session_id: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SetSessionLifecycleRequest {
    session_id: String,
    #[serde(default, deserialize_with = "deserialize_patch_bool")]
    resolved: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch_bool")]
    archived: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct SetSessionPinnedRequest {
    session_id: String,
    pinned: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetTitleRequest {
    session_id: String,
    // Require the key even though a null value is valid.
    #[serde(deserialize_with = "Option::deserialize")]
    title: Option<String>,
}

fn deserialize_patch_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    bool::deserialize(deserializer).map(Some)
}

#[derive(Debug, serde::Deserialize)]
struct SubmitInputRequest {
    session_id: String,
    prompt: Vec<crate::acp::protocol::ContentBlock>,
    #[serde(default)]
    expected_run_id: Option<String>,
    #[serde(default)]
    client_input_id: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct DiscardQueuedInputRequest {
    session_id: String,
    input_id: String,
}

/// A single entry of a session's undo stack.
#[typeshare]
#[derive(Debug, serde::Serialize)]
struct UndoStackFrameResponse {
    message_id: String,
    /// `true` when the undo that produced this frame failed part-way. Redo
    /// can still restore the state before that undo, but the frame is
    /// discarded by the next prompt.
    restore_failed: bool,
}

#[typeshare]
#[derive(Debug, serde::Serialize)]
struct UndoSessionResponse {
    success: bool,
    message: Option<String>,
    reverted_files: Vec<String>,
    message_id: Option<String>,
    undo_stack: Vec<UndoStackFrameResponse>,
}

#[typeshare]
#[derive(Debug, serde::Serialize)]
struct RedoSessionResponse {
    success: bool,
    message: Option<String>,
    undo_stack: Vec<UndoStackFrameResponse>,
}

#[typeshare]
#[derive(Debug, serde::Serialize)]
struct UndoStackResponse {
    undo_stack: Vec<UndoStackFrameResponse>,
}

impl Sessions {
    pub(super) async fn handle_ext_session_get_lifecycle(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: GetSessionLifecycleRequest = parse_session_op_request(&req)?;
        let lifecycle = runtime
            .get_session_lifecycle_unloaded(&parsed.session_id)
            .await
            .map_err(|error| Error::internal_error().data(error.to_string()))?;
        ext_json_response(&lifecycle)
    }

    pub(super) async fn handle_ext_session_set_lifecycle(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: SetSessionLifecycleRequest = parse_session_op_request(&req)?;
        let patch = crate::session::lifecycle::SessionLifecyclePatch {
            resolved: parsed.resolved,
            archived: parsed.archived,
        };
        patch
            .validate()
            .map_err(|error| Error::invalid_params().data(error.to_string()))?;
        let lifecycle = runtime
            .patch_session_lifecycle_unloaded(&parsed.session_id, &patch)
            .await
            .map_err(|error| Error::internal_error().data(error.to_string()))?;
        ext_json_response(&lifecycle)
    }

    pub(super) async fn handle_ext_session_set_pinned(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: SetSessionPinnedRequest = parse_session_op_request(&req)?;
        let store = runtime.config.provider.history_store();
        if !store.supports_session_pins() {
            return Err(Error::method_not_found());
        }
        let (pin, changed) = store
            .set_session_pinned(&parsed.session_id, parsed.pinned)
            .await
            .map_err(|error| match error {
                crate::session::error::SessionError::SessionNotFound(_) => {
                    Error::invalid_params().data(error.to_string())
                }
                other => Error::internal_error().data(other.to_string()),
            })?;
        if changed {
            crate::control::notifications::emit_session_pins_changed_notification(
                runtime,
                &parsed.session_id,
            )
            .await;
        }
        ext_json_response(&pin)
    }

    pub(super) async fn handle_ext_session_set_title(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let store = runtime.config.provider.history_store();
        if !store.supports_session_naming() {
            return Err(Error::method_not_found());
        }
        let SetTitleRequest { session_id, title } = parse_session_op_request(&req)?;
        if session_id.trim().is_empty() {
            return Err(Error::new(-32602, "sessionId must not be blank"));
        }
        let title = title.as_deref().map(validate_session_title).transpose()?;
        let owner = Sessions::session_title_owner(runtime, &session_id).await?;
        let committed = owner
            .as_deref()
            .unwrap_or(runtime)
            .commit_session_title(&session_id, title)
            .await
            .map_err(title_storage_error)?;
        ext_json_response(
            &serde_json::json!({"title": committed.title, "updatedAt": committed.updated_at}),
        )
    }

    async fn session_title_owner(
        runtime: &AgentRuntime,
        session_id: &str,
    ) -> Result<Option<Arc<AgentRuntime>>, Error> {
        let store = runtime.config.provider.history_store();
        match resolve_session_location(store.as_ref(), session_id)
            .await
            .map_err(title_storage_error)?
        {
            SessionLocation::Local => {}
            SessionLocation::NotFound => {
                return Err(AgentError::SessionNotFound {
                    session_id: session_id.to_owned(),
                }
                .into());
            }
            SessionLocation::Remote { .. } => {
                return Err(
                    Error::new(-32603, "Connect to the session owner to change its title")
                        .data(serde_json::json!({"code": "title_remote_session"})),
                );
            }
            SessionLocation::Conflict { .. } => {
                return Err(Error::new(
                    -32603,
                    "This session ID exists both locally and as a remote bookmark",
                )
                .data(serde_json::json!({"code": "title_location_conflict"})));
            }
        }
        let owner = Sessions::profile_session_op_handle(runtime, session_id).await?;
        if owner.as_ref().is_some_and(|handle| {
            !handle
                .config
                .provider
                .history_store()
                .supports_session_naming()
        }) {
            return Err(Error::method_not_found());
        }
        Ok(owner)
    }

    pub(super) async fn handle_ext_session_submit_input(
        runtime: &AgentRuntime,
        req: ExtRequest,
        delivery: crate::agent::messages::InputDelivery,
    ) -> Result<ExtResponse, Error> {
        let parsed: SubmitInputRequest = parse_session_op_request(&req)?;
        runtime
            .session_materializer
            .ensure_writable(&parsed.session_id)
            .await?;
        // Early rejection; the session actor enforces the same rule for callers
        // that do not come through this handler.
        querymt_agent_core::slash::builtin::Builtin::parse_for(&parsed.prompt, delivery.into())
            .map_err(crate::error::AgentError::from)?;
        let session_id = parsed.session_id.clone();
        let operation = session_operation::SessionOperation::SubmitInput {
            has_key: parsed.client_input_id.is_some(),
        };
        let message = crate::agent::messages::SubmitInput {
            session_id: parsed.session_id,
            client_input_id: parsed.client_input_id,
            expected_run_id: parsed.expected_run_id,
            delivery,
            prompt: parsed.prompt,
        };
        let result = runtime
            .execute_session_operation(&session_id, operation, |session_ref| {
                Box::pin(session_ref.submit_input(message.clone()))
            })
            .await
            .map_err(session_operation::SessionOperationError::into_acp_error)?;
        ext_json_response(&result)
    }

    pub(super) async fn handle_ext_session_discard_queued_input(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: DiscardQueuedInputRequest = parse_session_op_request(&req)?;
        let session_id = parsed.session_id;
        let input_id = parsed.input_id;
        let result = runtime
            .execute_session_operation(
                &session_id,
                session_operation::SessionOperation::DiscardQueuedInput,
                |session_ref| Box::pin(session_ref.discard_queued_input(input_id.clone())),
            )
            .await
            .map_err(session_operation::SessionOperationError::into_acp_error)?;
        ext_json_response(&result)
    }

    pub(super) async fn handle_ext_session_runtime_state(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: SessionIdRequest = parse_session_op_request(&req)?;
        let mut observations = runtime
            .observe_session_runtimes(std::slice::from_ref(&parsed.session_id))
            .await;
        let state = observations.remove(&parsed.session_id).unwrap_or_else(|| {
            crate::agent::messages::SessionRuntimeStatus::unavailable("observation_unavailable")
        });
        if state.observation.reason.as_deref() == Some("session_not_found") {
            return Err(Error::invalid_params().data("unknown session"));
        }
        ext_json_response(&state)
    }

    /// `querymt/session/tools`: the tools a local turn of a running session
    /// would offer now, what is left out and the session's MCP servers. A
    /// session that is not running here (or runs on another node) is
    /// `-32002`; nothing is loaded or started.
    pub(super) async fn handle_ext_session_tools(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        #[derive(Debug, serde::Deserialize)]
        struct ToolsRequest {
            #[serde(alias = "sessionId")]
            session_id: String,
        }
        let parsed: ToolsRequest = parse_session_op_request(&req)?;
        let not_found = |message: String| {
            Error::new(-32002, message.clone()).data(serde_json::json!({
                "code": "session_not_found",
                "message": message,
                "sessionId": parsed.session_id,
            }))
        };
        let Some(session) = runtime.running_session_ref(&parsed.session_id).await else {
            return Err(not_found(format!(
                "session {} is not running",
                parsed.session_id
            )));
        };
        let Some(local) = session.local() else {
            return Err(not_found(
                "the tools of sessions hosted on another node cannot be read".to_string(),
            ));
        };
        let inventory = local.tool_inventory().await.map_err(Error::from)?;
        ext_json_response(&inventory)
    }

    /// Cancels the administration step running for `session_id` without a
    /// session actor (a handoff summary), on the runtime that hosts it.
    /// Returns whether there was one.
    pub(super) async fn cancel_admin_operation(runtime: &AgentRuntime, session_id: &str) -> bool {
        match runtime.session_host(session_id).await {
            Ok(host) => host.handle().admin_cancels.cancel(session_id),
            Err(_) => runtime.admin_cancels.cancel(session_id),
        }
    }

    /// Publishes a marker in the owner's sequence of `session_id` and observes it;
    /// without a live actor the observation is `runtime` with tip 0 (called by the
    /// prompt wait of `acp/shared.rs`).
    pub(crate) async fn session_delivery_barrier(
        runtime_of: &AgentRuntime,
        session_id: &str,
        runtime: crate::agent::messages::SessionRuntimeStatus,
    ) -> Result<crate::agent::messages::SessionDeliveryObservation, Error> {
        // Emit in the owning runtime's sequence space, without loading a runtime.
        if let Some(actor) = runtime_of.owned_session_ref(session_id).await {
            return actor.session_delivery_barrier().await.map_err(Error::from);
        }
        // No live actor can publish a marker; keep the observation without
        // materializing a runtime just to synthesize one.
        Ok(crate::agent::messages::SessionDeliveryObservation { runtime, tip: 0 })
    }

    pub(super) async fn handle_ext_session_undo(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: UndoSessionRequest = parse_session_op_request(&req)?;
        runtime
            .session_materializer
            .ensure_writable(&parsed.session_id)
            .await?;
        let profile_handle =
            Sessions::profile_session_op_handle(runtime, &parsed.session_id).await?;
        let session_handle = profile_handle.as_deref().unwrap_or(runtime);
        // An unknown session is a request error (`-32602 session_not_found`),
        // like every other session operation, and so is a session binding
        // that cannot be resolved; the owner's refusals stay in the response.
        let result = match session_handle
            .undo_routed(&parsed.session_id, &parsed.message_id)
            .await
        {
            Ok(result) => result,
            Err(error) if error.is_unknown_session() || error.is_binding_failure() => {
                return Err(error.into_acp_error());
            }
            Err(error) => Err(error.into_undo_error(&parsed.session_id)),
        };
        let undo_stack = Sessions::load_ext_undo_stack(session_handle, &parsed.session_id).await;

        match result {
            Ok(result) => ext_json_response(&UndoSessionResponse {
                success: true,
                message: None,
                reverted_files: result.reverted_files,
                message_id: Some(result.message_id),
                undo_stack,
            }),
            Err(err) => ext_json_response(&UndoSessionResponse {
                success: false,
                message: Some(err.to_string()),
                reverted_files: Vec::new(),
                message_id: None,
                undo_stack,
            }),
        }
    }

    pub(super) async fn handle_ext_session_redo(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: SessionIdRequest = parse_session_op_request(&req)?;
        runtime
            .session_materializer
            .ensure_writable(&parsed.session_id)
            .await?;
        let profile_handle =
            Sessions::profile_session_op_handle(runtime, &parsed.session_id).await?;
        let session_handle = profile_handle.as_deref().unwrap_or(runtime);
        // Reported like undo: an unknown session or an unresolvable binding
        // is a request error.
        let result = match session_handle.redo_routed(&parsed.session_id).await {
            Ok(result) => result,
            Err(error) if error.is_unknown_session() || error.is_binding_failure() => {
                return Err(error.into_acp_error());
            }
            Err(error) => Err(error.into_undo_error(&parsed.session_id)),
        };
        let undo_stack = Sessions::load_ext_undo_stack(session_handle, &parsed.session_id).await;

        match result {
            Ok(_) => ext_json_response(&RedoSessionResponse {
                success: true,
                message: None,
                undo_stack,
            }),
            Err(err) => ext_json_response(&RedoSessionResponse {
                success: false,
                message: Some(err.to_string()),
                undo_stack,
            }),
        }
    }

    pub(super) async fn handle_ext_session_undo_stack(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: SessionIdRequest = parse_session_op_request(&req)?;
        let profile_handle =
            Sessions::profile_session_op_handle(runtime, &parsed.session_id).await?;
        let session_handle = profile_handle.as_deref().unwrap_or(runtime);
        ext_json_response(&UndoStackResponse {
            undo_stack: Sessions::load_ext_undo_stack(session_handle, &parsed.session_id).await,
        })
    }

    pub(super) async fn profile_session_op_handle(
        runtime: &AgentRuntime,
        session_id: &str,
    ) -> Result<Option<Arc<AgentRuntime>>, Error> {
        let Some(profiles) = runtime.profiles() else {
            return Ok(None);
        };
        let Some(binding) = profiles.session_binding(session_id).await else {
            return Ok(None);
        };
        let runtime = profiles
            .runtime_for_profile(&binding.profile_id)
            .await
            .map_err(|err| {
                Error::internal_error().data(serde_json::json!({
                    "message": format_prefixed_error_chain(
                        &format!("Failed to load profile '{}'", binding.profile_id),
                        &err,
                    ),
                    "profileId": binding.profile_id,
                    "sessionId": session_id,
                }))
            })?;
        Ok(Some(runtime.handle()))
    }

    async fn load_ext_undo_stack(
        runtime: &AgentRuntime,
        session_id: &str,
    ) -> Vec<UndoStackFrameResponse> {
        runtime
            .config
            .provider
            .history_store()
            .list_revert_states(session_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|frame| UndoStackFrameResponse {
                message_id: frame.message_id,
                restore_failed: frame.restore_failed,
            })
            .collect()
    }
}

fn validate_session_title(title: &str) -> Result<String, Error> {
    let invalid = || {
        Error::new(
            -32602,
            "Title must be plain single-line text of 1-80 Unicode characters",
        )
    };
    if title
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(invalid());
    }
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 80 {
        return Err(invalid());
    }
    Ok(title.to_owned())
}

fn title_storage_error(error: SessionError) -> Error {
    match error {
        SessionError::SessionNotFound(session_id) => {
            AgentError::SessionNotFound { session_id }.into()
        }
        other => Error::new(
            -32603,
            "Could not save the session title; check the session store and retry",
        )
        .data(serde_json::json!({"code": "title_storage_error", "error": other.to_string()})),
    }
}

fn parse_session_op_request<T>(req: &ExtRequest) -> Result<T, Error>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_str(req.params.get())
        .map_err(|e| Error::invalid_params().data(serde_json::json!({ "error": e.to_string() })))
}
