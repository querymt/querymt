use super::*;
use crate::agent::undo::UndoError;
use crate::error::AgentError;
use futures_util::future::BoxFuture;
#[cfg(feature = "remote")]
use querymt_remote::RemoteTransportFailure;
use tracing::Instrument;

/// Replay safety feeds the recovery of a stale attachment, which only exists
/// with the `remote` feature.
#[cfg_attr(not(feature = "remote"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionOperationSafety {
    Idempotent,
    IdempotentWithKey,
    NonIdempotent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionOperation {
    LegacyPrompt,
    SubmitInput {
        has_key: bool,
    },
    DiscardQueuedInput,
    Cancel,
    SetMode,
    SetModel,
    SetReasoningEffort,
    SetLlmConfig,
    Undo,
    Redo,
    /// A read of the session (load, resume, history, configuration). Only
    /// the remote load paths use it.
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    Read,
}

impl SessionOperation {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::LegacyPrompt => "legacy_prompt",
            Self::SubmitInput { .. } => "submit_input",
            Self::DiscardQueuedInput => "discard_queued_input",
            Self::Cancel => "cancel",
            Self::SetMode => "set_mode",
            Self::SetModel => "set_model",
            Self::SetReasoningEffort => "set_reasoning_effort",
            Self::SetLlmConfig => "set_llm_config",
            Self::Undo => "undo",
            Self::Redo => "redo",
        }
    }

    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    pub(crate) fn safety(self) -> SessionOperationSafety {
        match self {
            Self::DiscardQueuedInput | Self::Read => SessionOperationSafety::Idempotent,
            Self::SubmitInput { has_key: true } => SessionOperationSafety::IdempotentWithKey,
            Self::LegacyPrompt
            | Self::SubmitInput { has_key: false }
            | Self::Cancel
            | Self::SetMode
            | Self::SetModel
            | Self::SetReasoningEffort
            | Self::SetLlmConfig
            | Self::Undo
            | Self::Redo => SessionOperationSafety::NonIdempotent,
        }
    }

    #[cfg(feature = "remote")]
    fn can_retry_after_recovery(self, failure: &RemoteTransportFailure, same_actor: bool) -> bool {
        self.can_retry(failure)
            && (failure.proven_not_delivered()
                || self.safety() == SessionOperationSafety::Idempotent
                || same_actor)
    }

    #[cfg(feature = "remote")]
    fn can_retry(self, failure: &RemoteTransportFailure) -> bool {
        failure.is_retryable_kind()
            && (matches!(
                self.safety(),
                SessionOperationSafety::Idempotent | SessionOperationSafety::IdempotentWithKey
            ) || failure.proven_not_delivered())
    }
}

/// Whether a request that failed through a replaced attachment is repeated.
#[cfg(feature = "remote")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplayRule {
    /// Loads and reads: always repeated once on the replacement.
    Always,
    /// Operations: repeated when [`SessionOperation::can_retry_after_recovery`]
    /// allows it; otherwise the outcome is reported as unknown.
    PerOperation,
}

#[derive(Clone)]
pub(crate) struct ResolvedSession {
    pub(crate) session_ref: SessionActorRef,
    #[cfg_attr(not(feature = "remote"), allow(dead_code))]
    pub(crate) attachment_id: Option<u64>,
    /// The connection result of a remote attachment: how it was obtained and
    /// the durable bookmark. `None` for a local session.
    #[cfg(feature = "remote")]
    pub(crate) connected: Option<remote_connect::ConnectedRemoteSession>,
}

#[cfg(feature = "remote")]
impl ResolvedSession {
    fn from_connected(connected: remote_connect::ConnectedRemoteSession) -> Self {
        Self {
            session_ref: connected.session_ref.clone(),
            attachment_id: Some(connected.attachment_id),
            connected: Some(connected),
        }
    }
}

#[derive(Debug)]
pub(crate) enum SessionOperationError {
    NotFound {
        session_id: String,
    },
    LocationConflict {
        session_id: String,
    },
    Storage {
        session_id: String,
        message: String,
    },
    /// A local session is stored but has no live actor ("unknown session").
    /// The registry lookup's invalid-params error is reported unchanged.
    NotLoaded(Error),
    /// A local session's binding could not be resolved (for example a
    /// profile that fails to load or an unknown delegate). The binding
    /// lookup's own error is reported unchanged, keeping its class.
    Local(Error),
    /// The session is hosted on another node, which this build cannot reach.
    #[cfg(not(feature = "remote"))]
    RemoteUnsupported {
        session_id: String,
    },
    #[cfg(feature = "remote")]
    Connect(remote_connect::RemoteSessionConnectError),
    Failed(AgentError),
    #[cfg(feature = "remote")]
    OutcomeUnknown {
        session_id: String,
        operation: SessionOperation,
        failure: RemoteTransportFailure,
    },
}

impl SessionOperationError {
    #[cfg(feature = "remote")]
    fn after_retry(
        session_id: &str,
        operation: SessionOperation,
        first_failure: &RemoteTransportFailure,
        error: AgentError,
    ) -> Self {
        match error.transport_failure() {
            Some(retry_failure)
                if !retry_failure.proven_not_delivered()
                    || !first_failure.proven_not_delivered() =>
            {
                Self::OutcomeUnknown {
                    session_id: session_id.to_owned(),
                    operation,
                    failure: if first_failure.proven_not_delivered() {
                        retry_failure.clone()
                    } else {
                        first_failure.clone()
                    },
                }
            }
            _ => Self::Failed(error),
        }
    }

