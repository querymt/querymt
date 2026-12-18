//! The profiles extension of the composition root: the profile methods
//! (`querymt/profiles`, `querymt/profile/*`, `querymt/session/setDelegateModel`,
//! `querymt/session/delegateModels`) and the notification
//! `querymt/session/delegateModelsChanged`.
//!
//! The profile host itself (`ProfileSessionHost`, the `SessionHost` and
//! `ProfileHost` ports) stays in the kernel and is registered by its `Core`
//! extension; this extension reads it through `runtime.ports().profile_host()`.

use crate::acp::protocol::{Error, ExtRequest, ExtResponse};
use querymt_agent_config::config::MemberBuildSpec;
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_kernel::AgentRuntime;
use querymt_agent_kernel::agent::handle::utils::{ext_json_response, format_prefixed_error_chain};
use querymt_agent_kernel::extension::{
    AgentRuntimeBuilder, CallCx, Extension, ExtensionFactory, ExtensionId, InstallError,
    MemberBuilder, MemberInstaller, Method, NoForward, RawParams, RawReply,
};
use querymt_agent_kernel::profile_host::ProfileRuntimeHandle as ProfileRuntime;
use std::sync::Arc;

/// A [`Method`] type and the function that serves it.
macro_rules! served {
    ($ext:ty, $method:ident, $name:expr, $serve:ident, |$h:ident, $req:ident, $cx:ident| $call:expr) => {
        pub(crate) struct $method;

        impl Method for $method {
            const NAME: &'static str = $name;
            type Params = RawParams;
            type Reply = RawReply;
        }

        async fn $serve(_: &$ext, cx: CallCx<'_>, params: RawParams) -> Result<RawReply, Error> {
            let $h = cx.runtime();
            let $cx = cx;
            #[allow(unused_variables)]
            let $req = params.into_request($name);
            $call.await.map(RawReply::from)
        }
    };
    ($ext:ty, $method:ident, $name:expr, $serve:ident, |$h:ident, $req:ident| $call:expr) => {
        pub(crate) struct $method;

        impl Method for $method {
            const NAME: &'static str = $name;
            type Params = RawParams;
            type Reply = RawReply;
        }

        async fn $serve(_: &$ext, cx: CallCx<'_>, params: RawParams) -> Result<RawReply, Error> {
            let $h = cx.runtime();
            #[allow(unused_variables)]
            let $req = params.into_request($name);
            $call.await.map(RawReply::from)
        }
    };
}

/// The notification `querymt/session/delegateModelsChanged`. The payload is
/// open: senders go through `notify_all_clients`, and registering the type is
/// what lists it.
pub(crate) struct DelegateModelsChanged;

impl querymt_agent_kernel::extension::Notification for DelegateModelsChanged {
    const NAME: &'static str =
        querymt_agent_protocol_types::names::QMT_NOTIFICATION_DELEGATE_MODELS_CHANGED;
    type Payload = serde_json::Value;
}

fn with_profiles(h: &AgentRuntime) -> bool {
    h.profiles().is_some()
}

fn with_profiles_or_mesh(h: &AgentRuntime) -> bool {
    h.profiles().is_some() || mesh_running(h)
}

/// Whether a mesh is running: an `EndpointResolver` is present and active
/// (design D4).
fn mesh_running(h: &AgentRuntime) -> bool {
    h.ports()
        .endpoint_resolver()
        .is_some_and(|endpoints| endpoints.mesh_active())
}

/// The profile methods.
pub(crate) struct Profiles {
    /// What a member of this runtime gets of it; `None` for a member.
    member_installer: Option<Arc<dyn MemberInstaller>>,
}

/// The profile methods a member of the runtime gets: its session-scoped
/// methods are part of what a member has of its parent.
struct ProfilesMember;

impl MemberInstaller for ProfilesMember {
    fn install_member(
        &self,
        _member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        builder.extension(Profiles::member_factory());
        Ok(())
    }
}

impl Profiles {
    const ID: ExtensionId = ExtensionId::new("profiles");

