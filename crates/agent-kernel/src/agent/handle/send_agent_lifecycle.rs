use super::*;
use crate::acp::protocol::McpServer;
use crate::agent::mcp::get_mcp_server_name;
use crate::agent::mcp_server_change::{announce_servers_changed, idle_only_error};
use crate::agent::native_mcp::NativeMcpScope;

fn unavailable_provider() -> Error {
    Error::new(-32002, "Native MCP offering is unavailable")
}

impl AgentRuntime {
    /// A transport-owned native provider reference, not a session attachment.
    #[doc(hidden)]
    pub async fn attach_native_mcp_provider(
        &self,
        session_id: &str,
        scope: &NativeMcpScope,
        server: McpServer,
    ) -> Result<String, Error> {
        let McpServer::Acp(native) = &server else {
            return Err(Error::invalid_params().data("Expected a native MCP server"));
        };
        let declaration = std::slice::from_ref(&server);
        crate::agent::native_mcp::check_setup_route(declaration, Some(scope))?;
        let hosted = self.native_provider_host(session_id).await;
        let host = hosted.as_deref().unwrap_or(self);
        let (actor, _guard) = host.lock_provider_target(session_id).await?;
        let local = actor.local().ok_or_else(unavailable_provider)?;
        let runtime = local.runtime().await.map_err(|_| unavailable_provider())?;
        let _idle = runtime
            .execution_permit
            .try_acquire()
            .map_err(|_| idle_only_error(session_id))?;
        let name = &native.name;
        if runtime
            .mcp_servers
            .effective()
            .iter()
            .any(|server| get_mcp_server_name(server) == name)
            || runtime.mcp_tool_state.load().server_tools(name).is_some()
            || runtime.mcp_tool_state.independent_name_conflict(name)
        {
            return Err(Error::invalid_params().data("Conflicting MCP server name"));
        }
        if !host.admits_independent_mcp(name) {
            return Err(unavailable_provider());
        }
        if runtime.managed_checkout.get() == Some(&true) {
            host.config
                .session_mcp_attachment_source
                .validate_workspace_roots(
                    &crate::agent::session_mcp::SessionMcpAttachmentContext {
                        session_id: session_id.to_string(),
                        cwd: runtime.cwd.clone(),
                        kind: crate::agent::session_mcp::SessionMaterializationKind::Resume,
                    },
                    declaration,
                    &[],
                )
                .await
                .map_err(|_| unavailable_provider())?;
        }
        crate::agent::native_mcp::check_setup_registrations(declaration, Some(scope), true)?;
        let id = uuid::Uuid::new_v4();
        let catalog = crate::agent::native_mcp::discover_catalog_for(scope, native, Some(id))
            .await
            .map_err(|_| unavailable_provider())?;
        let lifetime = catalog.route.lifetime.clone();
        {
            let registry = host.registry.lock().await;
            if !registry
                .get(session_id)
                .is_some_and(|current| Arc::ptr_eq(current, &actor))
                || !local.is_alive()
                || !host.admits_independent_mcp(name)
                || !runtime.mcp_tool_state.publish_independent_catalog(catalog)
            {
                return Err(unavailable_provider());
            }
        }
        announce_servers_changed(&host.config, session_id);
        let tools = Arc::downgrade(&runtime.mcp_tool_state);
        let config = Arc::downgrade(&host.config);
        let session_id = session_id.to_owned();
        tokio::spawn(async move {
            lifetime.cancelled().await;
            if tools
                .upgrade()
                .is_some_and(|tools| tools.remove_independent_catalog(id, None))
                && let Some(config) = config.upgrade()
            {
                announce_servers_changed(&config, &session_id);
            }
        });
        Ok(id.to_string())
    }

