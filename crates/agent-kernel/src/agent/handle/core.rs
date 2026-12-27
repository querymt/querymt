use super::utils::format_prefixed_error_chain;
use super::*;

/// `_meta.querymt.skippedMcpServers` key: MCP servers left out of a session
/// because their authorization is missing or could not be checked.
pub(crate) const SKIPPED_MCP_SERVERS_META_KEY: &str = "skippedMcpServers";

/// Disclose servers skipped while connecting `state` in a session response.
///
/// The transient `McpServerAuthRequired` event is emitted while the session is
/// still being created, which can be before the client listens for the new
/// session, so the response carries the same information.
fn with_skipped_mcp_servers(
    meta: Option<serde_json::Map<String, serde_json::Value>>,
    state: &crate::agent::core::McpToolState,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    with_skipped_list(meta, &state.skipped_servers())
}

/// [`with_skipped_mcp_servers`] for a given list; an empty list adds nothing.
pub(super) fn with_skipped_list(
    mut meta: Option<serde_json::Map<String, serde_json::Value>>,
    skipped: &[crate::control::notifications::SkippedMcpServer],
) -> Option<serde_json::Map<String, serde_json::Value>> {
    if skipped.is_empty() {
        return meta;
    }
    let map = meta.get_or_insert_with(serde_json::Map::new);
    let namespace = map
        .entry(querymt_agent_core::meta::QUERYMT_META_NAMESPACE.to_string())
        .or_insert_with(|| serde_json::json!({}));
    if let (Some(namespace), Ok(value)) = (namespace.as_object_mut(), serde_json::to_value(skipped))
    {
        namespace.insert(SKIPPED_MCP_SERVERS_META_KEY.to_string(), value);
    }
    meta
}

/// Agent-wide notification fan-out: the WebSocket connections through the
/// broadcast, the stdio client through the bridge (see
/// [`AgentRuntime::notify_all_clients`]). The two reach different
/// clients, so nothing arrives twice.
#[derive(Clone)]
pub(crate) struct ClientNotifier {
    ext_notifications: broadcast::Sender<ExtNotification>,
    bridge: Arc<StdMutex<Option<ClientBridgeSender>>>,
}

impl ClientNotifier {
    /// Sends `method` with `params` to every client. Failures are logged:
    /// the change being announced already happened.
    pub(crate) async fn notify(&self, method: &'static str, params: &impl serde::Serialize) {
        let raw = match serde_json::value::to_raw_value(params) {
            Ok(raw) => raw,
            Err(error) => {
                log::warn!("Failed to encode {method} notification: {error}");
                return;
            }
        };
        let notification = ExtNotification::new(method, std::sync::Arc::from(raw));
        let _ = self.ext_notifications.send(notification.clone());

        let bridge = self.bridge.lock().ok().and_then(|guard| guard.clone());
        if let Some(bridge) = bridge
            && let Err(error) = bridge.notify_ext(notification).await
        {
            log::warn!("Failed to send {method} notification: {error}");
        }
    }
}

impl AgentRuntime {
    /// Construct a `AgentRuntime` from a shared `KernelContext`.
    ///
    /// This is the canonical way to create a `AgentRuntime` after building
    /// an `KernelContext` via `AgentConfigBuilder::build()`.
    pub fn from_config(config: Arc<KernelContext>) -> Self {
        Self::from_config_with(config, Vec::new())
    }

    /// Like [`from_config`](Self::from_config), with the extensions that the
    /// composition root lists, built from the runtime's environment and
    /// installed after the built-in ones (design D14).
    ///
    /// # Panics
    ///
    /// When an extension's install returns an `InstallError`, or the
    /// composition does not build (a clash, a required port that nobody
    /// provides).
    pub fn from_config_with(
        config: Arc<KernelContext>,
        extensions: Vec<crate::extension::ExtensionFactory>,
    ) -> Self {
        if let Some(steps) = config.max_steps
            && config
                .get_session_limits()
                .and_then(|l| l.max_steps)
                .is_none()
        {
            tracing::warn!("max_steps is {steps} but no middleware driver enforces it");
        }
        let handle = Self::new_in_place(config);
        // Installed here, before any session is registered, so that every
        // `SessionObserver` is told of the first one.
        let env = crate::extension::ExtensionEnv {
            config: handle.config.clone(),
            registry: handle.registry.clone(),
            state: handle.feature_state.state.clone(),
        };
        // In order: a factory sees what the ones before it set in the state.
        let extras = extensions.into_iter().map(|build| build(&env)).collect();
        let installed =
            super::ext_methods::Core::default_extensions(&handle.profiles, &handle.config, extras);
        handle
            .install_extensions(installed)
            .expect("a new runtime has no extensions");
        handle
    }

