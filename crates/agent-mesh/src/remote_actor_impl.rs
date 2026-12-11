//! Remote actor trait implementations for `SessionActor`.
//!
//! This module provides the `RemoteActor` and `RemoteMessage` trait
//! implementations that allow `SessionActor` to participate in the kameo
//! mesh. Everything here is behind `#[cfg(feature = "remote")]`.
//!
//! ## Why manual impls instead of derive macros?
//!
//! `#[derive(RemoteActor)]` and `#[remote_message]` are proc macros that
//! expand to code referencing `kameo::remote::*`, which only exists when
//! `kameo/remote` is enabled. We can't conditionally apply derive macros
//! with `#[cfg]`, so we implement the traits manually behind a feature gate.
//!
//! Only the trait implementations live here: a node never dispatches through
//! kameo's own message registry, and the messages are reachable through the
//! routes installed on the `InboundRouter`.
//!
//! ## Guarded routes
//!
//! A guarded mesh only dispatches messages installed on its
//! [`InboundRouter`]. Every route goes through [`route`], which converts the
//! wire message into the local message (attaching the authenticated peer
//! where the handler needs it), asks the actor with bounded timeouts and
//! reports a stopped actor as a typed transport failure.

use crate::event_relay::{EventRelayActor, RelayLagged, RelayedEvent};
use crate::remote_call::{CallTimeouts, RemoteCallError};
use kameo::actor::{ActorRef, WeakActorRef};
use kameo::message::Message;
use kameo::remote::{RemoteActor, RemoteMessage};
use kameo::reply::Reply;
use querymt_agent_runtime::agent::file_proxy::FileProxyError;
use querymt_agent_runtime::agent::local_session::{
    LocalCallError, UnknownOutcome, WeakLocalSession, ask_with_timeouts,
};
use querymt_agent_runtime::agent::session_actor::SessionActor;
use querymt_agent_runtime::agent::undo::UndoError;
use querymt_agent_runtime::error::AgentError;
use querymt_remote::mesh_ingress::{InboundAccess, InboundRouter, PeerRequest};
use querymt_remote::{DeliveryCertainty, RemoteTransportFailure, RemoteTransportFailureKind};
use std::time::Duration;

/// Session and node reads, and owner-wide controls.
pub(crate) const READ: CallTimeouts =
    CallTimeouts::new(Duration::from_secs(10), Duration::from_secs(60));
/// Node-manager mutations that may materialize a session (create, resume,
/// fork). The ingress dispatch budget, the owner's request timeout shortened
/// to the caller's reply timeout, is what bounds them; this cap must not
/// undercut it, or a slow materialization would fail after it committed.
pub(crate) const NODE_MUTATION: CallTimeouts =
    CallTimeouts::new(Duration::from_secs(10), Duration::from_secs(600));
/// Session controls answered from actor state.
pub(crate) const CONTROL: CallTimeouts = CallTimeouts::uniform(Duration::from_secs(10));
/// A turn runs until the model finishes.
pub(crate) const TURN: CallTimeouts =
    CallTimeouts::new(Duration::from_secs(10), Duration::from_secs(600));
/// Workspace reads and subscriptions must not queue behind a busy session.
pub(crate) const FAST_INDEX: CallTimeouts =
    CallTimeouts::new(Duration::from_secs(3), Duration::from_secs(10));
pub(crate) const FAST_READ: CallTimeouts =
    CallTimeouts::new(Duration::from_secs(3), Duration::from_secs(30));

/// The error a route returns on the wire for a local reply error: the type the
/// caller decodes, which is [`AgentError`] for infallible replies.
pub(crate) trait WireError: Sized {
    type Wire: RemoteCallError + From<Self> + serde::Serialize + Send + 'static;
}

macro_rules! wire_error {
    ($($error:ty => $wire:ty),+ $(,)?) => {
        $(impl WireError for $error {
            type Wire = $wire;
        })+
    };
}

wire_error!(
    AgentError => AgentError,
    kameo::error::Infallible => AgentError,
    UndoError => UndoError,
    FileProxyError => FileProxyError,
    agent_client_protocol::Error => agent_client_protocol::Error,
);

