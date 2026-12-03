use querymt::error::{LLMError, TransportErrorKind};

// Keep this aligned with every mesh receiver config and the provider preflight.
#[cfg(any(feature = "kameo-mesh", test))]
pub(crate) const MESH_MESSAGE_SIZE_MAXIMUM: u64 = 50 * 1024 * 1024;
/// Map a kameo remote send error into a provider-pipeline [`LLMError`].
///
/// Classification is delegated to [`crate::transport_failure::classify_remote_send_error`],
/// which is the single source of truth for remote-send semantics. Duplicating
/// the match here previously let connectivity failures such as
/// `RemoteSendError::Io` degrade into `LLMError::IoError` — whose display
/// dropped the underlying cause — and made a mesh timeout look like a provider
/// rejection.
///
/// Handler errors are returned as `Err(E)` so callers keep the structured
/// provider payload.
pub fn remote_send_error_base<E: std::fmt::Display>(
    error: kameo::error::RemoteSendError<E>,
) -> Result<LLMError, E> {
    match crate::transport_failure::classify_remote_send_error(error) {
        Ok(failure) => Ok(transport_failure_to_llm_error(failure)),
        Err(handler) => Err(handler),
    }
}

/// Convert a classified remote transport failure into the provider-facing
/// error type, keeping the transport failure retryable instead of turning it
/// into a semantic rejection.
fn transport_failure_to_llm_error(
    failure: crate::transport_failure::RemoteTransportFailure,
) -> LLMError {
    use crate::transport_failure::RemoteTransportFailureKind as Kind;

    let kind = match failure.kind {
        Kind::ActorUnavailable | Kind::ConnectionClosed => TransportErrorKind::ConnectionClosed,
        Kind::DialFailure => TransportErrorKind::ConnectionRefused,
        Kind::MailboxFull => TransportErrorKind::Other,
        Kind::NetworkTimeout | Kind::ReplyTimeout => TransportErrorKind::Timeout,
        // Wire/protocol incompatibilities are never transient; replaying them
        // cannot succeed until both peers run compatible builds.
        Kind::ProtocolMismatch | Kind::Serialization => TransportErrorKind::ProtocolMismatch,
    };

    LLMError::Transport {
        kind,
        message: failure.message,
    }
}

/// Provider-streaming retry policy for remote sends.
///
/// Provider streams are resumable through stream leases, so compared with the
/// session-command policy in [`crate::transport_failure::classify_remote_send_error`]
/// more variants are safe to replay here. Protocol and serialization failures
/// stay non-retryable: they are deterministic, not transient.
pub fn should_retry_remote_send<E>(error: &kameo::error::RemoteSendError<E>) -> bool {
    use kameo::error::RemoteSendError;

    matches!(
        error,
        RemoteSendError::ActorNotRunning
            | RemoteSendError::ActorStopped
            | RemoteSendError::UnknownActor { .. }
            | RemoteSendError::DialFailure
            | RemoteSendError::ConnectionClosed
            | RemoteSendError::NetworkTimeout
            | RemoteSendError::ReplyTimeout
            | RemoteSendError::Io(_)
    )
}

