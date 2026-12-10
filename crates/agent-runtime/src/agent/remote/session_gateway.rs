//! `SessionGateway`: the remote identity of a session (design D8).
//!
//! A gateway is an actor with `RemoteActor::REMOTE_ID = "querymt::SessionActor"`.
//! References handed to peers, the router key and the published names of a
//! session all use the gateway's actor id. It is created together with the
//! session's export when a mesh is set (see `session_exports`), and
//! it registers the session's routes on the mesh's [`InboundRouter`].
//!
//! A route does not pass through the gateway's mailbox: it calls the session
//! through `LocalSession::call` (G5), holding the session weakly, so a route
//! does not keep the session's actor alive.
//!
//! ## Why manual impls instead of derive macros?
//!
//! `#[derive(RemoteActor)]` and `#[remote_message]` expand to code referencing
//! `kameo::remote::*`, which only exists when `kameo/remote` is enabled, and a
//! derive cannot be applied conditionally on a feature. Only the trait
//! implementations live here: a node never dispatches through kameo's own
//! message registry.

use crate::agent::local_session::{LocalSession, WeakLocalSession};
use crate::agent::messages;
use crate::agent::remote::event_forwarder::PeerSubscription;
use crate::agent::remote::remote_actor_impl::{
    CONTROL, FAST_INDEX, FAST_READ, READ, ReplyWire, TURN, WireError, ask_session,
};
use crate::agent::remote::remote_call::{CallTimeouts, RemoteCallError};
use crate::agent::session_actor::{
    PeerInteraction, PeerTurn, SessionActor, SubscribePeerEvents, TurnAuthority,
    UnsubscribePeerEvents, VerifyPeerAttachment,
};
use crate::error::AgentError;
use kameo::actor::{ActorRef, Spawn, WeakActorRef};
use kameo::message::Message;
use kameo::remote::RemoteMessage;
use kameo::reply::Reply;
use querymt_remote::mesh_ingress::{InboundAccess, InboundRouter, PeerRequest};
use querymt_remote::peer_access::GrantStore;
use querymt_remote::{DeliveryCertainty, RemoteTransportFailure, RemoteTransportFailureKind};
use std::sync::Arc;

/// The remote actor of one local session.
pub struct SessionGateway {
    session: WeakLocalSession,
}

impl kameo::Actor for SessionGateway {
    type Args = Self;
    type Error = kameo::error::Infallible;

    fn name() -> &'static str {
        "SessionGateway"
    }

    async fn on_start(args: Self::Args, _actor_ref: ActorRef<Self>) -> Result<Self, Self::Error> {
        Ok(args)
    }
}

impl kameo::remote::RemoteActor for SessionGateway {
    const REMOTE_ID: &'static str = "querymt::SessionActor";
}

impl SessionGateway {
    /// The session this gateway serves.
    #[must_use]
    pub fn session_id(&self) -> &str {
        self.session.session_id()
    }

    /// A gateway with no routes, for fixtures that register the routes they need.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn spawn_unrouted(session: &WeakLocalSession) -> ActorRef<Self> {
        Self::spawn(Self {
            session: session.clone(),
        })
    }

    /// Spawns the gateway of `session` and registers its routes on `mesh`.
    /// The routes are in place when this returns, so the gateway's id can be
    /// handed to peers at once.
    ///
    /// The gateway watches the session's shutdown, one way and without
    /// `ActorRef::link` (a link would stop the session when the gateway dies
    /// abnormally): when the session stops it withdraws its routes,
    /// deregisters its names and stops (G6, G7).
    pub(crate) fn serve(
        mesh: &querymt_remote::MeshHandle,
        session: &LocalSession,
    ) -> ServedSession {
        let weak = session.downgrade();
        let gateway = Self::spawn(Self {
            session: weak.clone(),
        });
        register_session_routes(
            mesh,
            SessionScope {
                gateway: gateway.id(),
                session: &weak,
            },
        );
        let published = Arc::new(Published {
            mesh: mesh.clone(),
            gateway: gateway.id(),
            session_id: session.session_id().to_owned(),
            scopes: parking_lot::Mutex::new(Some(Default::default())),
        });
        let (actor, watched, ended) = (
            session.actor().downgrade(),
            published.clone(),
            gateway.downgrade(),
        );
        tokio::spawn(async move {
            // The gateway's own end (an export withdrawn) ends the watch.
            tokio::select! {
                () = actor.wait_for_shutdown() => {
                    watched.withdraw();
                    if let Some(gateway) = ended.upgrade() {
                        gateway.kill();
                    }
                }
                () = ended.wait_for_shutdown() => {}
            }
        });
        ServedSession { gateway, published }
    }
}

