use super::*;
use crate::error::AgentError;
use futures_util::future::BoxFuture;
use querymt_remote::RemoteTransportFailure;
use tracing::Instrument;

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
    /// A read of the session (load, resume, history, configuration).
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
        }
    }

    pub(crate) fn safety(self) -> SessionOperationSafety {
        match self {
            Self::DiscardQueuedInput | Self::Read => SessionOperationSafety::Idempotent,
            Self::SubmitInput { has_key: true } => SessionOperationSafety::IdempotentWithKey,
            Self::LegacyPrompt
            | Self::SubmitInput { has_key: false }
            | Self::Cancel
            | Self::SetMode
            | Self::SetModel
            | Self::SetReasoningEffort => SessionOperationSafety::NonIdempotent,
        }
    }

    fn can_retry_after_recovery(self, failure: &RemoteTransportFailure, same_actor: bool) -> bool {
        self.can_retry(failure)
            && (failure.proven_not_delivered()
                || self.safety() == SessionOperationSafety::Idempotent
                || same_actor)
    }

    fn can_retry(self, failure: &RemoteTransportFailure) -> bool {
        failure.is_retryable_kind()
            && (matches!(
                self.safety(),
                SessionOperationSafety::Idempotent | SessionOperationSafety::IdempotentWithKey
            ) || failure.proven_not_delivered())
    }
}

/// Whether a request that failed through a replaced attachment is repeated.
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
    pub(crate) attachment_id: Option<u64>,
    /// The connection result of a remote attachment: how it was obtained and
    /// the durable bookmark. `None` for a local session.
    pub(crate) connected: Option<remote_connect::ConnectedRemoteSession>,
}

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
    /// A local session could not be resolved to a running actor (for
    /// example stored but not loaded: "unknown session"). The lookup's own
    /// error is reported unchanged, keeping its class.
    Unavailable(Error),
    Connect(remote_connect::RemoteSessionConnectError),
    Failed(AgentError),
    OutcomeUnknown {
        session_id: String,
        operation: SessionOperation,
        failure: RemoteTransportFailure,
    },
}

impl SessionOperationError {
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

    pub(crate) fn into_acp_error(self) -> Error {
        match self {
            Self::Connect(error) => error.to_acp_error(),
            Self::Failed(error) => Error::from(error),
            Self::Unavailable(error) => error,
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
                SessionLocation::Local => self
                    .session_ref_for_agent_session(session_id)
                    .await
                    .map(|session_ref| ResolvedSession {
                        session_ref,
                        attachment_id: None,
                        connected: None,
                    })
                    .map_err(SessionOperationError::Unavailable),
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
                SessionLocation::NotFound => Err(SessionOperationError::NotFound {
                    session_id: session_id.to_string(),
                }),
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

    /// [`Self::with_remote_attachment`] for operations that need only the
    /// session reference and decide replay per operation.
    pub(crate) async fn execute_session_operation<T, F>(
        &self,
        session_id: &str,
        operation: SessionOperation,
        invoke: F,
    ) -> Result<T, SessionOperationError>
    where
        F: for<'a> FnMut(&'a SessionActorRef) -> BoxFuture<'a, Result<T, AgentError>> + Send,
    {
        // The engine's closure owns what it runs on, while `invoke` borrows its
        // session reference: the borrow lives inside the future, and `invoke`
        // is shared through a lock held only while the future is built.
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
    use querymt_remote::{DeliveryCertainty, RemoteTransportFailureKind};
    use std::sync::Arc;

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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_recovery_retries_idempotent_operation_after_actor_replacement() {
        assert_actor_replacement_retry(
            SessionOperation::DiscardQueuedInput,
            DeliveryCertainty::Unknown,
            true,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_recovery_retries_not_delivered_operation_after_actor_replacement() {
        assert_actor_replacement_retry(
            SessionOperation::LegacyPrompt,
            DeliveryCertainty::NotDelivered,
            true,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_recovery_does_not_replay_ambiguous_input_after_actor_replacement() {
        assert_actor_replacement_retry(
            SessionOperation::SubmitInput { has_key: true },
            DeliveryCertainty::Unknown,
            false,
        )
        .await;
    }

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
        // Each actor exports its routes to the mesh when it starts; a remote
        // request sent before then finds no route ("actor not running").
        original.wait_for_startup().await;
        replacement.wait_for_startup().await;
        let replacement_remote = replacement.clone().into_remote_ref().await;
        handle
            .attach_remote_session(
                id.clone(),
                original.into_remote_ref().await,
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
                                replacement.into_remote_ref().await,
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
    }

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
}
