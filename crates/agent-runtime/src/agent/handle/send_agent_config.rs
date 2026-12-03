use super::utils::format_prefixed_error_chain;
use super::*;
use crate::agent::remote::SessionActorRef;
use crate::agent::session_control::{SessionControlTransition, SessionModelSelection};
use crate::error::AgentError;

/// A change to a session's control state, applied to whichever actor owns the
/// session: the local one, or the one on the owner node of a remote session.
#[derive(Clone)]
enum ControlChange {
    Model {
        model_id: String,
        /// The node serving the model, when the request names one.
        requested_node: Option<String>,
    },
    Mode(AgentMode),
    ReasoningEffort(Option<querymt::chat::ReasoningEffort>),
}

impl ControlChange {
    #[cfg(feature = "remote")]
    fn operation(&self) -> session_operation::SessionOperation {
        use session_operation::SessionOperation;
        match self {
            Self::Model { .. } => SessionOperation::SetModel,
            Self::Mode(_) => SessionOperation::SetMode,
            Self::ReasoningEffort(_) => SessionOperation::SetReasoningEffort,
        }
    }

    /// Send the change to `session_ref`. `local_node` is this node's id: a
    /// model selected for a remote session is served by the viewing node
    /// unless the request names another one.
    async fn send(
        &self,
        session_ref: &SessionActorRef,
        local_node: Option<&str>,
    ) -> Result<SessionControlTransition, AgentError> {
        match self {
            Self::Model {
                model_id,
                requested_node,
            } => {
                let provider_node_id = requested_node.clone().or_else(|| {
                    session_ref
                        .is_remote()
                        .then(|| local_node.map(str::to_owned))
                        .flatten()
                });
                session_ref
                    .set_session_model(SessionModelSelection {
                        model_id: model_id.clone(),
                        provider_node_id,
                    })
                    .await
            }
            Self::Mode(mode) => session_ref.set_mode(*mode).await,
            Self::ReasoningEffort(effort) => session_ref.set_reasoning_effort(*effort).await,
        }
    }
}

impl LocalAgentHandle {
    /// Persists a session title and emits `session_info_update` metadata only
    /// after persistence succeeds. `None` explicitly clears the title. Returns
    /// the persisted RFC 3339 last-activity timestamp.
    pub async fn set_session_title(
        &self,
        session_id: &str,
        title: Option<String>,
    ) -> Result<String, Error> {
        let updated_at = self
            .config
            .provider
            .history_store()
            .set_session_name(session_id, title.clone())
            .await
            .map_err(|error| Error::from(crate::error::AgentError::from(error)))?;
        self.emit_event(
            session_id,
            querymt_agent_core::events::AgentEventKind::SessionMetadataUpdated {
                title: Some(title),
                updated_at: Some(updated_at.clone()),
            },
        );
        Ok(updated_at)
    }

    /// Apply `change` to the session, wherever it lives. A remote session
    /// that is not attached (its owner was unreachable when it was opened) is
    /// connected first, and a stale attachment is replaced once. Returns the
    /// owner's state transition and whether the session is remote.
    async fn apply_control_change(
        &self,
        session_id: &str,
        change: ControlChange,
    ) -> Result<(SessionControlTransition, bool), Error> {
        #[cfg(feature = "remote")]
        {
            let local_node = self.mesh().map(|mesh| {
                crate::agent::remote::NodeId::from_peer_id(*mesh.peer_id()).to_string()
            });
            let operation = change.operation();
            // The future outlives this closure's borrows: it owns its inputs.
            self.execute_session_operation(session_id, operation, |session_ref| {
                let is_remote = session_ref.is_remote();
                let change = change.clone();
                let local_node = local_node.clone();
                Box::pin(async move {
                    let transition = change.send(session_ref, local_node.as_deref()).await?;
                    Ok::<_, AgentError>((transition, is_remote))
                })
            })
            .await
            .map_err(session_operation::SessionOperationError::into_acp_error)
        }
        #[cfg(not(feature = "remote"))]
        {
            let session_ref = self.session_ref_for_agent_session(session_id).await?;
            let transition = change.send(&session_ref, None).await.map_err(Error::from)?;
            Ok((transition, session_ref.is_remote()))
        }
    }

    /// Select a session's model through the routed path shared by every
    /// model-selection entry point (`session/set_model`, the `model` config
    /// option, [`Self::set_provider`]).
    pub(crate) async fn select_session_model(
        &self,
        session_id: &str,
        model_id: String,
        requested_node: Option<String>,
    ) -> Result<(SessionControlTransition, bool), Error> {
        self.apply_control_change(
            session_id,
            ControlChange::Model {
                model_id,
                requested_node,
            },
        )
        .await
    }

