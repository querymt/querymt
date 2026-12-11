use super::*;

impl LocalAgentHandle {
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
        // only when) this runtime or a profile enables managed worktrees.
        let mut meta = self.build_delegation_meta().unwrap_or_default();
        if let Some(workspace) = self.workspace_capability().await {
            meta.insert(
                crate::acp::shared::QUERYMT_META_NAMESPACE.to_string(),
                serde_json::json!({ "workspace": workspace }),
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
    /// the default baseline is this runtime's, else the active profile's,
    /// else the first enabling profile's.
    async fn workspace_capability(&self) -> Option<serde_json::Value> {
        let Some(profiles) = self.profiles() else {
            return self
                .config
                .workspace_service()
                .map(|service| service.capability_meta());
        };
        let enabled = profiles.workspace_profiles().await;
        let default_baseline = match self.config.workspace_service() {
            Some(service) => service.default_baseline(),
            None => {
                let active = profiles.active_profile_id().await;
                enabled
                    .iter()
                    .find(|(id, _)| *id == active)
                    .or(enabled.first())?
                    .1
                    .baseline
            }
        };
        let mut meta = crate::worktree::WorkspaceService::capability_meta_for(default_baseline);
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
        let page = crate::api::AgentSessions::list_for_acp_with_runtime(self, view_store, req)
            .await
            .map_err(|error| match error {
                crate::api::AcpSessionListError::InvalidCursor => {
                    Error::invalid_params().data("invalid session list cursor")
                }
                crate::api::AcpSessionListError::MeshAccessDenied => {
                    crate::error::AgentError::MeshAccessDenied.into()
                }
                crate::api::AcpSessionListError::Backend(error) => {
                    Error::internal_error().data(error.to_string())
                }
            })?;
        Ok(ListSessionsResponse::new(page.sessions).next_cursor(page.next_cursor))
    }

    pub(super) async fn handle_fork_session(
        &self,
        req: ForkSessionRequest,
    ) -> Result<ForkSessionResponse, Error> {
        // A session another node owns is forked by its owner, so the fork is
        // remote too; a durable local/remote conflict is rejected.
        #[cfg(feature = "remote")]
        if let Some(bookmark) = self
            .remote_owner_bookmark(req.session_id.0.as_ref())
            .await?
        {
            return self
                .fork_remote_hosted_session(&bookmark.node_id, req)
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
        let session_id = req.session_id.to_string();

        // Resolve durable ownership before touching a local actor registry, just
        // as load does. A second runtime would own a competing event counter.
        #[cfg(feature = "remote")]
        if let Some(bookmark) = self.remote_owner_bookmark(&session_id).await? {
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
            let mut response = self
                .resume_bookmarked_remote_session(&session_id, bookmark)
                .await?;
            if let Some(meta) = super::core::with_skipped_list(response.meta.take(), &skipped) {
                response = response.meta(meta);
            }
            return Ok(response);
        }

        self.adopt_unbound_session_binding(&session_id).await?;
        let (session_ref, skipped) =
            if let Some((owner, binding)) = self.bound_session_handle(&session_id).await? {
                let owner = owner
                    .as_any()
                    .downcast_ref::<LocalAgentHandle>()
                    .ok_or_else(|| {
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
                owner.resume_session_in_runtime(req).await?
            } else {
                if self.profiles().is_some() {
                    return Err(Error::invalid_params().data(serde_json::json!({
                        "message": "Session has no profile binding",
                        "sessionId": session_id,
                    })));
                }
                self.resume_session_in_runtime(req).await?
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
            .validate_request_mcp_servers(&req.mcp_servers)?;
        if let Some(session_ref) =
            crate::agent::session_registry::live_session(&self.registry, &session_id).await
        {
            self.replace_client_mcp_servers(&session_id, &session_ref, req.mcp_servers)
                .await?;
            let skipped = skipped_servers_of(&session_ref).await;
            return Ok((session_ref, skipped));
        }
        // Keep the owning materializer's single-flight guard through registration
        // and finalization, including concurrent load/resume requests.
        match self
            .session_materializer
            .prepare_resume_session_locked(req, Some(&self.registry), guard)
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
    ) -> Result<(), Error> {
        use crate::agent::mcp_server_change::{
            apply_server_change, idle_only_error, plan_for_runtime,
        };
        // A session hosted on another node is not changed from here.
        let Some(local) = session_ref.local() else {
            return Ok(());
        };
        let runtime = local.runtime().await.map_err(Error::from)?;
        let plan = plan_for_runtime(&runtime, &requested);
        if plan.is_empty() {
            return Ok(());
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
        apply_server_change(&self.config, session_id, &runtime, requested, plan).await
    }

    async fn run_session_end_hook(&self, session_id: &str, reason: &str) -> Result<(), Error> {
        let permission_mode = {
            let mode = *self
                .default_mode
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            crate::hooks::permission_mode_label(mode).to_string()
        };
        let result = self
            .config
            .hooks
            .run_session_end(crate::hooks::SessionEndRequest {
                session_id: session_id.to_string(),
                cwd: None,
                model: String::new(),
                permission_mode,
                reason: reason.to_string(),
            })
            .await
            .map_err(|error| Error::internal_error().data(error.to_string()))?;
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
    /// [`remove_stored_copy`]: crate::session::local_copy::remove_stored_copy
    pub(crate) async fn delete_session_owned(
        &self,
        store: Arc<dyn crate::session::store::SessionStore>,
        session_id: &str,
    ) -> crate::session::error::SessionResult<()> {
        use crate::session::error::SessionError;

        let delete_guard = self.terminate_for_delete(session_id).await;
        // After the materialization guard (connects never take that guard).
        #[cfg(feature = "remote")]
        let connect_gate = self.lock_remote_connect(session_id).await;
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
        if let Some(profiles) = self.profiles() {
            profiles.forget_session_binding(session_id).await;
        }
        if removed.is_err() {
            return removed.map(|_| ());
        }
        // Still under both locks, so this is the deleted session's entry:
        // a load or attach of a new session with this id waits for them.
        #[cfg(feature = "remote")]
        let attachment = {
            let mut registry = self.registry.lock().await;
            self.remote_state()
                .attachments()
                .take_or_remove(&mut registry, session_id)
        };
        #[cfg(not(feature = "remote"))]
        self.registry.lock().await.remove(session_id);
        #[cfg(feature = "remote")]
        drop(connect_gate);
        drop(delete_guard);
        // The taken attachment is owned here; releasing it needs no lock.
        #[cfg(feature = "remote")]
        if let Some(attachment) = attachment {
            crate::agent::remote::attachments::cleanup_installed_remote_attachment(
                attachment, true,
            )
            .await;
        }
        if pins {
            crate::control::notifications::emit_session_pins_changed_notification(self, session_id)
                .await;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub async fn clear_delegate_model_overrides(&self, session_id: &str) {
        self.config
            .delegate_model_overrides
            .clear_parent(session_id)
            .await;

        let Some(profiles) = self.profiles() else {
            return;
        };
        if let Some(binding) = profiles.session_binding(session_id).await
            && let Ok(runtime) = profiles.runtime_for_profile(&binding.profile_id).await
        {
            runtime
                .handle()
                .config
                .delegate_model_overrides
                .clear_parent(session_id)
                .await;
        }
    }

    /// `session/resume` of a session another node owns: its mode and
    /// configuration come from one owner control read, which is also the
    /// first call through a reused attachment (a dead one is replaced once).
    #[cfg(feature = "remote")]
    fn resume_bookmarked_remote_session<'a>(
        &'a self,
        session_id: &'a str,
        bookmark: crate::session::store::RemoteSessionBookmark,
    ) -> futures_util::future::BoxFuture<'a, Result<ResumeSessionResponse, Error>> {
        use super::session_operation::{ReplayRule, SessionOperation, SessionOperationError};
        Box::pin(async move {
            let connected = self
                .ensure_remote_session_connected(
                    session_id,
                    Some(&bookmark.node_id),
                    super::remote_connect::RemoteConnectReason::Open,
                )
                .await
                .map_err(|error| error.to_acp_error())?;
            let (state, _) = self
                .with_remote_attachment(
                    session_id,
                    SessionOperation::Read,
                    ReplayRule::Always,
                    false,
                    Some(connected),
                    |resolved| async move { resolved.session_ref.get_session_control().await },
                )
                .await
                .map_err(SessionOperationError::into_acp_error)?;
            let mode = state.active_mode;
            Ok(ResumeSessionResponse::new()
                .modes(crate::agent::session_registry::mode_state(mode))
                .config_options(Self::remote_config_options(&state)))
        })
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