    /// A runtime with no extensions yet, for the tests that install a
    /// composition of their own with `install_extensions`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_config_uninstalled(config: Arc<KernelContext>) -> Self {
        Self::new_in_place(config)
    }

    fn new_in_place(config: Arc<KernelContext>) -> Self {
        let registry_inner = SessionRegistry::new(config.clone());
        let session_observers = registry_inner.observers();
        let registry = Arc::new(Mutex::new(registry_inner));
        let session_materializer = Arc::new(SessionMaterializer::new(config.clone()));
        let (ext_notifications, _) = broadcast::channel(64);
        let bridge = Arc::new(StdMutex::new(None));
        let profiles: ProfileRuntimeSlot = Arc::new(ArcSwap::from_pointee(None));
        let default_mode = *config
            .default_mode
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let feature_state = super::ext_methods::FeatureState::new(&profiles);
        Self {
            config,
            registry,
            session_materializer,
            client_state: Arc::new(StdMutex::new(None)),
            bridge,
            ext_notifications,
            default_mode: StdMutex::new(default_mode),
            default_reasoning_effort: ArcSwap::from_pointee(None),
            session_observers,
            feature_state,
            profiles,
            admin_cancels: Default::default(),
            session_holds: Default::default(),
            extensions: std::sync::OnceLock::new(),
            shutdown_done: AtomicBool::new(false),
        }
    }

    /// Subscribes to agent events via the fanout (live stream).
    pub fn subscribe_events(
        &self,
    ) -> broadcast::Receiver<std::sync::Arc<querymt_agent_core::events::EventEnvelope>> {
        self.config.event_sink.fanout().subscribe()
    }

    pub fn set_profiles(&self, profiles: ProfileRuntime) {
        self.profiles.store(Arc::new(Some(profiles)));
    }

    /// What the extensions installed in this runtime keep in it.
    #[must_use]
    pub fn runtime_state(&self) -> &Arc<crate::extension::RuntimeState> {
        &self.feature_state.state
    }

    pub fn profiles(&self) -> Option<ProfileRuntime> {
        self.profiles.load_full().as_ref().clone()
    }

    /// The command catalog a session advertises: exactly what submitting a
    /// prompt in that session would run.
    ///
    /// - User commands come from the session's own host: the profile runtime
    ///   it is bound to, else this handle. A live session reports the registry
    ///   it expands prompts with; an idle one re-resolves from its checkout.
    ///   A session whose profile cannot be loaded, or that is bookmarked as
    ///   living on a mesh peer (whose commands are not visible here), has none.
    /// - Built-ins come from [`Builtin`](querymt_agent_core::slash::builtin::Builtin)
    ///   filtered by what the host can run. `/compact` is always present.
    #[doc(hidden)]
    pub async fn slash_command_catalog(
        &self,
        session_id: &str,
    ) -> crate::acp::protocol::SessionNotification {
        use querymt_agent_core::slash::builtin::{Builtin, BuiltinHost};

        // Hosted on another node whether or not an attachment is installed:
        // a session opened while its owner was unreachable has none.
        let remote = self.is_remote_session(session_id).await;
        let mut workspace_service = false;
        let mut update = if remote {
            crate::acp::protocol::AvailableCommandsUpdate::new(Vec::new())
        } else {
            let host = match self.session_host(session_id).await {
                Ok(host) => host,
                Err(error) => {
                    tracing::debug!(
                        session_id,
                        error = %error,
                        "slash catalog: profile runtime lookup failed"
                    );
                    return Self::catalog_notification(
                        session_id,
                        crate::acp::protocol::AvailableCommandsUpdate::new(Vec::new()),
                        BuiltinHost {
                            local: true,
                            workspace_service: false,
                        },
                    );
                }
            };
            let host = host.handle();
            workspace_service = host.config.placement_provider().is_some();
            crate::acp::protocol::AvailableCommandsUpdate::new(
                host.session_user_commands(session_id).await,
            )
        };
        update
            .available_commands
            .retain(|cmd| !Builtin::is_reserved(cmd.name.trim_start_matches('/')));
        Self::catalog_notification(
            session_id,
            update,
            BuiltinHost {
                local: !remote,
                workspace_service,
            },
        )
    }

    /// Append the built-ins `host` can run to `update`.
    fn catalog_notification(
        session_id: &str,
        mut update: crate::acp::protocol::AvailableCommandsUpdate,
        host: querymt_agent_core::slash::builtin::BuiltinHost,
    ) -> crate::acp::protocol::SessionNotification {
        crate::extension::append_builtins(&mut update, host);
        crate::acp::protocol::SessionNotification::new(
            session_id.to_owned(),
            crate::acp::protocol::SessionUpdate::AvailableCommandsUpdate(update),
        )
    }

    /// Read the command files again for every live local session of this
    /// handle: each rebuilds its registry, expands its next prompt from it,
    /// and announces the new command list when it changed.
    pub async fn reload_slash_commands(&self) {
        let actors: Vec<_> = {
            let registry = self.registry_lock().await;
            registry
                .session_ids()
                .iter()
                .filter_map(|id| {
                    registry
                        .local_actor_ref(id)
                        .cloned()
                        .map(|actor| (id.clone(), actor))
                })
                .collect()
        };
        let ports = self.config.turn_ports.load();
        for (session_id, actor) in actors {
            // One ask for the runtime, then the catalogs reload outside the
            // mailbox; a session that does not answer in time is skipped.
            let Some(runtime) = Self::session_runtime_of(&actor).await else {
                continue;
            };
            let cx = crate::extension::SessionToolsCx::of_runtime(
                &self.config,
                &runtime,
                &session_id,
                None,
            );
            for catalog in ports.command_catalogs() {
                catalog.reload(&cx).await;
            }
        }
    }

    /// The runtime of a live session actor (one ask, 5 s for the mailbox and
    /// 5 s for the reply), or `None` when it does not answer.
    async fn session_runtime_of(
        actor: &kameo::actor::ActorRef<crate::agent::session_actor::SessionActor>,
    ) -> Option<Arc<crate::agent::core::SessionRuntime>> {
        actor
            .ask(crate::agent::messages::GetRuntime)
            .mailbox_timeout(std::time::Duration::from_secs(5))
            .reply_timeout(std::time::Duration::from_secs(5))
            .send()
            .await
            .ok()
            .map(|reply| reply.0)
    }

    /// The user commands a locally hosted session on this handle runs.
    ///
    /// A live session reports exactly what it expands prompts with: the
    /// `CommandCatalog` providers are asked over the live session's runtime
    /// (one `GetRuntime` ask, then outside the mailbox, with no tool
    /// selection), so catalog and invocation cannot diverge. A session without a live actor is asked with the
    /// working directory it would open with: the managed binding's effective
    /// cwd (the owner, or a shared child such as a non-isolated delegate),
    /// otherwise the session's stored cwd.
    async fn session_user_commands(
        &self,
        session_id: &str,
    ) -> Vec<crate::acp::protocol::AvailableCommand> {
        if let Some(live) = self.live_session_commands(session_id).await {
            return live;
        }
        let catalogs = self.config.turn_ports.load();
        if catalogs.command_catalogs().is_empty() {
            return Vec::new();
        }
        let cwd = self.idle_session_cwd(session_id).await;
        let state = crate::extension::SessionExt::default();
        let cx = crate::extension::SessionToolsCx::detached(
            &self.config,
            session_id,
            cwd.as_deref(),
            &state,
        );
        catalogs
            .command_catalogs()
            .iter()
            .flat_map(|catalog| catalog.advertised(&cx))
            .collect()
    }

    /// The commands the live local session actor advertises, or `None` when
    /// `session_id` has no live local actor.
    async fn live_session_commands(
        &self,
        session_id: &str,
    ) -> Option<Vec<crate::acp::protocol::AvailableCommand>> {
        let actor = {
            let registry = self.registry_lock().await;
            registry.local_actor_ref(session_id).cloned()
        }?;
        let runtime = Self::session_runtime_of(&actor).await?;
        let cx =
            crate::extension::SessionToolsCx::of_runtime(&self.config, &runtime, session_id, None);
        Some(
            self.config
                .turn_ports
                .load()
                .command_catalogs()
                .iter()
                .flat_map(|catalog| catalog.advertised(&cx))
                .collect(),
        )
    }

    /// The working directory a session without a live actor would open with.
    async fn idle_session_cwd(&self, session_id: &str) -> Option<std::path::PathBuf> {
        let bound_cwd = match self.config.placement_provider() {
            Some(placement) => placement
                .resolve_bound(session_id, None)
                .await
                .ok()?
                .and_then(|bound| bound.working_directory),
            None => None,
        };
        match bound_cwd {
            Some(cwd) => Some(cwd),
            None => {
                self.config
                    .provider
                    .history_store()
                    .get_session(session_id)
                    .await
                    .ok()??
                    .cwd
            }
        }
    }

    /// The configuration options of the live session `session_id`, or of `mode` without an id.
    pub async fn session_config_options(
        &self,
        session_id: Option<&str>,
        mode: AgentMode,
        reasoning_effort: Option<ReasoningEffort>,
    ) -> Result<Vec<SessionConfigOption>, Error> {
        if let Some(session_id) = session_id {
            let session_ref = self.local_session_ref(session_id).await?;
            let state = session_ref
                .get_session_control()
                .await
                .map_err(Error::from)?;
            return self
                .config_options_for_state(session_id, session_ref.is_remote(), &state)
                .await;
        }
        self.session_profile_config_options(None, mode, reasoning_effort)
            .await
    }

    /// The configuration options of a session, built from its authoritative
    /// control state (the one a setter's transition already carries), so a
    /// change does not need a second round trip to read the state back.
    pub(crate) async fn config_options_for_state(
        &self,
        session_id: &str,
        is_remote: bool,
        state: &crate::agent::session_control::SessionControlState,
    ) -> Result<Vec<SessionConfigOption>, Error> {
        // Remote profiles belong to the owner, not this viewing node.
        if is_remote {
            return Ok(self.remote_config_options(state));
        }
        let mut options = self
            .session_profile_config_options(
                Some(session_id),
                state.active_mode,
                state.reasoning_effort,
            )
            .await?;
        options.push(self.model_option_of(state));
        Ok(options)
    }

    fn model_option_of(
        &self,
        state: &crate::agent::session_control::SessionControlState,
    ) -> SessionConfigOption {
        let binding = &state.effective_model;
        crate::agent::session_registry::model_config_option(
            &binding.provider,
            &binding.model,
            binding.provider_node_id.as_deref(),
            crate::extension::reported_model_id(
                self.config.turn_ports.load().model_selection(),
                binding,
            ),
        )
    }

    #[doc(hidden)]
    pub async fn session_profile_config_options(
        &self,
        session_id: Option<&str>,
        mode: AgentMode,
        reasoning_effort: Option<ReasoningEffort>,
    ) -> Result<Vec<SessionConfigOption>, Error> {
        let Some(session_id) = session_id else {
            return Ok(crate::agent::session_registry::config_options(
                mode,
                reasoning_effort,
            ));
        };

        let Some(profiles) = self.profile_host() else {
            return Ok(crate::agent::session_registry::config_options(
                mode,
                reasoning_effort,
            ));
        };

        let Some(binding) = self.session_binding(session_id).await else {
            return Ok(crate::agent::session_registry::config_options(
                mode,
                reasoning_effort,
            ));
        };

        let profile_list = profiles.list_profiles().await.map_err(|err| {
            Error::internal_error().data(serde_json::json!({
                "message": format_prefixed_error_chain("Failed to list profiles", &err),
            }))
        })?;

        Ok(
            crate::agent::session_registry::config_options_with_profiles(
                mode,
                reasoning_effort,
                Some(binding.profile_id.as_str()),
                &profile_list,
            ),
        )
    }

    /// Configuration options of an owner's session control state.
    pub fn remote_config_options(
        &self,
        state: &crate::agent::session_control::SessionControlState,
    ) -> Vec<SessionConfigOption> {
        let mut options = crate::agent::session_registry::config_options(
            state.active_mode,
            state.reasoning_effort,
        );
        options.push(self.model_option_of(state));
        options
    }

    /// The bookmark of a session another node owns, or `None` for a local or
    /// unknown session. A session that is both local and bookmarked is
    /// rejected: load, resume and fork must not pick one of the two.
    pub(crate) async fn remote_owner_bookmark(
        &self,
        session_id: &str,
    ) -> Result<Option<crate::session::store::RemoteSessionBookmark>, Error> {
        let store = self.config.provider.history_store();
        let Some(bookmark) = store
            .get_remote_session_bookmark(session_id)
            .await
            .map_err(|error| Error::internal_error().data(error.to_string()))?
        else {
            return Ok(None);
        };
        if store
            .get_session(session_id)
            .await
            .map_err(|error| Error::internal_error().data(error.to_string()))?
            .is_some()
        {
            return Err(Error::invalid_params().data(serde_json::json!({
                "message": "Session ID exists both locally and remotely",
                "sessionId": session_id,
            })));
        }
        Ok(Some(bookmark))
    }

    /// Where `session_id` lives for an open: this node's store, else a local
    /// actor registered without a row, else a profile runtime's binding (a
    /// profile runtime can own the session in a separate store), else the
    /// bookmark. A session that is both local and bookmarked is rejected.
    async fn session_location_for_open(
        &self,
        session_id: &str,
    ) -> Result<crate::session::location::SessionLocation, Error> {
        use crate::session::location::{SessionLocation, resolve_session_location};
        let store = self.config.provider.history_store();
        match resolve_session_location(store.as_ref(), session_id)
            .await
            .map_err(Error::into_internal_error)?
        {
            SessionLocation::Conflict { .. } => {
                Err(Error::invalid_params().data(serde_json::json!({
                    "message": "Session ID exists both locally and remotely",
                    "sessionId": session_id,
                })))
            }
            SessionLocation::NotFound => {
                let local_actor = self
                    .registry
                    .lock()
                    .await
                    .get(session_id)
                    .is_some_and(|actor| !actor.is_remote());
                if local_actor || self.session_binding(session_id).await.is_some() {
                    return Ok(SessionLocation::Local);
                }
                Ok(SessionLocation::NotFound)
            }
            location => Ok(location),
        }
    }

    /// The owner an open of `session_id` (`session/load`, `session/resume`,
    /// the delegate-model methods) goes to: `None` for a session of this
    /// node. This node's durable state decides first
    /// (`session_location_for_open`); only a session it does not know is
    /// passed to the endpoint resolver, which names the owner. Without an
    /// endpoint resolver no other node owns a session.
    ///
    /// Called by the kernel's load and resume, and by `querymt-agent`'s
    /// delegate-model methods.
    ///
    /// # Errors
    ///
    /// The session is both local and bookmarked; it is unknown to this node
    /// and the resolver names no owner (unknown, no mesh, lookup failed or
    /// timed out); or, without an endpoint resolver, it is bookmarked or
    /// unknown. The data carries the session id.
    pub async fn remote_owner_for_open(
        &self,
        session_id: &str,
    ) -> Result<Option<crate::extension::RemoteSessionOwner>, Error> {
        use crate::extension::RemoteSessionOwner;
        use crate::session::location::SessionLocation;
        let not_found = |message: &str| {
            Error::new(
                agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND,
                message,
            )
            .data(serde_json::json!({
                "message": message,
                "sessionId": session_id,
            }))
        };
        let endpoints = self.ports().endpoint_resolver().cloned();
        match (self.session_location_for_open(session_id).await?, endpoints) {
            (SessionLocation::Local, _) => Ok(None),
            (SessionLocation::Remote { bookmark }, Some(_)) => {
                Ok(Some(RemoteSessionOwner::Bookmarked(bookmark)))
            }
            (SessionLocation::Remote { .. }, None) => Err(not_found(
                "Session is owned by a peer, but this build does not support mesh sessions",
            )),
            (SessionLocation::NotFound, Some(endpoints)) => endpoints
                .discover_session_owner(self, session_id)
                .await
                .map(|node_id| Some(RemoteSessionOwner::Discovered { node_id }))
                .map_err(|error| error.into_acp_error(session_id)),
            (SessionLocation::NotFound, None) => Err(not_found("Session not found locally")),
            (SessionLocation::Conflict { .. }, _) => {
                unreachable!("session_location_for_open rejects conflicts")
            }
        }
    }

    /// Acquire the registry lock with tracing for wait and hold durations.
    ///
    /// Returns a guard after recording `registry.lock.wait_ms` for lock acquisition.
    ///
    /// Hold duration is not instrumented here because the plain mutex guard does not
    /// provide a drop hook for recording `registry.lock.hold_ms`.
    pub async fn registry_lock(&self) -> tokio::sync::MutexGuard<'_, SessionRegistry> {
        let start = std::time::Instant::now();
        let guard = self.registry.lock().await;
        let wait_ms = start.elapsed().as_millis() as u64;

        if wait_ms > 10 {
            tracing::warn!(
                wait_ms,
                "Registry lock wait exceeded 10ms - possible contention"
            );
        }

        // Note: We can't easily instrument hold duration with a simple guard
        // because the guard needs to record the time on drop.
        // For now, we rely on callers to use tracing spans if needed.
        // The key insight is that with the 3-phase pattern, hold duration
        // should be microseconds for register_prepared_session().
        guard
    }

    /// Access the agent-level tool registry for built-in tool execution.
    ///
    /// This describes the agent, not a session: session-bound tools (the
    /// `skill` tool) are absent. Session-accurate tool listings come from
    /// `ToolsAvailable` events, which include them.
    pub fn tool_registry(&self) -> Arc<ToolRegistry> {
        self.config.tool_registry_arc()
    }

    /// Access the pending elicitations map for resolving tool and MCP server elicitation requests.
    pub fn pending_elicitations(&self) -> crate::elicitation::PendingElicitationMap {
        self.config.pending_elicitations()
    }

    /// Access the workspace manager actor ref.
    pub fn workspace_manager_actor(&self) -> ActorRef<WorkspaceIndexManagerActor> {
        self.config.workspace_manager_actor()
    }

    /// Sets the process-wide outbound channel used for agent-wide extension
    /// notifications (schedules, control) by the single-client stdio transport.
    pub async fn set_bridge(&self, bridge: ClientBridgeSender) {
        if let Ok(mut handle) = self.bridge.lock() {
            *handle = Some(bridge);
        }
    }

    pub fn subscribe_ext_notifications(&self) -> broadcast::Receiver<ExtNotification> {
        self.ext_notifications.subscribe()
    }

    pub fn broadcast_ext_notification(&self, notification: ExtNotification) {
        let _ = self.ext_notifications.send(notification);
    }

    /// Sends an agent-wide extension notification to every client: WebSocket
    /// connections through the broadcast, the stdio client through the
    /// bridge. The two reach different clients, so nothing arrives twice.
    ///
    /// Failures are logged: the change being announced already happened.
    pub async fn notify_all_clients(&self, method: &'static str, params: &impl serde::Serialize) {
        self.client_notifier().notify(method, params).await;
    }

    /// The [`ClientNotifier`] of this handle, for background tasks that
    /// announce agent-wide changes without holding the handle.
    pub(crate) fn client_notifier(&self) -> ClientNotifier {
        ClientNotifier {
            ext_notifications: self.ext_notifications.clone(),
            bridge: self.bridge.clone(),
        }
    }

    /// Records the active ACP connection for one materialized session.
    ///
    /// The route is transport-owned state used only for the editor workspace
    /// query capability of locally hosted sessions; the session actor itself
    /// holds no bridge.
    pub async fn set_session_bridge(
        &self,
        session_id: &str,
        bridge: ClientBridgeSender,
    ) -> Result<(), Error> {
        // Fail fast for unknown sessions; the route itself holds no session ref.
        // `local_session_ref` is right here: a bridge only exists for a
        // session this node hosts, and a remote session's owner holds its own
        // connection, so this must never connect an owner.
        self.local_session_ref(session_id).await?;
        if let Ok(mut bridges) = self.config.session_bridges.lock() {
            bridges.insert(
                session_id.to_string(),
                crate::agent::agent_config::SessionBridgeRoute {
                    bridge: bridge.clone(),
                },
            );
        }
        if let Some((session_handle, _)) = self.bound_session_handle(session_id).await?
            && let local_handle = &*session_handle
            && let Ok(mut bridges) = local_handle.config.session_bridges.lock()
        {
            bridges.insert(
                session_id.to_string(),
                crate::agent::agent_config::SessionBridgeRoute { bridge },
            );
        }
        Ok(())
    }

    pub async fn clear_session_bridge(&self, session_id: &str, connection_id: Arc<str>) -> bool {
        self.remove_session_bridge_routes(session_id, &connection_id)
            .await
    }

    /// Removes every route for `session_id` that belongs to `connection_id`.
    /// Returns whether any route was removed.
    async fn remove_session_bridge_routes(
        &self,
        session_id: &str,
        connection_id: &Arc<str>,
    ) -> bool {
        let mut removed =
            Self::remove_session_bridge_routes_from_handle(self, session_id, connection_id);
        if let Some(profiles) = self.profile_host() {
            for runtime in profiles.materialized_runtimes().await {
                removed |= Self::remove_session_bridge_routes_from_handle(
                    &runtime.handle(),
                    session_id,
                    connection_id,
                );
            }
        }
        removed
    }

    fn remove_session_bridge_routes_from_handle(
        handle: &AgentRuntime,
        session_id: &str,
        connection_id: &Arc<str>,
    ) -> bool {
        let mut removed = Self::remove_session_bridge(&handle.config, session_id, connection_id);
        for local_handle in handle.local_members() {
            removed |= Self::remove_session_bridge(&local_handle.config, session_id, connection_id);
        }
        removed
    }

    fn remove_session_bridge(
        config: &KernelContext,
        session_id: &str,
        connection_id: &Arc<str>,
    ) -> bool {
        if let Ok(mut bridges) = config.session_bridges.lock()
            && bridges
                .get(session_id)
                .and_then(|route| route.bridge.connection_id())
                == Some(connection_id.as_ref())
        {
            bridges.remove(session_id);
            return true;
        }
        false
    }

    /// Emits an event for external observers.
    ///
    /// This is a detached fire-and-forget API.
    /// FIXME: Prefer an awaited emit path for critical flows.
    pub fn emit_event(&self, session_id: &str, kind: querymt_agent_core::events::AgentEventKind) {
        self.config.emit_event(session_id, kind);
    }

    /// The port through which an extension that serves this node's models
    /// (the mesh) reaches the inventory and the account service. Provided by
    /// the `Models` extension, which keeps it in the runtime's state.
    /// A runtime without a models extension has no local models.
    pub fn local_models(&self) -> Arc<dyn crate::extension::LocalModels> {
        self.feature_state
            .state
            .get::<Arc<dyn crate::extension::LocalModels>>()
            .map(|port| Arc::clone(&*port))
            .unwrap_or_else(|| Arc::new(crate::extension::local_models::NoLocalModels::new()))
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn is_shutdown(&self) -> bool {
        self.shutdown_done.load(Ordering::SeqCst)
    }

    /// The local members that have been built, in ID order: what the
    /// runtime's member-runtimes providers list.
    pub fn local_members(&self) -> Vec<Arc<AgentRuntime>> {
        self.ports()
            .member_runtimes()
            .iter()
            .flat_map(|provider| provider.built())
            .collect()
    }

    /// The local member `id`, built on first use: `None` for an unknown id,
    /// a remote member and a member that cannot be built. The members'
    /// `MemberRuntimes` providers answer it, in contribution order.
    pub(crate) fn local_member(&self, id: &str) -> Option<Arc<AgentRuntime>> {
        self.ports()
            .member_runtimes()
            .iter()
            .find_map(|provider| provider.local(id))
    }

    /// The description of every member of this runtime's roster, built or
    /// not, in the roster's order; empty for a runtime no provider lists
    /// members for. Builds none.
    pub fn member_infos(&self) -> Vec<querymt_agent_core::delegation::roster::AgentInfo> {
        self.ports()
            .member_runtimes()
            .iter()
            .flat_map(|provider| provider.infos())
            .collect()
    }

    /// The `provider/model` member `id` is configured with, read without
    /// building it.
    pub fn configured_member_model_id(&self, id: &str) -> Option<String> {
        self.ports()
            .member_runtimes()
            .iter()
            .find_map(|provider| provider.configured_model_id(id))
    }

    /// The store of this runtime's delegate model overrides, when a provider
    /// of the member-runtimes port keeps one.
    pub fn delegate_model_overrides(
        &self,
    ) -> Option<querymt_agent_core::delegation::model_overrides::DelegateModelOverrideStore> {
        self.ports()
            .member_runtimes()
            .iter()
            .find_map(|provider| provider.model_overrides())
    }

    /// Create a new session with already-connected MCP peers.
    ///
    /// This is used by mobile FFI clients that manage MCP transport lifetimes
    /// externally (e.g. pipe transports) and want those tools available in
    /// each newly created session.
    ///
    /// Uses the 3-phase materialization pattern:
    /// Create a new session.
    ///
    /// Uses the 3-phase materialization pattern:
    /// 1. Prepare (NO lock): DB creation, MCP init, actor spawn
    /// 2. Register (lock held): Insert into in-memory maps (microseconds)
    /// 3. Finalize (NO lock): DHT registration, event emission
    pub async fn new_session(
        &self,
        req: NewSessionRequest,
    ) -> std::result::Result<NewSessionResponse, Error> {
        self.new_session_scoped(req, None).await
    }

    pub async fn new_session_scoped(
        &self,
        req: NewSessionRequest,
        scope: Option<&crate::agent::native_mcp::NativeMcpScope>,
    ) -> std::result::Result<NewSessionResponse, Error> {
        crate::agent::native_mcp::check_setup_route(&req.mcp_servers, scope)?;
        // Auth check stays on AgentRuntime (connection-level concern)
        if let Ok(state) = self.client_state.lock()
            && let Some(state) = state.as_ref()
        {
            let auth_required = !self.config.auth_methods.is_empty();

            if auth_required && !state.authenticated {
                return Err(Error::auth_required());
            }
        }

        let Some(profiles) = self.profile_host() else {
            return self
                .materialize_new_session_scoped(&SessionHost::Connection(self), req, scope)
                .await;
        };
        let profile_id = match requested_profile_id_from_meta(req.meta.as_ref()) {
            Some(profile_id) => profile_id.to_string(),
            None => profiles.active_profile_id().await,
        };
        let runtime = profiles.runtime_for_profile(&profile_id).await.map_err(|err| {
            Error::invalid_params().data(serde_json::json!({
                "message": format_prefixed_error_chain(&format!("Failed to load profile '{profile_id}'"), &err),
                "profileId": profile_id,
            }))
        })?;
        let host = SessionHost::Profile {
            handle: runtime.handle(),
            binding: runtime.session_binding(),
        };
        self.materialize_new_session_scoped(&host, req, scope).await
    }

    /// Create a session in `host`: prepare it, bind it to the host's profile
    /// before it is registered (removing it again when binding fails), then
    /// register and finalize it. Every new session goes through here, so a
    /// session is never runnable without its binding and an isolated
    /// session always discloses its workspace.
    ///
    /// # Errors
    ///
    /// Fails when preparation, binding or finalization fails.
    pub async fn materialize_new_session(
        &self,
        host: &SessionHost<'_>,
        req: NewSessionRequest,
    ) -> std::result::Result<NewSessionResponse, Error> {
        self.materialize_new_session_scoped(host, req, None).await
    }

    async fn materialize_new_session_scoped(
        &self,
        host: &SessionHost<'_>,
        req: NewSessionRequest,
        scope: Option<&crate::agent::native_mcp::NativeMcpScope>,
    ) -> std::result::Result<NewSessionResponse, Error> {
        let runtime = host.handle();
        if let SessionHost::Profile { handle, .. } = host
            && let Some(bridge) = self.bridge.lock().ok().and_then(|guard| guard.clone())
        {
            handle.set_bridge(bridge).await;
        }

        // Phase 1: Prepare session (heavy work, NO registry lock held)
        let prepared = runtime
            .session_materializer
            .prepare_new_session_scoped(req, scope)
            .await?;
        let session_id = prepared.session_id.clone();
        if let Some(binding) = host.binding()
            && let Some(profiles) = self.profile_host()
            && let Err(error) = profiles
                .set_session_binding(&session_id, binding.clone())
                .await
        {
            prepared.actor_ref.kill();
            let cleanup = runtime
                .config
                .provider
                .history_store()
                .delete_session(&session_id)
                .await;
            return Err(Error::internal_error().data(serde_json::json!({
                "message": format_prefixed_error_chain("Failed to bind session to profile", &error),
                "profileId": binding.profile_id,
                "sessionId": session_id,
                "cleanupError": cleanup.err().map(|error| error.to_string()),
            })));
        }

        // Phase 2: Register session (fast, registry lock held for microseconds only)
        let session_ref =
            crate::agent::session_registry::register_prepared_session(&runtime.registry, &prepared)
                .await;

        // Phase 3: Finalize session (post-registration work, NO registry lock held)
        runtime
            .session_materializer
            .finalize_session(&prepared)
            .await?;

        // Current per-session settings for the response.
        let current_mode = session_ref.get_mode().await.map_err(Error::from)?;
        let reasoning_effort = runtime
            .session_reasoning_effort(&session_ref, &session_id)
            .await;
        let config_options = self
            .session_config_options(Some(&session_id), current_mode, reasoning_effort)
            .await?;

        let mut namespace = serde_json::Map::new();
        if let Some(binding) = host.binding() {
            namespace.insert("profile_id".into(), binding.profile_id.clone().into());
            namespace.insert("profile_source".into(), "querymt_profile_manager".into());
        }
        // Disclose the resolved binding for isolated sessions only.
        if let Some(workspace) = &prepared.workspace_meta {
            namespace.extend((**workspace).clone());
        }
        let meta = (!namespace.is_empty()).then(|| {
            serde_json::Map::from_iter([(
                querymt_agent_core::meta::QUERYMT_META_NAMESPACE.to_string(),
                serde_json::Value::Object(namespace),
            )])
        });
        let response = NewSessionResponse::new(session_id)
            .modes(crate::agent::session_registry::mode_state(current_mode))
            .config_options(config_options);
        Ok(
            match with_skipped_mcp_servers(meta, &prepared.runtime.mcp_tool_state) {
                Some(meta) => response.meta(meta),
                None => response,
            },
        )
    }

    /// Load an existing session. MCP attachments are resolved internally by
    /// the [`SessionMaterializer`] via the runtime attachment source.
    ///
    /// Uses the 3-phase materialization pattern with single-flight protection:
    /// 1. Check registry (lock held briefly): Return existing if already materialized
    /// 2. Prepare (NO lock): DB validation, MCP init, actor spawn
    /// 3. Register (lock held): Insert into in-memory maps (microseconds)
    /// 4. Finalize (NO lock): DHT registration, event emission
    ///
    /// The load future is built and boxed here, so callers hold a pointer
    /// instead of the load's whole state (large in unoptimized builds).
    pub fn load_session(
        &self,
        req: crate::acp::protocol::LoadSessionRequest,
    ) -> futures_util::future::BoxFuture<
        '_,
        std::result::Result<crate::acp::protocol::LoadSessionResponse, Error>,
    > {
        self.load_session_scoped(req, None)
    }

    pub fn load_session_scoped<'a>(
        &'a self,
        req: crate::acp::protocol::LoadSessionRequest,
        scope: Option<&'a crate::agent::native_mcp::NativeMcpScope>,
    ) -> futures_util::future::BoxFuture<
        'a,
        std::result::Result<crate::acp::protocol::LoadSessionResponse, Error>,
    > {
        Box::pin(async move {
            crate::agent::native_mcp::check_setup_route(&req.mcp_servers, scope)?;
            self.load_session_unboxed(req, scope).await
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "keeps load ordering across remote, read-only and local paths"
    )]
    async fn load_session_unboxed(
        &self,
        req: crate::acp::protocol::LoadSessionRequest,
        scope: Option<&crate::agent::native_mcp::NativeMcpScope>,
    ) -> std::result::Result<crate::acp::protocol::LoadSessionResponse, Error> {
        let session_id = req.session_id.to_string();
        let load_window = crate::session::history_window::load_window_from_meta(req.meta.as_ref());

        // Resolve ownership before profile routing or local materialization:
        // this node's durable state first (local I/O); the endpoint resolver
        // is asked only for an id this node does not know. An owner is only
        // named when there is a resolver.
        if let Some(owner) = self.remote_owner_for_open(&session_id).await?
            && let Some(endpoints) = self.ports().endpoint_resolver().cloned()
        {
            crate::agent::native_mcp::check_setup_route(&req.mcp_servers, None)?;
            return endpoints
                .load_remote_session(self, &session_id, owner, load_window)
                .await;
        }

        // A read-only session (previous owner, archived workspace) replays its
        // history but never materializes: no actor, no lease, no cwd inside a
        // checkout it no longer owns.
        if let Some(reason) = self
            .session_materializer
            .read_only_reason(&session_id)
            .await?
        {
            crate::agent::native_mcp::check_setup_route(&req.mcp_servers, None)?;
            // Snapshot and workspace disclosure come from the runtime that
            // owns the session, not necessarily this handle.
            let bound = self.bound_session_handle(&session_id).await?;
            let meta_handle = bound
                .as_ref()
                .and_then(|(handle, _)| handle.local())
                .unwrap_or(self);
            let mut meta = meta_handle
                .session_load_snapshot_meta(&session_id, load_window)
                .await?
                .unwrap_or_default();
            let namespace = meta
                .entry(querymt_agent_core::meta::QUERYMT_META_NAMESPACE.to_string())
                .or_insert_with(|| serde_json::json!({}));
            if let Some(namespace) = namespace.as_object_mut() {
                namespace.insert("sessionAccess".to_string(), reason.access_meta());
            }
            return Ok(LoadSessionResponse::new().meta(meta));
        }

        if let Some(profiles) = self.profile_host() {
            self.adopt_unbound_session_binding(&session_id).await?;
            let binding = self.session_binding(&session_id).await.ok_or_else(|| {
                Error::invalid_params().data(serde_json::json!({
                    "message": "Session has no profile binding",
                    "sessionId": session_id,
                }))
            })?;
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
            if let Some(agent_id) = binding.agent_id.as_deref() {
                let delegate_handle = runtime.session_handle(Some(agent_id)).ok_or_else(|| {
                    Error::invalid_params().data(serde_json::json!({
                        "message": "Session is bound to an unknown delegate",
                        "profileId": binding.profile_id,
                        "agentId": agent_id,
                        "sessionId": session_id,
                    }))
                })?;
                if scope.is_some()
                    && let Some(local) = delegate_handle.local()
                {
                    return local.load_session_scoped(req, scope).await;
                }
                crate::agent::native_mcp::check_setup_route(&req.mcp_servers, None)?;
                return delegate_handle.load_session(req).await;
            }

            let profile_handle = runtime.handle();
            let bridge = self.bridge.lock().ok().and_then(|guard| guard.clone());
            if let Some(bridge) = bridge {
                profile_handle.set_bridge(bridge).await;
            }

            let existing_session_ref =
                crate::agent::session_registry::live_session(&profile_handle.registry, &session_id)
                    .await;
            let (session_ref, prepared) = if let Some(session_ref) = existing_session_ref {
                (session_ref, None)
            } else {
                match profile_handle
                    .session_materializer
                    .prepare_load_session_scoped(req, Some(&profile_handle.registry), scope)
                    .await?
                {
                    PreparedSessionResult::Prepared(prepared) => {
                        let session_ref =
                            crate::agent::session_registry::register_prepared_session(
                                &profile_handle.registry,
                                &prepared,
                            )
                            .await;
                        profile_handle
                            .session_materializer
                            .finalize_session(&prepared)
                            .await?;
                        (session_ref, Some(prepared))
                    }
                    PreparedSessionResult::AlreadyRegistered(session_ref) => (session_ref, None),
                }
            };
            let current_mode = session_ref.get_mode().await.map_err(Error::from)?;
            let reasoning_effort = profile_handle
                .session_reasoning_effort(&session_ref, &session_id)
                .await;
            let profile_list = profiles.list_profiles().await.map_err(|err| {
                Error::internal_error().data(serde_json::json!({
                    "message": format_prefixed_error_chain("Failed to list profiles", &err),
                }))
            })?;
            let mut config_options = crate::agent::session_registry::config_options_with_profiles(
                current_mode,
                reasoning_effort,
                Some(binding.profile_id.as_str()),
                &profile_list,
            );
            let state = session_ref
                .get_session_control()
                .await
                .map_err(Error::from)?;
            let model = state.effective_model;
            config_options.push(crate::agent::session_registry::model_config_option(
                &model.provider,
                &model.model,
                model.provider_node_id.as_deref(),
                crate::extension::reported_model_id(
                    self.config.turn_ports.load().model_selection(),
                    &model,
                ),
            ));
            let mut response = LoadSessionResponse::new()
                .modes(crate::agent::session_registry::mode_state(current_mode))
                .config_options(config_options);
            let mut meta = profile_handle
                .session_load_snapshot_meta(&session_id, load_window)
                .await?;
            if let Some(prepared) = prepared {
                meta = with_skipped_mcp_servers(meta, &prepared.runtime.mcp_tool_state);
            }
            if let Some(meta) = meta {
                response = response.meta(meta);
            }
            return Ok(response);
        }

        // Single-flight check: Check if session is already materialized
        // Clone the session_ref out of the registry to avoid holding the lock
        // during the async get_mode() call.
        let existing_session_ref =
            crate::agent::session_registry::live_session(&self.registry, &session_id).await;

        if let Some(session_ref) = existing_session_ref {
            // Registry lock is now dropped, safe to make async actor calls.
            let current_mode = session_ref.get_mode().await.map_err(Error::from)?;
            let reasoning_effort = self
                .session_reasoning_effort(&session_ref, &session_id)
                .await;
            let config_options = self
                .session_config_options(Some(&session_id), current_mode, reasoning_effort)
                .await?;
            let mut response = LoadSessionResponse::new()
                .modes(crate::agent::session_registry::mode_state(current_mode))
                .config_options(config_options);
            if let Some(meta) = self
                .session_load_snapshot_meta(&session_id, load_window)
                .await?
            {
                response = response.meta(meta);
            }
            return Ok(response);
        }

        // Phase 1: Prepare session (heavy work, NO registry lock held)
        // The session_materializer's internal single-flight lock prevents
        // duplicate materialization of the same session ID.
        // Pass registry so it can re-check after acquiring the lock.
        let (prepared, session_ref) = match self
            .session_materializer
            .prepare_load_session_scoped(req, Some(&self.registry), scope)
            .await?
        {
            PreparedSessionResult::Prepared(prepared) => {
                let session_ref = crate::agent::session_registry::register_prepared_session(
                    &self.registry,
                    &prepared,
                )
                .await;
                (Some(prepared), session_ref)
            }
            PreparedSessionResult::AlreadyRegistered(session_ref) => (None, session_ref),
        };

        // Phase 3: Finalize session (post-registration work, NO registry lock held)
        if let Some(prepared) = prepared.as_ref() {
            self.session_materializer.finalize_session(prepared).await?;
        }

        // Get current per-session settings for the response.
        let current_mode = session_ref.get_mode().await.map_err(Error::from)?;
        let reasoning_effort = self
            .session_reasoning_effort(&session_ref, &session_id)
            .await;

        let config_options = self
            .session_config_options(Some(&session_id), current_mode, reasoning_effort)
            .await?;

        let mut response = LoadSessionResponse::new()
            .modes(crate::agent::session_registry::mode_state(current_mode))
            .config_options(config_options);
        let mut meta = self
            .session_load_snapshot_meta(&session_id, load_window)
            .await?;
        // Only a freshly materialized session connected its MCP servers now.
        if let Some(prepared) = prepared.as_ref() {
            meta = with_skipped_mcp_servers(meta, &prepared.runtime.mcp_tool_state);
        }
        if let Some(meta) = meta {
            response = response.meta(meta);
        }

        Ok(response)
    }

    /// The stored title of a session; `None` when the store does not name sessions.
    pub async fn persisted_session_title(
        &self,
        session_id: &str,
    ) -> Result<Option<querymt_agent_core::session::store::SessionTitle>, Error> {
        let store = self.config.provider.history_store();
        if !store.supports_session_naming() {
            return Ok(None);
        }
        store
            .get_session_title(session_id)
            .await
            .map_err(|err| crate::error::AgentError::from(err).into())
    }

    /// `_meta` for a `session/load` response: title metadata, the history
    /// snapshot and, for managed sessions only, the workspace disclosure.
    async fn session_load_snapshot_meta(
        &self,
        session_id: &str,
        window: Option<crate::session::history_window::LoadWindow>,
    ) -> std::result::Result<Option<serde_json::Map<String, serde_json::Value>>, Error> {
        let mut meta = serde_json::Map::new();
        if let Some(title) = self.persisted_session_title(session_id).await? {
            meta.insert("title".into(), serde_json::json!(title.title));
            meta.insert("updatedAt".into(), serde_json::json!(title.updated_at));
        }
        if let Some(view_store) = self.config.storage.view_store() {
            let probe = crate::agent::load_telemetry::LoadProbe::start();
            let snapshot = crate::session::load_snapshot::load_session_snapshot_windowed(
                self, view_store, session_id, window,
            )
            .await
            .map_err(|error| {
                Error::internal_error().data(serde_json::json!({
                    "message": format!("Failed to build session load snapshot: {error}"),
                    "sessionId": session_id,
                }))
            })?;
            let snapshot = serde_json::to_value(snapshot).map_err(|error| {
                Error::internal_error().data(serde_json::json!({
                    "message": format!("Failed to serialize session load snapshot: {error}"),
                    "sessionId": session_id,
                }))
            })?;
            probe.log_finished("local_load", session_id, &snapshot);
            meta.insert(
                querymt_agent_protocol_types::names::SESSION_LOAD_SNAPSHOT_RESPONSE_KEY.to_string(),
                snapshot,
            );
        }

        // A read-only session has no attachable binding (its workspace is
        // archived or was handed off); `sessionAccess` discloses its state.
        let read_only = self
            .session_materializer
            .read_only_reason(session_id)
            .await?
            .is_some();
        if !read_only
            && let Some(placement) = self.config.placement_provider()
            && let Some(bound) = placement
                .resolve_bound(session_id, None)
                .await
                .map_err(|err| Error::internal_error().data(super::utils::error_message_of(&err)))?
            && let Some(disclosure) = bound.meta
        {
            meta.insert(
                querymt_agent_core::meta::QUERYMT_META_NAMESPACE.to_string(),
                serde_json::Value::Object(disclosure),
            );
        }
        Ok((!meta.is_empty()).then_some(meta))
    }

    /// Gracefully shutdown the agent and all background tasks.
    /// Request agent shutdown without waiting for background work to drain.
    pub async fn shutdown(&self) {
        if self.shutdown_done.swap(true, Ordering::SeqCst) {
            return;
        }
        log::info!("AgentRuntime: Requesting shutdown");

        // Installed extensions stop first, in the reverse of their start order
        // (the scheduler, then delegation and its members, then the mesh).
        self.stop_extensions().await;

        // The delegation extension stopped the service and its members if
        // it was started. A runtime that never started its extensions still
        // has its built members shut down, through the member-runtimes port.
        // Members own no members, so this recursion is one level deep.
        futures_util::future::join_all(
            self.local_members()
                .into_iter()
                .map(|member| async move { Box::pin(member.shutdown()).await }),
        )
        .await;

        self.config.shutdown().await;

        log::info!("AgentRuntime: Shutdown requested");
    }
}