    #[doc(hidden)]
    pub async fn detach_native_mcp_provider(
        &self,
        session_id: &str,
        scope: &NativeMcpScope,
        id: &str,
    ) -> Result<(), Error> {
        let id = uuid::Uuid::parse_str(id)
            .map_err(|_| Error::invalid_params().data("Invalid MCP provider attachment"))?;
        let hosted = self.native_provider_host(session_id).await;
        let host = hosted.as_deref().unwrap_or(self);
        let (actor, _guard) = host.lock_provider_target(session_id).await?;
        let local = actor.local().ok_or_else(unavailable_provider)?;
        let runtime = local.runtime().await.map_err(|_| unavailable_provider())?;
        let _idle = runtime
            .execution_permit
            .try_acquire()
            .map_err(|_| idle_only_error(session_id))?;
        if !scope.is_live() || !local.is_alive() {
            return Err(unavailable_provider());
        }
        if !runtime
            .mcp_tool_state
            .remove_independent_catalog(id, Some(scope))
        {
            return Err(Error::invalid_params().data("Invalid MCP provider attachment"));
        }
        announce_servers_changed(&host.config, session_id);
        Ok(())
    }

    async fn native_provider_host(&self, session_id: &str) -> Option<Arc<AgentRuntime>> {
        if self.registry.lock().await.get(session_id).is_none() {
            for profile in [true, false] {
                if let Some(host) = self.loaded_host(session_id, profile).await {
                    return Some(host.runtime);
                }
            }
        }
        None
    }

    async fn lock_provider_target(
        &self,
        session_id: &str,
    ) -> Result<
        (
            Arc<dyn SessionEndpoint>,
            crate::agent::session_materializer::SessionSingleFlightGuard,
        ),
        Error,
    > {
        let target = self
            .registry
            .lock()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(unavailable_provider)?;
        let guard = self.session_materializer.lock_session(session_id).await;
        let registry = self.registry.lock().await;
        if !registry
            .get(session_id)
            .is_some_and(|current| Arc::ptr_eq(current, &target))
            || !target.local().is_some_and(|actor| actor.is_alive())
        {
            return Err(unavailable_provider());
        }
        Ok((target, guard))
    }

    fn admits_independent_mcp(&self, name: &str) -> bool {
        let config = self.config.tool_config_snapshot();
        config.includes_provider()
            && config
                .allow
                .as_ref()
                .is_none_or(|allow| allow.servers().any(|server| server == name))
            && !config
                .deny
                .covers(&crate::config::ToolSpec::McpAll(name.to_owned()))
    }

    pub(super) async fn handle_initialize(
        &self,
        req: InitializeRequest,
    ) -> Result<InitializeResponse, Error> {
        use crate::acp::protocol::{
            AgentCapabilities, Implementation, McpCapabilities, PromptCapabilities,
            ProtocolVersion, SessionCapabilities, SessionCloseCapabilities,
            SessionDeleteCapabilities, SessionForkCapabilities, SessionListCapabilities,
            SessionResumeCapabilities,
        };

        let protocol_version = if req.protocol_version <= ProtocolVersion::LATEST {
            req.protocol_version
        } else {
            ProtocolVersion::LATEST
        };

        if let Ok(mut state) = self.client_state.lock() {
            *state = Some(ClientState {
                protocol_version,
                client_capabilities: req.client_capabilities.clone(),
                client_info: req.client_info.clone(),
                authenticated: false,
            });
        }

        let auth_methods = self.config.auth_methods.clone();

        let mut capabilities = AgentCapabilities::new()
            .load_session(true)
            .prompt_capabilities(PromptCapabilities::new().image(true).embedded_context(true))
            .mcp_capabilities(McpCapabilities::new().http(true).sse(true))
            .session_capabilities(
                SessionCapabilities::new()
                    .list(SessionListCapabilities::new())
                    .fork(SessionForkCapabilities::new())
                    .resume(SessionResumeCapabilities::new())
                    .close(SessionCloseCapabilities::new())
                    .delete(SessionDeleteCapabilities::new()),
            );

        // Additive `_meta`: delegation targets, and workspace support when (and
        // only when) this runtime or a profile enables managed worktrees. The
        // worktree extension contributes the runtime's own `querymt.workspace`
        // entry; `querymt` is the last key, after the extensions' entries.
        let mut meta = self.extension_report().initialize_meta;
        let mut namespace =
            match meta.shift_remove(querymt_agent_core::meta::QUERYMT_META_NAMESPACE) {
                Some(serde_json::Value::Object(namespace)) => namespace,
                _ => serde_json::Map::new(),
            };
        let contributed = namespace.shift_remove("workspace");
        if let Some(workspace) = self.workspace_capability(contributed).await {
            namespace.insert("workspace".to_string(), workspace);
        }
        if !namespace.is_empty() {
            meta.insert(
                querymt_agent_core::meta::QUERYMT_META_NAMESPACE.to_string(),
                serde_json::Value::Object(namespace),
            );
        }
        if !meta.is_empty() {
            capabilities = capabilities.meta(meta);
        }

        Ok(InitializeResponse::new(protocol_version)
            .agent_capabilities(capabilities)
            .auth_methods(auth_methods)
            .agent_info(
                Implementation::new("querymt-agent", querymt_utils::BUILD_VERSION)
                    .title("QueryMT Agent"),
            ))
    }