    /// The factory the composition root lists: the extension of a root, which
    /// gives its members the profile methods too.
    pub(crate) fn factory() -> ExtensionFactory {
        Box::new(|_| {
            Arc::new(Self {
                member_installer: Some(Arc::new(ProfilesMember)),
            })
        })
    }

    /// The extension of a member: the methods, and no member installer.
    fn member_factory() -> ExtensionFactory {
        Box::new(|_| {
            Arc::new(Self {
                member_installer: None,
            })
        })
    }
}

served!(
    Profiles,
    ProfilesList,
    "querymt/profiles",
    serve_profiles,
    |h, req| Profiles::handle_ext_profiles(h, req)
);
served!(
    Profiles,
    ProfileAgents,
    "querymt/profile/agents",
    serve_profile_agents,
    |h, req| Profiles::handle_ext_profile_agents(h, req)
);
served!(
    Profiles,
    ProfileSetActive,
    "querymt/profile/setActive",
    serve_profile_set_active,
    |h, req| Profiles::handle_ext_set_active_profile(h, req)
);
served!(
    Profiles,
    SetDelegateModel,
    "querymt/session/setDelegateModel",
    serve_set_delegate_model,
    |h, req, cx| Profiles::handle_ext_set_delegate_model(
        h,
        req,
        cx.extras().get::<NoForward>().is_some()
    )
);
served!(
    Profiles,
    DelegateModels,
    "querymt/session/delegateModels",
    serve_delegate_models,
    |h, req, cx| Profiles::handle_ext_delegate_models(
        h,
        req,
        cx.extras().get::<NoForward>().is_some()
    )
);

impl Extension for Profiles {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        if let Some(installer) = &self.member_installer {
            b.ports().member_installer(installer.clone());
        }
        b.method::<ProfilesList, _, _>(&self, serve_profiles)
            .when(with_profiles_or_mesh);
        b.method::<ProfileAgents, _, _>(&self, serve_profile_agents)
            .when(with_profiles);
        b.method::<ProfileSetActive, _, _>(&self, serve_profile_set_active)
            .when(with_profiles);
        // The two delegate-model handlers read the profile host of the
        // connection's runtime (`Profiles::owner_delegate_models(runtime.profiles(), …)`),
        // which a profile's own runtime does not have.
        b.method::<SetDelegateModel, _, _>(&self, serve_set_delegate_model)
            .when(with_profiles_or_mesh)
            .session_scoped(|p| p.session_id());
        b.method::<DelegateModels, _, _>(&self, serve_delegate_models)
            .when(with_profiles_or_mesh)
            .session_scoped(|p| p.session_id());
        let _ = b.notification_when::<DelegateModelsChanged>(with_profiles_or_mesh);
        b.report(|parts, rt| parts.features.profiles = rt.profiles().is_some());
        // The WebSocket API server is the root's (`api` feature); the kernel
        // reports `websocket: false` for a composition without the root.
        b.report(|parts, _rt| parts.transport.websocket = cfg!(feature = "api"));
        Ok(())
    }
}

impl Profiles {
    pub(super) async fn handle_ext_profiles(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        #[derive(serde::Deserialize, Default)]
        struct Request {
            #[serde(alias = "nodeId")]
            node_id: Option<String>,
        }
        let parsed: Option<Request> = serde_json::from_str(req.params.get())
            .map_err(|error| Error::invalid_params().data(error.to_string()))?;
        if let Some(node_id) = parsed.and_then(|request| request.node_id) {
            return match runtime.ports().endpoint_resolver() {
                Some(endpoints) => {
                    ext_json_response(&endpoints.remote_profiles(runtime, &node_id).await?)
                }
                None => Err(Error::method_not_found()),
            };
        }
        ext_json_response(&Self::profiles_response(runtime).await?)
    }