/// A gateway and what it has put on the mesh.
pub(crate) struct ServedSession {
    pub(crate) gateway: ActorRef<SessionGateway>,
    pub(crate) published: Arc<Published>,
}

/// What a gateway has put on the mesh: its routes (under its actor id) and
/// the names it is published under, one per scope.
pub(crate) struct Published {
    mesh: querymt_remote::MeshHandle,
    gateway: kameo::actor::ActorId,
    session_id: String,
    /// The scopes the gateway is published in; `None` once it was withdrawn,
    /// which is final: a publication that raced the withdrawal registers nothing.
    scopes:
        parking_lot::Mutex<Option<std::collections::HashSet<crate::agent::remote::MeshScopeId>>>,
}

impl Published {
    /// Publishes `gateway` under the session's name in each of `scopes` that
    /// does not hold it. Starts the registrations and returns them.
    pub(crate) fn publish(
        &self,
        gateway: &ActorRef<SessionGateway>,
        scopes: &[crate::agent::remote::MeshScopeId],
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let mut published = self.scopes.lock();
        let Some(published) = published.as_mut() else {
            return Vec::new();
        };
        scopes
            .iter()
            .filter_map(|scope| {
                let name = crate::agent::remote::scope::scoped_session(scope, &self.session_id);
                // Leaving a scope can remove its callbacks without changing the export runtime.
                (published.insert(scope.clone()) || !self.mesh.has_re_register_fn(&name))
                    .then(|| self.mesh.start_register_actor(gateway.clone(), name))
            })
            .collect()
    }

    /// Withdraws the routes and deregisters the names, for good: nothing is
    /// published afterwards. A second call finds nothing to do.
    pub(crate) fn withdraw(&self) {
        let scopes = self.scopes.lock().take().unwrap_or_default();
        self.mesh.inbound_router().withdraw_actor(self.gateway);
        for scope in scopes {
            self.mesh
                .deregister_actor(&crate::agent::remote::scope::scoped_session(
                    &scope,
                    &self.session_id,
                ));
        }
    }
}

/// Where the gateway of a session can be found by code that holds the
/// session's [`LocalSession`] (the node manager's handoff). The mesh
/// extension sets it when it creates a gateway and clears it when it withdraws
/// it. Holds the gateway weakly.
#[derive(Default)]
pub(crate) struct GatewaySlot(parking_lot::Mutex<Option<WeakActorRef<SessionGateway>>>);

impl GatewaySlot {
    pub(crate) fn set(&self, gateway: Option<&ActorRef<SessionGateway>>) {
        *self.0.lock() = gateway.map(ActorRef::downgrade);
    }

    /// The running gateway of the session, if there is one.
    pub(crate) fn get(&self) -> Option<ActorRef<SessionGateway>> {
        self.0
            .lock()
            .as_ref()
            .and_then(WeakActorRef::upgrade)
            .filter(ActorRef::is_alive)
    }
}

// ── Routes ───────────────────────────────────────────────────────────────

/// The session a gateway serves, and the gateway's own id: what a route is
/// registered under on the router.
#[derive(Clone, Copy)]
pub(crate) struct SessionScope<'a> {
    pub(crate) gateway: kameo::actor::ActorId,
    pub(crate) session: &'a WeakLocalSession,
}