pub(crate) type ReplyOk<A, W> = <<A as Message<W>>::Reply as Reply>::Ok;
pub(crate) type ReplyWire<A, W> = <<<A as Message<W>>::Reply as Reply>::Error as WireError>::Wire;

/// Ask a local actor on behalf of a mesh peer.
///
/// # Errors
///
/// Returns the handler error, or an `ActorUnavailable`, `MailboxFull` or
/// `ReplyTimeout` transport failure with the delivery certainty kameo proves.
pub(crate) async fn ask_local<A, W>(
    actor: &WeakActorRef<A>,
    message: W,
    timeouts: CallTimeouts,
) -> Result<ReplyOk<A, W>, ReplyWire<A, W>>
where
    A: kameo::Actor + Message<W>,
    W: Send + 'static,
    <A::Reply as Reply>::Error: WireError,
{
    let actor = actor.upgrade().ok_or_else(|| {
        ReplyWire::<A, W>::transport(RemoteTransportFailure::new(
            RemoteTransportFailureKind::ActorUnavailable,
            DeliveryCertainty::NotDelivered,
            "actor stopped",
        ))
    })?;
    // The call and its error mapping are `LocalSession`'s (task 4.1); this only
    // names each case as the transport failure the caller decodes.
    ask_with_timeouts(&actor, message, timeouts)
        .await
        .map_err(wire_failure)
}

/// The failure a peer decodes for a local call that did not return a reply: the
/// handler's own error, or a typed transport failure that says what is known
/// about delivery.
pub(crate) fn wire_failure<E, Wire>(error: LocalCallError<E>) -> Wire
where
    E: Into<Wire>,
    Wire: RemoteCallError,
{
    use DeliveryCertainty::{NotDelivered, Unknown};
    use RemoteTransportFailureKind as Kind;

    let (kind, delivery, detail) = match error {
        LocalCallError::Handler(error) => return error.into(),
        LocalCallError::NotRunning => (Kind::ActorUnavailable, NotDelivered, "actor not running"),
        LocalCallError::OutcomeUnknown(UnknownOutcome::ActorStopped) => {
            (Kind::ActorUnavailable, Unknown, "actor stopped")
        }
        LocalCallError::NotDelivered => (Kind::MailboxFull, NotDelivered, "actor mailbox full"),
        LocalCallError::OutcomeUnknown(UnknownOutcome::ReplyTimeout) => {
            (Kind::ReplyTimeout, Unknown, "actor reply timed out")
        }
        // The enums are `#[non_exhaustive]`: a failure added later may have
        // run the message, so the peer must not assume it was not delivered.
        _ => (Kind::ActorUnavailable, Unknown, "actor call failed"),
    };
    Wire::transport(RemoteTransportFailure::new(kind, delivery, detail))
}

/// Call a session on behalf of a mesh peer, through `LocalSession::call`.
///
/// A session that is gone (its handle dropped) answers "actor not running", not
/// delivered.
///
/// # Errors
///
/// The handler error, or a transport failure as [`wire_failure`] maps it.
pub(crate) async fn ask_session<W>(
    session: &WeakLocalSession,
    message: W,
    timeouts: CallTimeouts,
) -> Result<ReplyOk<SessionActor, W>, ReplyWire<SessionActor, W>>
where
    SessionActor: Message<W>,
    W: Send + 'static,
    <<SessionActor as Message<W>>::Reply as Reply>::Error: WireError,
{
    let Some(session) = session.upgrade() else {
        return Err(ReplyWire::<SessionActor, W>::transport(
            RemoteTransportFailure::new(
                RemoteTransportFailureKind::ActorUnavailable,
                DeliveryCertainty::NotDelivered,
                "actor not running",
            ),
        ));
    };
    session.call(message, timeouts).await.map_err(wire_failure)
}