    pub(super) async fn handle_ext_set_active_profile(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        #[derive(serde::Deserialize)]
        struct SetActiveProfileRequest {
            #[serde(alias = "profileId")]
            profile_id: String,
        }

        let parsed: SetActiveProfileRequest =
            serde_json::from_str(req.params.get()).map_err(|e| {
                Error::invalid_params().data(serde_json::json!({
                    "message": format!("invalid profile setActive params: {e}"),
                }))
            })?;
        let profile_id = parsed.profile_id.trim();
        if profile_id.is_empty() {
            return Err(Error::invalid_params().data(serde_json::json!({
                "message": "profile_id must be a non-empty string",
            })));
        }

        let profiles = runtime.profiles().ok_or_else(|| {
            Error::invalid_params().data(serde_json::json!({
                "message": "profiles are not configured",
            }))
        })?;

        // This mutates the profile manager's shared backend default for all clients and
        // only affects sessions created after the change; existing sessions stay bound.
        profiles
            .set_active_profile(profile_id)
            .await
            .map_err(|err| {
                Error::invalid_params().data(serde_json::json!({
                    "message": format_prefixed_error_chain("Failed to set active profile", &err),
                    "profileId": profile_id,
                }))
            })?;

        ext_json_response(&Self::profiles_response(runtime).await?)
    }

    pub(super) async fn handle_ext_profile_agents(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        #[derive(serde::Deserialize)]
        struct ProfileAgentsRequest {
            #[serde(alias = "profileId")]
            profile_id: String,
        }

        let parsed: ProfileAgentsRequest = serde_json::from_str(req.params.get()).map_err(|e| {
            Error::invalid_params().data(serde_json::json!({
                "message": format!("invalid profile agents params: {e}"),
            }))
        })?;
        let profile_id = parsed.profile_id.trim();
        if profile_id.is_empty() {
            return Err(Error::invalid_params().data(serde_json::json!({
                "message": "profile_id must be a non-empty string",
            })));
        }

        let profiles = runtime.profiles().ok_or_else(|| {
            Error::invalid_params().data(serde_json::json!({
                "message": "profiles are not configured",
            }))
        })?;
        let runtime = profiles
            .runtime_for_profile(profile_id)
            .await
            .map_err(|err| {
                Error::invalid_params().data(serde_json::json!({
                    "message": format_prefixed_error_chain("Failed to load profile", &err),
                    "profileId": profile_id,
                }))
            })?;

        let delegates: Vec<querymt_agent_core::delegation::roster::AgentInfo> =
            runtime.handle().member_infos();
        let mut agents = vec![serde_json::json!({
            "id": "primary",
            "name": "Session",
            "description": "Main profile agent",
            "capabilities": [],
        })];
        agents.extend(delegates.into_iter().map(|agent| {
            serde_json::json!({
                "id": agent.id.as_str(),
                "name": agent.name,
                "description": agent.description,
                "capabilities": agent.capabilities,
                "configured_default_model_id": Self::configured_delegate_model_id(&runtime.handle(), agent.id.as_str()),
            })
        }));

        ext_json_response(&serde_json::json!({
            "profile_id": profile_id,
            "agents": agents,
        }))
    }

    /// Read current assignments without loading a session actor or applying client preferences.
    pub(super) async fn handle_ext_delegate_models(
        runtime: &AgentRuntime,
        req: ExtRequest,
        peer: bool,
    ) -> Result<ExtResponse, Error> {
        use crate::control::delegate_models::DelegateModelsRequest;

        let parsed: DelegateModelsRequest = serde_json::from_str(req.params.get())
            .map_err(|error| Error::invalid_params().data(error.to_string()))?;
        // A peer's request (`NoForward`) is answered from this runtime's
        // own binding and store and is never passed on.
        let session_id = parsed.session_id.trim();
        if session_id.is_empty() {
            return Err(Error::invalid_params().data("session_id must be nonempty"));
        }
        if !peer
            && let Some(node_id) = Self::delegate_session_owner(runtime, session_id).await?
            && let Some(endpoints) = runtime.ports().endpoint_resolver()
        {
            return ext_json_response(
                &endpoints
                    .remote_delegate_models(runtime, &node_id, parsed)
                    .await?,
            );
        }
        ext_json_response(&Self::owner_delegate_models(runtime.profiles().as_ref(), parsed).await?)
    }

