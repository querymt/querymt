//! Loading a session that another node hosts: the handoff the owner answers
//! with, the snapshot of its state, and the events its journal replays. Part
//! of the mesh, which the runtime's `handle` module reaches only behind
//! the `remote` feature.

use super::*;
use crate::handle::remote_connect::RemoteConnectCoordinatorInternalExt as _;
use crate::handle::remote_mesh::RemoteMeshExt as _;
use crate::handle::remote_sessions::RemoteSessionsInternalExt as _;

#[expect(
    async_fn_in_trait,
    reason = "workspace-internal trait; no `Send` bound needed"
)]
pub trait RemoteSessionLoadExt {
    /// Build the load snapshot of a remote session from the local journal,
    /// after the sync barrier (see [`Self::load_remote_snapshot`]).
    #[doc(hidden)]
    async fn build_remote_attach_snapshot_with_budget(
        &self,
        session_id: &str,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
        sync: Result<(), querymt_agent_kernel::error::AgentError>,
        budget: std::time::Duration,
    ) -> Result<serde_json::Value, agent_client_protocol::Error>;
}

impl RemoteSessionLoadExt for AgentRuntime {
    async fn build_remote_attach_snapshot_with_budget(
        &self,
        session_id: &str,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
        sync: Result<(), querymt_agent_kernel::error::AgentError>,
        budget: std::time::Duration,
    ) -> Result<serde_json::Value, agent_client_protocol::Error> {
        let bookmark = self
            .config
            .provider
            .history_store()
            .get_remote_session_bookmark(session_id)
            .await
            .map_err(|error| {
                agent_client_protocol::Error::internal_error().data(serde_json::json!({
                    "message": error.to_string(),
                    "sessionId": session_id,
                }))
            })?
            .ok_or_else(|| {
                agent_client_protocol::Error::from(
                    querymt_agent_kernel::error::AgentError::SessionNotFound {
                        session_id: session_id.to_string(),
                    },
                )
            })?;
        self.build_remote_snapshot(session_id, bookmark, window, sync, budget)
            .await
    }
}