    /// Whether the session is unknown here: neither stored nor bookmarked
    /// (`NotFound`), or stored but without a live actor (`NotLoaded`). A
    /// failure to resolve the session's binding is not.
    pub(crate) fn is_unknown_session(&self) -> bool {
        matches!(self, Self::NotFound { .. } | Self::NotLoaded(_))
    }

    /// Whether the local session's binding could not be resolved.
    pub(crate) fn is_binding_failure(&self) -> bool {
        matches!(self, Self::Local(_))
    }

    /// The undo/redo view of this failure: the owner's own refusals and
    /// transport failures keep their [`UndoError`] class, everything else is
    /// reported with the message the caller would have got from the registry
    /// lookup ("Session not found") or from the failed step.
    pub(crate) fn into_undo_error(self, session_id: &str) -> UndoError {
        match self {
            Self::NotFound { .. } | Self::NotLoaded(_) => {
                UndoError::Other(format!("Session not found: {session_id}"))
            }
            Self::Local(error) => UndoError::Other(error.to_string()),
            Self::LocationConflict { .. } => UndoError::Other(format!(
                "Session ID exists both locally and remotely: {session_id}"
            )),
            Self::Storage { message, .. } => UndoError::Store(message),
            #[cfg(not(feature = "remote"))]
            Self::RemoteUnsupported { .. } => {
                UndoError::Other("remote sessions require the remote feature".to_string())
            }
            #[cfg(feature = "remote")]
            Self::Connect(error) => UndoError::Other(error.to_string()),
            Self::Failed(AgentError::MeshAccessDenied) => UndoError::AccessDenied,
            Self::Failed(AgentError::RemoteTransport(failure)) => UndoError::Transport(failure),
            Self::Failed(error) => UndoError::Other(error.to_string()),
            #[cfg(feature = "remote")]
            Self::OutcomeUnknown { failure, .. } => UndoError::Transport(failure),
        }
    }

    pub(crate) fn into_acp_error(self) -> Error {
        match self {
            #[cfg(feature = "remote")]
            Self::Connect(error) => error.to_acp_error(),
            Self::Failed(error) => Error::from(error),
            Self::NotLoaded(error) | Self::Local(error) => error,
            #[cfg(not(feature = "remote"))]
            Self::RemoteUnsupported { session_id } => {
                Error::invalid_params().data(serde_json::json!({
                    "category": "session_operation",
                    "code": "remote_unsupported",
                    "session_id": session_id,
                    "message": "remote sessions require the remote feature",
                }))
            }
            Self::NotFound { session_id } => Error::invalid_params().data(serde_json::json!({
                "category": "session_operation",
                "code": "session_not_found",
                "session_id": session_id,
            })),
            Self::LocationConflict { session_id } => {
                Error::invalid_params().data(serde_json::json!({
                    "category": "session_operation",
                    "code": "session_location_conflict",
                    "session_id": session_id,
                }))
            }
            Self::Storage {
                session_id,
                message,
            } => Error::internal_error().data(serde_json::json!({
                "category": "session_operation",
                "code": "session_resolution_failed",
                "session_id": session_id,
                "message": message,
            })),
            #[cfg(feature = "remote")]
            Self::OutcomeUnknown {
                session_id,
                operation,
                failure,
            } => Error::internal_error().data(serde_json::json!({
                "category": "session_operation",
                "code": "submission_outcome_unknown",
                "session_id": session_id,
                "operation": operation.as_str(),
                "transport_kind": failure.kind.as_str(),
                "transport_delivery": failure.delivery.as_str(),
                "message": failure.message,
            })),
        }
    }
}

impl LocalAgentHandle {
    /// This node's mesh id, or `None` when the agent is not on a mesh (always
    /// the case in a build without the `remote` feature).
    pub(crate) fn local_mesh_node_id(&self) -> Option<String> {
        #[cfg(feature = "remote")]
        {
            self.mesh()
                .map(|mesh| crate::agent::remote::NodeId::from_peer_id(*mesh.peer_id()).to_string())
        }
        #[cfg(not(feature = "remote"))]
        {
            None
        }
    }

    /// Whether `session_id` is hosted on another node: an attachment to its
    /// owner is installed, or it is bookmarked as remote with no attachment
    /// (its owner was unreachable when it was opened). Always `false` without
    /// the `remote` feature. A session that is both local and bookmarked is a
    /// conflict, not a remote session.
    pub(crate) async fn is_remote_session(&self, session_id: &str) -> bool {
        #[cfg(feature = "remote")]
        {
            if matches!(
                self.local_session_ref(session_id).await,
                Ok(session_ref) if session_ref.is_remote()
            ) {
                return true;
            }
            matches!(self.remote_owner_bookmark(session_id).await, Ok(Some(_)))
        }
        #[cfg(not(feature = "remote"))]
        {
            let _ = session_id;
            false
        }
    }