    /// `_meta.querymt.workspace` for `initialize`: present when this runtime
    /// or any profile enables managed worktrees. With profiles, `profiles`
    /// lists the ones that do, so a client can offer worktrees per profile;
    /// the default baseline is the contributed entry's (this runtime's, from
    /// the worktree extension), else the active profile's, else the first
    /// enabling profile's. The contributed entry is used as it is.
    async fn workspace_capability(
        &self,
        contributed: Option<serde_json::Value>,
    ) -> Option<serde_json::Value> {
        let Some(profiles) = self.profile_host() else {
            return contributed;
        };
        let enabled = profiles.workspace_profiles().await;
        let mut meta = match contributed {
            Some(meta) => meta,
            None => {
                let active = profiles.active_profile_id().await;
                let default_baseline = enabled
                    .iter()
                    .find(|(id, _)| *id == active)
                    .or(enabled.first())?
                    .1
                    .baseline;
                crate::worktree::WorkspaceService::capability_meta_for(default_baseline)
            }
        };
        meta["profiles"] = enabled.into_iter().map(|(id, _)| id).collect();
        Some(meta)
    }

    pub(super) async fn handle_authenticate(
        &self,
        req: AuthenticateRequest,
    ) -> Result<AuthenticateResponse, Error> {
        let auth_methods = &self.config.auth_methods;

        if !auth_methods.is_empty() && !auth_methods.iter().any(|m| *m.id() == req.method_id) {
            return Err(Error::invalid_params().data(serde_json::json!({
                "message": "unknown auth method",
                "methodId": req.method_id.to_string(),
            })));
        }

        if let Ok(mut state) = self.client_state.lock()
            && let Some(state) = state.as_mut()
        {
            state.authenticated = true;
        }
        Ok(AuthenticateResponse::new())
    }

    pub(super) async fn handle_list_sessions(
        &self,
        req: ListSessionsRequest,
    ) -> Result<ListSessionsResponse, Error> {
        let view_store = self
            .config
            .storage
            .view_store()
            .ok_or_else(|| Error::internal_error().data("view store unavailable"))?;
        let page = crate::session::acp_listing::list_for_acp_with_runtime(self, view_store, req)
            .await
            .map_err(|error| match error {
                crate::session::acp_listing::AcpSessionListError::InvalidCursor => {
                    Error::invalid_params().data("invalid session list cursor")
                }
                crate::session::acp_listing::AcpSessionListError::MeshAccessDenied => {
                    crate::error::AgentError::MeshAccessDenied.into()
                }
                crate::session::acp_listing::AcpSessionListError::Backend(error) => {
                    Error::internal_error().data(error.to_string())
                }
            })?;
        Ok(ListSessionsResponse::new(page.sessions).next_cursor(page.next_cursor))
    }