    pub async fn owner_delegate_models(
        profiles: Option<&ProfileRuntime>,
        parsed: crate::control::delegate_models::DelegateModelsRequest,
    ) -> Result<crate::control::delegate_models::DelegateAssignmentsInfo, Error> {
        use crate::control::delegate_models::*;
        let session_id = parsed.session_id.trim();
        if session_id.is_empty() {
            return Err(Error::invalid_params().data("session_id must be nonempty"));
        }
        let profiles = profiles.ok_or_else(Error::invalid_params)?;
        let binding = profiles.session_binding(session_id).await.ok_or_else(|| {
            Error::invalid_params().data("session is not bound to an available profile")
        })?;
        let runtime = profiles
            .runtime_for_profile(&binding.profile_id)
            .await
            .map_err(|error| {
                Error::internal_error().data(format_prefixed_error_chain(
                    "Failed to load bound profile",
                    &error,
                ))
            })?;
        let handle = runtime.handle();
        let store = handle.config.provider.history_store();
        let session = store
            .get_session(session_id)
            .await
            .map_err(Error::into_internal_error)?
            .ok_or_else(|| Error::invalid_params().data("unknown session"))?;
        let state = store
            .get_delegate_assignments(session_id)
            .await
            .map_err(Error::into_internal_error)?;
        let editable = binding.agent_id.is_none()
            && session.fork_origin != Some(crate::session::domain::ForkOrigin::Delegation);
        let agents: Vec<querymt_agent_core::delegation::roster::AgentInfo> = if editable {
            handle.member_infos()
        } else {
            Vec::new()
        };
        let legacy_routes = if state.is_none() {
            Some(match handle.delegate_model_overrides() {
                Some(overrides) => overrides.list_parent_routes(session_id).await,
                None => std::collections::BTreeMap::new(),
            })
        } else {
            None
        };
        let mut assignments = Vec::with_capacity(agents.len());
        for agent in agents {
            let route = match &state {
                Some(state) => {
                    querymt_agent_core::delegation::model_overrides::DelegateRouteOverrides {
                        model: state.overrides.get(agent.id.as_str()).cloned(),
                        reasoning_effort: state.reasoning_overrides.get(agent.id.as_str()).copied(),
                    }
                }
                None => legacy_routes
                    .as_ref()
                    .and_then(|routes| routes.get(agent.id.as_str()))
                    .cloned()
                    .unwrap_or_default(),
            };
            let model = route.model;
            let reasoning_effort = route.reasoning_effort;
            assignments.push(DelegateAssignmentInfo {
                agent_id: agent.id.to_string(),
                name: agent.name,
                description: agent.description,
                source: if model.is_some() {
                    DelegateAssignmentSource::Override
                } else {
                    DelegateAssignmentSource::ProfileDefault
                },
                model: model.into(),
                configured_default_model_id: Self::configured_delegate_model_id(
                    &handle,
                    agent.id.as_str(),
                )
                .into(),
                reasoning_effort: reasoning_effort.into(),
            });
        }
        // Keep orphan overrides visible after a profile edit; never silently turn them into inheritance.
        let routes = match &state {
            Some(state) => state
                .overrides
                .keys()
                .chain(state.reasoning_overrides.keys())
                .cloned()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .map(|agent_id| {
                    (
                        agent_id.clone(),
                        querymt_agent_core::delegation::model_overrides::DelegateRouteOverrides {
                            model: state.overrides.get(&agent_id).cloned(),
                            reasoning_effort: state.reasoning_overrides.get(&agent_id).copied(),
                        },
                    )
                })
                .collect(),
            None => legacy_routes.unwrap_or_default(),
        };
        let orphaned_overrides = routes
            .into_iter()
            .filter(|(agent_id, _)| !Self::roster_has(&handle, agent_id))
            .map(|(agent_id, route)| OrphanedDelegateAssignment {
                model: route.model.into(),
                reasoning_effort: route.reasoning_effort.into(),
                agent_id,
            })
            .collect();
        Ok(DelegateAssignmentsInfo {
            version: DELEGATE_MODELS_VERSION,
            reasoning_effort_supported: true,
            session_id: session_id.to_owned(),
            profile_id: binding.profile_id,
            revision: state.as_ref().map(|state| state.revision).into(),
            durable: state.is_some(),
            editable,
            assignments,
            orphaned_overrides,
        })
    }