/// Install the guarded route for wire message `M` on `actor`.
///
/// `local` turns the decoded wire message into the message the actor
/// handles. It runs before the ask, so it is where the authenticated peer is
/// attached; it must never copy authority from the wire payload.
pub(crate) fn route<A, M, W, F>(
    router: &InboundRouter,
    actor: &ActorRef<A>,
    access: InboundAccess,
    timeouts: CallTimeouts,
    local: F,
) where
    A: kameo::Actor + RemoteActor + RemoteMessage<M> + Message<W>,
    M: serde::de::DeserializeOwned + Send + 'static,
    W: Send + 'static,
    F: Fn(PeerRequest, M) -> Result<W, ReplyWire<A, W>> + Send + Sync + 'static,
    <A::Reply as Reply>::Ok: serde::Serialize + Send,
    <A::Reply as Reply>::Error: WireError,
{
    let weak = actor.downgrade();
    let handler = move |origin, message| {
        let weak = weak.clone();
        let message = local(origin, message);
        async move { ask_local(&weak, message?, timeouts).await }
    };
    router.register::<A, M, _, _, _, _>(actor.id(), access, handler);
}

/// Route a message the actor handles as received.
pub(crate) fn route_direct<A, M>(
    router: &InboundRouter,
    actor: &ActorRef<A>,
    access: InboundAccess,
    timeouts: CallTimeouts,
) where
    A: kameo::Actor + RemoteActor + RemoteMessage<M> + Message<M>,
    M: serde::de::DeserializeOwned + Send + 'static,
    <A::Reply as Reply>::Ok: serde::Serialize + Send,
    <A::Reply as Reply>::Error: WireError,
{
    route::<A, M, M, _>(router, actor, access, timeouts, |_, message| Ok(message));
}

/// Use only for reads that are safe under the session grant. Mutations must
/// carry their authenticated origin into the actor, or require full access.
pub(crate) fn route_read<A, M>(router: &InboundRouter, actor: &ActorRef<A>)
where
    A: kameo::Actor + RemoteActor + RemoteMessage<M> + Message<M>,
    M: serde::de::DeserializeOwned + Send + 'static,
    <A::Reply as Reply>::Ok: serde::Serialize + Send,
    <A::Reply as Reply>::Error: WireError,
{
    route_direct::<A, M>(router, actor, InboundAccess::Sessions, READ);
}

/// Accept callbacks only from the session owner selected at attachment time.
/// The destination is specific to one attachment and authorizes no other RPC.
pub(crate) fn register_session_relay(
    router: &InboundRouter,
    relay: &ActorRef<EventRelayActor>,
    owner: libp2p::PeerId,
    session_id: &str,
) {
    macro_rules! register_callback {
        ($message:ty, $session:expr) => {{
            let weak = relay.downgrade();
            let session_id = session_id.to_owned();
            let deliver = move |origin: querymt_remote::mesh_ingress::PeerRequest,
                                message: $message| {
                let weak = weak.clone();
                let matches_attachment =
                    origin.key().peer.as_peer_id() == &owner && ($session)(&message, &session_id);
                async move {
                    if !matches_attachment {
                        return Err(AgentError::MeshAccessDenied);
                    }
                    let relay = weak
                        .upgrade()
                        .ok_or_else(|| AgentError::RemoteActor("session relay stopped".into()))?;
                    relay
                        .tell(message)
                        .mailbox_timeout(Duration::from_secs(3))
                        .send()
                        .await
                        .map_err(|error| AgentError::RemoteActor(error.to_string()))
                }
            };
            router.register::<EventRelayActor, $message, _, _, _, _>(
                relay.id(),
                InboundAccess::Identity,
                deliver,
            );
        }};
    }
    register_callback!(RelayedEvent, |msg: &RelayedEvent, id: &str| msg
        .event
        .session_id
        == id);
    register_callback!(RelayLagged, |msg: &RelayLagged, id: &str| msg.session_id
        == id);
}

// ── EventRelayActor RemoteActor ──────────────────────────────────────────

impl kameo::remote::RemoteActor for EventRelayActor {
    const REMOTE_ID: &'static str = "querymt::EventRelayActor";
}

// ── EventRelayActor RemoteMessage ────────────────────────────────────────

impl kameo::remote::RemoteMessage<RelayLagged> for EventRelayActor {
    const REMOTE_ID: &'static str = "querymt::RelayLagged";
}

impl kameo::remote::RemoteMessage<RelayedEvent> for EventRelayActor {
    const REMOTE_ID: &'static str = "querymt::RelayedEvent";
}