pub(crate) trait RemoteSessionLoadInternalExt {
    /// Resolve a `SessionHandoff` into a concrete remote actor reference.
    ///
    /// - `DirectRemote` → return the embedded ref directly.
    /// - `LookupOnly` → DHT lookup for the session in every scope, keeping
    ///   only an actor on `node_id` (a lookup error in one scope does not stop
    ///   the others).
    /// - `NoAttachPath` → error.
    async fn resolve_handoff(
        &self,
        session_id: &str,
        node_id: &str,
        handoff: crate::node_manager::SessionHandoff,
    ) -> Result<
        kameo::actor::RemoteActorRef<crate::session_gateway::SessionGateway>,
        agent_client_protocol::Error,
    >;
    /// Load a connected remote session: its snapshot, profile and
    /// configuration, requested concurrently (see [`join_remote_load_requests`]).
    ///
    /// A reused attachment can outlive the actor it points to (the owner
    /// restarted before the link was seen to die). The sync step of the
    /// snapshot runs through [`Self::with_remote_attachment`], which replaces
    /// the attachment once when that step fails because of it; the snapshot is
    /// then built through the replacement. The configuration read goes
    /// through the same engine.
    ///
    /// Failing to replace the attachment returns [`RemoteLoadError::Connect`],
    /// so callers handle it like a failed initial connect (for example by
    /// serving a stale local snapshot when the owner is unreachable).
    async fn load_connected_remote_session<P, C, Pf, Cf>(
        &self,
        session_id: &str,
        connected: super::remote_connect::ConnectedRemoteSession,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
        profile: impl FnOnce() -> Pf,
        config: impl FnOnce() -> Cf,
    ) -> Result<(serde_json::Value, P, C), RemoteLoadError>
    where
        Pf: std::future::Future<Output = P>,
        Cf: std::future::Future<Output = Result<C, agent_client_protocol::Error>>,
        C: Default;
    /// Connect to a remote session and load it: the one path behind
    /// `session/load` of a bookmarked session, `remote/attachSession` and
    /// `remote/createSession`.
    ///
    /// The snapshot, the owner's profile and its configuration are read
    /// concurrently once connected (see [`Self::load_connected_remote_session`]).
    /// When the owner cannot be reached, a window that is already local is
    /// served as a stale snapshot without an attachment (`attached: false`).
    ///
    /// `node_manager` is the owner's node manager when the caller already
    /// found it (it is looked up for the profile otherwise).
    ///
    /// The future is built and boxed here so that callers hold only a
    /// pointer: the connect and load futures are large in unoptimized builds.
    fn open_remote_session<'a>(
        &'a self,
        session_id: &'a str,
        node_id: &'a str,
        options: super::remote_connect::RemoteConnectOptions<'a>,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
        node_manager: Option<NodeManagerRef>,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<OpenedRemoteSession, agent_client_protocol::Error>,
    >;
    /// [`Self::load_connected_remote_session`] with the owner's profile and
    /// configuration as the concurrent requests, boxed (see
    /// [`Self::open_remote_session`]).
    fn load_opened_remote_session<'a>(
        &'a self,
        session_id: &'a str,
        node_id: &'a str,
        connected: super::remote_connect::ConnectedRemoteSession,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
        node_manager: Option<NodeManagerRef>,
    ) -> futures_util::future::BoxFuture<'a, Result<OpenedRemoteLoad, RemoteLoadError>>;
    /// Make a connected remote session's history local, then build its load
    /// snapshot from the local journal (the same builder local sessions use).
    ///
    /// The whole transfer shares one budget (60 s by default). A failed or
    /// unreachable owner may be served from a complete local copy, marked
    /// stale, unless access is known to be denied. A transfer that exceeds
    /// its budget fails with a retryable `remote_transfer_failed` error.
    ///
    /// The sync step runs through [`Self::with_remote_attachment`]: a reused
    /// attachment whose actor cannot be reached is replaced once before
    /// anything is built (see [`Self::load_connected_remote_session`]).
    async fn load_remote_snapshot(
        &self,
        session_id: &str,
        connected: &super::remote_connect::ConnectedRemoteSession,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
    ) -> Result<serde_json::Value, RemoteLoadError>;
    /// The full event history of an attached remote session, read from the
    /// local journal in the owner's order (`seq` = owner position).
    ///
    /// Waits for any running sync and transfers only ranges that are not yet
    /// local, so a load followed by a connection subscription moves each event
    /// across the mesh once. `Ok(None)` when the session is not a remote
    /// session with a bookmark (the caller keeps its existing source).
    async fn remote_session_events_from_journal(
        &self,
        session_id: &str,
        session_ref: &std::sync::Arc<dyn querymt_agent_kernel::extension::SessionEndpoint>,
    ) -> Result<
        Option<Vec<querymt_agent_core::events::AgentEvent>>,
        querymt_agent_kernel::error::AgentError,
    >;
    /// Structured prompt records for the prompts among `events` of a remote
    /// session, fetched from the owner (attached and reachable before
    /// `deadline`). Nothing is stored locally. An access denial is returned;
    /// other errors or timeouts leave the prompts as `PromptReceived` text.
    async fn remote_prompt_records_for(
        &self,
        session_id: &str,
        events: &[querymt_agent_core::events::AgentEvent],
        deadline: tokio::time::Instant,
    ) -> Result<
        Vec<querymt_agent_kernel::session::load_snapshot::UserPromptRecord>,
        querymt_agent_kernel::error::AgentError,
    >;
    /// A snapshot served purely from the local copy when the owner cannot be
    /// reached at all, with the configuration options the local copy last
    /// recorded (empty unless it holds mode, effort and model); `None` when
    /// the requested window is not already local.
    async fn stale_remote_snapshot(
        &self,
        session_id: &str,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
    ) -> Result<
        Option<(
            serde_json::Value,
            Vec<querymt_agent_core::protocol::SessionConfigOption>,
        )>,
        agent_client_protocol::Error,
    >;
    /// The configuration options the local copy of a remote session last
    /// recorded: its journal folded through the config projection. Empty when
    /// the copy does not hold mode, reasoning effort and model.
    async fn last_known_config_options(
        &self,
        session_id: &str,
    ) -> Vec<querymt_agent_core::protocol::SessionConfigOption>;
    /// [`Self::build_remote_attach_snapshot_with_budget`] for a session
    /// whose bookmark the caller already holds.
    async fn build_remote_snapshot(
        &self,
        session_id: &str,
        bookmark: querymt_agent_kernel::session::store::RemoteSessionBookmark,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
        sync: Result<(), querymt_agent_kernel::error::AgentError>,
        budget: std::time::Duration,
    ) -> Result<serde_json::Value, agent_client_protocol::Error>;
    /// Configuration is read from the attached owner, never this node's profile.
    ///
    /// A load passes the attachment its snapshot is built through, so both
    /// reads start from the same attachment and a replacement of a stale one is
    /// shared (the connect coordinator reuses a newer generation). `windowed`
    /// is the load's, so a replacement made by this read does not start a
    /// full-history transfer under a windowed load.
    async fn remote_session_config_options(
        &self,
        session_id: &str,
        connected: Option<super::remote_connect::ConnectedRemoteSession>,
        windowed: bool,
    ) -> Result<Vec<SessionConfigOption>, Error>;
    /// `session/load` of a session another node owns; the kernel reaches it
    /// through `EndpointResolver::load_remote_session`.
    fn load_remote_session<'a>(
        &'a self,
        session_id: &'a str,
        owner: querymt_agent_kernel::extension::RemoteSessionOwner,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
    ) -> futures_util::future::BoxFuture<'a, Result<LoadSessionResponse, Error>>;
}

