use super::utils::format_prefixed_error_chain;
use super::*;

/// Bounds for the runtime-status probe in `unload_idle_in_runtime`, which
/// runs under the registry lock.
const UNLOAD_STATUS_MAILBOX_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
const UNLOAD_STATUS_REPLY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
const STOP_LOCAL_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(25);
const STOP_REMOTE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);
/// Longest wait for a deleted session's cancelled run to end before its task
/// is aborted.
const DELETE_RUN_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The result of looking a local session up in its runtime's registry.
pub(crate) enum LocalSessionLookup {
    /// The session's actor is registered.
    Live(Arc<dyn SessionEndpoint>),
    /// The session has no live actor (stored but not loaded): the
    /// invalid-params "unknown session" error a caller reports.
    NotLoaded(Error),
}

/// The runtime a session lives in, resolved once per request.
pub enum SessionHost<'a> {
    /// This handle: the session is unbound, or no profiles are attached.
    Connection(&'a AgentRuntime),
    /// The profile runtime (or one of its delegates) the session is bound to.
    Profile {
        handle: Arc<AgentRuntime>,
        binding: crate::profile_host::SessionProfileBinding,
    },
}

impl SessionHost<'_> {
    /// The handle that runs the session's session-layer work.
    pub fn handle(&self) -> &AgentRuntime {
        match self {
            Self::Connection(handle) => handle,
            Self::Profile { handle, .. } => handle,
        }
    }

    /// The session's profile binding, when it has one.
    pub(crate) fn binding(&self) -> Option<&crate::profile_host::SessionProfileBinding> {
        match self {
            Self::Connection(_) => None,
            Self::Profile { binding, .. } => Some(binding),
        }
    }
}