/// Install the guarded route for session message `M` on a gateway.
///
/// The wire payload is [`messages::ForSession<M>`]. A request that names
/// another session than the one the gateway serves is refused as "actor not
/// running, not delivered" before any effect, as when the session is gone.
/// Only the sharing protocol is accepted: a legacy-format request carries no
/// session id. The route calls the session through `LocalSession::call`; it
/// does not pass through the gateway's mailbox (design D8, G5).
pub(crate) fn session_route<M, W, F>(
    router: &InboundRouter,
    scope: SessionScope<'_>,
    access: InboundAccess,
    timeouts: CallTimeouts,
    local: F,
) where
    SessionGateway: RemoteMessage<messages::ForSession<M>>,
    SessionActor: Message<W>,
    M: serde::de::DeserializeOwned + Send + 'static,
    W: Send + 'static,
    F: Fn(PeerRequest, M) -> Result<W, ReplyWire<SessionActor, W>> + Send + Sync + 'static,
    <<SessionActor as Message<W>>::Reply as Reply>::Ok: serde::Serialize + Send,
    <<SessionActor as Message<W>>::Reply as Reply>::Error: WireError,
{
    let session = scope.session.clone();
    let session_id: Arc<str> = Arc::from(scope.session.session_id());
    let handler = move |origin, wrapped: messages::ForSession<M>| {
        let session = session.clone();
        let session_id = session_id.clone();
        // The session must be alive before anything else is looked at: between
        // its stopping and the withdrawal of this route no handler runs (G7).
        let message = if !session.upgrade().is_some_and(|session| session.is_alive()) {
            Err(not_running::<W>())
        } else if wrapped.session_id == *session_id {
            local(origin, wrapped.message)
        } else {
            tracing::debug!(
                requested = %wrapped.session_id,
                "mesh request for a session this gateway does not serve"
            );
            Err(not_running::<W>())
        };
        async move { ask_session(&session, message?, timeouts).await }
    };
    router.register::<SessionGateway, messages::ForSession<M>, _, _, _, _>(
        scope.gateway,
        access,
        handler,
    );
}

/// The refusal for a request to a session that is not served: "actor not
/// running", not delivered.
fn not_running<W: Send + 'static>() -> ReplyWire<SessionActor, W>
where
    SessionActor: Message<W>,
    <<SessionActor as Message<W>>::Reply as Reply>::Error: WireError,
{
    ReplyWire::<SessionActor, W>::transport(RemoteTransportFailure::new(
        RemoteTransportFailureKind::ActorUnavailable,
        DeliveryCertainty::NotDelivered,
        "actor not running",
    ))
}

/// Route a session message the actor handles as received.
pub(crate) fn session_route_direct<M>(
    router: &InboundRouter,
    scope: SessionScope<'_>,
    access: InboundAccess,
    timeouts: CallTimeouts,
) where
    SessionGateway: RemoteMessage<messages::ForSession<M>>,
    SessionActor: Message<M>,
    M: serde::de::DeserializeOwned + Send + 'static,
    <<SessionActor as Message<M>>::Reply as Reply>::Ok: serde::Serialize + Send,
    <<SessionActor as Message<M>>::Reply as Reply>::Error: WireError,
{
    session_route::<M, M, _>(router, scope, access, timeouts, |_, message| Ok(message));
}