impl RemoteSessionLoadInternalExt for AgentRuntime {
    async fn resolve_handoff(
        &self,
        session_id: &str,
        node_id: &str,
        handoff: crate::node_manager::SessionHandoff,
    ) -> Result<
        kameo::actor::RemoteActorRef<crate::session_gateway::SessionGateway>,
        agent_client_protocol::Error,
    > {
        use querymt_agent_kernel::error::AgentError;

        match handoff {
            crate::node_manager::SessionHandoff::DirectRemote { session_ref } => Ok(session_ref),
            crate::node_manager::SessionHandoff::LookupOnly => {
                let mesh = self.mesh().ok_or_else(|| {
                    agent_client_protocol::Error::from(AgentError::MeshNotBootstrapped)
                })?;
                match Self::lookup_remote_session_actor(&mesh, session_id, Some(node_id)).await {
                    Ok(Some((found, _))) => Ok(found),
                    Ok(None) => Err(agent_client_protocol::Error::from(
                        AgentError::RemoteSessionNotFound {
                            details: format!(
                                "session {} registered but not found in DHT after lookup",
                                session_id
                            ),
                        },
                    )),
                    Err(reason) => Err(agent_client_protocol::Error::from(
                        AgentError::SwarmLookupFailed {
                            key: session_id.to_string(),
                            reason,
                        },
                    )),
                }
            }
            crate::node_manager::SessionHandoff::NoAttachPath => Err(
                agent_client_protocol::Error::from(AgentError::RemoteSessionNotFound {
                    details: format!(
                        "session {} was created but the remote node cannot provide an attach path",
                        session_id
                    ),
                }),
            ),
        }
    }

    async fn load_connected_remote_session<P, C, Pf, Cf>(
        &self,
        session_id: &str,
        connected: super::remote_connect::ConnectedRemoteSession,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
        profile: impl FnOnce() -> Pf,
        config: impl FnOnce() -> Cf,
    ) -> Result<(serde_json::Value, P, C), RemoteLoadError>
    where
        Pf: std::future::Future<Output = P>,
        Cf: std::future::Future<Output = Result<C, agent_client_protocol::Error>>,
        C: Default,
    {
        join_remote_load_requests(
            session_id,
            self.load_remote_snapshot(session_id, &connected, window),
            profile(),
            config(),
        )
        .await
    }

    fn open_remote_session<'a>(
        &'a self,
        session_id: &'a str,
        node_id: &'a str,
        options: super::remote_connect::RemoteConnectOptions<'a>,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
        node_manager: Option<NodeManagerRef>,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<OpenedRemoteSession, agent_client_protocol::Error>,
    > {
        Box::pin(async move {
            let loaded = match self.connect_remote_session(session_id, options).await {
                Ok(connected) => {
                    self.load_opened_remote_session(
                        session_id,
                        node_id,
                        connected,
                        window,
                        node_manager,
                    )
                    .await
                }
                Err(error) => Err(RemoteLoadError::Connect(error)),
            };
            match loaded {
                Ok((snapshot, profile, config_options)) => Ok(OpenedRemoteSession {
                    snapshot,
                    profile,
                    config_options,
                    attachment: RemoteAttachment::Attached,
                }),
                Err(RemoteLoadError::Failed(error)) => Err(error),
                Err(RemoteLoadError::Connect(error)) => {
                    let refused_at = std::time::Instant::now();
                    let stale = if error.owner_unreachable() {
                        self.stale_remote_snapshot(session_id, window).await?
                    } else {
                        None
                    };
                    match stale {
                        Some((snapshot, config_options)) => {
                            // A refused connect carries its own wait, less the
                            // time the local copy took; after a fresh failure
                            // the cooldown entry holds it.
                            let retry_after = match &error {
                                super::remote_connect::RemoteSessionConnectError::CoolingDown {
                                    retry_after_ms,
                                    ..
                                } => std::time::Duration::from_millis(*retry_after_ms)
                                    .checked_sub(refused_at.elapsed())
                                    .filter(|wait| !wait.is_zero()),
                                _ => self.load_retry_after(session_id),
                            };
                            // Nothing is attached: changes to the session
                            // connect on demand, and the load says so.
                            tracing::warn!(
                                session_id,
                                node_id,
                                error = %error,
                                "owner unreachable on open; serving the local copy without an attachment"
                            );
                            Ok(OpenedRemoteSession {
                                snapshot,
                                profile: None,
                                config_options,
                                attachment: RemoteAttachment::Detached {
                                    reason: DetachReason::OwnerUnreachable,
                                    retry_after,
                                },
                            })
                        }
                        None => Err(error.to_acp_error()),
                    }
                }
            }
        })
    }