    pub(super) async fn handle_fork_session(
        &self,
        req: ForkSessionRequest,
    ) -> Result<ForkSessionResponse, Error> {
        crate::agent::native_mcp::check_setup_route(&req.mcp_servers, None)?;
        // A session another node owns is forked by its owner, so the fork is
        // remote too; a durable local/remote conflict is rejected.
        if let Some(endpoints) = self.ports().endpoint_resolver()
            && let Some(bookmark) = self
                .remote_owner_bookmark(req.session_id.0.as_ref())
                .await?
        {
            return endpoints
                .fork_remote_session(self, &bookmark.node_id, req)
                .await;
        }
        self.session_materializer
            .ensure_writable(req.session_id.0.as_ref())
            .await?;
        // Phase 1: Prepare fork (heavy DB work, NO registry lock held)
        let response = self.session_materializer.prepare_fork_session(req).await?;

        // The forked session is created in DB but not materialized yet.
        // The client will need to load it separately (which will use the 3-phase pattern).
        Ok(response)
    }

    pub(super) async fn handle_resume_session(
        &self,
        req: ResumeSessionRequest,
    ) -> Result<ResumeSessionResponse, Error> {
        self.resume_session_scoped(req, None).await
    }

    pub async fn resume_session_scoped(
        &self,
        req: ResumeSessionRequest,
        scope: Option<&crate::agent::native_mcp::NativeMcpScope>,
    ) -> Result<ResumeSessionResponse, Error> {
        crate::agent::native_mcp::check_setup_route(&req.mcp_servers, scope)?;
        let session_id = req.session_id.to_string();

        // Resolve ownership before touching a local actor registry, just as
        // load does. A second runtime would own a competing event counter.
        if let Some(owner) = self.remote_owner_for_open(&session_id).await?
            && let Some(endpoints) = self.ports().endpoint_resolver()
        {
            // Client servers are not applied to a session another node owns:
            // the resume goes on as without them and each requested server is
            // reported as unsupported (design D4).
            let skipped: Vec<_> = req
                .mcp_servers
                .iter()
                .map(|server| {
                    crate::control::notifications::SkippedMcpServer::unsupported_remote(
                        crate::agent::mcp::get_mcp_server_name(server),
                        "MCP servers cannot be attached to sessions hosted on another node",
                    )
                })
                .collect();
            let mut response = endpoints
                .resume_remote_session(self, &session_id, owner)
                .await?;
            if let Some(meta) = super::core::with_skipped_list(response.meta.take(), &skipped) {
                response = response.meta(meta);
            }
            return Ok(response);
        }

        self.adopt_unbound_session_binding(&session_id).await?;
        let (session_ref, skipped) =
            if let Some((owner, binding)) = self.bound_session_handle(&session_id).await? {
                let owner = owner.local().ok_or_else(|| {
                    Error::internal_error().data(serde_json::json!({
                        "message": "bound session runtime is not local",
                        "sessionId": session_id,
                        "profileId": binding.profile_id,
                        "agentId": binding.agent_id,
                    }))
                })?;
                let bridge = self.bridge.lock().ok().and_then(|guard| guard.clone());
                if let Some(bridge) = bridge {
                    owner.set_bridge(bridge).await;
                }
                owner.resume_session_in_runtime(req, scope).await?
            } else {
                if self.profile_host().is_some() {
                    return Err(Error::invalid_params().data(serde_json::json!({
                        "message": "Session has no profile binding",
                        "sessionId": session_id,
                    })));
                }
                self.resume_session_in_runtime(req, scope).await?
            };
        let current_mode = session_ref.get_mode().await.map_err(Error::from)?;
        let reasoning_effort = self
            .session_reasoning_effort(&session_ref, &session_id)
            .await;
        let config_options = self
            .session_config_options(Some(&session_id), current_mode, reasoning_effort)
            .await?;
        let mut response = ResumeSessionResponse::new()
            .modes(crate::agent::session_registry::mode_state(current_mode))
            .config_options(config_options);
        // Every resume of a local session reports what it skips (cold start,
        // change and shortcut alike): a client replaces its list from the
        // response, so a missing entry would clear a server that is still
        // skipped.
        if let Some(meta) = super::core::with_skipped_list(response.meta.take(), &skipped) {
            response = response.meta(meta);
        }
        Ok(response)
    }