    pub(crate) async fn session_ref_for_operation(
        &self,
        session_id: &str,
        operation: SessionOperation,
    ) -> Result<ResolvedSession, SessionOperationError> {
        let span = tracing::info_span!(
            "remote.session.operation",
            session_id,
            operation = operation.as_str(),
            attachment_id = tracing::field::Empty,
        );
        async move {
            let store = self.config.provider.history_store();
            use crate::session::location::{SessionLocation, resolve_session_location};
            let location = resolve_session_location(store.as_ref(), session_id)
                .await
                .map_err(|error| SessionOperationError::Storage {
                    session_id: session_id.to_string(),
                    message: error.to_string(),
                })?;
            match location {
                SessionLocation::Conflict { .. } => Err(SessionOperationError::LocationConflict {
                    session_id: session_id.to_string(),
                }),
                SessionLocation::Local => {
                    use super::session_control::LocalSessionLookup;
                    match self
                        .lookup_local_session(session_id)
                        .await
                        .map_err(SessionOperationError::Local)?
                    {
                        LocalSessionLookup::Live(session_ref) => Ok(ResolvedSession {
                            session_ref,
                            attachment_id: None,
                            #[cfg(feature = "remote")]
                            connected: None,
                        }),
                        LocalSessionLookup::NotLoaded(error) => {
                            Err(SessionOperationError::NotLoaded(error))
                        }
                    }
                }
                #[cfg(not(feature = "remote"))]
                SessionLocation::Remote { .. } => Err(SessionOperationError::RemoteUnsupported {
                    session_id: session_id.to_string(),
                }),
                #[cfg(feature = "remote")]
                SessionLocation::Remote { bookmark } => {
                    let installed = {
                        let registry = self.registry.lock().await;
                        registry.remote_attachment(session_id)
                    };
                    // An attachment whose connection to the owner was lost is
                    // verified by the connect coordinator before use.
                    if let Some(snapshot) = installed.filter(|snapshot| !snapshot.unverified) {
                        tracing::Span::current().record("attachment_id", snapshot.attachment_id);
                        return Ok(ResolvedSession::from_connected(
                            remote_connect::ConnectedRemoteSession {
                                session_ref: snapshot.session_ref,
                                attachment_id: snapshot.attachment_id,
                                bookmark: Some(bookmark),
                                outcome: remote_connect::RemoteConnectOutcome::Reused,
                            },
                        ));
                    }
                    self.connect_remote_session(
                        session_id,
                        remote_connect::RemoteConnectOptions {
                            node_hint: Some(&bookmark.node_id),
                            peer_label: None,
                            preferred_scope: None,
                            reason: remote_connect::RemoteConnectReason::OperationRecovery,
                            replace: remote_connect::RemoteReplacePolicy::ReuseIfPresent,
                            handoff: None,
                            windowed: false,
                            fork_origin: None,
                        },
                    )
                    .await
                    .map(|connected| {
                        tracing::Span::current().record("attachment_id", connected.attachment_id);
                        ResolvedSession::from_connected(connected)
                    })
                    .map_err(SessionOperationError::Connect)
                }
                // Not in the store: a live local actor still counts (a session
                // registered without a stored row), anything else is unknown.
                SessionLocation::NotFound => match self.local_session_ref(session_id).await {
                    Ok(session_ref) => Ok(ResolvedSession {
                        session_ref,
                        attachment_id: None,
                        #[cfg(feature = "remote")]
                        connected: None,
                    }),
                    Err(_) => Err(SessionOperationError::NotFound {
                        session_id: session_id.to_string(),
                    }),
                },
            }
        }
        .instrument(span)
        .await
    }

    /// Run `call` through the session's attachment: the one engine that
    /// recovers a stale attachment (design D3).
    ///
    /// The attachment comes from `initial` when the caller has just connected
    /// it, otherwise from [`Self::session_ref_for_operation`]. When `call`
    /// fails with a transport failure that a new attachment may fix, the
    /// attachment is replaced once and `call` repeated once on the
    /// replacement if `replay` allows it. A second failure is returned. Returns
    /// the value and the attachment it was obtained through.
    #[cfg(feature = "remote")]
    pub(crate) async fn with_remote_attachment<T, F, Fut>(
        &self,
        session_id: &str,
        operation: SessionOperation,
        replay: ReplayRule,
        windowed: bool,
        initial: Option<remote_connect::ConnectedRemoteSession>,
        call: F,
    ) -> Result<(T, ResolvedSession), SessionOperationError>
    where
        F: FnMut(ResolvedSession) -> Fut,
        Fut: std::future::Future<Output = Result<T, AgentError>>,
    {
        self.with_remote_attachment_until(
            session_id, operation, replay, windowed, initial, None, call,
        )
        .await
    }