    fn load_opened_remote_session<'a>(
        &'a self,
        session_id: &'a str,
        node_id: &'a str,
        connected: super::remote_connect::ConnectedRemoteSession,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
        node_manager: Option<NodeManagerRef>,
    ) -> futures_util::future::BoxFuture<'a, Result<OpenedRemoteLoad, RemoteLoadError>> {
        // The configuration read starts from the snapshot's attachment.
        let config_connected = connected.clone();
        let windowed = window.is_some();
        Box::pin(self.load_connected_remote_session(
            session_id,
            connected,
            window,
            move || self.remote_session_profile(node_id, session_id, node_manager.clone()),
            move || {
                self.remote_session_config_options(session_id, Some(config_connected), windowed)
            },
        ))
    }

    async fn load_remote_snapshot(
        &self,
        session_id: &str,
        connected: &super::remote_connect::ConnectedRemoteSession,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
    ) -> Result<serde_json::Value, RemoteLoadError> {
        use querymt_agent_kernel::agent::handle::session_operation::{
            ReplayRule, SessionOperation, SessionOperationError,
        };
        // One deadline for the sync and the snapshot's own backfill.
        let deadline = tokio::time::Instant::now() + remote_transfer_budget();
        let windowed = window.is_some();
        let synced = self
            .with_remote_attachment_until(
                session_id,
                SessionOperation::Read,
                ReplayRule::Always,
                windowed,
                Some(connected.clone()),
                // The transfer's deadline also bounds a replacement of the
                // attachment, not only the sync attempts.
                Some(deadline),
                |resolved| async move {
                    let connected = resolved
                        .connected
                        .as_ref()
                        .expect("a remote attachment carries its connection result");
                    match tokio::time::timeout_at(
                        deadline,
                        self.sync_remote_for_load(session_id, connected, windowed),
                    )
                    .await
                    {
                        Ok(result) => result,
                        Err(_) => Err(
                            querymt_agent_kernel::error::AgentError::RemoteTransferFailed {
                                session_id: session_id.to_owned(),
                                message: "history transfer timed out".into(),
                            },
                        ),
                    }
                },
            )
            .await;
        let (sync, bookmark) = match synced {
            Ok(((), resolved)) => (
                Ok(()),
                resolved.connected.and_then(|connected| connected.bookmark),
            ),
            Err(SessionOperationError::Connect(error)) => {
                return Err(RemoteLoadError::Connect(error));
            }
            Err(SessionOperationError::Failed(error)) => {
                log::warn!(
                    "remote history sync before load failed: session_id={session_id}: {error}"
                );
                (Err(error), connected.bookmark.clone())
            }
            Err(other) => return Err(RemoteLoadError::Failed(other.into_acp_error())),
        };
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        // The connect coordinator already read the bookmark under its gate.
        match bookmark {
            Some(bookmark) => {
                self.build_remote_snapshot(session_id, bookmark, window, sync, remaining)
                    .await
            }
            None => {
                self.build_remote_attach_snapshot_with_budget(session_id, window, sync, remaining)
                    .await
            }
        }
        .map_err(RemoteLoadError::Failed)
    }

    async fn remote_session_events_from_journal(
        &self,
        session_id: &str,
        session_ref: &std::sync::Arc<dyn querymt_agent_kernel::extension::SessionEndpoint>,
    ) -> Result<
        Option<Vec<querymt_agent_core::events::AgentEvent>>,
        querymt_agent_kernel::error::AgentError,
    > {
        if !session_ref.is_remote() {
            return Ok(None);
        }
        let Some(bookmark) = self
            .config
            .provider
            .history_store()
            .get_remote_session_bookmark(session_id)
            .await
            .map_err(|error| {
                querymt_agent_kernel::error::AgentError::Internal(error.to_string())
            })?
        else {
            return Ok(None);
        };
        let sink = self.config.event_sink.clone();
        let state = sink.remote_sync(session_id, &bookmark.node_id);
        if state.history_denied() {
            return Err(querymt_agent_kernel::error::AgentError::MeshAccessDenied);
        }
        let internal = |error: querymt_agent_kernel::session::error::SessionError| {
            querymt_agent_kernel::error::AgentError::Internal(error.to_string())
        };
        state.hydrate().await.map_err(internal)?;
        let deadline = tokio::time::Instant::now() + remote_transfer_budget();
        let _ = tokio::time::timeout_at(deadline, state.wait_synced()).await;
        let tip = state.tip();
        if tip > 0 && !state.is_covered(1, tip) {
            let fetch = crate::event_backfill::RemoteSync::with_state(
                sink.clone(),
                state.clone(),
                session_ref.clone(),
                &bookmark.peer_label,
            );
            match tokio::time::timeout_at(deadline, fetch.ensure_covered(1, tip)).await {
                Ok(result) => result?,
                Err(_) => {
                    return Err(querymt_agent_kernel::error::AgentError::Internal(
                        "history transfer timed out".into(),
                    ));
                }
            }
        }
        // Read under the apply guard and only while `state` is current: a
        // removal supersedes it under the same guard, so the read and the
        // state's tip describe the same stored copy.
        let history = {
            let _apply = state.lock_apply().await;
            if state.is_superseded() {
                return Err(querymt_agent_kernel::error::AgentError::Internal(
                    "the local copy of the remote session was replaced while loading".into(),
                ));
            }
            sink.journal()
                .load_remote_history(session_id, &bookmark.node_id)
                .await
                .map_err(internal)?
        };
        if state.history_denied() {
            return Err(querymt_agent_kernel::error::AgentError::MeshAccessDenied);
        }
        // Nothing synced and nothing local: let the caller use its own source.
        if tip == 0 && history.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            history
                .into_iter()
                .map(|(position, durable)| {
                    let mut event = querymt_agent_core::events::AgentEvent::from(durable);
                    event.seq = position;
                    event
                })
                .collect(),
        ))
    }

    async fn remote_prompt_records_for(
        &self,
        session_id: &str,
        events: &[querymt_agent_core::events::AgentEvent],
        deadline: tokio::time::Instant,
    ) -> Result<
        Vec<querymt_agent_kernel::session::load_snapshot::UserPromptRecord>,
        querymt_agent_kernel::error::AgentError,
    > {
        use querymt_agent_kernel::error::AgentError;
        let ids = querymt_agent_kernel::session::load_snapshot::prompt_message_ids(events);
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let session_ref = {
            let registry = self.registry.lock().await;
            registry.get(session_id).cloned()
        };
        // For a bookmarked session the registry entry is its owner attachment.
        let Some(session_ref) = session_ref else {
            return Ok(Vec::new());
        };
        match tokio::time::timeout_at(deadline, session_ref.get_user_prompts(Some(ids))).await {
            Ok(Ok(fetched)) => Ok(fetched),
            Ok(Err(AgentError::MeshAccessDenied)) => {
                if let Some(node_id) = session_ref.remote_node_id() {
                    self.config
                        .event_sink
                        .remote_sync(session_id, node_id)
                        .note_history_denial();
                }
                Err(AgentError::MeshAccessDenied)
            }
            Ok(Err(error)) => {
                tracing::warn!(session_id, %error, "failed to fetch prompt records from owner");
                Ok(Vec::new())
            }
            Err(_) => {
                tracing::warn!(session_id, "fetching prompt records from owner timed out");
                Ok(Vec::new())
            }
        }
    }

    async fn stale_remote_snapshot(
        &self,
        session_id: &str,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
    ) -> Result<
        Option<(
            serde_json::Value,
            Vec<querymt_agent_core::protocol::SessionConfigOption>,
        )>,
        agent_client_protocol::Error,
    > {
        use querymt_agent_kernel::error::AgentError;
        let offline =
            AgentError::from_transport_failure(querymt_remote::RemoteTransportFailure::new(
                querymt_remote::RemoteTransportFailureKind::DialFailure,
                querymt_remote::DeliveryCertainty::NotDelivered,
                "owner unreachable",
            ));
        match self
            .build_remote_attach_snapshot_with_budget(
                session_id,
                window,
                Err(offline),
                remote_transfer_budget(),
            )
            .await
        {
            Ok(snapshot) => {
                let config_options = self.last_known_config_options(session_id).await;
                Ok(Some((snapshot, config_options)))
            }
            Err(error) if crate::error_mapping::is_acp_mesh_access_denied(&error) => Err(error),
            Err(_) => Ok(None),
        }
    }

    async fn last_known_config_options(
        &self,
        session_id: &str,
    ) -> Vec<querymt_agent_core::protocol::SessionConfigOption> {
        use querymt_agent_kernel::session::config_projection::SessionConfigProjection;
        let bookmark = match self
            .config
            .provider
            .history_store()
            .get_remote_session_bookmark(session_id)
            .await
        {
            Ok(Some(bookmark)) => bookmark,
            Ok(None) => return Vec::new(),
            Err(error) => {
                tracing::warn!(session_id, %error, "could not read the bookmark for last-known options");
                return Vec::new();
            }
        };
        let history = match self
            .config
            .event_sink
            .journal()
            .load_remote_history(session_id, &bookmark.node_id)
            .await
        {
            Ok(history) => history,
            Err(error) => {
                tracing::warn!(session_id, %error, "could not read the local copy for last-known options");
                return Vec::new();
            }
        };
        history
            .into_iter()
            .fold(
                SessionConfigProjection::default(),
                |mut projection, (_, durable)| {
                    projection.observe(&querymt_agent_core::events::AgentEvent::from(durable).kind);
                    projection
                },
            )
            .snapshot()
            .unwrap_or_default()
    }

    async fn build_remote_snapshot(
        &self,
        session_id: &str,
        bookmark: querymt_agent_kernel::session::store::RemoteSessionBookmark,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
        sync: Result<(), querymt_agent_kernel::error::AgentError>,
        budget: std::time::Duration,
    ) -> Result<serde_json::Value, agent_client_protocol::Error> {
        use querymt_agent_kernel::error::AgentError;
        let transfer_failed = |message: String| {
            agent_client_protocol::Error::from(AgentError::RemoteTransferFailed {
                session_id: session_id.to_string(),
                message,
            })
        };
        let internal = |message: String| {
            agent_client_protocol::Error::internal_error().data(serde_json::json!({
                "message": message,
                "sessionId": session_id,
            }))
        };
        let sink = self.config.event_sink.clone();
        let state = sink.remote_sync(session_id, &bookmark.node_id);
        if matches!(&sync, Err(AgentError::MeshAccessDenied)) {
            state.note_history_denial();
        }
        if state.history_denied() {
            return Err(AgentError::MeshAccessDenied.into());
        }
        // An owner on an incompatible build is reported as such, not as a
        // failed transfer.
        if let Err(AgentError::RemoteNodeUpgradeRequired { node }) = &sync {
            return Err(agent_client_protocol::Error::from(
                AgentError::RemoteNodeUpgradeRequired { node: node.clone() },
            ));
        }
        if let Err(error) = &sync
            && !error
                .transport_failure()
                .is_some_and(|failure| failure.owner_unreachable())
        {
            return Err(transfer_failed(error.to_string()));
        }
        let view_store = self
            .config
            .storage
            .view_store()
            .ok_or_else(|| internal("view store unavailable".into()))?;
        let deadline = tokio::time::Instant::now() + budget;

        // Barrier: whatever sync is running (or just ran) must finish first.
        let stale = sync.is_err();
        state
            .hydrate()
            .await
            .map_err(|error| internal(error.to_string()))?;
        if !stale
            && tokio::time::timeout_at(deadline, state.wait_synced())
                .await
                .is_err()
        {
            return Err(transfer_failed("history transfer timed out".into()));
        }

        let probe = querymt_agent_kernel::agent::load_telemetry::LoadProbe::start();
        // Each pass moves the window's lower edge down by one chunk; the
        // absolute deadline is the only bound on the transfer.
        let mut snapshot = loop {
            let built =
                querymt_agent_kernel::session::load_snapshot::load_session_snapshot_with_bookmark(
                    self,
                    view_store.clone(),
                    session_id,
                    window,
                    Some(bookmark.clone()),
                )
                .await
                .map_err(|error| {
                    internal(format!("Failed to build session load snapshot: {error}"))
                })?;
            let Some((start, end)) = missing_older_range(&state, &built, window.is_some()) else {
                break built;
            };
            if stale || !state.has_data() && state.tip() == 0 && sync.is_err() {
                return Err(transfer_failed(
                    "the requested history is not available locally and the owner did not respond"
                        .into(),
                ));
            }
            // A window already in the local journal is served even with no
            // budget left; only a new transfer needs time.
            if tokio::time::Instant::now() >= deadline {
                return Err(transfer_failed("history transfer timed out".into()));
            }
            let session_ref = {
                let registry = self.registry.lock().await;
                registry.get(session_id).cloned()
            };
            let Some(session_ref) = session_ref else {
                return Err(transfer_failed("session is no longer attached".into()));
            };
            let fetch = crate::event_backfill::RemoteSync::new(
                sink.clone(),
                session_ref,
                session_id,
                &bookmark.node_id,
                &bookmark.peer_label,
            );
            match tokio::time::timeout_at(deadline, fetch.ensure_covered(start, end)).await {
                Ok(Ok(())) => {}
                Ok(Err(AgentError::MeshAccessDenied)) => {
                    state.note_history_denial();
                    return Err(AgentError::MeshAccessDenied.into());
                }
                Ok(Err(error)) => return Err(transfer_failed(error.to_string())),
                Err(_) => return Err(transfer_failed("history transfer timed out".into())),
            }
        };
        if stale && !state.has_data() {
            return Err(transfer_failed(
                "the owner did not respond and no history is available locally".into(),
            ));
        }
        // Older history may still be filling: whole-session state covers only
        // what is local so far.
        if window.is_some()
            && state.tip() > 0
            && !state.is_covered(1, state.tip())
            && let Some(summary) = snapshot.summary.as_mut()
        {
            summary.usage.partial = true;
            snapshot.accounting.mark_untransferred_history();
        }
        // Structured prompt blocks of the returned events, from the owner
        // only while it is reachable. They are attached after the window is
        // cut, so they never count toward its `maxBytes` budget.
        if !stale {
            let prompts = self
                .remote_prompt_records_for(
                    session_id,
                    &snapshot.audit.events,
                    deadline.max(tokio::time::Instant::now() + REMOTE_PROMPT_FETCH_MIN_BUDGET),
                )
                .await?;
            querymt_agent_kernel::session::load_snapshot::merge_prompt_records(
                snapshot.user_prompts.get_or_insert_with(Vec::new),
                prompts,
            );
        }
        if state.history_denied() {
            return Err(AgentError::MeshAccessDenied.into());
        }
        if stale {
            match snapshot.history.as_mut() {
                Some(history) => history.stale = Some(true),
                None => {
                    snapshot.history =
                        Some(querymt_agent_kernel::session::history_window::HistoryInfo {
                            complete: true,
                            before: None,
                            stale: Some(true),
                        })
                }
            }
        }
        let value = serde_json::to_value(snapshot).map_err(|error| internal(error.to_string()))?;
        probe.log_finished("remote_attach", session_id, &value);
        Ok(value)
    }

    async fn remote_session_config_options(
        &self,
        session_id: &str,
        connected: Option<super::remote_connect::ConnectedRemoteSession>,
        windowed: bool,
    ) -> Result<Vec<SessionConfigOption>, Error> {
        use querymt_agent_kernel::agent::handle::session_operation::{
            ReplayRule, SessionOperation, SessionOperationError,
        };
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
        Ok(self.remote_config_options(&state))
    }

    fn load_remote_session<'a>(
        &'a self,
        session_id: &'a str,
        owner: querymt_agent_kernel::extension::RemoteSessionOwner,
        window: Option<querymt_agent_kernel::session::history_window::LoadWindow>,
    ) -> futures_util::future::BoxFuture<'a, Result<LoadSessionResponse, Error>> {
        use crate::handle::remote_connect::{RemoteConnectOptions, RemoteConnectReason};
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
                .map_err(|error| {
                    crate::handle::remote_sessions::with_error_session_id(error, session_id)
                })?;
            // The first attach to a discovered owner recorded the bookmark.
            let bookmark = match owner {
                querymt_agent_kernel::extension::RemoteSessionOwner::Bookmarked(bookmark) => {
                    bookmark
                }
                querymt_agent_kernel::extension::RemoteSessionOwner::Discovered { .. } => self
                    .config
                    .provider
                    .history_store()
                    .get_remote_session_bookmark(session_id)
                    .await
                    .map_err(|error| Error::internal_error().data(error.to_string()))?
                    .ok_or_else(|| {
                        Error::internal_error().data(serde_json::json!({
                            "message": "Opened remote session has no bookmark",
                            "sessionId": session_id,
                        }))
                    })?,
            };
            let mut meta = serde_json::Map::new();
            meta.insert(
                querymt_agent_protocol_types::names::SESSION_LOAD_SNAPSHOT_RESPONSE_KEY.into(),
                opened.snapshot,
            );
            meta.insert("location".into(), serde_json::json!("remote"));
            meta.insert("nodeId".into(), serde_json::json!(bookmark.node_id));
            meta.insert("nodeLabel".into(), serde_json::json!(bookmark.peer_label));
            meta.insert("cwd".into(), serde_json::json!(bookmark.cwd));
            meta.insert("title".into(), serde_json::json!(bookmark.title));
            // Next to the session access state the app reads under `querymt`.
            let attachment = crate::handle::remote_session_load::RemoteAttachmentMeta::new(
                opened.attachment,
                bookmark.node_id.clone(),
                (!bookmark.peer_label.is_empty()).then(|| bookmark.peer_label.clone()),
            );
            match serde_json::to_value(attachment) {
                Ok(value) => {
                    meta.entry(querymt_agent_core::meta::QUERYMT_META_NAMESPACE)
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
}

/// A remote session opened by [`AgentRuntime::open_remote_session`].
pub(crate) struct OpenedRemoteSession {
    /// The load snapshot (`querymt/sessionLoadSnapshot.v1`).
    pub(crate) snapshot: serde_json::Value,
    /// The owner's profile binding; `None` when the owner did not answer.
    pub(crate) profile: Option<Option<crate::RemoteSessionProfile>>,
    /// The owner's configuration; empty when it was unavailable.
    pub(crate) config_options: Vec<querymt_agent_core::protocol::SessionConfigOption>,
    /// Whether the owner's attachment is installed.
    pub(crate) attachment: RemoteAttachment,
}

/// Whether a loaded remote session is attached to its owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteAttachment {
    Attached,
    /// The owner did not answer and the local copy was served.
    Detached {
        reason: DetachReason,
        /// How long the agent refuses connects to the session, when it is
        /// cooling down after failed connects.
        retry_after: Option<std::time::Duration>,
    },
}