    /// Resume `req`'s session in this runtime. Also returns the servers the
    /// session skips, read while the session's guard is still held, so a
    /// concurrent resume cannot change what this answer reports.
    async fn resume_session_in_runtime(
        &self,
        req: ResumeSessionRequest,
        scope: Option<&crate::agent::native_mcp::NativeMcpScope>,
    ) -> Result<
        (
            Arc<dyn SessionEndpoint>,
            Vec<crate::agent::core::SkippedMcpServer>,
        ),
        Error,
    > {
        let session_id = req.session_id.to_string();
        // The per-session guard is held from before the live-session check to
        // the answer: a concurrent load, resume or delete of this session
        // waits, whether the session is started or its servers are changed.
        let guard = self.session_materializer.lock_session(&session_id).await;
        self.session_materializer
            .validate_request_mcp_servers(&req.mcp_servers, scope)?;
        if let Some(session_ref) =
            crate::agent::session_registry::live_session(&self.registry, &session_id).await
        {
            self.replace_client_mcp_servers(&session_id, &session_ref, req.mcp_servers, scope)
                .await?;
            let skipped = skipped_servers_of(&session_ref).await;
            return Ok((session_ref, skipped));
        }
        // Keep the owning materializer's single-flight guard through registration
        // and finalization, including concurrent load/resume requests.
        match self
            .session_materializer
            .prepare_resume_session_locked(req, Some(&self.registry), guard, scope)
            .await?
        {
            PreparedSessionResult::Prepared(prepared) => {
                let session_ref = crate::agent::session_registry::register_prepared_session(
                    &self.registry,
                    &prepared,
                )
                .await;
                self.session_materializer
                    .finalize_session(&prepared)
                    .await?;
                let skipped = skipped_servers_of(&session_ref).await;
                Ok((session_ref, skipped))
            }
            PreparedSessionResult::AlreadyRegistered(session_ref) => {
                let skipped = skipped_servers_of(&session_ref).await;
                Ok((session_ref, skipped))
            }
        }
    }