    fn roster_has(handle: &AgentRuntime, agent_id: &str) -> bool {
        handle
            .member_infos()
            .iter()
            .any(|info| info.id.as_str() == agent_id)
    }

    // This is profile configuration, not a resolved Mesh route or historical execution identity.
    fn configured_delegate_model_id(handle: &AgentRuntime, agent_id: &str) -> Option<String> {
        // Reads the configuration; listing a member never builds it.
        handle.configured_member_model_id(agent_id)
    }

    pub(super) async fn handle_ext_set_delegate_model(
        runtime: &AgentRuntime,
        req: ExtRequest,
        peer: bool,
    ) -> Result<ExtResponse, Error> {
        use crate::control::delegate_models::SetDelegateModelRequest;

        let parsed: SetDelegateModelRequest =
            serde_json::from_str(req.params.get()).map_err(|e| {
                Error::invalid_params().data(serde_json::json!({
                    "message": format!("invalid setDelegateModel params: {e}"),
                }))
            })?;
        // A peer's request (`NoForward`) goes straight to the owner's
        // answer, as on `dev`, so its empty ids get that answer's text.
        if !peer {
            let session_id = parsed.session_id.trim();
            if session_id.is_empty() {
                return Err(Error::invalid_params().data("session_id must be nonempty"));
            }
            if let Some(node_id) = Self::delegate_session_owner(runtime, session_id).await?
                && let Some(endpoints) = runtime.ports().endpoint_resolver()
            {
                return ext_json_response(
                    &endpoints
                        .remote_set_delegate_model(runtime, &node_id, parsed)
                        .await?,
                );
            }
        }
        ext_json_response(
            &Self::owner_set_delegate_model(
                runtime.profiles().as_ref(),
                Self::mesh_node_id(runtime),
                parsed,
            )
            .await?,
        )
    }