impl RemoteAttachment {
    pub(crate) fn is_attached(&self) -> bool {
        matches!(self, Self::Attached)
    }
}

/// Why a loaded remote session is detached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetachReason {
    OwnerUnreachable,
}

/// `_meta.querymt.remoteAttachment` of a `session/load` response.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteAttachmentMeta {
    state: AttachmentState,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<DetachReasonMeta>,
    node_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_after_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum AttachmentState {
    Attached,
    Detached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum DetachReasonMeta {
    OwnerUnreachable,
}

impl RemoteAttachmentMeta {
    pub(crate) fn new(
        attachment: RemoteAttachment,
        node_id: impl Into<String>,
        node_label: Option<String>,
    ) -> Self {
        let (state, reason, retry_after_ms) = match attachment {
            RemoteAttachment::Attached => (AttachmentState::Attached, None, None),
            RemoteAttachment::Detached {
                reason: DetachReason::OwnerUnreachable,
                retry_after,
            } => (
                AttachmentState::Detached,
                Some(DetachReasonMeta::OwnerUnreachable),
                retry_after.map(|wait| u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)),
            ),
        };
        Self {
            state,
            reason,
            node_id: node_id.into(),
            node_label,
            retry_after_ms,
        }
    }
}

/// A reference to a mesh node's node manager.
pub(crate) type NodeManagerRef = kameo::actor::RemoteActorRef<crate::RemoteNodeManager>;