    /// Replace the client-supplied MCP servers of a running session with
    /// `requested` (design D1). The caller holds the session's single-flight
    /// guard and validated `requested`.
    ///
    /// An empty plan is the shortcut: nothing is connected or disconnected.
    /// Otherwise the session must be idle: the execution permit is taken
    /// without waiting (a run holds it) and kept until the change is done, so
    /// a prompt that arrives meanwhile starts afterwards with the new tools.
    async fn replace_client_mcp_servers(
        &self,
        session_id: &str,
        session_ref: &Arc<dyn SessionEndpoint>,
        requested: Vec<crate::acp::protocol::McpServer>,
        scope: Option<&crate::agent::native_mcp::NativeMcpScope>,
    ) -> Result<(), Error> {
        use crate::agent::mcp_server_change::{
            apply_server_change, idle_only_error, plan_for_runtime,
        };
        // A session hosted on another node is not changed from here.
        let Some(local) = session_ref.local() else {
            return Ok(());
        };
        let runtime = local.runtime().await.map_err(Error::from)?;
        let plan = plan_for_runtime(&runtime, &requested, scope);
        if plan.is_empty() {
            return Ok(());
        }
        if requested.iter().any(|server| {
            runtime
                .mcp_tool_state
                .independent_name_conflict(get_mcp_server_name(server))
        }) {
            return Err(Error::invalid_params().data("Conflicting MCP server name"));
        }
        if runtime.managed_checkout.get() == Some(&true) {
            let effective = crate::agent::mcp_server_set::effective_servers(
                &runtime.mcp_servers.base(),
                &requested,
            );
            // Peers were validated when the session started; they are not
            // kept, and the default source fails closed on any peer.
            self.config
                .session_mcp_attachment_source
                .validate_workspace_roots(
                    &crate::agent::session_mcp::SessionMcpAttachmentContext {
                        session_id: session_id.to_string(),
                        cwd: runtime.cwd.clone(),
                        kind: crate::agent::session_mcp::SessionMaterializationKind::Resume,
                    },
                    &effective,
                    &[],
                )
                .await?;
        }
        let _permit = runtime
            .execution_permit
            .clone()
            .try_acquire_owned()
            .map_err(|_| idle_only_error(session_id))?;
        let base = runtime.mcp_servers.base();
        self.session_materializer.validate_native_policy(
            &requested,
            &base.iter().map(crate::agent::mcp::get_mcp_server_name),
        )?;
        crate::agent::native_mcp::check_setup_registrations(&requested, scope, true)?;
        Box::pin(apply_server_change(
            &self.config,
            session_id,
            &runtime,
            requested,
            plan,
            scope,
        ))
        .await
    }

    async fn run_session_end_hook(&self, session_id: &str, reason: &str) -> Result<(), Error> {
        let permission_mode = {
            let mode = *self
                .default_mode
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            crate::extension::hook_stages::permission_mode_label(mode).to_string()
        };
        let result = self
            .config
            .raise(crate::extension::hook_stages::SessionEndRequest {
                session_id: session_id.to_string(),
                cwd: None,
                model: String::new(),
                permission_mode,
                reason: reason.to_string(),
            })
            .await
            .map_err(|error| {
                Error::internal_error().data(crate::extension::handler_cause(error).to_string())
            })?;
        for notice in result.notices {
            self.config.emit_event(
                session_id,
                querymt_agent_core::events::AgentEventKind::HookNotice {
                    event_name: notice.event_name,
                    message: notice.message,
                    is_error: notice.is_error,
                },
            );
        }
        Ok(())
    }

    pub(super) async fn handle_close_session(
        &self,
        req: CloseSessionRequest,
    ) -> Result<CloseSessionResponse, Error> {
        let session_id = req.session_id.to_string();
        let result = self.stop_session(&session_id).await;
        if let Err(error) = self.run_session_end_hook(&session_id, "close").await {
            tracing::warn!(session_id, %error, "session_end hook failed during close");
        }
        self.clear_delegate_model_overrides(&session_id).await;
        result?;
        Ok(CloseSessionResponse::new())
    }

    pub(super) async fn handle_delete_session(
        &self,
        req: DeleteSessionRequest,
    ) -> Result<DeleteSessionResponse, Error> {
        let session_id = req.session_id.to_string();

        // The hook runs before the per-session guard is taken so a slow hook
        // cannot hold up loads of this session.
        if let Err(error) = self.run_session_end_hook(&session_id, "delete").await {
            tracing::warn!(session_id, %error, "session_end hook failed during delete");
        }
        match self
            .delete_session_owned(self.config.provider.history_store(), &session_id)
            .await
        {
            // Nothing stored: the in-memory state is cleared all the same.
            Ok(()) | Err(crate::session::error::SessionError::SessionNotFound(_)) => {
                Ok(DeleteSessionResponse::new())
            }
            Err(e) => {
                Err(Error::internal_error().data(serde_json::json!({"error": e.to_string()})))
            }
        }
    }