impl AgentRuntime {
    /// The runtime hosting `session_id` (see [`SessionHost`]).
    ///
    /// # Errors
    ///
    /// Fails when the session is bound to a profile that cannot be loaded or
    /// to a delegate the profile no longer has.
    pub async fn session_host(&self, session_id: &str) -> Result<SessionHost<'_>, Error> {
        Ok(match self.bound_session_handle(session_id).await? {
            Some((handle, binding)) => SessionHost::Profile { handle, binding },
            None => SessionHost::Connection(self),
        })
    }

    /// The runtime a new session of a worktree command is created in: the
    /// one hosting its source session, or the one `session/new` would pick.
    /// A source session from before profiles gets a binding first, so its
    /// child lands where the source will run.
    ///
    /// # Errors
    ///
    /// The profile runtime cannot be built, or the source cannot be bound.
    pub async fn creation_host(
        &self,
        source_session_id: Option<&str>,
    ) -> Result<SessionHost<'_>, crate::worktree::WorktreeOpError> {
        use crate::worktree::WorktreeOpError;
        let Some(source) = source_session_id else {
            let Some(profiles) = self.profile_host() else {
                return Ok(SessionHost::Connection(self));
            };
            let active = profiles.active_profile_id().await;
            let runtime = profiles
                .runtime_for_profile(&active)
                .await
                .map_err(|err| WorktreeOpError::SessionStart(format!("{err:#}")))?;
            return Ok(SessionHost::Profile {
                handle: runtime.handle(),
                binding: runtime.session_binding(),
            });
        };
        self.adopt_unbound_session_binding(source)
            .await
            .map_err(|err| WorktreeOpError::from_acp(&err))?;
        self.session_host(source)
            .await
            .map_err(|err| WorktreeOpError::from_acp(&err))
    }

    /// Config of the runtime hosting `session_id`. Each profile runtime owns
    /// its own event sink, so session events must go through this one.
    /// `None` (logged) when the runtime cannot be resolved.
    pub async fn hosting_config(&self, session_id: &str) -> Option<Arc<KernelContext>> {
        match self.session_host(session_id).await {
            Ok(host) => Some(host.handle().config.clone()),
            Err(err) => {
                tracing::warn!(session_id, error = %err, "worktree: runtime lookup failed");
                None
            }
        }
    }

    /// Records that `previous` handed its workspace to `successor` on the
    /// previous owner's stream, durably, and releases that stream: no actor
    /// remains to retire it. Returns the announcement's session sequence, or
    /// `None` (logged) when the runtime cannot be resolved or the event is
    /// not recorded. Best effort.
    ///
    /// Called by delegation (later `querymt-agent-delegation`) when a
    /// delegate takes over a workspace, and by the worktree handoff through
    /// `HandoffHost::announce_handoff`.
    pub async fn announce_ownership_transfer(
        &self,
        previous: &str,
        workspace_id: &str,
        successor: &str,
        summary_seeded: bool,
        slash_command: Option<&querymt_agent_core::events::SlashCommandRecord>,
    ) -> Option<i64> {
        let config = self.hosting_config(previous).await?;
        let event = config
            .emit_event_persisted(
                previous,
                querymt_agent_core::events::AgentEventKind::WorktreeOwnershipTransferred {
                    slash_command: slash_command.cloned(),
                    workspace_id: workspace_id.to_string(),
                    successor_session_id: successor.to_string(),
                    summary_seeded,
                },
            )
            .await;
        // No actor remains to retire the previous owner's stream.
        config.event_sink.retire_session_stream(previous).await;
        match event {
            Ok(event) => Some(event.session_seq),
            Err(err) => {
                tracing::warn!(previous, error = %err, "failed to record handoff announcement");
                None
            }
        }
    }

    /// What the profiles of this runtime answer (design D3); `None` for a
    /// runtime without a profile manager.
    pub(crate) fn profile_host(&self) -> Option<&Arc<dyn crate::extension::ProfileHost>> {
        self.ports().profile_host().filter(|host| host.configured())
    }

    /// The profile binding of `session_id`, from the first session host that
    /// keeps one. Builds nothing.
    pub(crate) async fn session_binding(
        &self,
        session_id: &str,
    ) -> Option<crate::profile_host::SessionProfileBinding> {
        for host in self.ports().session_hosts() {
            if let Some(binding) = host.session_binding(session_id).await {
                return Some(binding);
            }
        }
        None
    }

    /// In profile mode, give a locally stored session that has no usable profile
    /// binding one (see `ProfileRuntimeManager::adopt_unbound_session`), so history
    /// created before profiles existed, or by a config-file run, stays openable.
    /// Unknown session ids are left alone and fail later as before.
    pub(super) async fn adopt_unbound_session_binding(
        &self,
        session_id: &str,
    ) -> Result<(), Error> {
        for host in self.ports().session_hosts() {
            host.adopt(session_id).await?;
        }
        Ok(())
    }

    pub(crate) async fn bound_session_handle(
        &self,
        session_id: &str,
    ) -> Result<
        Option<(
            Arc<AgentRuntime>,
            crate::profile_host::SessionProfileBinding,
        )>,
        Error,
    > {
        let Some(profiles) = self.profile_host() else {
            return Ok(None);
        };
        let Some(binding) = self.session_binding(session_id).await else {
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
        let session_handle = runtime
            .session_handle(binding.agent_id.as_deref())
            .ok_or_else(|| {
                Error::invalid_params().data(serde_json::json!({
                    "message": "session is bound to an unknown delegate",
                    "sessionId": session_id,
                    "profileId": binding.profile_id,
                    "agentId": binding.agent_id,
                }))
            })?;
        Ok(Some((session_handle, binding)))
    }

    /// Live actor for a session, wherever it is registered: this handle or an
    /// already built profile runtime or delegate. `None` when no actor is
    /// materialized. Unlike [`Self::bound_session_handle`], never builds a
    /// runtime or delegate. `pub` only under `test-support` (DEV-108).
    #[cfg(any(test, feature = "test-support"))]
    pub async fn owned_session_ref(&self, id: &str) -> Option<Arc<dyn SessionEndpoint>> {
        self.live_session_ref(id).await
    }
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) async fn owned_session_ref(&self, id: &str) -> Option<Arc<dyn SessionEndpoint>> {
        self.live_session_ref(id).await
    }

    /// Whether `session_id` has a live actor in this runtime or in a profile
    /// runtime it hosts. A session without one (read-only, or unloaded) has
    /// nothing to retire its event stream.
    pub async fn session_has_actor(&self, session_id: &str) -> bool {
        self.live_session_ref(session_id).await.is_some()
    }

    async fn live_session_ref(&self, session_id: &str) -> Option<Arc<dyn SessionEndpoint>> {
        let own = self.registry.lock().await.get(session_id).cloned();
        if own.is_some() {
            return own;
        }
        // Profile hosts only; a member is `member_hosting_session`.
        let hosted = self.loaded_host(session_id, true).await?;
        let registry = hosted.runtime.registry.lock().await;
        registry.get(session_id).cloned()
    }

    /// First host with the live session, by kind: only the profile host sets `profile_id`.
    async fn loaded_host(
        &self,
        session_id: &str,
        profile_bound: bool,
    ) -> Option<crate::extension::HostedSession> {
        for host in self.ports().session_hosts() {
            if let Some(hosted) = host.resolve_loaded(session_id).await
                && hosted.profile_id.is_some() == profile_bound
            {
                return Some(hosted);
            }
        }
        None
    }

    /// The actor of `session_id` registered on this agent (or on the runtime
    /// the session is bound to).
    ///
    /// This is a registry lookup only: it never consults remote bookmarks and
    /// never connects a remote owner. Operations that must reach a remote
    /// session go through [`Self::execute_session_operation`].
    ///
    /// # Errors
    ///
    /// Returns an invalid-params error ("unknown session", or "unknown session
    /// for bound runtime") when no actor is registered for the session, and
    /// the binding lookup's error when the session's binding cannot be read.
    #[doc(hidden)]
    pub async fn local_session_ref(
        &self,
        session_id: &str,
    ) -> Result<Arc<dyn SessionEndpoint>, Error> {
        match self.lookup_local_session(session_id).await? {
            LocalSessionLookup::Live(session_ref) => Ok(session_ref),
            LocalSessionLookup::NotLoaded(error) => Err(error),
        }
    }

    /// [`Self::local_session_ref`], keeping a registry miss apart from a
    /// failure to resolve the session's binding.
    ///
    /// # Errors
    ///
    /// Returns the binding lookup's error when the session's binding cannot
    /// be resolved (for example a profile that fails to load or an unknown
    /// delegate). A missing actor is `Ok(LocalSessionLookup::NotLoaded)`.
    pub(crate) async fn lookup_local_session(
        &self,
        session_id: &str,
    ) -> Result<LocalSessionLookup, Error> {
        if let Some((session_handle, binding)) = self.bound_session_handle(session_id).await? {
            let local_handle = &*session_handle;
            let registry = local_handle.registry.lock().await;
            return Ok(match registry.get(session_id).cloned() {
                Some(session_ref) => LocalSessionLookup::Live(session_ref),
                None => {
                    LocalSessionLookup::NotLoaded(Error::invalid_params().data(serde_json::json!({
                        "message": "unknown session for bound runtime",
                        "sessionId": session_id,
                        "profileId": binding.profile_id,
                        "agentId": binding.agent_id,
                    })))
                }
            });
        }

        let registry = self.registry.lock().await;
        Ok(match registry.get(session_id).cloned() {
            Some(session_ref) => LocalSessionLookup::Live(session_ref),
            None => {
                LocalSessionLookup::NotLoaded(Error::invalid_params().data(serde_json::json!({
                    "message": "unknown session",
                    "sessionId": session_id,
                })))
            }
        })
    }

    pub async fn stop_session(&self, session_id: &str) -> Result<(), Error> {
        if let Some((session_handle, _binding)) = self.bound_session_handle(session_id).await? {
            let local_handle = &*session_handle;
            return local_handle.stop_session_in_runtime(session_id).await;
        }

        self.stop_session_in_runtime(session_id).await
    }

    /// Tear down `session_id`'s local actor for deletion: no graceful-stop
    /// wait, no stop events. Cancelling and shutting the actor down is enough
    /// because nothing will read the run's outcome once the session is gone.
    /// Routed to the bound runtime like [`Self::stop_session`]. Remote-hosted
    /// sessions keep the full stop protocol; unloaded sessions are a no-op.
    ///
    /// Returns the per-session materialization guard of the runtime that owns
    /// the session. The caller must keep it until the session row is deleted:
    /// a concurrent load/resume of this session then waits, and afterwards
    /// finds no row instead of registering an actor for a deleted session.
    /// The guard is per session, so creating sessions and materializing other
    /// sessions are never blocked. Teardown is best-effort (failures are
    /// logged); the guard is returned regardless.
    #[doc(hidden)]
    pub async fn terminate_for_delete(
        &self,
        session_id: &str,
    ) -> crate::agent::session_materializer::SessionSingleFlightGuard {
        // Resolve the owning runtime before locking: this may build a profile
        // runtime, which must not happen while loads of this session wait.
        let bound = match self.bound_session_handle(session_id).await {
            Ok(bound) => bound,
            Err(error) => {
                tracing::warn!(session_id, %error, "failed to resolve session runtime for delete");
                None
            }
        };
        let bound_handle = bound.as_ref().and_then(|(handle, _)| handle.local());
        let runtime: &AgentRuntime = bound_handle.unwrap_or(self);

        let guard = runtime.session_materializer.lock_session(session_id).await;
        if let Err(error) = Box::pin(runtime.terminate_session_in_runtime(session_id)).await {
            tracing::warn!(session_id, %error, "failed to terminate session actor for delete");
        }
        guard
    }

    /// Drop the session's todo list. A profile-bound session runs with its
    /// runtime's own `KernelContext`, so its list lives in that runtime's store
    /// rather than this handle's; clear both. Call before the profile binding
    /// is forgotten.
    pub(crate) async fn discard_session_todos(&self, session_id: &str) {
        self.config.todo_store.remove(session_id);
        match self.bound_session_handle(session_id).await {
            Ok(Some((handle, _))) => {
                if let Some(local) = handle.local() {
                    local.config.todo_store.remove(session_id);
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(session_id, %error, "failed to resolve session runtime for todo cleanup");
            }
        }
    }

    async fn terminate_session_in_runtime(&self, session_id: &str) -> Result<(), Error> {
        let removed = {
            let mut registry = self.registry.lock().await;
            match registry.get(session_id) {
                None => return Ok(()),
                Some(session) if session.is_remote() => None,
                Some(_) => registry.remove(session_id),
            }
        };
        let Some(session_ref) = removed else {
            return self.stop_session_in_runtime(session_id).await;
        };
        // Also waits for the cancelled run's task: a run outlives its actor,
        // and its last events (a scheduled run's completion) must not be
        // written after the journal is deleted.
        if let Err(err) = session_ref.shutdown_for_delete(DELETE_RUN_WAIT).await {
            tracing::warn!(session_id, error = %err, "failed to shut down deleted session actor");
        }
        Ok(())
    }

    /// Unload `session_id`'s actor when it is loaded and idle, without
    /// cancelling anything. Returns `Ok(true)` when the session is busy (a
    /// running turn, queued or steered input, or a remote host) and was left
    /// untouched, `Ok(false)` when it is now unloaded or never was loaded.
    #[doc(hidden)]
    pub async fn unload_session_if_idle(&self, session_id: &str) -> Result<bool, Error> {
        if let Some((session_handle, _)) = self.bound_session_handle(session_id).await?
            && let Some(local) = session_handle.local()
        {
            return Box::pin(local.unload_idle_in_runtime(session_id)).await;
        }
        if let Some(member) = self.member_hosting_session(session_id).await {
            return Box::pin(member.unload_idle_in_runtime(session_id)).await;
        }
        self.unload_idle_in_runtime(session_id).await
    }

    /// The built local member whose registry holds `session_id`'s actor, when
    /// this handle does not hold it itself. In a config-file run a delegate
    /// session is not profile-bound: its actor lives in its member's registry,
    /// so the root's own registry reports it as not loaded. Observe only; a
    /// member is never built. The members' `SessionHost` answers, and
    /// declines a session this handle holds itself.
    async fn member_hosting_session(&self, session_id: &str) -> Option<Arc<AgentRuntime>> {
        Some(self.loaded_host(session_id, false).await?.runtime)
    }

    /// Whether `session_id` has a running turn, queued input or pending
    /// steering. Unlike [`Self::unload_session_if_idle`] it never unloads the
    /// session; a session that is not loaded is idle, and a stalled actor
    /// (status timeout) is treated as busy.
    pub async fn session_is_busy(&self, session_id: &str) -> Result<bool, Error> {
        if let Some((session_handle, _)) = self.bound_session_handle(session_id).await?
            && let Some(local) = session_handle.local()
        {
            return Box::pin(local.session_is_busy_in_runtime(session_id)).await;
        }
        if let Some(member) = self.member_hosting_session(session_id).await {
            return Box::pin(member.session_is_busy_in_runtime(session_id)).await;
        }
        self.session_is_busy_in_runtime(session_id).await
    }

    /// The actor of a session that is running on this agent: this handle's
    /// own registry, an already built profile runtime or one of its delegates
    /// (which is where a profile-bound session runs), or a member that hosts
    /// the session. Observe only: unlike [`Self::bound_session_handle`] it
    /// never builds a profile runtime or delegate (an unbuilt one holds no
    /// live actor), and never loads, resumes or starts a session.
    pub(super) async fn running_session_ref(
        &self,
        session_id: &str,
    ) -> Option<Arc<dyn SessionEndpoint>> {
        if let Some(session) = self.owned_session_ref(session_id).await {
            return Some(session);
        }
        let member = self.member_hosting_session(session_id).await?;
        member.registry.lock().await.get(session_id).cloned()
    }

    /// Holds `session_id` of this runtime busy until the guard is dropped or
    /// [`Self::release_session_hold`] ends the hold: the session is reported
    /// busy and is not unloaded. `lease` is the shared checkout activity lease
    /// kept with the hold. Calling package: `querymt-agent-delegation`.
    pub fn hold_session(
        &self,
        session_id: &str,
        lease: Option<crate::worktree::gate::CheckoutActivityLease>,
    ) -> super::session_holds::SessionHold {
        self.session_holds.hold(session_id, lease)
    }

    /// Ends the hold on `session_id` (and its lease) before its guard is
    /// dropped. Calling package: `querymt-agent-delegation`.
    pub fn release_session_hold(&self, session_id: &str) {
        self.session_holds.release(session_id);
    }

    async fn session_is_busy_in_runtime(&self, session_id: &str) -> Result<bool, Error> {
        use crate::agent::messages::SessionRuntimePhase;

        // A session an extension holds busy (a delegation still finishing in
        // this delegate's checkout).
        if self.session_holds.is_held(session_id) {
            return Ok(true);
        }
        let session = {
            let registry = self.registry.lock().await;
            registry.get(session_id).cloned()
        };
        let Some(session) = session else {
            return Ok(false);
        };
        if session.is_remote() {
            return Ok(true);
        }
        let status = match session
            .get_runtime_status_with_timeout(
                UNLOAD_STATUS_MAILBOX_TIMEOUT,
                UNLOAD_STATUS_REPLY_TIMEOUT,
            )
            .await
        {
            Ok(status) => status,
            Err(crate::error::AgentError::SessionTimeout { .. }) => return Ok(true),
            Err(err) => return Err(Error::from(err)),
        };
        Ok(status.phase != SessionRuntimePhase::Idle
            || status.queued_input_count > 0
            || status.pending_steering_count > 0)
    }

    async fn unload_idle_in_runtime(&self, session_id: &str) -> Result<bool, Error> {
        use crate::agent::messages::SessionRuntimePhase;

        // A delegation still finishing in this delegate's checkout reads its
        // history through the actor: never unload it from under it.
        if self.session_holds.is_held(session_id) {
            return Ok(true);
        }
        // The idle check and the removal happen under one registry lock, so a
        // prompt cannot look the actor up between them: it either runs first
        // (the session is then busy) or finds the session unloaded.
        let removed = {
            let mut registry = self.registry.lock().await;
            let Some(session) = registry.get(session_id).cloned() else {
                return Ok(false);
            };
            if session.is_remote() {
                return Ok(true);
            }
            // Bounded: a stalled actor must not hold the registry lock
            // forever. A timeout is treated as busy and the session is left
            // loaded.
            let status = match session
                .get_runtime_status_with_timeout(
                    UNLOAD_STATUS_MAILBOX_TIMEOUT,
                    UNLOAD_STATUS_REPLY_TIMEOUT,
                )
                .await
            {
                Ok(status) => status,
                Err(crate::error::AgentError::SessionTimeout { .. }) => return Ok(true),
                Err(err) => return Err(Error::from(err)),
            };
            if status.phase != SessionRuntimePhase::Idle
                || status.queued_input_count > 0
                || status.pending_steering_count > 0
            {
                return Ok(true);
            }
            registry.remove(session_id)
        };
        if let Some(session) = removed
            && let Err(err) = session.shutdown().await
        {
            tracing::warn!(session_id, error = %err, "failed to shut down idle session actor");
        }
        Ok(false)
    }

    #[doc(hidden)]
    pub async fn stop_session_in_runtime(&self, session_id: &str) -> Result<(), Error> {
        use crate::agent::messages::{SessionRuntimePhase, SessionRuntimeStatus};

        const STOP_ESCALATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

        let session_ref = {
            let registry = self.registry.lock().await;
            registry.get(session_id).cloned()
        };

        let Some(session_ref) = session_ref else {
            // Not loaded here, so no run of this process exists. An unmatched
            // run_started can only be an orphan; close it (local sessions only,
            // reconciliation skips remote bookmarks).
            let closed =
                crate::session::run_reconcile::reconcile_orphaned_run(&self.config, session_id)
                    .await;
            if closed.is_empty() {
                log::warn!(
                    "Stop requested for session {} but not found in registry",
                    session_id
                );
            }
            return Ok(());
        };

        self.config
            .emit_event(session_id, AgentEventKind::SessionStopRequested);
        let _ = session_ref.cancel().await;

        // Give the cancelled run up to STOP_ESCALATION_TIMEOUT to wind down,
        // returning as soon as the session is idle. The mailbox is ordered, so
        // the first status already reflects the cancel above.
        let poll_interval = if session_ref.is_remote() {
            STOP_REMOTE_POLL_INTERVAL
        } else {
            STOP_LOCAL_POLL_INTERVAL
        };
        let deadline = tokio::time::Instant::now() + STOP_ESCALATION_TIMEOUT;
        loop {
            let idle = matches!(
                session_ref.get_runtime_status().await,
                Ok(status) if status.phase == SessionRuntimePhase::Idle
            );
            let now = tokio::time::Instant::now();
            if idle || now >= deadline {
                break;
            }
            tokio::time::sleep(poll_interval.min(deadline - now)).await;
        }

        let status = session_ref
            .get_runtime_status()
            .await
            .unwrap_or(SessionRuntimeStatus::Running);
        let stopped_gracefully = status.phase == SessionRuntimePhase::Idle
            || (status.phase == SessionRuntimePhase::CancelRequested && !session_ref.is_remote());
        if stopped_gracefully {
            tracing::debug!(
                session_id,
                phase = ?status.phase,
                "session stop completed gracefully; releasing runtime resources",
            );
        } else {
            if status.phase == SessionRuntimePhase::CancelRequested {
                tracing::warn!(
                    "Session {} stop: still CancelRequested after {:?}; escalating to force-stop",
                    session_id,
                    STOP_ESCALATION_TIMEOUT
                );
            }

            self.config.emit_event(
                session_id,
                AgentEventKind::SessionForceStopped {
                    escalated_after_ms: STOP_ESCALATION_TIMEOUT.as_millis() as u64,
                    reason: "graceful cancellation timeout elapsed".to_string(),
                },
            );
        }

        if session_ref.is_remote() {
            if let Some(endpoints) = self.ports().endpoint_resolver() {
                endpoints.stop_remote_session(self, session_id).await?;
            }
        } else {
            let removed = {
                let mut registry = self.registry.lock().await;
                registry.remove(session_id)
            };
            if let Some(session_ref) = removed
                && let Err(err) = session_ref.shutdown().await
            {
                tracing::warn!(session_id, error = %err, "failed to shut down session actor");
            }
        }

        Ok(())
    }
}