    pub async fn owner_set_delegate_model(
        profiles: Option<&ProfileRuntime>,
        owner_node_id: Option<String>,
        parsed: crate::control::delegate_models::SetDelegateModelRequest,
    ) -> Result<crate::control::delegate_models::SetDelegateModelResponse, Error> {
        use crate::control::delegate_models::*;
        let session_id = parsed.session_id.trim();
        let agent_id = parsed.agent_id.trim();
        if session_id.is_empty() || agent_id.is_empty() {
            return Err(Error::invalid_params().data(serde_json::json!({
                "message": "session_id and agent_id must be non-empty strings",
            })));
        }

        let profiles = profiles.ok_or_else(|| {
            Error::invalid_params().data(serde_json::json!({
                "message": "profiles are not configured",
            }))
        })?;
        let binding = profiles.session_binding(session_id).await.ok_or_else(|| {
            Error::invalid_params().data(serde_json::json!({
                "message": "session is not bound to a profile",
                "sessionId": session_id,
            }))
        })?;
        let runtime = profiles
            .runtime_for_profile(&binding.profile_id)
            .await
            .map_err(|err| {
                Error::internal_error().data(serde_json::json!({
                    "message": format_prefixed_error_chain("Failed to load bound profile", &err),
                    "profileId": binding.profile_id,
                    "sessionId": session_id,
                }))
            })?;
        let profile_handle = runtime.handle();
        let store = profile_handle.config.provider.history_store();
        let session = store
            .get_session(session_id)
            .await
            .map_err(Error::into_internal_error)?
            .ok_or_else(|| Error::invalid_params().data("unknown session for bound profile"))?;
        if binding.agent_id.is_some()
            || session.fork_origin == Some(crate::session::domain::ForkOrigin::Delegation)
        {
            return Err(
                Error::invalid_params().data("Configure delegate models on their parent session")
            );
        }
        let before = store
            .get_delegate_assignments(session_id)
            .await
            .map_err(Error::into_internal_error)?;
        if before.is_none() && parsed.expected_revision.is_some() {
            return Err(Error::invalid_params().data(
                "This storage backend does not support revision-checked delegate assignments",
            ));
        }
        let orphan_route = match &before {
            Some(state) => {
                querymt_agent_core::delegation::model_overrides::DelegateRouteOverrides {
                    model: state.overrides.get(agent_id).cloned(),
                    reasoning_effort: state.reasoning_overrides.get(agent_id).copied(),
                }
            }
            None => match profile_handle.delegate_model_overrides() {
                Some(overrides) => overrides.get_route(session_id, agent_id).await,
                None => {
                    querymt_agent_core::delegation::model_overrides::DelegateRouteOverrides::default(
                    )
                }
            },
        };
        let stored_orphan = orphan_route.model.is_some() || orphan_route.reasoning_effort.is_some();
        let clears_orphan = parsed.model_id.0.is_none()
            && match &parsed.reasoning_effort {
                crate::control::delegate_models::OptionalNullable::Missing => {
                    orphan_route.reasoning_effort.is_none()
                }
                crate::control::delegate_models::OptionalNullable::Null => true,
                crate::control::delegate_models::OptionalNullable::Value(_) => false,
            };
        if !Self::roster_has(&profile_handle, agent_id) && !(stored_orphan && clears_orphan) {
            return Err(Error::invalid_params().data(serde_json::json!({
                "message": "unknown delegate agent",
                "sessionId": session_id,
                "agentId": agent_id,
                "profileId": binding.profile_id,
            })));
        }

        let model = match parsed.model_id.0 {
            Some(model_id) => {
                let model_id = model_id.trim();
                if model_id.is_empty() {
                    return Err(Error::invalid_params().data(serde_json::json!({
                        "message": "model_id must be null or a non-empty string",
                    })));
                }
                let node_id = parsed.node_id.as_deref().map(str::trim).map(str::to_string);
                let node_id = node_id.filter(|node| Some(node) != owner_node_id.as_ref());
                if node_id.as_ref().is_some_and(String::is_empty) {
                    return Err(
                        Error::invalid_params().data("node_id must be null or a non-empty string")
                    );
                }
                if node_id.is_some() && profile_handle.ports().endpoint_resolver().is_none() {
                    return Err(Error::invalid_params().data(serde_json::json!({
                        "message": "node_id requires the remote feature",
                    })));
                }

                let models = querymt_agent_providers::models_or_enumerate_local(
                    &profile_handle.config,
                    querymt_agent_providers::model_inventory::ModelInventory::of(&profile_handle)
                        .as_ref(),
                )
                .await;
                let model_exists = models
                    .iter()
                    .any(|entry| entry.id == model_id && entry.node_id == node_id);
                let current_delegate_model =
                    Self::configured_delegate_model_id(&profile_handle, agent_id);
                if !model_exists
                    && (node_id.is_some() || current_delegate_model.as_deref() != Some(model_id))
                {
                    return Err(Error::invalid_params().data(serde_json::json!({
                        "message": "unknown model or provider node",
                        "modelId": model_id,
                        "nodeId": node_id,
                    })));
                }

                Some(
                    querymt_agent_core::delegation::model_overrides::DelegateModelOverride {
                        model_id: model_id.to_string(),
                        node_id,
                    },
                )
            }
            None => {
                if parsed.node_id.is_some() {
                    return Err(Error::invalid_params().data(serde_json::json!({
                        "message": "node_id cannot be set when model_id is null",
                    })));
                }
                None
            }
        };

        let persisted = if before.is_some() {
            Some(
                store
                    .set_delegate_assignment_with_reasoning(
                        session_id,
                        agent_id,
                        model.clone(),
                        parsed.reasoning_effort.as_update(),
                        parsed.expected_revision,
                    )
                    .await
                    .map_err(|error| {
                        match error {
                        crate::session::error::SessionError::DelegateAssignmentRevisionConflict {
                            expected,
                            found,
                        } => Error::new(
                            crate::control::delegate_models::DELEGATE_ASSIGNMENT_CONFLICT_ACP_CODE,
                            "Delegate assignments changed; refresh before retrying",
                        )
                        .data(serde_json::json!({
                            "code": "delegate_assignment_conflict",
                            "expected_revision": expected,
                            "actual_revision": found,
                            "message": "Delegate assignments changed; refresh before retrying",
                        })),
                        other => Error::into_internal_error(other),
                    }
                    })?,
            )
        } else {
            None
        };
        // The legacy cache is only used by storage backends without durable support.
        let legacy_write = if persisted.is_none() {
            // A runtime without a store answers as a fresh, empty one.
            Some(
                profile_handle
                    .delegate_model_overrides()
                    .unwrap_or_default()
                    .update_route(
                        session_id,
                        agent_id,
                        model.clone(),
                        parsed.reasoning_effort.as_update(),
                    )
                    .await,
            )
        } else {
            None
        };
        let legacy_changed = legacy_write.as_ref().is_some_and(|(changed, _)| *changed);
        let reasoning_effort = match (&persisted, &legacy_write) {
            (Some(write), _) => write.assignments.reasoning_overrides.get(agent_id).copied(),
            (None, Some((_, route))) => route.reasoning_effort,
            (None, None) => None,
        };
        let revision = persisted.as_ref().map(|write| write.assignments.revision);
        if legacy_changed || persisted.as_ref().is_some_and(|write| write.changed) {
            profile_handle.emit_event(
                session_id,
                AgentEventKind::DelegateModelsChanged { revision },
            );
        }
        Ok(SetDelegateModelResponse {
            version: DELEGATE_MODELS_VERSION,
            reasoning_effort_supported: true,
            session_id: session_id.to_owned(),
            agent_id: agent_id.to_owned(),
            model: model.into(),
            reasoning_effort: reasoning_effort.into(),
            revision: revision.into(),
            durable: persisted.is_some(),
        })
    }