pub fn remote_send_error_to_llm_error_no_handler(
    error: kameo::error::RemoteSendError<kameo::error::Infallible>,
) -> LLMError {
    match remote_send_error_base(error) {
        Ok(err) => err,
        Err(never) => match never {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kameo::error::RemoteSendError;
    use std::borrow::Cow;

    #[test]
    fn retry_classifier_only_retries_connection_recovery_cases() {
        assert!(should_retry_remote_send::<String>(
            &RemoteSendError::ActorNotRunning
        ));
        assert!(should_retry_remote_send::<String>(
            &RemoteSendError::ActorStopped
        ));
        assert!(should_retry_remote_send::<String>(
            &RemoteSendError::UnknownActor {
                actor_remote_id: Cow::Borrowed("actor"),
            }
        ));
        assert!(!should_retry_remote_send::<String>(
            &RemoteSendError::UnknownMessage {
                actor_remote_id: Cow::Borrowed("actor"),
                message_remote_id: Cow::Borrowed("message"),
            }
        ));
        assert!(should_retry_remote_send::<String>(
            &RemoteSendError::DialFailure
        ));
        assert!(should_retry_remote_send::<String>(
            &RemoteSendError::ConnectionClosed
        ));
        assert!(!should_retry_remote_send::<String>(
            &RemoteSendError::MailboxFull
        ));
        assert!(!should_retry_remote_send::<String>(
            &RemoteSendError::BadActorType
        ));
    }

    #[test]
    fn remote_send_error_base_maps_transport_and_provider_failures() {
        let err = remote_send_error_base::<String>(RemoteSendError::ReplyTimeout).unwrap();
        assert!(matches!(
            err,
            LLMError::Transport {
                kind: TransportErrorKind::Timeout,
                ..
            }
        ));

        let err = remote_send_error_base::<String>(RemoteSendError::BadActorType).unwrap();
        assert!(matches!(
            err,
            LLMError::Transport {
                kind: TransportErrorKind::ProtocolMismatch,
                ..
            }
        ));

        let err = remote_send_error_base::<String>(RemoteSendError::UnknownMessage {
            actor_remote_id: Cow::Borrowed("actor"),
            message_remote_id: Cow::Borrowed("message"),
        })
        .unwrap();
        assert!(matches!(
            err,
            LLMError::Transport {
                kind: TransportErrorKind::ProtocolMismatch,
                ..
            }
        ));

        let err = remote_send_error_base::<String>(RemoteSendError::SerializeReply(
            "serialize fail".to_string(),
        ))
        .unwrap();
        let LLMError::Transport {
            kind: TransportErrorKind::ProtocolMismatch,
            message,
        } = &err
        else {
            panic!("expected protocol mismatch transport error, got {err:?}")
        };
        assert!(message.contains("failed to serialize reply"));
        assert!(message.contains("serialize fail"));
        assert!(!err.is_retryable());
    }

    #[test]
    fn remote_send_error_base_preserves_handler_error() {
        let err = remote_send_error_base(RemoteSendError::HandlerError("handler boom".to_string()))
            .expect_err("handler errors should bubble up");
        assert_eq!(err, "handler boom");
    }

    #[test]
    fn wire_protocol_failures_map_to_non_retryable_protocol_mismatch() {
        let err = remote_send_error_base::<String>(RemoteSendError::DeserializeMessage(
            "invalid type: map, expected field identifier".to_string(),
        ))
        .unwrap();
        let LLMError::Transport { kind, message } = &err else {
            panic!("expected transport error, got {err:?}")
        };
        assert_eq!(*kind, TransportErrorKind::ProtocolMismatch);
        assert!(!err.is_retryable());
        let restored = LLMError::from_payload(err.to_payload());
        assert!(!restored.is_retryable());
        assert!(matches!(
            restored,
            LLMError::Transport {
                kind: TransportErrorKind::ProtocolMismatch,
                ..
            }
        ));
        assert!(message.contains("failed to deserialize message"));
        assert!(message.contains("invalid type: map, expected field identifier"));
    }

    #[test]
    fn io_failures_stay_retryable_transport_errors_with_cause() {
        // A mesh I/O failure (for example an inbound stream timing out) is a
        // connectivity problem: it must stay retryable and keep kameo's message
        // instead of degrading into an opaque provider rejection.
        let err = remote_send_error_base::<String>(RemoteSendError::Io(Some(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "timed out",
        ))))
        .unwrap();
        let LLMError::Transport { kind, message } = &err else {
            panic!("expected transport error, got {err:?}")
        };
        assert_eq!(*kind, TransportErrorKind::ConnectionClosed);
        assert!(err.is_retryable());
        assert!(message.contains("timed out"));

        let none = remote_send_error_base::<String>(RemoteSendError::Io(None)).unwrap();
        assert!(none.is_retryable());
        assert!(matches!(none, LLMError::Transport { .. }));
    }

    #[test]
    fn connectivity_failures_stay_retryable_transport_errors() {
        let cases = [
            (RemoteSendError::NetworkTimeout, TransportErrorKind::Timeout),
            (RemoteSendError::ReplyTimeout, TransportErrorKind::Timeout),
            (
                RemoteSendError::DialFailure,
                TransportErrorKind::ConnectionRefused,
            ),
            (
                RemoteSendError::ConnectionClosed,
                TransportErrorKind::ConnectionClosed,
            ),
            (
                RemoteSendError::ActorNotRunning,
                TransportErrorKind::ConnectionClosed,
            ),
        ];
        for (error, expected_kind) in cases {
            let err = remote_send_error_base::<String>(error).unwrap();
            let LLMError::Transport { kind, .. } = &err else {
                panic!("expected transport error, got {err:?}")
            };
            assert_eq!(*kind, expected_kind);
            assert!(err.is_retryable(), "{err:?} should stay retryable");
        }
    }

    #[test]
    fn provider_stream_retry_policy_replays_connectivity_but_not_protocol_failures() {
        assert!(should_retry_remote_send::<String>(&RemoteSendError::Io(
            Some(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out"
            ))
        )));
        assert!(should_retry_remote_send::<String>(
            &RemoteSendError::NetworkTimeout
        ));
        assert!(!should_retry_remote_send::<String>(
            &RemoteSendError::DeserializeMessage("bad wire".to_string())
        ));
        assert!(!should_retry_remote_send::<String>(
            &RemoteSendError::BadActorType
        ));
    }
}
