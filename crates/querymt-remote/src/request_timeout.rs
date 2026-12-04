use kameo::actor::RemoteActorRef;
use kameo::remote::messaging::{SwarmRequest, SwarmResponse};
use kameo::remote::{RemoteActor, RemoteMessage};

use crate::MeshEgress;
use crate::mesh_ingress::SharingCallError;
use crate::{DeliveryCertainty, RemoteTransportFailure, RemoteTransportFailureKind};
use kameo::error::RemoteSendError;
use std::time::Duration;

/// A protected ask can be refused by the ingress gate before reaching an actor.
#[derive(Debug, thiserror::Error)]
pub enum SharingAskError<E: std::fmt::Display> {
    #[error(transparent)]
    Sharing(#[from] SharingCallError),
    #[error(transparent)]
    Actor(#[from] RemoteSendError<E>),
}

/// Send an ask over the sharing protocol, retaining distinct mailbox and reply
/// timeouts. The one request path to a peer: nothing is retried in another
/// format after any failure, and a peer without the protocol fails the call.
///
/// `reply_timeout` bounds the whole exchange, mailbox wait included, and the
/// owner shortens its dispatch budget to it. Choose `reply_timeout >=
/// mailbox_timeout` so the handler has time to run.
pub async fn ask<A, M, R, E>(
    mesh: &MeshEgress,
    actor_ref: &RemoteActorRef<A>,
    msg: &M,
    mailbox_timeout: Duration,
    reply_timeout: Duration,
) -> Result<R, SharingAskError<E>>
where
    A: kameo::Actor + RemoteActor + RemoteMessage<M>,
    M: serde::Serialize + Send + Sync + 'static,
    R: serde::de::DeserializeOwned,
    E: serde::de::DeserializeOwned + std::fmt::Debug + std::fmt::Display,
{
    let actor_id = actor_ref.id();
    let peer = actor_id
        .peer_id()
        .copied()
        .ok_or(SharingCallError::Unavailable)?;
    let payload = rmp_serde::to_vec_named(msg)
        .map_err(|error| RemoteSendError::SerializeMessage(error.to_string()))?;
    let exchange = mesh.sharing_call(
        peer,
        SwarmRequest::Ask {
            actor_id,
            actor_remote_id: <A as RemoteActor>::REMOTE_ID.into(),
            message_remote_id: <A as RemoteMessage<M>>::REMOTE_ID.into(),
            payload,
            mailbox_timeout: Some(mailbox_timeout),
            reply_timeout: Some(reply_timeout),
            immediate: false,
        },
    );
    let response = tokio::time::timeout(reply_timeout, exchange)
        .await
        .map_err(|_| {
            SharingCallError::Transport(libp2p::request_response::OutboundFailure::Timeout)
        })??;
    match response {
        SwarmResponse::Ask(Ok(bytes)) => {
            rmp_serde::from_slice(&bytes).map_err(|_| SharingCallError::UnexpectedReply.into())
        }
        SwarmResponse::Ask(Err(RemoteSendError::HandlerError(bytes))) => {
            let error = rmp_serde::from_slice(&bytes)
                .map_err(|error| RemoteSendError::DeserializeHandlerError(error.to_string()))?;
            Err(RemoteSendError::HandlerError(error).into())
        }
        SwarmResponse::Ask(Err(error)) => Err(error
            .map_err(|_| unreachable!("handler error handled above"))
            .into()),
        _ => Err(SharingCallError::UnexpectedReply.into()),
    }
}

/// Protocol-independent outcome of a failed remote ask.
#[derive(Debug)]
pub enum RemoteAskFailure<E> {
    /// The remote handler ran and returned this error.
    Handler(E),
    /// The owner's access policy refused the request or changed before the reply.
    AccessDenied,
    /// The request failed in transport; see the failure for delivery certainty.
    Transport(RemoteTransportFailure),
}

impl<E: std::fmt::Display> From<RemoteSendError<E>> for RemoteAskFailure<E> {
    fn from(error: RemoteSendError<E>) -> Self {
        match crate::classify_remote_send_error(error) {
            Ok(failure) => Self::Transport(failure),
            Err(error) => Self::Handler(error),
        }
    }
}

impl<E: std::fmt::Display> From<SharingAskError<E>> for RemoteAskFailure<E> {
    fn from(error: SharingAskError<E>) -> Self {
        use crate::mesh_ingress::SharingRejection as Rejection;
        use DeliveryCertainty::{NotDelivered, Unknown};
        use RemoteTransportFailureKind as Kind;

        let (error, kind, delivery) = match error {
            SharingAskError::Actor(error) => return error.into(),
            SharingAskError::Sharing(SharingCallError::Transport(error)) => {
                return RemoteSendError::<E>::from(error).into();
            }
            SharingAskError::Sharing(SharingCallError::Rejected(
                Rejection::Denied | Rejection::Changed,
            )) => return Self::AccessDenied,
            SharingAskError::Sharing(error @ SharingCallError::Rejected(Rejection::Busy)) => {
                (error, Kind::MailboxFull, NotDelivered)
            }
            SharingAskError::Sharing(
                error @ SharingCallError::Rejected(Rejection::Unavailable),
            ) => (error, Kind::ActorUnavailable, NotDelivered),
            // Raised only before submission: no peer id, no guarded transport
            // or a stopped swarm. A reply dropped in flight is a transport failure.
            SharingAskError::Sharing(error @ SharingCallError::Unavailable) => {
                (error, Kind::DialFailure, NotDelivered)
            }
            SharingAskError::Sharing(
                error @ (SharingCallError::UnsupportedProtocol
                | SharingCallError::Rejected(Rejection::UnsupportedOperation)),
            ) => (error, Kind::ProtocolMismatch, NotDelivered),
            SharingAskError::Sharing(error @ SharingCallError::UnexpectedReply) => {
                (error, Kind::Serialization, Unknown)
            }
        };
        Self::Transport(RemoteTransportFailure::new(
            kind,
            delivery,
            error.to_string(),
        ))
    }
}
