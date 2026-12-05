use super::utils::format_prefixed_error_chain;
use super::*;
use crate::agent::remote::SessionActorRef;
use crate::agent::session_control::{SessionControlTransition, SessionModelSelection};
use crate::error::AgentError;

/// A change to a session's control state, applied to whichever actor owns the
/// session: the local one, or the one on the owner node of a remote session.
#[derive(Clone, Debug, PartialEq)]
enum ControlChange {
    Model {
        model_id: String,
        /// The node serving the model, when the request names one.
        requested_node: Option<String>,
    },
    Mode(AgentMode),
    ReasoningEffort(Option<querymt::chat::ReasoningEffort>),
}

/// What a `session/set_config_option` request asks for, parsed at the
/// protocol boundary: invalid ids and values are `-32602` errors here.
#[derive(Clone, Debug, PartialEq)]
enum ConfigOptionChange {
    Control(ControlChange),
    /// Confirm the session's profile (a session keeps the profile it was
    /// created with).
    Profile(String),
}

impl TryFrom<&crate::acp::protocol::SetSessionConfigOptionRequest> for ConfigOptionChange {
    type Error = Error;

    fn try_from(
        req: &crate::acp::protocol::SetSessionConfigOptionRequest,
    ) -> Result<Self, Self::Error> {
        use crate::acp::protocol::SessionConfigOptionValue;

        let config_id = req.config_id.0.as_ref();
        let SessionConfigOptionValue::ValueId { value: value_id } = &req.value else {
            return Err(Error::invalid_params().data(serde_json::json!({
                "error": "config option requires a value id",
            })));
        };
        let value = value_id.0.as_ref();
        match config_id {
            "model" => Ok(Self::Control(ControlChange::Model {
                model_id: value.to_string(),
                requested_node: LocalAgentHandle::requested_model_node(req.meta.as_ref())?,
            })),
            "mode" => value
                .parse::<AgentMode>()
                .map(|mode| Self::Control(ControlChange::Mode(mode)))
                .map_err(|e| Error::invalid_params().data(serde_json::json!({ "error": e }))),
            "reasoning_effort" => {
                if value == "auto" {
                    return Ok(Self::Control(ControlChange::ReasoningEffort(None)));
                }
                serde_json::from_value::<querymt::chat::ReasoningEffort>(serde_json::json!(value))
                    .map(|effort| Self::Control(ControlChange::ReasoningEffort(Some(effort))))
                    .map_err(|e| {
                        Error::invalid_params().data(serde_json::json!({
                            "error": format!("Invalid reasoning effort '{}': {}", value, e),
                        }))
                    })
            }
            "profile" => Ok(Self::Profile(value.to_string())),
            _ => Err(Error::invalid_params().data(serde_json::json!({
                "error": format!("Unsupported configId: {}", config_id),
            }))),
        }
    }
}

impl ControlChange {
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
    /// Sets or clears the manual override. Returns the persisted activity time.
    pub async fn set_session_title(
        &self,
        session_id: &str,
        title: Option<String>,
    ) -> Result<String, Error> {
        let store = self.config.provider.history_store();
        if store.supports_session_titles() {
            return Ok(self
                .set_manual_session_title(session_id, title)
                .await
                .map_err(AgentError::from)?
                .updated_at);
        }
        let updated_at = store
            .set_session_name(session_id, title.clone())
            .await
            .map_err(AgentError::from)?;
        self.emit_event(
            session_id,
            querymt_agent_core::events::AgentEventKind::SessionMetadataUpdated {
                title: Some(title),
                updated_at: Some(updated_at.clone()),
            },
        );
        Ok(updated_at)
    }

    pub(crate) async fn set_manual_session_title(
        &self,
        session_id: &str,
        title: Option<String>,
    ) -> crate::session::error::SessionResult<crate::session::store::SessionTitleState> {
        let mutation = self
            .config
            .provider
            .history_store()
            .set_manual_session_title(session_id, title)
            .await?;
        self.config
            .publish_session_title_mutation(session_id, &mutation);
        Ok(mutation.state)
    }
}