/// Session counterpart of
/// [`route_read`](crate::agent::remote::remote_actor_impl::route_read).
pub(crate) fn session_route_read<M>(router: &InboundRouter, scope: SessionScope<'_>)
where
    SessionGateway: RemoteMessage<messages::ForSession<M>>,
    SessionActor: Message<M>,
    M: serde::de::DeserializeOwned + Send + 'static,
    <<SessionActor as Message<M>>::Reply as Reply>::Ok: serde::Serialize + Send,
    <<SessionActor as Message<M>>::Reply as Reply>::Error: WireError,
{
    session_route_direct::<M>(router, scope, InboundAccess::Sessions, READ);
}

pub(crate) fn register_session_history(router: &InboundRouter, scope: SessionScope<'_>) {
    session_route_read::<messages::GetHistory>(router, scope);
    session_route_read::<messages::GetUserPrompts>(router, scope);
    session_route_read::<messages::GetEventStreamChunk>(router, scope);
}

/// Registers every session route of the gateway `scope.gateway` on `mesh`.
pub(crate) fn register_session_routes(mesh: &querymt_remote::MeshHandle, scope: SessionScope<'_>) {
    let (router, store) = (mesh.inbound_router(), mesh.quota_store());
    register_session_history(router, scope);
    register_session_controls(router, scope);
    register_file_proxy(router, scope);
    register_session_subscriptions(router, mesh, store.clone(), scope);
    register_session_turns(router, store.clone(), scope);
    register_session_interactions(router, store.clone(), scope);
}

/// Reads of session state, and controls that change the session's model,
/// tools context or workspace. Those controls are not bounded by a session
/// grant's model and tool limits, so they need full access.
fn register_session_controls(router: &InboundRouter, scope: SessionScope<'_>) {
    session_route_read::<messages::SessionDeliveryBarrier>(router, scope);
    session_route_read::<messages::GetSessionControl>(router, scope);
    session_route_read::<messages::GetMode>(router, scope);
    session_route_read::<messages::GetSessionLimits>(router, scope);
    session_route::<messages::GetLlmConfig, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        READ,
        |origin, _| {
            Ok(crate::agent::session_actor::GetPeerLlmConfig {
                full: matches!(
                    origin.grant(),
                    Some(querymt_remote::peer_access::PeerGrant::Full)
                ),
            })
        },
    );
    session_route_read::<messages::GetReasoningEffort>(router, scope);
    macro_rules! full {
        ($($message:ty),+ $(,)?) => {
            $(session_route_direct::<$message>(router, scope, InboundAccess::Full, READ);)+
        };
    }
    full!(
        messages::SetMode,
        messages::SetReasoningEffort,
        messages::SetLlmConfig,
        messages::SetPlanningContext,
        messages::Undo,
        messages::Redo,
    );
    // Selecting a model on another node spends nothing on this host: that node
    // authorizes and meters the calls, under the caller's own node (a model on
    // the caller's node), or under the caller's model pass or, for Full
    // access, this host's access (a third node). The binding alone confers no
    // use of the model, so the session grant is enough. Selecting one of this
    // host's own models still needs full access.
    session_route::<messages::SetSessionModel, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        READ,
        |origin, message: messages::SetSessionModel| {
            let full = matches!(
                origin.grant(),
                Some(querymt_remote::peer_access::PeerGrant::Full)
            );
            if full || selects_remote_node(&origin, &message.selection) {
                Ok(message)
            } else {
                tracing::warn!(
                    peer = %origin.key().peer,
                    model = %message.selection.model_id,
                    provider_node = message.selection.provider_node_id.as_deref().unwrap_or(""),
                    "mesh model selection denied: only full access may select a model on this host"
                );
                Err(AgentError::MeshAccessDenied)
            }
        },
    );
}

/// Whether `selection` pins the session's model to a node other than this host.
fn selects_remote_node(
    origin: &PeerRequest,
    selection: &crate::agent::session_control::SessionModelSelection,
) -> bool {
    selection
        .provider_node_id
        .as_deref()
        .and_then(|node| querymt_remote::NodeId::parse(node).ok())
        .is_some_and(|node| node != origin.key().host)
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "callers pass `Arc<dyn QuotaStore>`; by-value is what upcasts it to `Arc<dyn GrantStore>`"
)]
fn register_session_interactions(
    router: &InboundRouter,
    store: Arc<dyn GrantStore>,
    scope: SessionScope<'_>,
) {
    fn interaction<M>(router: &InboundRouter, store: &Arc<dyn GrantStore>, scope: SessionScope<'_>)
    where
        SessionGateway: RemoteMessage<messages::ForSession<M>>,
        SessionActor: Message<PeerInteraction<M>>,
        <SessionActor as Message<PeerInteraction<M>>>::Reply:
            Reply<Error = AgentError, Ok: serde::Serialize + Send>,
        M: serde::de::DeserializeOwned + Send + 'static,
    {
        let store = store.clone();
        session_route::<M, _, _>(
            router,
            scope,
            InboundAccess::Sessions,
            CONTROL,
            move |origin, message| {
                let peer = Arc::new(PeerTurn::from_request(&origin, store.clone())?);
                Ok(PeerInteraction { peer, message })
            },
        );
    }
    interaction::<messages::ListPendingInteractions>(router, &store, scope);
    interaction::<messages::ClaimInteractionDelivery>(router, &store, scope);
    interaction::<messages::ResolveInteraction>(router, &store, scope);
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "callers pass `Arc<dyn QuotaStore>`; by-value is what upcasts it to `Arc<dyn GrantStore>`"
)]
pub(crate) fn register_session_turns(
    router: &InboundRouter,
    store: Arc<dyn GrantStore>,
    scope: SessionScope<'_>,
) {
    fn turn<M>(
        router: &InboundRouter,
        store: &Arc<dyn GrantStore>,
        scope: SessionScope<'_>,
        timeouts: CallTimeouts,
        authority: fn(&mut M) -> &mut TurnAuthority,
        pass: fn(&mut M) -> Option<querymt_remote::ModelPass>,
    ) where
        SessionGateway: RemoteMessage<messages::ForSession<M>>,
        SessionActor: Message<M>,
        <SessionActor as Message<M>>::Reply: Reply<Ok: serde::Serialize + Send>,
        <<SessionActor as Message<M>>::Reply as Reply>::Error: WireError<Wire = AgentError>,
        M: serde::de::DeserializeOwned + Send + 'static,
    {
        let store = store.clone();
        session_route::<M, M, _>(
            router,
            scope,
            InboundAccess::Sessions,
            timeouts,
            move |origin, mut message| {
                let pass = pass(&mut message);
                *authority(&mut message) = TurnAuthority::Peer(Arc::new(
                    PeerTurn::from_request(&origin, store.clone())?.with_pass(pass),
                ));
                Ok(message)
            },
        );
    }
    turn::<messages::Prompt>(
        router,
        &store,
        scope,
        TURN,
        |msg| &mut msg.authority,
        |msg| msg.pass.take(),
    );
    turn::<messages::SubmitSessionInput>(
        router,
        &store,
        scope,
        CONTROL,
        |msg| &mut msg.authority,
        |msg| msg.pass.take(),
    );
    turn::<messages::DiscardQueuedInput>(
        router,
        &store,
        scope,
        CONTROL,
        |msg| &mut msg.authority,
        |_| None,
    );
    turn::<messages::GetRuntimeStatus>(
        router,
        &store,
        scope,
        CONTROL,
        |msg| &mut msg.authority,
        |_| None,
    );
    turn::<messages::Cancel>(
        router,
        &store,
        scope,
        CONTROL,
        |msg| &mut msg.authority,
        |_| None,
    );
}