/// Snapshot, profile and configuration of a loaded remote session.
type OpenedRemoteLoad = (
    serde_json::Value,
    Option<Option<crate::RemoteSessionProfile>>,
    Vec<querymt_agent_core::protocol::SessionConfigOption>,
);

/// Why loading a connected remote session failed.
#[derive(Debug)]
pub(crate) enum RemoteLoadError {
    /// Replacing a dead attachment failed; handled like a failed connect.
    Connect(super::remote_connect::RemoteSessionConnectError),
    /// The load failed for another reason.
    Failed(agent_client_protocol::Error),
}

const DEFAULT_REMOTE_TRANSFER_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

/// Prompt records are small; even a load whose history budget is spent may
/// spend this long fetching the window's missing prompt blocks.
const REMOTE_PROMPT_FETCH_MIN_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

/// Total budget for one load's remote history transfer, aligned with the
/// 60 s history reply timeout; overridable for operators.
pub(crate) fn remote_transfer_budget() -> std::time::Duration {
    std::env::var("QUERYMT_REMOTE_TRANSFER_BUDGET_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .map(std::time::Duration::from_millis)
        .unwrap_or(DEFAULT_REMOTE_TRANSFER_BUDGET)
}

/// The `source_seq` range that must be transferred before the snapshot is
/// valid, if any: a window must not span an uncovered gap nor claim to start
/// the history while older events are not local.
fn missing_older_range(
    state: &querymt_agent_kernel::session::remote_sync::RemoteSyncState,
    snapshot: &querymt_agent_kernel::session::SessionLoadSnapshot,
    windowed: bool,
) -> Option<(i64, i64)> {
    let tip = state.tip();
    if tip <= 0 {
        return None;
    }
    if !windowed {
        return (!state.is_covered(1, tip)).then_some((1, tip));
    }
    let coverage = state.coverage();
    let &(top_start, _) = coverage.ranges().last()?;
    if top_start <= 1 {
        return None;
    }
    let first = snapshot.audit.events.first().map(|event| event.seq);
    let reached_top = match (&snapshot.history, first) {
        (Some(history), _) if history.complete => true,
        (_, Some(seq)) => seq <= top_start,
        (_, None) => true,
    };
    reached_top.then(|| {
        let start = (top_start - crate::event_backfill::WINDOW_CHUNK_EVENTS as i64).max(1);
        (start, top_start - 1)
    })
}

/// Run the load-time requests of a connected remote session concurrently.
///
/// Only the snapshot can fail the load. The profile lookup is already
/// best-effort, and a failed configuration request yields an empty default
/// (logged). Total latency is the slowest request, not their sum.
pub(crate) async fn join_remote_load_requests<T, E, P, C, Sf, Pf, Cf>(
    session_id: &str,
    snapshot: Sf,
    profile: Pf,
    config: Cf,
) -> Result<(T, P, C), E>
where
    Sf: std::future::Future<Output = Result<T, E>>,
    Pf: std::future::Future<Output = P>,
    Cf: std::future::Future<Output = Result<C, agent_client_protocol::Error>>,
    C: Default,
{
    let (snapshot, profile, config) = tokio::join!(snapshot, profile, config);
    let config = config.unwrap_or_else(|error| {
        tracing::warn!(session_id, error = %error, "remote configuration unavailable during load");
        C::default()
    });
    Ok((snapshot?, profile, config))
}

#[cfg(test)]
mod join_tests {
    use super::join_remote_load_requests;
    use agent_client_protocol::Error;
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn slow_profile_bounds_the_load_not_the_sum() {
        let start = tokio::time::Instant::now();
        let (snapshot, profile, config) = join_remote_load_requests(
            "s",
            async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok::<_, Error>(1)
            },
            async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Some("profile")
            },
            async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok::<_, Error>(vec![7])
            },
        )
        .await
        .unwrap();
        assert_eq!((snapshot, profile, config), (1, Some("profile"), vec![7]));
        assert_eq!(start.elapsed(), Duration::from_secs(3));
    }

    #[tokio::test(start_paused = true)]
    async fn config_failure_still_loads_without_options() {
        let (snapshot, _, config) = join_remote_load_requests(
            "s",
            async { Ok::<_, Error>(1) },
            async { None::<()> },
            async { Err::<Vec<u8>, _>(Error::internal_error()) },
        )
        .await
        .unwrap();
        assert_eq!(snapshot, 1);
        assert!(config.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn snapshot_failure_fails_the_load() {
        let result = join_remote_load_requests(
            "s",
            async { Err::<u8, _>(Error::internal_error()) },
            async { None::<()> },
            async { Ok::<Vec<u8>, Error>(Vec::new()) },
        )
        .await;
        assert!(result.is_err());
    }
}

#[cfg(test)]
mod remote_attachment_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn remote_attachment_meta_omits_empty_fields() {
        let attached = RemoteAttachmentMeta::new(RemoteAttachment::Attached, "12D3KooWabc", None);
        assert_eq!(
            serde_json::to_value(attached).unwrap(),
            serde_json::json!({ "state": "attached", "nodeId": "12D3KooWabc" })
        );

        let detached = RemoteAttachmentMeta::new(
            RemoteAttachment::Detached {
                reason: DetachReason::OwnerUnreachable,
                retry_after: Some(Duration::from_millis(1_500)),
            },
            "12D3KooWabc",
            Some("nas".into()),
        );
        assert_eq!(
            serde_json::to_value(detached).unwrap(),
            serde_json::json!({
                "state": "detached",
                "reason": "owner_unreachable",
                "nodeId": "12D3KooWabc",
                "nodeLabel": "nas",
                "retryAfterMs": 1500,
            })
        );

        let no_wait = RemoteAttachmentMeta::new(
            RemoteAttachment::Detached {
                reason: DetachReason::OwnerUnreachable,
                retry_after: None,
            },
            "n",
            None,
        );
        let value = serde_json::to_value(no_wait).unwrap();
        assert!(value.get("retryAfterMs").is_none() && value.get("nodeLabel").is_none());
    }
}