fn requested_profile_id_from_meta(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<&str> {
    let profile_id = meta?.get("querymt")?.get("profile_id")?.as_str()?.trim();
    (!profile_id.is_empty() && profile_id != "default").then_some(profile_id)
}

#[cfg(test)]
mod skipped_mcp_meta_tests {
    use super::*;
    use crate::agent::core::{McpToolState, SkippedMcpServer};

    #[test]
    fn no_skipped_servers_leaves_meta_untouched() {
        let state = McpToolState::empty();
        assert_eq!(with_skipped_mcp_servers(None, &state), None);
    }

    #[test]
    fn skipped_servers_are_disclosed_and_existing_meta_is_kept() {
        let state = McpToolState::empty();
        state.set_skipped_servers(vec![
            SkippedMcpServer::auth_required("linear"),
            SkippedMcpServer::auth_unavailable("corp", "idp unreachable"),
            SkippedMcpServer::connect_failed("broken", "process exited"),
        ]);
        let mut existing = serde_json::Map::new();
        existing.insert("other".into(), serde_json::json!(1));
        let meta = with_skipped_mcp_servers(Some(existing), &state).unwrap();
        assert_eq!(meta["other"], 1);
        let skipped = &meta["querymt"][SKIPPED_MCP_SERVERS_META_KEY];
        assert_eq!(skipped[0]["server_name"], "linear");
        assert_eq!(skipped[0]["provider_id"], "mcp:linear");
        assert!(skipped[0].get("error").is_none());
        assert_eq!(skipped[1]["error"], "idp unreachable");
        assert_eq!(skipped[0]["kind"], "auth_required");
        assert_eq!(skipped[1]["kind"], "auth_unavailable");
        assert_eq!(skipped[2]["kind"], "connect_failed");
        assert_eq!(skipped[2]["error"], "process exited");
    }
}

#[cfg(test)]
mod notify_all_clients_tests {
    use crate::acp::client_bridge::{ClientBridgeMessage, ClientBridgeSender};
    use crate::test_utils::TestAgent;
    use tokio::sync::broadcast::error::TryRecvError;

    const METHOD: &str = "querymt/test/changed";

    #[tokio::test]
    async fn reaches_the_broadcast_and_the_bridge_once_each() {
        let fixture = TestAgent::new().await;
        let mut broadcast = fixture.handle.subscribe_ext_notifications();
        let (tx, mut bridge) = tokio::sync::mpsc::channel(8);
        fixture.handle.set_bridge(ClientBridgeSender::new(tx)).await;

        fixture
            .handle
            .notify_all_clients(METHOD, &serde_json::json!({ "n": 1 }))
            .await;

        let global = broadcast.recv().await.expect("broadcast notification");
        assert_eq!(global.method.as_ref(), METHOD);
        assert_eq!(global.params.get(), r#"{"n":1}"#);
        match bridge.recv().await.expect("bridge notification") {
            ClientBridgeMessage::ExtNotification(notification) => {
                assert_eq!(notification.method.as_ref(), METHOD);
                assert_eq!(notification.params.get(), r#"{"n":1}"#);
            }
            other => panic!("expected an extension notification, got {other:?}"),
        }
        assert!(matches!(broadcast.try_recv(), Err(TryRecvError::Empty)));
        assert!(bridge.try_recv().is_err(), "the bridge got it once");
    }

    #[tokio::test]
    async fn without_a_bridge_it_still_broadcasts() {
        let fixture = TestAgent::new().await;
        let mut broadcast = fixture.handle.subscribe_ext_notifications();

        fixture
            .handle
            .notify_all_clients(METHOD, &serde_json::json!({}))
            .await;

        let global = broadcast.recv().await.expect("broadcast notification");
        assert_eq!(global.method.as_ref(), METHOD);
    }
}

#[cfg(test)]
mod unenforced_step_limit_tests {
    use crate::agent::AgentRuntime;
    use crate::agent::agent_config_builder::AgentConfigBuilder;
    use crate::session::sqlite_storage::SqliteStorage;
    use crate::test_utils::StepLimit;
    use crate::test_utils::helpers::empty_plugin_registry;
    use querymt_agent_services::test_helpers::warn_capture::WarnEvents;
    use std::sync::Arc;

    async fn runtime_with_max_steps(limit: bool) -> usize {
        let (registry, _dir) = empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm = querymt::LLMParams::new().provider("mock").model("mock");
        let mut builder =
            AgentConfigBuilder::new(Arc::new(registry), storage, llm).with_max_steps(4);
        if limit {
            builder = builder.with_middleware(StepLimit::after(4));
        }
        let warnings = WarnEvents::default();
        let _guard = warnings.install();
        let _runtime = AgentRuntime::from_config(Arc::new(builder.build()));
        warnings
            .events()
            .iter()
            .filter(|e| e.values().any(|v| v.contains("max_steps")))
            .count()
    }

    /// A runtime built from a config whose `max_steps` no driver enforces is
    /// not refused here (`build_root` refuses); it logs one warning.
    #[tokio::test]
    async fn from_config_warns_once_when_nothing_enforces_max_steps() {
        assert_eq!(runtime_with_max_steps(false).await, 1);
    }

    #[tokio::test]
    async fn from_config_is_quiet_when_a_driver_enforces_max_steps() {
        assert_eq!(runtime_with_max_steps(true).await, 0);
    }
}
