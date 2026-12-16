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
        .entry(crate::acp::shared::QUERYMT_META_NAMESPACE.to_string())
        .or_insert_with(|| serde_json::json!({}));
    if let (Some(namespace), Ok(value)) = (namespace.as_object_mut(), serde_json::to_value(skipped))
    {
        namespace.insert(SKIPPED_MCP_SERVERS_META_KEY.to_string(), value);
    }
    meta
}

/// Agent-wide notification fan-out: the WebSocket connections through the
/// broadcast, the stdio client through the bridge (see
/// [`LocalAgentHandle::notify_all_clients`]). The two reach different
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

impl LocalAgentHandle {
    /// Construct a `LocalAgentHandle` from a shared `AgentConfig`.
    ///
    /// This is the canonical way to create a `LocalAgentHandle` after building
    /// an `AgentConfig` via `AgentConfigBuilder::build()`.
    pub fn from_config(config: Arc<AgentConfig>) -> Self {
        #[cfg(feature = "remote")]
        let (remote_disconnect_tx, mut remote_disconnect_rx) =
            tokio::sync::mpsc::unbounded_channel();
        #[cfg(feature = "remote")]
        let mut registry_inner = SessionRegistry::new(config.clone());
        #[cfg(not(feature = "remote"))]
        let registry_inner = SessionRegistry::new(config.clone());
        #[cfg(feature = "remote")]
        registry_inner.set_remote_disconnect_tx(remote_disconnect_tx);
        #[cfg(feature = "remote")]
        let session_exports = registry_inner.exports.clone();
        let registry = Arc::new(Mutex::new(registry_inner));
        #[cfg(feature = "remote")]
        {
            let registry = registry.clone();
            tokio::spawn(async move {
                while let Some(disconnect) = remote_disconnect_rx.recv().await {
                    let attachment = {
                        let mut registry = registry.lock().await;
                        registry.invalidate_remote_attachment_if_current(
                            &disconnect.session_id,
                            disconnect.relay_actor_id,
                        )
                    };
                    let matched = attachment.is_some();
                    let remote_actor_id = attachment
                        .as_ref()
                        .map(|value| value.remote_actor_id)
                        .unwrap_or(0);
                    log::info!(
                        "remote disconnect: session_id={} node_id={} attachment_id={} remote_actor_id={} reason={} matched_current={}",
                        disconnect.session_id,
                        disconnect.remote_node_id.as_deref().unwrap_or(""),
                        disconnect.relay_actor_id,
                        remote_actor_id,
                        disconnect.reason,
                        matched,
                    );
                    if let Some(attachment) = attachment {
                        crate::agent::session_registry::cleanup_installed_remote_attachment(
                            attachment, false,
                        )
                        .await;
                    }
                }
            });
        }
        let session_materializer = Arc::new(SessionMaterializer::new(config.clone()));
        let model_inventory = crate::model_inventory::ModelInventory::new(config.clone());
        let (ext_notifications, _) = broadcast::channel(64);
        let bridge = Arc::new(StdMutex::new(None));
        // Every client hears when the model catalog was rebuilt (credential
        // change, plugin update, mesh change), whatever its transport.
        // Handles built outside a runtime (some tests) have no announcer.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(
                crate::control::notifications::announce_model_catalog_updates(
                    model_inventory.subscribe_updates(),
                    ClientNotifier {
                        ext_notifications: ext_notifications.clone(),
                        bridge: Arc::clone(&bridge),
                    },
                ),
            );
        }
        let profiles: ProfileRuntimeSlot = Arc::new(ArcSwap::from_pointee(None));
        let oauth_service = crate::auth::service::OAuthService::new(
            config.clone(),
            model_inventory.clone(),
            std::sync::Arc::new(Mutex::new(std::collections::HashMap::new())),
            std::sync::Arc::new(Mutex::new(None)),
        );
        // MCP logins also cover the servers of profiles installed later.
        #[cfg(feature = "oauth")]
        let oauth_service = oauth_service.with_profile_slot(profiles.clone());
        let default_mode = *config
            .default_mode
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        Self {
            config,
            registry,
            session_materializer,
            client_state: Arc::new(StdMutex::new(None)),
            bridge,
            ext_notifications,
            default_mode: StdMutex::new(default_mode),
            default_reasoning_effort: ArcSwap::from_pointee(None),
            #[cfg(feature = "remote")]
            mesh: StdMutex::new(None),
            #[cfg(feature = "remote")]
            session_exports,
            #[cfg(feature = "remote")]
            local_mesh_actor_refs: OnceCell::new(),
            #[cfg(feature = "remote")]
            local_mesh_node_name: StdMutex::new(None),
            #[cfg(feature = "remote")]
            mesh_identity_file: StdMutex::new(None),
            #[cfg(feature = "remote")]
            remote_node_cache: Arc::new(RemoteNodeMetadataCache::new()),
            #[cfg(feature = "remote")]
            listed_session_owners: moka::sync::Cache::builder()
                .max_capacity(8_192)
                .time_to_live(std::time::Duration::from_secs(30 * 60))
                .build(),
            #[cfg(feature = "remote")]
            remote_connect_gates: Default::default(),
            #[cfg(feature = "remote")]
            remote_connect_cooldowns: Default::default(),
            #[cfg(feature = "remote")]
            mesh_join_gates: Default::default(),
            #[cfg(feature = "remote")]
            attachment_watch_started: Default::default(),
            model_inventory,
            recipe_downloads: Arc::default(),
            oauth_service,
            profiles,
            scheduler_handle: Arc::new(parking_lot::Mutex::new(None)),
            delegation_service: parking_lot::Mutex::new(None),
            admin_cancels: Default::default(),
            delegation_holds: Default::default(),
            shutdown_done: AtomicBool::new(false),
            slash_global_watch: ParkingMutex::new(None),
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
    /// - Built-ins come from [`Builtin`](crate::slash_commands::builtin::Builtin)
    ///   filtered by what the host can run. `/compact` is always present.
    #[doc(hidden)]
    pub async fn slash_command_catalog(
        &self,
        session_id: &str,
    ) -> crate::acp::protocol::SessionNotification {
        use crate::slash_commands::builtin::{Builtin, BuiltinHost};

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
            workspace_service = host.config.workspace_service().is_some();
            let registry = host.session_user_registry(session_id).await;
            crate::slash_commands::acp::registry_to_acp_update(&registry)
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
        host: crate::slash_commands::builtin::BuiltinHost,
    ) -> crate::acp::protocol::SessionNotification {
        crate::slash_commands::acp::append_builtins(&mut update, host);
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
                .filter_map(|id| registry.local_actor_ref(id).cloned())
                .collect()
        };
        for actor in actors {
            let _ = actor
                .ask(crate::agent::messages::ReloadSlashCommands)
                .mailbox_timeout(std::time::Duration::from_secs(5))
                .reply_timeout(std::time::Duration::from_secs(5))
                .send()
                .await;
        }
    }

    /// The user commands a locally hosted session on this handle runs.
    ///
    /// A live session reports exactly the registry it expands prompts with
    /// ([`SessionRuntime::effective_slash_registry`]), so catalog and
    /// invocation cannot diverge. A session without a live actor re-resolves
    /// from its project root, falling back to this handle's registry.
    async fn session_user_registry(
        &self,
        session_id: &str,
    ) -> crate::slash_commands::SlashCommandRegistry {
        if let Some(live) = self.live_session_slash_registry(session_id).await {
            return (*live).clone();
        }
        match self.session_catalog_registry(session_id).await {
            Some(registry) => registry,
            None => (*self.config.slash_command_registry.load_full()).clone(),
        }
    }

    /// The registry the live local session actor expands prompts with, or
    /// `None` when `session_id` has no live local actor.
    async fn live_session_slash_registry(
        &self,
        session_id: &str,
    ) -> Option<Arc<crate::slash_commands::SlashCommandRegistry>> {
        let actor = {
            let registry = self.registry_lock().await;
            registry.local_actor_ref(session_id).cloned()
        }?;
        actor
            .ask(crate::agent::messages::GetSessionSlashRegistry)
            .mailbox_timeout(std::time::Duration::from_secs(5))
            .reply_timeout(std::time::Duration::from_secs(5))
            .send()
            .await
            .ok()
    }

    /// Prompt catalog re-resolved for a session without a live actor.
    ///
    /// Uses the same rule the materializer applies: the managed binding's
    /// effective cwd when the session is bound to a managed checkout (the
    /// owner, or a shared child such as a non-isolated delegate), otherwise
    /// the session's stored cwd; both go through
    /// [`SlashCommandRegistry::registry_for_session_cwd`], so catalog and
    /// execution agree. No workspace service is required.
    ///
    /// Returns `None` — keeping the agent-level registry — for disabled or
    /// absent discovery config, or a session without a cwd.
    ///
    /// [`SlashCommandRegistry::registry_for_session_cwd`]: crate::slash_commands::SlashCommandRegistry::registry_for_session_cwd
    async fn session_catalog_registry(
        &self,
        session_id: &str,
    ) -> Option<crate::slash_commands::SlashCommandRegistry> {
        let slash_config = self.config.slash_commands_config.as_ref()?;
        if !slash_config.enabled {
            return None;
        }
        let bound_cwd = match self.config.workspace_service() {
            Some(service) => service
                .resolve_existing_session(session_id, None)
                .await
                .ok()?
                .map(|binding| binding.effective_cwd),
            None => None,
        };
        let cwd = match bound_cwd {
            Some(cwd) => cwd,
            None => {
                self.config
                    .provider
                    .history_store()
                    .get_session(session_id)
                    .await
                    .ok()??
                    .cwd?
            }
        };
        Some(
            crate::slash_commands::SlashCommandRegistry::registry_for_session_cwd(
                slash_config,
                &cwd,
            ),
        )
    }

    pub(crate) async fn session_config_options(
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
            return Ok(Self::remote_config_options(state));
        }
        let mut options = self
            .session_profile_config_options(
                Some(session_id),
                state.active_mode,
                state.reasoning_effort,
            )
            .await?;
        options.push(Self::model_option_of(state));
        Ok(options)
    }

    fn model_option_of(
        state: &crate::agent::session_control::SessionControlState,
    ) -> SessionConfigOption {
        let binding = &state.effective_model;
        crate::agent::session_registry::model_config_option(
            &binding.provider,
            &binding.model,
            binding.provider_node_id.as_deref(),
            crate::session::recipes::reported_model_id(binding),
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

        let Some(profiles) = self.profiles() else {
            return Ok(crate::agent::session_registry::config_options(
                mode,
                reasoning_effort,
            ));
        };

        let Some(binding) = profiles.session_binding(session_id).await else {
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

    /// Configuration is read from the attached owner, never this node's profile.
    ///
    /// A load passes the attachment its snapshot is built through, so both
    /// reads start from the same attachment and a replacement of a stale one is
    /// shared (the connect coordinator reuses a newer generation). `windowed`
    /// is the load's, so a replacement made by this read does not start a
    /// full-history transfer under a windowed load.
    #[cfg(feature = "remote")]
    pub(crate) async fn remote_session_config_options(
        &self,
        session_id: &str,
        connected: Option<super::remote_connect::ConnectedRemoteSession>,
        windowed: bool,
    ) -> Result<Vec<SessionConfigOption>, Error> {
        use super::session_operation::{ReplayRule, SessionOperation, SessionOperationError};
        let (state, _) = self
            .with_remote_attachment(
                session_id,
                SessionOperation::Read,
                ReplayRule::Always,
                windowed,
                connected,
                |resolved| async move { resolved.session_ref.get_session_control().await },
            )
            .await
            .map_err(SessionOperationError::into_acp_error)?;
        Ok(Self::remote_config_options(&state))
    }

    /// Configuration options of an owner's session control state.
    pub(crate) fn remote_config_options(
        state: &crate::agent::session_control::SessionControlState,
    ) -> Vec<SessionConfigOption> {
        let mut options = crate::agent::session_registry::config_options(
            state.active_mode,
            state.reasoning_effort,
        );
        options.push(Self::model_option_of(state));
        options
    }

    /// The bookmark of a session another node owns, or `None` for a local or
    /// unknown session. A session that is both local and bookmarked is
    /// rejected: load, resume and fork must not pick one of the two.
    #[cfg(feature = "remote")]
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

    /// `session/load` of a session another node owns.
    #[cfg(feature = "remote")]
    fn load_remote_session<'a>(
        &'a self,
        session_id: &'a str,
        owner: super::remote_sessions::RemoteOpenOwner,
        window: Option<crate::session::history_window::LoadWindow>,
    ) -> futures_util::future::BoxFuture<'a, Result<LoadSessionResponse, Error>> {
        use crate::agent::handle::remote_connect::{RemoteConnectOptions, RemoteConnectReason};
        Box::pin(async move {
            let node_id = owner.node_id();
            let opened = self
                .open_remote_session(
                    session_id,
                    node_id,
                    RemoteConnectOptions {
                        node_hint: Some(node_id),
                        peer_label: None,
                        preferred_scope: None,
                        reason: RemoteConnectReason::Open,
                        replace: RemoteConnectReason::Open.default_replace_policy(),
                        handoff: None,
                        windowed: window.is_some(),
                        fork_origin: None,
                    },
                    window,
                    None,
                )
                .await
                .map_err(|error| super::utils::with_error_session_id(error, session_id))?;
            let bookmark = match owner {
                super::remote_sessions::RemoteOpenOwner::Bookmarked(bookmark) => bookmark,
                super::remote_sessions::RemoteOpenOwner::Discovered { .. } => self
                    .remote_owner_bookmark(session_id)
                    .await?
                    .ok_or_else(|| {
                        Error::internal_error().data(serde_json::json!({
                            "message": "Opened remote session has no bookmark",
                            "sessionId": session_id,
                        }))
                    })?,
            };
            let mut meta = serde_json::Map::new();
            meta.insert(
                crate::acp::shared::SESSION_LOAD_SNAPSHOT_RESPONSE_KEY.into(),
                opened.snapshot,
            );
            meta.insert("location".into(), serde_json::json!("remote"));
            meta.insert("nodeId".into(), serde_json::json!(bookmark.node_id));
            meta.insert("nodeLabel".into(), serde_json::json!(bookmark.peer_label));
            meta.insert("cwd".into(), serde_json::json!(bookmark.cwd));
            meta.insert("title".into(), serde_json::json!(bookmark.title));
            // Next to the session access state the app reads under `querymt`.
            let attachment = crate::agent::handle::model_registry::RemoteAttachmentMeta::new(
                opened.attachment,
                bookmark.node_id.clone(),
                (!bookmark.peer_label.is_empty()).then(|| bookmark.peer_label.clone()),
            );
            match serde_json::to_value(attachment) {
                Ok(value) => {
                    meta.entry(crate::acp::shared::QUERYMT_META_NAMESPACE)
                        .or_insert_with(|| serde_json::json!({}))
                        .as_object_mut()
                        .map(|querymt| querymt.insert("remoteAttachment".into(), value));
                }
                Err(error) => {
                    tracing::warn!(session_id, %error, "could not serialize remote attachment state");
                }
            }
            if let Some(profile) = opened.profile {
                meta.insert(
                    "profileId".into(),
                    serde_json::json!(profile.as_ref().map(|value| &value.profile_id)),
                );
                meta.insert(
                    "profileLabel".into(),
                    serde_json::json!(profile.as_ref().map(|value| &value.profile_label)),
                );
            }
            Ok(LoadSessionResponse::new()
                .config_options(opened.config_options)
                .meta(meta))
        })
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
    pub(crate) async fn notify_all_clients(
        &self,
        method: &'static str,
        params: &impl serde::Serialize,
    ) {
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
        if let Some(profiles) = self.profiles() {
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
        handle: &LocalAgentHandle,
        session_id: &str,
        connection_id: &Arc<str>,
    ) -> bool {
        let mut removed = Self::remove_session_bridge(&handle.config, session_id, connection_id);
        if let Some(roster) = handle.config.roster() {
            for local_handle in roster.snapshot().built_local() {
                removed |=
                    Self::remove_session_bridge(&local_handle.config, session_id, connection_id);
            }
        }
        removed
    }

    fn remove_session_bridge(
        config: &AgentConfig,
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

    /// Start the scheduler actor if a schedule repository is configured.
    ///
    /// This should be called after construction, during agent startup.
    /// Returns `true` if the scheduler was started (lease acquired).
    /// Returns `false` if no schedule repository is configured or the lease
    /// was not acquired (another scheduler is active).
    pub async fn start_scheduler(&self) -> bool {
        let schedule_repo = match &self.config.schedule_repository {
            Some(repo) => repo.clone(),
            None => {
                log::debug!(
                    "LocalAgentHandle: no schedule repository configured, skipping scheduler"
                );
                return false;
            }
        };

        let handle = crate::scheduler::SchedulerActor::spawn(
            schedule_repo,
            self.config.provider.history_store(),
            self.registry.clone(),
            self.config.clone(),
            crate::scheduler::SchedulerConfig::default(),
        )
        .await;

        match handle {
            Some(h) => {
                *self.scheduler_handle.lock() = Some(h);
                log::info!("LocalAgentHandle: scheduler started");
                true
            }
            None => {
                log::info!("LocalAgentHandle: scheduler not started (lease not acquired)");
                false
            }
        }
    }

    /// Get a reference to the scheduler handle, if the scheduler is running.
    pub fn scheduler(&self) -> Option<crate::scheduler::SchedulerHandle> {
        self.scheduler_handle.lock().clone()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn is_shutdown(&self) -> bool {
        self.shutdown_done.load(Ordering::SeqCst)
    }

    /// Make this handle the owner of a running delegation service. Replaces
    /// (and aborts) a previously installed listener.
    pub(crate) fn install_delegation_service(
        &self,
        orchestrator: Arc<crate::delegation::DelegationOrchestrator>,
        listener: tokio::task::JoinHandle<()>,
    ) {
        let previous = self
            .delegation_service
            .lock()
            .replace(super::DelegationService {
                orchestrator,
                listener,
            });
        drop(previous);
    }

    /// The local members that have been built, in ID order.
    pub fn local_members(&self) -> Vec<Arc<LocalAgentHandle>> {
        self.config
            .roster()
            .map(|roster| roster.snapshot().built_local().cloned().collect())
            .unwrap_or_default()
    }

    /// The delegation service owned by this handle, if it is a root.
    pub fn delegation_orchestrator(
        &self,
    ) -> Option<Arc<crate::delegation::DelegationOrchestrator>> {
        self.delegation_service
            .lock()
            .as_ref()
            .map(|service| service.orchestrator.clone())
    }

    /// Stops the owned delegation service: no new claims, listener drained
    /// (aborted after one second), active delegations cancelled.
    async fn stop_delegation_service(&self) {
        let Some(mut service) = self.delegation_service.lock().take() else {
            return;
        };
        service.orchestrator.begin_shutdown();
        let listener = &mut service.listener;
        tokio::select! {
            _ = &mut *listener => {}
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {
                listener.abort();
                let _ = (&mut *listener).await;
            }
        }
        service.orchestrator.cancel_active_delegations().await;
    }

    #[doc(hidden)]
    pub fn clear_scheduler_handle(&self) {
        *self.scheduler_handle.lock() = None;
    }

    pub(super) fn scheduler_unavailable_error() -> agent_client_protocol::Error {
        agent_client_protocol::Error::internal_error().data("Scheduler unavailable".to_string())
    }

    pub(super) fn is_actor_not_running_error(error_message: &str) -> bool {
        error_message.contains("actor not running")
    }

    pub(super) async fn get_or_start_scheduler(&self) -> Option<crate::scheduler::SchedulerHandle> {
        if let Some(scheduler) = self.scheduler() {
            return Some(scheduler);
        }

        if self.start_scheduler().await {
            return self.scheduler();
        }

        None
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
        // Auth check stays on LocalAgentHandle (connection-level concern)
        if let Ok(state) = self.client_state.lock()
            && let Some(state) = state.as_ref()
        {
            let auth_required = !self.config.auth_methods.is_empty();

            if auth_required && !state.authenticated {
                return Err(Error::auth_required());
            }
        }

        let Some(profiles) = self.profiles() else {
            return self
                .materialize_new_session(&SessionHost::Connection(self), req)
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
        self.materialize_new_session(&host, req).await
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
    pub(crate) async fn materialize_new_session(
        &self,
        host: &SessionHost<'_>,
        req: NewSessionRequest,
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
            .prepare_new_session(req)
            .await?;
        let session_id = prepared.session_id.clone();
        if let Some(binding) = host.binding()
            && let Some(profiles) = self.profiles()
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
        if let Some(service) = runtime.config.workspace_service()
            && let Some(workspace) = service
                .resolve_existing_session(&session_id, None)
                .await
                .map_err(|err| Error::internal_error().data(err.to_string()))?
        {
            namespace.insert(
                crate::worktree::SESSION_WORKSPACE_META_KEY.to_string(),
                serde_json::json!(workspace.disclosure()),
            );
        }
        let meta = (!namespace.is_empty()).then(|| {
            serde_json::Map::from_iter([(
                crate::acp::shared::QUERYMT_META_NAMESPACE.to_string(),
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
        Box::pin(self.load_session_unboxed(req))
    }

    async fn load_session_unboxed(
        &self,
        req: crate::acp::protocol::LoadSessionRequest,
    ) -> std::result::Result<crate::acp::protocol::LoadSessionResponse, Error> {
        let session_id = req.session_id.to_string();
        let load_window = crate::session::history_window::load_window_from_meta(req.meta.as_ref());

        #[cfg(feature = "remote")]
        if let Some(owner) = self.remote_owner_for_open(&session_id).await? {
            return self
                .load_remote_session(&session_id, owner, load_window)
                .await;
        }
        #[cfg(not(feature = "remote"))]
        self.ensure_local_session_for_open(&session_id).await?;

        // A read-only session (previous owner, archived workspace) replays its
        // history but never materializes: no actor, no lease, no cwd inside a
        // checkout it no longer owns.
        if let Some(reason) = self
            .session_materializer
            .read_only_reason(&session_id)
            .await?
        {
            // Snapshot and workspace disclosure come from the runtime that
            // owns the session, not necessarily this handle.
            let bound = self.bound_session_handle(&session_id).await?;
            let meta_handle = bound
                .as_ref()
                .and_then(|(handle, _)| handle.as_any().downcast_ref::<LocalAgentHandle>())
                .unwrap_or(self);
            let mut meta = meta_handle
                .session_load_snapshot_meta(&session_id, load_window)
                .await?
                .unwrap_or_default();
            let namespace = meta
                .entry(crate::acp::shared::QUERYMT_META_NAMESPACE.to_string())
                .or_insert_with(|| serde_json::json!({}));
            if let Some(namespace) = namespace.as_object_mut() {
                namespace.insert("sessionAccess".to_string(), reason.access_meta());
            }
            return Ok(LoadSessionResponse::new().meta(meta));
        }

        if let Some(profiles) = self.profiles() {
            self.adopt_unbound_session_binding(&session_id).await?;
            let binding = profiles.session_binding(&session_id).await.ok_or_else(|| {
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
            let session_ref = if let Some(session_ref) = existing_session_ref {
                session_ref
            } else {
                match profile_handle
                    .session_materializer
                    .prepare_load_session(req, Some(&profile_handle.registry))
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
                        session_ref
                    }
                    PreparedSessionResult::AlreadyRegistered(session_ref) => session_ref,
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
                crate::session::recipes::reported_model_id(&model),
            ));
            let mut response = LoadSessionResponse::new()
                .modes(crate::agent::session_registry::mode_state(current_mode))
                .config_options(config_options);
            if let Some(meta) = profile_handle
                .session_load_snapshot_meta(&session_id, load_window)
                .await?
            {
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
            .prepare_load_session(req, Some(&self.registry))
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

    pub(crate) async fn persisted_session_title(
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
                crate::acp::shared::SESSION_LOAD_SNAPSHOT_RESPONSE_KEY.to_string(),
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
            && let Some(service) = self.config.workspace_service()
            && let Some(binding) = service
                .resolve_existing_session(session_id, None)
                .await
                .map_err(|err| Error::internal_error().data(err.to_string()))?
        {
            meta.insert(
                crate::acp::shared::QUERYMT_META_NAMESPACE.to_string(),
                serde_json::json!({
                    crate::worktree::SESSION_WORKSPACE_META_KEY: binding.disclosure(),
                }),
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
        log::info!("LocalAgentHandle: Requesting shutdown");

        self.stop_delegation_service().await;
        // Members own no members, so this recursion is one level deep.
        futures_util::future::join_all(
            self.local_members()
                .into_iter()
                .map(|member| async move { Box::pin(member.shutdown()).await }),
        )
        .await;

        if let Some(scheduler) = self.scheduler() {
            scheduler.request_shutdown();
        }
        self.clear_scheduler_handle();

        #[cfg(feature = "remote")]
        self.clear_mesh();

        self.config.shutdown().await;

        log::info!("LocalAgentHandle: Shutdown requested");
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

    /// A completed model catalog refresh reaches the stdio client (bridge)
    /// and the WebSocket connections (broadcast) once each.
    #[tokio::test]
    async fn model_catalog_refresh_is_announced_to_every_transport_once() {
        let fixture = TestAgent::new().await;
        let mut broadcast = fixture.handle.subscribe_ext_notifications();
        let (tx, mut bridge) = tokio::sync::mpsc::channel(8);
        fixture.handle.set_bridge(ClientBridgeSender::new(tx)).await;

        fixture.handle.model_inventory.refresh_snapshot(true).await;

        let timeout = std::time::Duration::from_secs(5);
        let global = tokio::time::timeout(timeout, broadcast.recv())
            .await
            .expect("broadcast announcement")
            .expect("broadcast open");
        assert_eq!(
            global.method.as_ref(),
            crate::acp::shared::QMT_NOTIFICATION_MODELS_CHANGED
        );
        assert_eq!(global.params.get(), r#"{"reason":"refresh_completed"}"#);
        match tokio::time::timeout(timeout, bridge.recv())
            .await
            .expect("bridge announcement")
            .expect("bridge open")
        {
            ClientBridgeMessage::ExtNotification(notification) => assert_eq!(
                notification.method.as_ref(),
                crate::acp::shared::QMT_NOTIFICATION_MODELS_CHANGED
            ),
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