    /// The node a `session/set_config_option` request asks to serve the model
    /// (`_meta.querymt.modelEntry.node_id`), if it names one.
    #[cfg(feature = "remote")]
    fn requested_model_node(
        meta: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<Option<String>, Error> {
        #[derive(serde::Deserialize)]
        struct QuerymtMeta {
            #[serde(rename = "modelEntry")]
            model_entry: crate::model_registry::ModelEntry,
        }

        #[derive(serde::Deserialize)]
        struct RequestMeta {
            querymt: QuerymtMeta,
        }

        meta.and_then(|m| {
            serde_json::from_value::<RequestMeta>(serde_json::Value::Object(m.clone())).ok()
        })
        .and_then(|m| m.querymt.model_entry.node_id)
        .map(|node_id| {
            crate::agent::remote::NodeId::parse(&node_id)
                .map(|node| node.to_string())
                .map_err(|e| {
                    Error::invalid_params().data(serde_json::json!({
                        "error": format!("invalid modelEntry.node_id '{}': {}", node_id, e),
                    }))
                })
        })
        .transpose()
    }

    pub(super) async fn handle_set_session_model(
        &self,
        req: SetSessionModelRequest,
    ) -> Result<SetSessionModelResponse, Error> {
        let session_id = req.session_id.to_string();
        self.session_materializer
            .ensure_writable(&session_id)
            .await?;
        self.apply_control_change(
            &session_id,
            ControlChange::Model {
                model_id: req.model_id.to_string(),
                requested_node: None,
            },
        )
        .await?;
        Ok(SetSessionModelResponse::new())
    }

    pub(super) async fn handle_set_session_mode(
        &self,
        req: crate::acp::protocol::SetSessionModeRequest,
    ) -> Result<crate::acp::protocol::SetSessionModeResponse, Error> {
        let mode = req
            .mode_id
            .0
            .parse::<AgentMode>()
            .map_err(|e| Error::invalid_params().data(serde_json::json!({ "error": e })))?;
        let session_id = req.session_id.to_string();
        self.session_materializer
            .ensure_writable(&session_id)
            .await?;
        self.apply_control_change(&session_id, ControlChange::Mode(mode))
            .await?;
        Ok(crate::acp::protocol::SetSessionModeResponse::new())
    }

    /// Apply the selected option and return the authoritative configuration of its owner.
    pub(super) async fn handle_set_session_config_option(
        &self,
        req: crate::acp::protocol::SetSessionConfigOptionRequest,
    ) -> Result<crate::acp::protocol::SetSessionConfigOptionResponse, Error> {
        use crate::acp::protocol::SessionConfigOptionValue;

        let config_id = req.config_id.0.as_ref();

        let SessionConfigOptionValue::ValueId { value: value_id } = req.value else {
            return Err(Error::invalid_params().data(serde_json::json!({
                "error": "config option requires a value id",
            })));
        };

        let session_id = req.session_id.0.to_string();
        self.session_materializer
            .ensure_writable(&session_id)
            .await?;

        let change =
            match config_id {
                "model" => {
                    #[cfg(feature = "remote")]
                    let requested_node = Self::requested_model_node(req.meta.as_ref())?;
                    #[cfg(not(feature = "remote"))]
                    let requested_node = None;
                    ControlChange::Model {
                        model_id: value_id.0.to_string(),
                        requested_node,
                    }
                }
                "mode" => ControlChange::Mode(value_id.0.parse::<AgentMode>().map_err(|e| {
                    Error::invalid_params().data(serde_json::json!({ "error": e }))
                })?),
                "reasoning_effort" => {
                    let effort_str = value_id.0.as_ref();
                    ControlChange::ReasoningEffort(if effort_str == "auto" {
                        None
                    } else {
                        Some(
                            serde_json::from_value::<querymt::chat::ReasoningEffort>(
                                serde_json::json!(effort_str),
                            )
                            .map_err(|e| {
                                Error::invalid_params().data(serde_json::json!({
                            "error": format!("Invalid reasoning effort '{}': {}", effort_str, e),
                        }))
                            })?,
                        )
                    })
                }
                "profile" => return self.confirm_session_profile(&session_id, &value_id.0).await,
                _ => {
                    return Err(Error::invalid_params().data(serde_json::json!({
                        "error": format!("Unsupported configId: {}", config_id),
                    })));
                }
            };

        let (transition, is_remote) = self.apply_control_change(&session_id, change).await?;
        let config_options = self
            .config_options_for_state(&session_id, is_remote, &transition.current)
            .await?;
        Ok(crate::acp::protocol::SetSessionConfigOptionResponse::new(
            config_options,
        ))
    }

    /// `session/set_config_option` for the profile: a session keeps the
    /// profile it was created with, so this only confirms the binding and
    /// reports the current options.
    async fn confirm_session_profile(
        &self,
        session_id: &str,
        profile_id: &str,
    ) -> Result<crate::acp::protocol::SetSessionConfigOptionResponse, Error> {
        let profiles = self.profiles().ok_or_else(|| {
            Error::invalid_params().data(serde_json::json!({
                "message": "profiles are not configured",
            }))
        })?;
        let available_profiles = profiles.list_profiles().await.map_err(|err| {
            Error::internal_error().data(serde_json::json!({
                "message": format_prefixed_error_chain("Failed to list profiles", &err),
            }))
        })?;
        if !available_profiles
            .iter()
            .any(|profile| profile.id == profile_id)
        {
            return Err(Error::invalid_params().data(serde_json::json!({
                "message": format!("unknown profile: {profile_id}"),
                "profileId": profile_id,
            })));
        }

        let Some(binding) = profiles.session_binding(session_id).await else {
            return Err(Error::invalid_params().data(serde_json::json!({
                "message": "cannot change profile for an existing unbound session",
                "sessionId": session_id,
            })));
        };
        if binding.profile_id != profile_id {
            return Err(Error::invalid_params().data(serde_json::json!({
                "message": "cannot change profile for an existing session",
                "sessionId": session_id,
                "currentProfileId": binding.profile_id,
                "requestedProfileId": profile_id,
            })));
        }

        // A profile-bound session is always local (the binding is this node's),
        // so the registry lookup is right here. Reads stay tolerant: the
        // options are reported even if the actor cannot answer them.
        let session_ref = self.session_ref_for_agent_session(session_id).await?;
        let mode = session_ref.get_mode().await.unwrap_or(AgentMode::Build);
        let effort = self
            .session_reasoning_effort(&session_ref, session_id)
            .await;
        let config_options = self
            .session_profile_config_options(Some(session_id), mode, effort)
            .await?;
        Ok(crate::acp::protocol::SetSessionConfigOptionResponse::new(
            config_options,
        ))
    }
}