    /// The node that owns `session_id` when it is not this one, by the
    /// kernel's open decision. A discovered owner is connected first, as an
    /// open would be: the connect is access-checked and records the
    /// bookmark. Without an endpoint resolver a session that is not local is
    /// an error, as for a load.
    async fn delegate_session_owner(
        runtime: &AgentRuntime,
        session_id: &str,
    ) -> Result<Option<String>, Error> {
        use querymt_agent_kernel::extension::RemoteSessionOwner;
        match runtime.remote_owner_for_open(session_id).await? {
            None => Ok(None),
            Some(RemoteSessionOwner::Bookmarked(bookmark)) => Ok(Some(bookmark.node_id)),
            Some(RemoteSessionOwner::Discovered { node_id }) => {
                let endpoints = runtime.ports().endpoint_resolver().ok_or_else(|| {
                    Error::internal_error().data(serde_json::json!({
                        "message": "a session owner was discovered without an endpoint resolver",
                        "sessionId": session_id,
                    }))
                })?;
                endpoints
                    .connect_for_operation(runtime, session_id, &node_id)
                    .await
                    .map_err(|error| {
                        let mut error = error.to_acp_error();
                        let mut data = match error.data.take() {
                            Some(value @ serde_json::Value::Object(_)) => value,
                            Some(detail) => serde_json::json!({ "message": detail }),
                            None => serde_json::json!({ "message": error.message }),
                        };
                        data["sessionId"] = serde_json::json!(session_id);
                        error.data(data)
                    })?;
                Ok(Some(node_id))
            }
        }
    }

    fn mesh_node_id(runtime: &AgentRuntime) -> Option<String> {
        runtime
            .ports()
            .endpoint_resolver()
            .and_then(|endpoints| endpoints.local_node_id())
    }

    /// The answer of `querymt/profiles` on this runtime: the profile host's
    /// own, as a peer's `ListRemoteProfiles` gets it.
    async fn profiles_response(runtime: &AgentRuntime) -> Result<serde_json::Value, Error> {
        match runtime.ports().profile_host() {
            Some(host) => host.owner_profiles().await,
            None => Err(Error::internal_error().data(serde_json::json!({
                "message": "the profile host is not available",
            }))),
        }
    }
}