pub(crate) fn register_file_proxy(router: &InboundRouter, scope: SessionScope<'_>) {
    use crate::agent::session_actor::{GetPeerFileIndex, ReadPeerFile};

    session_route::<messages::GetFileIndex, _, _>(
        router,
        scope,
        InboundAccess::Filesystem,
        FAST_INDEX,
        |_, _| Ok(GetPeerFileIndex),
    );
    session_route::<messages::ReadRemoteFile, _, _>(
        router,
        scope,
        InboundAccess::Filesystem,
        FAST_READ,
        |_, message| Ok(ReadPeerFile(message)),
    );
}

pub(crate) fn register_session_subscriptions(
    router: &InboundRouter,
    mesh: &querymt_remote::MeshHandle,
    store: Arc<dyn GrantStore>,
    scope: SessionScope<'_>,
) {
    let egress = mesh.sharing_egress();
    session_route::<messages::SubscribeEvents, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        FAST_INDEX,
        move |origin, message| {
            Ok(SubscribePeerEvents {
                message,
                subscriber: PeerSubscription {
                    egress: egress.clone(),
                    store: store.clone(),
                    changes: origin.take_policy_changes(),
                    origin,
                },
            })
        },
    );
    session_route::<messages::UnsubscribeEvents, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        FAST_INDEX,
        |origin, message| {
            Ok(UnsubscribePeerEvents {
                message,
                peer: *origin.key().peer.as_peer_id(),
            })
        },
    );
    session_route::<messages::VerifyAttachment, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        FAST_INDEX,
        |origin, message| {
            Ok(VerifyPeerAttachment {
                message,
                peer: *origin.key().peer.as_peer_id(),
            })
        },
    );
}

// ── RemoteMessage implementations ────────────────────────────────────────
//
// Each message type needs `impl RemoteMessage<Msg> for SessionGateway`, which
// gives it the id the sharing protocol routes on. The messages are reachable
// only through the routes installed on the `InboundRouter`.

macro_rules! remote_msg_impl {
    ($msg_ty:ty, $remote_id:expr) => {
        impl kameo::remote::RemoteMessage<$msg_ty> for SessionGateway {
            const REMOTE_ID: &'static str = $remote_id;
        }
    };
}

/// A session request over the sharing protocol keeps the message id of the
/// message it carries; only the payload type differs.
impl<M> kameo::remote::RemoteMessage<messages::ForSession<M>> for SessionGateway
where
    SessionGateway: kameo::remote::RemoteMessage<M>,
{
    const REMOTE_ID: &'static str = <SessionGateway as kameo::remote::RemoteMessage<M>>::REMOTE_ID;
}