    /// [`Self::with_remote_attachment`] under an absolute `deadline` that also
    /// bounds the replacement of a stale attachment (waiting for the connect
    /// gate included), so a caller with its own budget does not spend a second
    /// one on recovery. A replacement that runs out of time fails as a connect
    /// timeout.
    #[cfg(feature = "remote")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn with_remote_attachment_until<T, F, Fut>(
        &self,
        session_id: &str,
        operation: SessionOperation,
        replay: ReplayRule,
        windowed: bool,
        initial: Option<remote_connect::ConnectedRemoteSession>,
        deadline: Option<tokio::time::Instant>,
        mut call: F,
    ) -> Result<(T, ResolvedSession), SessionOperationError>
    where
        F: FnMut(ResolvedSession) -> Fut,
        Fut: std::future::Future<Output = Result<T, AgentError>>,
    {
        let resolved = match initial {
            Some(connected) => ResolvedSession::from_connected(connected),
            None => {
                self.session_ref_for_operation(session_id, operation)
                    .await?
            }
        };
        let error = match call(resolved.clone()).await {
            Ok(value) => return Ok((value, resolved)),
            Err(error) => error,
        };
        let Some(failure) = error.transport_failure().cloned() else {
            return Err(SessionOperationError::Failed(error));
        };
        let Some(attachment_id) = resolved.attachment_id else {
            return Err(SessionOperationError::Failed(error));
        };
        if !failure.is_retryable_kind() {
            return Err(SessionOperationError::Failed(error));
        }

        // §17/§18: invalidation → single-flight recovery → retry decision is
        // one observable unit. `retry_decision` records whether the request
        // was replayed once, refused replay (outcome unknown), or the recovery
        // itself failed.
        let retry_span = tracing::info_span!(
            "remote.session.operation.retry",
            session_id,
            operation = operation.as_str(),
            failure_kind = failure.kind.as_str(),
            delivery = failure.delivery.as_str(),
            previous_attachment_id = attachment_id,
            recovered_attachment_id = tracing::field::Empty,
            retry_decision = tracing::field::Empty,
        );
        async move {
            log::info!(
                "remote session {session_id} {}: attachment_id={attachment_id} failed ({error}); \
                 replacing it",
                operation.as_str(),
            );
            let recovered = self
                .replace_failed_remote_attachment(
                    session_id,
                    attachment_id,
                    resolved.session_ref.remote_node_id(),
                    windowed,
                    deadline,
                )
                .await
                .map_err(|error| {
                    tracing::Span::current().record("retry_decision", "recovery_failed");
                    if replay == ReplayRule::PerOperation && !failure.proven_not_delivered() {
                        SessionOperationError::OutcomeUnknown {
                            session_id: session_id.to_owned(),
                            operation,
                            failure: failure.clone(),
                        }
                    } else {
                        SessionOperationError::Connect(error)
                    }
                })?;

            // Only ambiguous keyed submissions depend on an actor-local receipt.
            let same_remote_actor = match (&resolved.session_ref, &recovered.session_ref) {
                (SessionActorRef::Remote(failed), SessionActorRef::Remote(recovered)) => {
                    failed.actor_ref.id().peer_id() == recovered.actor_ref.id().peer_id()
                        && failed.actor_ref.id().sequence_id()
                            == recovered.actor_ref.id().sequence_id()
                        && failed.remote_node_id == recovered.remote_node_id
                }
                _ => false,
            };
            if replay == ReplayRule::PerOperation
                && !operation.can_retry_after_recovery(&failure, same_remote_actor)
            {
                tracing::Span::current().record("retry_decision", "outcome_unknown_no_replay");
                log::warn!(
                    "remote session operation not replayed (session_id={}, operation={}, attachment_id={}, failure_kind={}, delivery={})",
                    session_id,
                    operation.as_str(),
                    attachment_id,
                    failure.kind.as_str(),
                    failure.delivery.as_str(),
                );
                return Err(SessionOperationError::OutcomeUnknown {
                    session_id: session_id.to_string(),
                    operation,
                    failure,
                });
            }

            tracing::Span::current().record("recovered_attachment_id", recovered.attachment_id);
            tracing::Span::current().record("retry_decision", "replayed_once");
            tracing::info!(
                session_id,
                operation = operation.as_str(),
                previous_attachment_id = attachment_id,
                attachment_id = recovered.attachment_id,
                "retrying remote session request once after recovery"
            );
            // `recovered` may itself be `Reused` when another caller installed a
            // newer generation meanwhile; the call is not repeated a second time.
            let recovered = ResolvedSession::from_connected(recovered);
            match call(recovered.clone()).await {
                Ok(value) => Ok((value, recovered)),
                Err(error) if replay == ReplayRule::Always => {
                    Err(SessionOperationError::Failed(error))
                }
                Err(error) => Err(SessionOperationError::after_retry(
                    session_id, operation, &failure, error,
                )),
            }
        }
        .instrument(retry_span)
        .await
    }

    /// The shared path of a session operation, built in every configuration:
    /// resolves the session (a remote bookmark is connected on demand) and
    /// runs `invoke` on its actor. With the `remote` feature it is
    /// [`Self::with_remote_attachment`] and decides replay per operation;
    /// without it a remote bookmark is reported as unsupported and `invoke`
    /// runs once on a local session.
    ///
    /// `invoke` returns a boxed future rather than being an `AsyncFnMut`: the
    /// callers are `SendAgent` methods under `#[async_trait]`, whose futures
    /// must be `Send`, and on stable Rust an `AsyncFnMut` bound cannot require
    /// that of the future it returns.
    pub(crate) async fn execute_session_operation<T, F>(
        &self,
        session_id: &str,
        operation: SessionOperation,
        invoke: F,
    ) -> Result<T, SessionOperationError>
    where
        F: for<'a> FnMut(&'a SessionActorRef) -> BoxFuture<'a, Result<T, AgentError>> + Send,
    {
        #[cfg(feature = "remote")]
        {
            // The engine's closure owns what it runs on, while `invoke` borrows
            // its session reference: the borrow lives inside the future, and
            // `invoke` is shared through a lock held only while the future is
            // built.
            let invoke = std::sync::Mutex::new(invoke);
            let invoke = &invoke;
            self.with_remote_attachment(
                session_id,
                operation,
                ReplayRule::PerOperation,
                false,
                None,
                move |resolved: ResolvedSession| async move {
                    let session_ref = resolved.session_ref;
                    let call = invoke.lock().expect("invoke lock poisoned")(&session_ref);
                    call.await
                },
            )
            .await
            .map(|(value, _)| value)
        }
        #[cfg(not(feature = "remote"))]
        {
            let mut invoke = invoke;
            let resolved = self
                .session_ref_for_operation(session_id, operation)
                .await?;
            invoke(&resolved.session_ref)
                .await
                .map_err(SessionOperationError::Failed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::agent_config_builder::AgentConfigBuilder;
    use crate::agent::core::{SessionRuntime, ToolPolicy};
    use crate::agent::session_actor::SessionActor;
    use crate::session::backend::StorageBackend;
    use crate::session::sqlite_storage::SqliteStorage;
    use crate::session::store::RemoteSessionBookmark;
    use crate::test_utils::{
        MockLlmProvider, SharedLlmProvider, TestProviderFactory, mock_plugin_registry,
    };
    use kameo::actor::Spawn;
    use querymt::LLMParams;
    #[cfg(feature = "remote")]
    use querymt_remote::{DeliveryCertainty, RemoteTransportFailureKind};
    use std::sync::Arc;

    #[cfg(feature = "remote")]
    fn failure(
        kind: RemoteTransportFailureKind,
        delivery: DeliveryCertainty,
    ) -> RemoteTransportFailure {
        RemoteTransportFailure::new(kind, delivery, "test")
    }

    async fn handle_with_real_storage() -> (LocalAgentHandle, Arc<SqliteStorage>, tempfile::TempDir)
    {
        let provider = Arc::new(tokio::sync::Mutex::new(MockLlmProvider::new()));
        let shared = SharedLlmProvider {
            inner: provider,
            tools: vec![].into_boxed_slice(),
        };
        let factory = Arc::new(TestProviderFactory::new(shared));
        let (plugin_registry, temp_dir) = mock_plugin_registry(factory).expect("plugin registry");
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("storage"),
        );
        let config = Arc::new(
            AgentConfigBuilder::new(
                Arc::new(plugin_registry),
                storage.clone(),
                LLMParams::new().provider("mock").model("mock-model"),
            )
            .with_tool_policy(ToolPolicy::ProviderOnly)
            .build(),
        );
        (LocalAgentHandle::from_config(config), storage, temp_dir)
    }

    fn bookmark(session_id: &str) -> RemoteSessionBookmark {
        RemoteSessionBookmark {
            session_id: session_id.to_string(),
            node_id: "node-offline".to_string(),
            peer_label: "offline".to_string(),
            cwd: None,
            created_at: 1,
            title: None,
            fork_origin: None,
        }
    }

    #[cfg(feature = "remote")]
    #[test]
    fn retry_after_actor_replacement_requires_receipt_only_for_ambiguous_keyed_input() {
        let unknown = failure(
            RemoteTransportFailureKind::ReplyTimeout,
            DeliveryCertainty::Unknown,
        );
        let not_delivered = failure(
            RemoteTransportFailureKind::ActorUnavailable,
            DeliveryCertainty::NotDelivered,
        );
        assert!(SessionOperation::DiscardQueuedInput.can_retry_after_recovery(&unknown, false));
        assert!(SessionOperation::LegacyPrompt.can_retry_after_recovery(&not_delivered, false));
        assert!(
            SessionOperation::SubmitInput { has_key: true }
                .can_retry_after_recovery(&not_delivered, false)
        );
        assert!(
            !SessionOperation::SubmitInput { has_key: true }
                .can_retry_after_recovery(&unknown, false)
        );
        assert!(
            SessionOperation::SubmitInput { has_key: true }
                .can_retry_after_recovery(&unknown, true)
        );
        assert!(!SessionOperation::LegacyPrompt.can_retry_after_recovery(&unknown, true));
    }

    #[cfg(feature = "remote")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_recovery_retries_idempotent_operation_after_actor_replacement() {
        assert_actor_replacement_retry(
            SessionOperation::DiscardQueuedInput,
            DeliveryCertainty::Unknown,
            true,
        )
        .await;
    }

    #[cfg(feature = "remote")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_recovery_retries_not_delivered_operation_after_actor_replacement() {
        assert_actor_replacement_retry(
            SessionOperation::LegacyPrompt,
            DeliveryCertainty::NotDelivered,
            true,
        )
        .await;
    }

    #[cfg(feature = "remote")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_recovery_does_not_replay_ambiguous_input_after_actor_replacement() {
        assert_actor_replacement_retry(
            SessionOperation::SubmitInput { has_key: true },
            DeliveryCertainty::Unknown,
            false,
        )
        .await;
    }

    #[cfg(feature = "remote")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_recovery_repeated_actor_replacements_do_not_stall_idle_mesh() {
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            for _ in 0..3 {
                assert_actor_replacement_retry(
                    SessionOperation::DiscardQueuedInput,
                    DeliveryCertainty::Unknown,
                    true,
                )
                .await;
                assert_actor_replacement_retry(
                    SessionOperation::LegacyPrompt,
                    DeliveryCertainty::NotDelivered,
                    true,
                )
                .await;
                assert_actor_replacement_retry(
                    SessionOperation::SubmitInput { has_key: true },
                    DeliveryCertainty::Unknown,
                    false,
                )
                .await;
            }
        })
        .await
        .expect("repeated replacements must not require network activity to wake the mesh");
    }

    #[cfg(feature = "remote")]
    async fn assert_actor_replacement_retry(
        operation: SessionOperation,
        certainty: DeliveryCertainty,
        should_retry: bool,
    ) {
        let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh()
            .await
            .clone();
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        let handle = Arc::new(handle);
        let (host, _host_storage, _host_tmp) = handle_with_real_storage().await;
        handle.set_mesh(mesh.clone());
        let id = format!("operation-replacement-{}", uuid::Uuid::now_v7());
        let make_actor = || {
            SessionActor::spawn(
                SessionActor::new(
                    host.config.clone(),
                    id.clone(),
                    SessionRuntime::new(
                        None,
                        Default::default(),
                        crate::agent::core::McpToolState::empty(),
                    ),
                )
                .with_mesh(Some(mesh.clone())),
            )
        };
        let original = make_actor();
        let replacement = make_actor();
        // Each actor is served through a gateway with its routes on the mesh.
        original.wait_for_startup().await;
        replacement.wait_for_startup().await;
        for actor in [&original, &replacement] {
            crate::agent::remote::test_helpers::fixtures::serve_session_with_events(
                &mesh,
                actor,
                &id,
                Some(host.config.event_sink.fanout().clone()),
            );
        }
        let replacement_remote =
            crate::agent::remote::test_helpers::fixtures::gateway_ref(&replacement).await;
        handle
            .attach_remote_session(
                id.clone(),
                crate::agent::remote::test_helpers::fixtures::gateway_ref(&original).await,
                "test-peer".into(),
                None,
                Some(mesh.peer_id().to_string()),
            )
            .await
            .unwrap();
        let mut attempts = 0;
        let result = handle
            .execute_session_operation(&id, operation, |sr| {
                attempts += 1;
                let attempt = attempts;
                let sr = sr.clone();
                let mesh = mesh.clone();
                let handle = handle.clone();
                let replacement = replacement.clone();
                let id = id.clone();
                Box::pin(async move {
                    if attempt == 1 {
                        // A concurrent recovery installs a new actor before
                        // the old in-flight operation reports its failure.
                        handle
                            .attach_remote_session(
                                id,
                                crate::agent::remote::test_helpers::fixtures::gateway_ref(
                                    &replacement,
                                )
                                .await,
                                "test-peer".into(),
                                None,
                                Some(mesh.peer_id().to_string()),
                            )
                            .await
                            .map_err(|e| AgentError::Internal(e.to_string()))?;
                        return Err(AgentError::from_transport_failure(failure(
                            RemoteTransportFailureKind::ConnectionClosed,
                            certainty,
                        )));
                    }
                    sr.get_mode().await
                })
            })
            .await;
        if should_retry {
            assert!(result.is_ok(), "{result:?}");
            assert_eq!(attempts, 2);
        } else {
            assert!(matches!(
                result,
                Err(SessionOperationError::OutcomeUnknown { .. })
            ));
            assert_eq!(attempts, 1);
        }
        let installed = handle.registry.lock().await.get(&id).cloned().unwrap();
        match installed {
            SessionActorRef::Remote(remote) => {
                assert_eq!(remote.actor_ref.id(), replacement_remote.id())
            }
            _ => panic!("recovery created a local replacement"),
        }
    }

    #[test]
    fn operation_safety_is_conservative() {
        assert_eq!(
            SessionOperation::DiscardQueuedInput.safety(),
            SessionOperationSafety::Idempotent
        );
        assert_eq!(
            SessionOperation::SubmitInput { has_key: true }.safety(),
            SessionOperationSafety::IdempotentWithKey
        );
        assert_eq!(
            SessionOperation::LegacyPrompt.safety(),
            SessionOperationSafety::NonIdempotent
        );
        // State changes on the owner are repeated only when provably undelivered.
        for operation in [
            SessionOperation::SetLlmConfig,
            SessionOperation::Undo,
            SessionOperation::Redo,
        ] {
            assert_eq!(
                operation.safety(),
                SessionOperationSafety::NonIdempotent,
                "{}",
                operation.as_str()
            );
        }
        assert_eq!(SessionOperation::SetLlmConfig.as_str(), "set_llm_config");
        assert_eq!(SessionOperation::Undo.as_str(), "undo");
        assert_eq!(SessionOperation::Redo.as_str(), "redo");
    }

    #[cfg(feature = "remote")]
    #[test]
    fn retry_policy_rejects_ambiguous_non_idempotent_and_protocol_failures() {
        assert!(!SessionOperation::LegacyPrompt.can_retry(&failure(
            RemoteTransportFailureKind::ReplyTimeout,
            DeliveryCertainty::Unknown,
        )));
        assert!(SessionOperation::LegacyPrompt.can_retry(&failure(
            RemoteTransportFailureKind::ActorUnavailable,
            DeliveryCertainty::NotDelivered,
        )));
        assert!(!SessionOperation::DiscardQueuedInput.can_retry(&failure(
            RemoteTransportFailureKind::ProtocolMismatch,
            DeliveryCertainty::NotDelivered,
        )));
        assert!(SessionOperation::DiscardQueuedInput.can_retry(&failure(
            RemoteTransportFailureKind::ReplyTimeout,
            DeliveryCertainty::Unknown,
        )));
        assert!(
            SessionOperation::SubmitInput { has_key: true }.can_retry(&failure(
                RemoteTransportFailureKind::ReplyTimeout,
                DeliveryCertainty::Unknown,
            ))
        );
        assert!(
            !SessionOperation::SubmitInput { has_key: false }.can_retry(&failure(
                RemoteTransportFailureKind::ReplyTimeout,
                DeliveryCertainty::Unknown,
            ))
        );
    }

    #[tokio::test]
    async fn resolver_returns_local_reference_without_remote_attachment() {
        let (handle, storage, _temp) = handle_with_real_storage().await;
        let store = storage.session_store();
        let session = store
            .create_session(None, None, None, None)
            .await
            .expect("create local session");
        let actor = SessionActor::spawn(SessionActor::new(
            handle.config.clone(),
            session.public_id.clone(),
            SessionRuntime::new(
                None,
                std::collections::HashMap::new(),
                crate::agent::core::McpToolState::empty(),
            ),
        ));
        handle
            .registry
            .lock()
            .await
            .insert(session.public_id.clone(), actor.clone());

        let resolved = handle
            .session_ref_for_operation(&session.public_id, SessionOperation::DiscardQueuedInput)
            .await
            .expect("resolve local session");
        assert!(!resolved.session_ref.is_remote());
        assert_eq!(resolved.attachment_id, None);
    }

    #[cfg(feature = "remote")]
    #[tokio::test]
    async fn offline_bookmark_recovers_without_local_substitution() {
        let (handle, storage, _temp) = handle_with_real_storage().await;
        let session_id = "remote-offline";
        storage
            .session_store()
            .save_remote_session_bookmark(&bookmark(session_id))
            .await
            .expect("save bookmark");

        let error = handle
            .session_ref_for_operation(session_id, SessionOperation::DiscardQueuedInput)
            .await
            .err()
            .expect("offline node must fail recovery");
        assert!(matches!(error, SessionOperationError::Connect(_)));
        assert!(
            storage
                .session_store()
                .get_session(session_id)
                .await
                .expect("local lookup")
                .is_none()
        );
        assert!(
            storage
                .session_store()
                .get_remote_session_bookmark(session_id)
                .await
                .expect("bookmark lookup")
                .is_some()
        );
    }

    #[tokio::test]
    async fn resolver_reports_durable_location_conflict() {
        let (handle, storage, _temp) = handle_with_real_storage().await;
        let store = storage.session_store();
        let session = store
            .create_session(None, None, None, None)
            .await
            .expect("create local session");
        store
            .save_remote_session_bookmark(&bookmark(&session.public_id))
            .await
            .expect("save conflicting bookmark");

        let error = handle
            .session_ref_for_operation(&session.public_id, SessionOperation::DiscardQueuedInput)
            .await
            .err()
            .expect("conflict must fail");
        assert!(matches!(
            error,
            SessionOperationError::LocationConflict { .. }
        ));
    }

    #[cfg(feature = "remote")]
    #[test]
    fn final_retry_preserves_ambiguity_from_either_attempt() {
        for (first, retry, unknown) in [
            (
                DeliveryCertainty::Unknown,
                DeliveryCertainty::NotDelivered,
                true,
            ),
            (
                DeliveryCertainty::NotDelivered,
                DeliveryCertainty::Unknown,
                true,
            ),
            (DeliveryCertainty::Unknown, DeliveryCertainty::Unknown, true),
            (
                DeliveryCertainty::NotDelivered,
                DeliveryCertainty::NotDelivered,
                false,
            ),
        ] {
            let result = SessionOperationError::after_retry(
                "session",
                SessionOperation::SubmitInput { has_key: true },
                &failure(RemoteTransportFailureKind::ConnectionClosed, first),
                AgentError::from_transport_failure(failure(
                    RemoteTransportFailureKind::ConnectionClosed,
                    retry,
                )),
            );
            assert_eq!(
                matches!(result, SessionOperationError::OutcomeUnknown { .. }),
                unknown
            );
            if let SessionOperationError::OutcomeUnknown { failure, .. } = result {
                assert!(!failure.proven_not_delivered());
            }
        }
    }

    /// A session stored on this agent that no actor serves: created in the
    /// store, never loaded.
    async fn stored_session_that_is_not_loaded(handle: &LocalAgentHandle) -> String {
        handle
            .config
            .provider
            .history_store()
            .create_session(Some("stored only".into()), None, None, None)
            .await
            .expect("create stored session")
            .public_id
    }

    #[tokio::test]
    async fn mode_change_for_a_stored_session_that_is_not_loaded() {
        use crate::send_agent::SendAgent;

        let (handle, _storage, _temp) = handle_with_real_storage().await;
        let session_id = stored_session_that_is_not_loaded(&handle).await;
        for (config_id, value) in [("mode", "plan"), ("reasoning_effort", "high")] {
            let error = SendAgent::set_session_config_option(
                &handle,
                crate::acp::protocol::SetSessionConfigOptionRequest::new(
                    session_id.clone(),
                    config_id,
                    value,
                ),
            )
            .await
            .expect_err("an unloaded session has no actor to change");
            assert_eq!(
                error.code,
                agent_client_protocol::ErrorCode::INVALID_PARAMS,
                "{config_id}: {error:?}"
            );
            let message = error
                .data
                .as_ref()
                .and_then(|data| data.get("message"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            assert!(
                message.starts_with("unknown session"),
                "{config_id}: {error:?}"
            );
        }
    }

    #[tokio::test]
    async fn cancel_for_an_unknown_session_is_accepted() {
        use crate::send_agent::SendAgent;

        let (handle, _storage, _temp) = handle_with_real_storage().await;
        SendAgent::cancel(
            &handle,
            crate::acp::protocol::CancelNotification::new("no-such-session"),
        )
        .await
        .expect("cancel of an unknown session succeeds without effect");
    }

    #[tokio::test]
    async fn cancel_for_a_stored_session_that_is_not_loaded() {
        use crate::send_agent::SendAgent;

        let (handle, _storage, _temp) = handle_with_real_storage().await;
        let session_id = stored_session_that_is_not_loaded(&handle).await;
        SendAgent::cancel(
            &handle,
            crate::acp::protocol::CancelNotification::new(session_id),
        )
        .await
        .expect("cancel of a stored, unloaded session succeeds without effect");
    }

    /// A profile host that binds every session to the delegate `missing` of
    /// its one runtime, which has no such delegate.
    struct BoundToMissingDelegate {
        view: Arc<crate::profile_host::ProfileRuntimeView>,
    }

    impl BoundToMissingDelegate {
        fn binding(&self) -> crate::profile_host::SessionProfileBinding {
            crate::profile_host::SessionProfileBinding {
                agent_id: Some("missing".into()),
                ..self.view.session_binding()
            }
        }
    }

    #[async_trait::async_trait]
    impl crate::profile_host::ProfileRuntimeHost for BoundToMissingDelegate {
        async fn list_profiles(&self) -> anyhow::Result<Vec<crate::profile_host::ProfileMetadata>> {
            Ok(vec![self.view.metadata.clone()])
        }
        async fn active_profile_id(&self) -> String {
            self.view.metadata.id.clone()
        }
        async fn set_active_profile(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn active_runtime(
            &self,
        ) -> anyhow::Result<Arc<crate::profile_host::ProfileRuntimeView>> {
            Ok(self.view.clone())
        }
        async fn runtime_for_profile(
            &self,
            _: &str,
        ) -> anyhow::Result<Arc<crate::profile_host::ProfileRuntimeView>> {
            Ok(self.view.clone())
        }
        async fn bind_session_to_runtime(
            &self,
            _: &str,
            _: &crate::profile_host::ProfileRuntimeView,
        ) -> anyhow::Result<crate::profile_host::SessionProfileBinding> {
            Ok(self.binding())
        }
        async fn set_session_binding(
            &self,
            _: &str,
            _: crate::profile_host::SessionProfileBinding,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn session_binding(
            &self,
            _: &str,
        ) -> Option<crate::profile_host::SessionProfileBinding> {
            Some(self.binding())
        }
        async fn adopt_unbound_session(
            &self,
            _: &str,
        ) -> anyhow::Result<Option<crate::profile_host::SessionProfileBinding>> {
            Ok(None)
        }
        async fn materialized_runtimes(&self) -> Vec<Arc<crate::profile_host::ProfileRuntimeView>> {
            vec![self.view.clone()]
        }
        async fn mcp_servers(&self) -> Vec<(String, crate::config::McpServerConfig)> {
            Vec::new()
        }
        async fn workspace_profiles(&self) -> Vec<(String, crate::config::WorkspaceSettings)> {
            Vec::new()
        }
        #[cfg(feature = "remote")]
        fn set_mesh_handle(&self, _: crate::agent::remote::MeshHandle) {}
        #[cfg(feature = "remote")]
        async fn set_mesh(&self, _: crate::agent::remote::MeshHandle) {}
        async fn forget_session_binding(
            &self,
            _: &str,
        ) -> Option<crate::profile_host::SessionProfileBinding> {
            None
        }
        async fn shutdown(&self) {}
    }

    /// A binding that cannot be resolved is not an unloaded session: cancel
    /// reports it instead of succeeding without effect.
    #[tokio::test]
    async fn cancel_for_a_session_bound_to_an_unknown_delegate_fails() {
        use crate::send_agent::SendAgent;

        let (handle, _storage, _temp) = handle_with_real_storage().await;
        let (runtime, _runtime_storage, _runtime_temp) = handle_with_real_storage().await;
        let view = Arc::new(crate::profile_host::ProfileRuntimeView {
            metadata: crate::profile_host::ProfileMetadata {
                id: "alpha".into(),
                name: "alpha".into(),
                description: None,
                tags: Vec::new(),
                source: crate::profile_host::ProfileSource::Embedded {
                    key: "alpha".into(),
                },
                config_kind: None,
                fingerprint: None,
            },
            handle: Arc::new(runtime),
            provider_lock: None,
        });
        let host: crate::agent::handle::ProfileRuntime = Arc::new(BoundToMissingDelegate { view });
        handle.profiles.store(Arc::new(Some(host)));
        let session_id = stored_session_that_is_not_loaded(&handle).await;

        let error = SendAgent::cancel(
            &handle,
            crate::acp::protocol::CancelNotification::new(session_id),
        )
        .await
        .expect_err("a binding that cannot be resolved is reported");

        assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
        let message = error
            .data
            .as_ref()
            .and_then(|data| data.get("message"))
            .and_then(serde_json::Value::as_str);
        assert_eq!(
            message,
            Some("session is bound to an unknown delegate"),
            "{error:?}"
        );
    }

    #[cfg(not(feature = "remote"))]
    #[tokio::test]
    async fn prompt_for_an_unknown_session_without_mesh_support() {
        use crate::send_agent::SendAgent;

        let (handle, _storage, _temp) = handle_with_real_storage().await;
        let error = SendAgent::prompt(
            &handle,
            crate::acp::protocol::PromptRequest::new("no-such-session", vec!["hi".into()]),
        )
        .await
        .expect_err("an unknown session is refused");
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
        let code = error
            .data
            .as_ref()
            .and_then(|data| data.get("code"))
            .and_then(serde_json::Value::as_str);
        assert_eq!(code, Some("session_not_found"), "{error:?}");
    }

    #[cfg(not(feature = "remote"))]
    #[tokio::test]
    async fn remote_bookmark_without_mesh_support_is_unsupported() {
        let (handle, storage, _temp) = handle_with_real_storage().await;
        storage
            .session_store()
            .save_remote_session_bookmark(&bookmark("remote-bookmarked"))
            .await
            .expect("save bookmark");
        let error = handle
            .session_ref_for_operation("remote-bookmarked", SessionOperation::Cancel)
            .await
            .err()
            .expect("a remote bookmark cannot be reached without the remote feature");
        let error = error.into_acp_error();
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
        assert_eq!(
            error
                .data
                .as_ref()
                .and_then(|data| data.get("code"))
                .and_then(serde_json::Value::as_str),
            Some("remote_unsupported")
        );
    }
}