impl AgentConfig {
    pub(crate) fn publish_session_title_mutation(
        &self,
        session_id: &str,
        mutation: &crate::session::store::SessionTitleMutation,
    ) {
        let title = mutation.title_changed.then(|| mutation.state.title.clone());
        let updated_at = mutation
            .activity_changed
            .then(|| mutation.state.updated_at.clone());
        if title.is_some() || updated_at.is_some() {
            self.emit_event(
                session_id,
                querymt_agent_core::events::AgentEventKind::SessionMetadataUpdated {
                    title,
                    updated_at,
                },
            );
        }
    }
}

impl LocalAgentHandle {
    /// Apply `change` to the session, wherever it lives. A remote session
    /// that is not attached (its owner was unreachable when it was opened) is
    /// connected first, and a stale attachment is replaced once. Returns the
    /// owner's state transition and whether the session is remote.
    async fn apply_control_change(
        &self,
        session_id: &str,
        change: ControlChange,
    ) -> Result<(SessionControlTransition, bool), Error> {
        let local_node = self.local_mesh_node_id();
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
        let change = ConfigOptionChange::try_from(&req)?;
        let session_id = req.session_id.0.to_string();
        self.session_materializer
            .ensure_writable(&session_id)
            .await?;

        let change = match change {
            ConfigOptionChange::Control(change) => change,
            ConfigOptionChange::Profile(profile_id) => {
                return self.confirm_session_profile(&session_id, &profile_id).await;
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
        // so `local_session_ref` is right here: it never consults bookmarks and
        // must never connect a remote owner for a profile confirmation. Reads stay tolerant: the
        // options are reported even if the actor cannot answer them.
        let session_ref = self.local_session_ref(session_id).await?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::protocol::SetSessionConfigOptionRequest;

    /// A well-formed libp2p peer id.
    const NODE: &str = "12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN";

    fn request(config_id: &str, value: &str) -> SetSessionConfigOptionRequest {
        SetSessionConfigOptionRequest::new("session", config_id.to_string(), value)
    }

    #[test]
    fn config_option_request_parses_model_with_node() {
        let meta = serde_json::json!({
            "querymt": {"modelEntry": {
                "id": "mock/m", "label": "m", "source": "preset",
                "provider": "mock", "model": "m", "node_id": NODE,
            }}
        });
        let req = request("model", "mock/m").meta(meta.as_object().unwrap().clone());
        assert_eq!(
            ConfigOptionChange::try_from(&req).unwrap(),
            ConfigOptionChange::Control(ControlChange::Model {
                model_id: "mock/m".into(),
                requested_node: Some(NODE.into()),
            })
        );
        // Without a node in the meta the node stays unset.
        assert_eq!(
            ConfigOptionChange::try_from(&request("model", "mock/m")).unwrap(),
            ConfigOptionChange::Control(ControlChange::Model {
                model_id: "mock/m".into(),
                requested_node: None,
            })
        );
    }

    #[test]
    fn config_option_request_rejects_unknown_config_id() {
        let error = ConfigOptionChange::try_from(&request("temperature", "1")).unwrap_err();
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
    }

    #[test]
    fn config_option_request_rejects_invalid_effort() {
        let error =
            ConfigOptionChange::try_from(&request("reasoning_effort", "turbo")).unwrap_err();
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
        let error = ConfigOptionChange::try_from(&request("mode", "nonsense")).unwrap_err();
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
    }

    #[test]
    fn config_option_request_maps_auto_effort_to_none() {
        assert_eq!(
            ConfigOptionChange::try_from(&request("reasoning_effort", "auto")).unwrap(),
            ConfigOptionChange::Control(ControlChange::ReasoningEffort(None))
        );
        assert_eq!(
            ConfigOptionChange::try_from(&request("reasoning_effort", "high")).unwrap(),
            ConfigOptionChange::Control(ControlChange::ReasoningEffort(Some(
                querymt::chat::ReasoningEffort::High
            )))
        );
    }
}