// ── Register all remotely-accessible messages ────────────────────────────

remote_msg_impl!(messages::Prompt, "querymt::Prompt");
remote_msg_impl!(messages::SubmitSessionInput, "querymt::SubmitSessionInput");
remote_msg_impl!(messages::DiscardQueuedInput, "querymt::DiscardQueuedInput");
remote_msg_impl!(messages::Cancel, "querymt::Cancel");
remote_msg_impl!(messages::SetMode, "querymt::SetMode");
remote_msg_impl!(messages::GetMode, "querymt::GetMode");
remote_msg_impl!(messages::GetSessionControl, "querymt::GetSessionControl");
remote_msg_impl!(messages::Undo, "querymt::Undo");
remote_msg_impl!(messages::Redo, "querymt::Redo");
remote_msg_impl!(messages::SetSessionModel, "querymt::SetSessionModel");
remote_msg_impl!(messages::GetHistory, "querymt::GetHistory");
remote_msg_impl!(messages::GetUserPrompts, "querymt::GetUserPrompts");
remote_msg_impl!(
    messages::GetEventStreamChunk,
    "querymt::GetEventStreamChunk"
);
remote_msg_impl!(messages::GetLlmConfig, "querymt::GetLlmConfig");
remote_msg_impl!(messages::GetSessionLimits, "querymt::GetSessionLimits");
remote_msg_impl!(messages::GetRuntimeStatus, "querymt::GetRuntimeStatus");
remote_msg_impl!(
    messages::SessionDeliveryBarrier,
    "querymt::SessionDeliveryBarrier"
);
remote_msg_impl!(messages::SetLlmConfig, "querymt::SetLlmConfig");
remote_msg_impl!(messages::SubscribeEvents, "querymt::SubscribeEvents");
remote_msg_impl!(messages::UnsubscribeEvents, "querymt::UnsubscribeEvents");
remote_msg_impl!(messages::VerifyAttachment, "querymt::VerifyAttachment");
remote_msg_impl!(messages::SetPlanningContext, "querymt::SetPlanningContext");
remote_msg_impl!(messages::GetFileIndex, "querymt::GetFileIndex");
remote_msg_impl!(messages::ReadRemoteFile, "querymt::ReadRemoteFile");
remote_msg_impl!(messages::SetReasoningEffort, "querymt::SetReasoningEffort");
remote_msg_impl!(messages::GetReasoningEffort, "querymt::GetReasoningEffort");

remote_msg_impl!(
    messages::ListPendingInteractions,
    "querymt::ListPendingInteractions"
);
remote_msg_impl!(
    messages::ClaimInteractionDelivery,
    "querymt::ClaimInteractionDelivery"
);
remote_msg_impl!(messages::ResolveInteraction, "querymt::ResolveInteraction");

#[cfg(test)]
mod for_session_tests {
    use super::*;

    #[test]
    fn for_session_round_trips_unit_and_struct_messages() {
        let wrapped = messages::ForSession {
            session_id: "s-1".to_string(),
            message: messages::GetMode,
        };
        let bytes = rmp_serde::to_vec_named(&wrapped).unwrap();
        let decoded: messages::ForSession<messages::GetMode> =
            rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(decoded.session_id, "s-1");

        let wrapped = messages::ForSession {
            session_id: "s-2".to_string(),
            message: messages::SetMode {
                mode: crate::agent::core::AgentMode::Plan,
            },
        };
        let bytes = rmp_serde::to_vec_named(&wrapped).unwrap();
        let decoded: messages::ForSession<messages::SetMode> =
            rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(decoded.session_id, "s-2");
        assert_eq!(decoded.message.mode, crate::agent::core::AgentMode::Plan);
    }

    #[test]
    fn for_session_keeps_the_inner_message_id() {
        assert_eq!(
            <SessionGateway as RemoteMessage<messages::ForSession<messages::Cancel>>>::REMOTE_ID,
            <SessionGateway as RemoteMessage<messages::Cancel>>::REMOTE_ID,
        );
        assert_eq!(
            <SessionGateway as RemoteMessage<messages::ForSession<messages::GetMode>>>::REMOTE_ID,
            "querymt::GetMode"
        );
    }
}