    /// Permanently delete `session_id`: the one sequence behind ACP
    /// `session/delete` and `AgentSessions::delete`.
    ///
    /// 1. Tear the actor down and wait for its cancelled runs
    ///    ([`Self::terminate_for_delete`]), holding the per-session
    ///    materialization guard, then the remote connection gate, so no load,
    ///    resume, connect or attachment install of this id runs meanwhile.
    /// 2. Close the ordered stream and remove bookmark, session row and
    ///    journal copy in one transaction ([`remove_stored_copy`]).
    /// 3. Clear the in-memory state (run lease, todos, delegate overrides,
    ///    profile binding) and take the registry entry or remote attachment,
    ///    still under both locks; release the attachment and notify pin
    ///    watchers after they drop.
    ///
    /// `SessionNotFound` when nothing was stored; the in-memory state is
    /// cleared then too. A storage failure leaves everything in place.
    ///
    /// Called by `querymt-agent` (`api/sessions.rs`).
    ///
    /// [`remove_stored_copy`]: crate::session::local_copy::remove_stored_copy
    #[doc(hidden)]
    pub async fn delete_session_owned(
        &self,
        store: Arc<dyn crate::session::store::SessionStore>,
        session_id: &str,
    ) -> crate::session::error::SessionResult<()> {
        use crate::session::error::SessionError;

        let delete_guard = self.terminate_for_delete(session_id).await;
        // After the materialization guard (connects never take that guard).
        let mut hold = match self.ports().endpoint_resolver() {
            Some(endpoints) => Some(endpoints.lock_for_delete(self, session_id).await),
            None => None,
        };
        let pins = store.supports_session_pins();
        let removed = crate::session::local_copy::remove_stored_copy(
            self.config.event_sink.clone(),
            store,
            session_id.to_string(),
            crate::session::local_copy::StoredCopy::Session,
        )
        .await;
        match &removed {
            Ok(_) => self.config.remove_run_lease_file(session_id),
            // No stored copy, but a list may still be held in memory.
            Err(SessionError::SessionNotFound(_)) => {}
            Err(_) => return removed.map(|_| ()),
        }
        self.discard_session_todos(session_id).await;
        self.clear_delegate_model_overrides(session_id).await;
        for host in self.ports().session_hosts() {
            host.forget(session_id).await;
        }
        if removed.is_err() {
            return removed.map(|_| ());
        }
        // Still under both locks, so this is the deleted session's entry:
        // a load or attach of a new session with this id waits for them.
        {
            let mut registry = self.registry.lock().await;
            match hold.as_mut() {
                Some(hold) => hold.remove(&mut registry, session_id),
                None => {
                    registry.remove(session_id);
                }
            }
        }
        if let Some(hold) = hold.as_mut() {
            hold.release();
        }
        drop(delete_guard);
        // The taken attachment is owned here; releasing it needs no lock.
        if let Some(hold) = hold {
            hold.finish().await;
        }
        if pins {
            crate::control::notifications::emit_session_pins_changed_notification(self, session_id)
                .await;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub async fn clear_delegate_model_overrides(&self, session_id: &str) {
        if let Some(overrides) = self.delegate_model_overrides() {
            overrides.clear_parent(session_id).await;
        }

        let Some(profiles) = self.profile_host() else {
            return;
        };
        if let Some(binding) = self.session_binding(session_id).await
            && let Ok(runtime) = profiles.runtime_for_profile(&binding.profile_id).await
            && let Some(overrides) = runtime.handle().delegate_model_overrides()
        {
            overrides.clear_parent(session_id).await;
        }
    }
}

/// The servers a local session currently skips; none for a remote session.
async fn skipped_servers_of(
    session_ref: &Arc<dyn SessionEndpoint>,
) -> Vec<crate::agent::core::SkippedMcpServer> {
    let Some(local) = session_ref.local() else {
        return Vec::new();
    };
    match local.runtime().await {
        Ok(runtime) => runtime.mcp_tool_state.skipped_servers(),
        Err(_) => Vec::new(),
    }
}
