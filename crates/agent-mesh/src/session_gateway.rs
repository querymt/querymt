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

use crate::event_forwarder::PeerSubscription;
use crate::event_forwarder::{EventForwarder, EventForwarderHandle};
use crate::peer_turn::PeerTurn;
use crate::remote_actor_impl::{
    CONTROL, FAST_INDEX, FAST_READ, READ, ReplyWire, TURN, WireError, ask_local, ask_session,
    wire_failure,
};
use crate::remote_call::{CallTimeouts, RemoteCallError};
use crate::wire::{self, PlainWire, WireMessage};
use kameo::actor::{ActorId, ActorRef, Spawn, WeakActorRef};
use kameo::message::{Context, Message};
use kameo::remote::RemoteMessage;
use kameo::reply::Reply;
use querymt_agent_kernel::agent::file_proxy::{
    FileProxyError, GetFileIndexResponse, ReadRemoteFileResponse, is_shareable_path,
};
use querymt_agent_kernel::agent::local_session::{
    LocalCallError, LocalSession, UnknownOutcome, WeakLocalSession,
};
use querymt_agent_kernel::agent::messages;
use querymt_agent_kernel::agent::session_actor::{PeerInteraction, SessionActor, TurnAuthority};
use querymt_agent_kernel::error::AgentError;
use querymt_remote::mesh_ingress::{InboundAccess, InboundRouter, PeerRequest};
use querymt_remote::peer_access::GrantStore;
use querymt_remote::{DeliveryCertainty, RemoteTransportFailure, RemoteTransportFailureKind};
use std::sync::Arc;

/// The remote actor of one local session.
pub struct SessionGateway {
    session: WeakLocalSession,
    /// The live deliveries to peers' event relays, by relay. Dropped with the
    /// gateway, so a withdrawn gateway (session stopped, mesh replaced) leaves
    /// no forwarder behind. Only the gateway's mailbox changes it (G5).
    forwarders: std::collections::HashMap<ActorId, (String, EventForwarderHandle)>,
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
        Self::spawn(Self::new(session.clone()))
    }

    /// Removes the forwarder of `relay` if it was installed under `name`.
    pub(crate) fn remove_forwarder(&mut self, relay: ActorId, name: &str) -> bool {
        if self
            .forwarders
            .get(&relay)
            .is_some_and(|(installed, _)| installed == name)
        {
            self.forwarders.remove(&relay);
            return true;
        }
        false
    }

    /// An unspawned gateway of `session`, to test the forwarder map.
    #[cfg(test)]
    pub(crate) fn for_test(
        session: &kameo::actor::ActorRef<SessionActor>,
        context: &Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
    ) -> Self {
        let session = LocalSession::new("for-test", session.clone(), context.clone());
        Self::new(session.downgrade())
    }

    #[cfg(test)]
    pub(crate) fn insert_forwarder(
        &mut self,
        relay: ActorId,
        name: &str,
        handle: EventForwarderHandle,
    ) {
        self.forwarders.insert(relay, (name.to_owned(), handle));
    }

    #[cfg(test)]
    pub(crate) fn has_forwarder(&self, relay: ActorId) -> bool {
        self.forwarders.contains_key(&relay)
    }

    fn new(session: WeakLocalSession) -> Self {
        Self {
            session,
            forwarders: std::collections::HashMap::new(),
        }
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
        let gateway = Self::spawn(Self::new(weak.clone()));
        register_session_routes(
            mesh,
            SessionScope {
                gateway: &gateway,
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
    scopes: parking_lot::Mutex<Option<std::collections::HashSet<crate::MeshScopeId>>>,
}

impl Published {
    /// Publishes `gateway` under the session's name in each of `scopes` that
    /// does not hold it. Starts the registrations and returns them.
    pub(crate) fn publish(
        &self,
        gateway: &ActorRef<SessionGateway>,
        scopes: &[crate::MeshScopeId],
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let mut published = self.scopes.lock();
        let Some(published) = published.as_mut() else {
            return Vec::new();
        };
        scopes
            .iter()
            .filter_map(|scope| {
                let name = crate::scope::scoped_session(scope, &self.session_id);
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
                .deregister_actor(&crate::scope::scoped_session(&scope, &self.session_id));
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
    pub(crate) gateway: &'a ActorRef<SessionGateway>,
    pub(crate) session: &'a WeakLocalSession,
}

/// Install the guarded route for the wire message `W` on a gateway.
///
/// The wire message names its session. A request that names another session
/// than the one the gateway serves is refused as "actor not running, not
/// delivered" before any effect, as when the session is gone. `local` builds
/// the kernel message `L` from the decoded wire message and the authenticated
/// peer; it must never copy authority from the payload. The route calls the
/// session through `LocalSession::call`; it does not pass through the
/// gateway's mailbox (design D8, G5).
pub(crate) fn session_route<W, L, F>(
    router: &InboundRouter,
    scope: SessionScope<'_>,
    access: InboundAccess,
    timeouts: CallTimeouts,
    local: F,
) where
    SessionGateway: RemoteMessage<W>,
    SessionActor: Message<L>,
    W: WireMessage + serde::de::DeserializeOwned + Send + 'static,
    L: Send + 'static,
    F: Fn(PeerRequest, W) -> Result<L, ReplyWire<SessionActor, L>> + Send + Sync + 'static,
    <<SessionActor as Message<L>>::Reply as Reply>::Ok: serde::Serialize + Send,
    <<SessionActor as Message<L>>::Reply as Reply>::Error: WireError,
{
    let session = scope.session.clone();
    let session_id: Arc<str> = Arc::from(scope.session.session_id());
    let handler = move |origin, wire: W| {
        let session = session.clone();
        let session_id = session_id.clone();
        // The session must be alive before anything else is looked at: between
        // its stopping and the withdrawal of this route no handler runs (G7).
        let message = if !session.upgrade().is_some_and(|session| session.is_alive()) {
            Err(not_running::<SessionActor, L>())
        } else if wire.session_id() == &*session_id {
            local(origin, wire)
        } else {
            tracing::debug!(
                requested = %wire.session_id(),
                "mesh request for a session this gateway does not serve"
            );
            Err(not_running::<SessionActor, L>())
        };
        async move { ask_session(&session, message?, timeouts).await }
    };
    router.register::<SessionGateway, W, _, _, _, _>(scope.gateway.id(), access, handler);
}

/// Install the guarded route for the wire message `W` whose answer the gateway
/// builds itself from reads of the session (what only a peer is shown), instead
/// of asking the session for one kernel message. The request is checked as
/// [`session_route`] checks it; `serve` gets the authenticated peer, the decoded
/// message and the session, and its failures are the wire error `E`.
pub(crate) fn session_route_with<W, R, E, F, Fut>(
    router: &InboundRouter,
    scope: SessionScope<'_>,
    access: InboundAccess,
    serve: F,
) where
    SessionGateway: RemoteMessage<W>,
    W: WireMessage + serde::de::DeserializeOwned + Send + 'static,
    R: serde::Serialize + Send + 'static,
    E: RemoteCallError + serde::Serialize + Send + 'static,
    F: Fn(PeerRequest, W, LocalSession) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<R, E>> + Send + 'static,
{
    let session = scope.session.clone();
    let session_id: Arc<str> = Arc::from(scope.session.session_id());
    let handler = move |origin, wire: W| {
        let live = session.upgrade().filter(LocalSession::is_alive);
        let served = match live {
            Some(live) if wire.session_id() == &*session_id => Ok(serve(origin, wire, live)),
            Some(_) => {
                tracing::debug!(
                    requested = %wire.session_id(),
                    "mesh request for a session this gateway does not serve"
                );
                Err(not_running_as::<E>())
            }
            None => Err(not_running_as::<E>()),
        };
        async move { served?.await }
    };
    router.register::<SessionGateway, W, _, _, _, _>(scope.gateway.id(), access, handler);
}

fn not_running_as<E: RemoteCallError>() -> E {
    E::transport(RemoteTransportFailure::new(
        RemoteTransportFailureKind::ActorUnavailable,
        DeliveryCertainty::NotDelivered,
        "actor not running",
    ))
}

/// Install the guarded route for the wire message `W` that the gateway itself
/// handles (the subscription messages): the request is checked as
/// [`session_route`] checks it and then asked of the gateway's mailbox, never
/// of the session's, so it does not wait for what the session is doing.
fn gateway_route<W, L, F>(
    router: &InboundRouter,
    scope: SessionScope<'_>,
    access: InboundAccess,
    timeouts: CallTimeouts,
    local: F,
) where
    SessionGateway: RemoteMessage<W> + Message<L>,
    W: WireMessage + serde::de::DeserializeOwned + Send + 'static,
    L: Send + 'static,
    F: Fn(PeerRequest, W) -> L + Send + Sync + 'static,
    <<SessionGateway as Message<L>>::Reply as Reply>::Ok: serde::Serialize + Send,
    <<SessionGateway as Message<L>>::Reply as Reply>::Error: WireError,
{
    let session = scope.session.clone();
    let gateway = scope.gateway.downgrade();
    let session_id: Arc<str> = Arc::from(scope.session.session_id());
    let handler = move |origin, wire: W| {
        let admitted = if !session.upgrade().is_some_and(|session| session.is_alive())
            || wire.session_id() != &*session_id
        {
            Err(not_running::<SessionGateway, L>())
        } else {
            Ok(local(origin, wire))
        };
        let gateway = gateway.clone();
        async move { ask_local(&gateway, admitted?, timeouts).await }
    };
    router.register::<SessionGateway, W, _, _, _, _>(scope.gateway.id(), access, handler);
}

/// The refusal for a request to a session that is not served: "actor not
/// running", not delivered.
fn not_running<A, W: Send + 'static>() -> ReplyWire<A, W>
where
    A: kameo::Actor + Message<W>,
    <<A as Message<W>>::Reply as Reply>::Error: WireError,
{
    ReplyWire::<A, W>::transport(RemoteTransportFailure::new(
        RemoteTransportFailureKind::ActorUnavailable,
        DeliveryCertainty::NotDelivered,
        "actor not running",
    ))
}

/// Route a wire message whose kernel message needs nothing from the connection.
pub(crate) fn session_route_direct<W>(
    router: &InboundRouter,
    scope: SessionScope<'_>,
    access: InboundAccess,
    timeouts: CallTimeouts,
) where
    SessionGateway: RemoteMessage<W>,
    SessionActor: Message<W::Local>,
    W: PlainWire + serde::de::DeserializeOwned + Send + 'static,
    W::Local: Send + 'static,
    <<SessionActor as Message<W::Local>>::Reply as Reply>::Ok: serde::Serialize + Send,
    <<SessionActor as Message<W::Local>>::Reply as Reply>::Error: WireError,
{
    session_route::<W, W::Local, _>(router, scope, access, timeouts, |_, wire| {
        Ok(wire.into_local())
    });
}

/// Session counterpart of
/// [`route_read`](crate::remote_actor_impl::route_read).
pub(crate) fn session_route_read<W>(router: &InboundRouter, scope: SessionScope<'_>)
where
    SessionGateway: RemoteMessage<W>,
    SessionActor: Message<W::Local>,
    W: PlainWire + serde::de::DeserializeOwned + Send + 'static,
    W::Local: Send + 'static,
    <<SessionActor as Message<W::Local>>::Reply as Reply>::Ok: serde::Serialize + Send,
    <<SessionActor as Message<W::Local>>::Reply as Reply>::Error: WireError,
{
    session_route_direct::<W>(router, scope, InboundAccess::Sessions, READ);
}

/// A read of the session that does not use its mailbox, bounded by the reply
/// timeout of `timeouts` (deviations.md DEV-170): a read that does not answer
/// in time fails as a reply that did not come in time, as a call did.
async fn read_within<T, E>(
    timeouts: CallTimeouts,
    read: impl std::future::Future<Output = Result<T, LocalCallError<E>>>,
) -> Result<T, LocalCallError<E>> {
    tokio::time::timeout(timeouts.reply, read)
        .await
        .unwrap_or(Err(LocalCallError::OutcomeUnknown(
            UnknownOutcome::ReplyTimeout,
        )))
}

pub(crate) fn register_session_history(router: &InboundRouter, scope: SessionScope<'_>) {
    session_route_with::<wire::GetHistory, _, _, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        |_, _, session| async move {
            read_within(READ, session.history())
                .await
                .map_err(wire_failure::<_, AgentError>)
        },
    );
    session_route_with::<wire::GetUserPrompts, _, _, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        |_, wire, session| async move {
            read_within(READ, session.user_prompts(wire.message_ids.as_deref()))
                .await
                .map_err(wire_failure::<_, AgentError>)
        },
    );
    session_route_with::<wire::GetToolImage, _, _, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        |_, wire, session| async move {
            use querymt_agent_kernel::extension::SessionEndpoint as _;
            let read = async {
                // A stopped session answers as for the other reads.
                if !session.is_alive() {
                    return Err(LocalCallError::NotRunning);
                }
                let image = session.get_tool_image(wire.call_id).await;
                image.map_err(LocalCallError::Handler)
            };
            read_within(READ, read)
                .await
                .map_err(wire_failure::<_, AgentError>)
        },
    );
    session_route_with::<wire::GetEventStreamChunk, _, _, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        |_, wire, session| async move {
            read_within(READ, session.event_stream_chunk(&wire.into_local()))
                .await
                .map_err(wire_failure::<_, AgentError>)
        },
    );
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
    session_route_read::<wire::SessionDeliveryBarrier>(router, scope);
    session_route_read::<wire::GetSessionControl>(router, scope);
    session_route_read::<wire::GetMode>(router, scope);
    session_route_with::<wire::GetSessionLimits, _, _, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        |_, _, session| async move {
            session
                .session_limits()
                .map_err(wire_failure::<_, AgentError>)
        },
    );
    session_route_with::<wire::GetLlmConfig, _, _, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        move |origin, _, session| {
            let full = matches!(
                origin.grant(),
                Some(querymt_remote::peer_access::PeerGrant::Full)
            );
            async move {
                peer_llm_config(&session, full, READ)
                    .await
                    .map_err(wire_failure::<_, AgentError>)
            }
        },
    );
    session_route_read::<wire::GetReasoningEffort>(router, scope);
    macro_rules! full {
        ($($message:ty),+ $(,)?) => {
            $(session_route_direct::<$message>(router, scope, InboundAccess::Full, READ);)+
        };
    }
    full!(
        wire::SetMode,
        wire::SetReasoningEffort,
        wire::SetLlmConfig,
        wire::SetPlanningContext,
        wire::Undo,
        wire::Redo,
    );
    // Selecting a model on another node spends nothing on this host: that node
    // authorizes and meters the calls, under the caller's own node (a model on
    // the caller's node), or under the caller's model pass or, for Full
    // access, this host's access (a third node). The binding alone confers no
    // use of the model, so the session grant is enough. Selecting one of this
    // host's own models still needs full access.
    session_route::<wire::SetSessionModel, messages::SetSessionModel, _>(
        router,
        scope,
        InboundAccess::Sessions,
        READ,
        |origin, message: wire::SetSessionModel| {
            let full = matches!(
                origin.grant(),
                Some(querymt_remote::peer_access::PeerGrant::Full)
            );
            if full || selects_remote_node(&origin, &message.selection) {
                Ok(messages::SetSessionModel {
                    selection: message.selection,
                })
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
    selection: &querymt_agent_kernel::agent::session_control::SessionModelSelection,
) -> bool {
    selection
        .provider_node_id
        .as_deref()
        .and_then(|node| querymt_remote::NodeId::parse(node).ok())
        .is_some_and(|node| node != origin.key().host)
}

fn register_session_interactions(
    router: &InboundRouter,
    store: Arc<dyn GrantStore>,
    scope: SessionScope<'_>,
) {
    fn interaction<W>(router: &InboundRouter, store: Arc<dyn GrantStore>, scope: SessionScope<'_>)
    where
        SessionGateway: RemoteMessage<W>,
        SessionActor: Message<PeerInteraction<W::Local>>,
        <SessionActor as Message<PeerInteraction<W::Local>>>::Reply:
            Reply<Error = AgentError, Ok: serde::Serialize + Send>,
        W: PlainWire + serde::de::DeserializeOwned + Send + 'static,
        W::Local: Send + 'static,
    {
        session_route::<W, _, _>(
            router,
            scope,
            InboundAccess::Sessions,
            CONTROL,
            move |origin, wire: W| {
                let principal = Arc::new(PeerTurn::from_request(&origin, store.clone())?);
                Ok(PeerInteraction {
                    principal,
                    message: wire.into_local(),
                })
            },
        );
    }
    interaction::<wire::ListPendingInteractions>(router, store.clone(), scope);
    interaction::<wire::ClaimInteractionDelivery>(router, store.clone(), scope);
    interaction::<wire::ResolveInteraction>(router, store, scope);
}

pub(crate) fn register_session_turns(
    router: &InboundRouter,
    store: Arc<dyn GrantStore>,
    scope: SessionScope<'_>,
) {
    // The authority of a turn is the authenticated peer's, never the payload's.
    let authority = |origin: &PeerRequest, store: &Arc<dyn GrantStore>, pass| {
        Ok::<_, AgentError>(TurnAuthority::External(Arc::new(
            PeerTurn::from_request(origin, store.clone())?.with_pass(pass),
        )))
    };
    let prompt_store = store.clone();
    session_route::<wire::Prompt, messages::Prompt, _>(
        router,
        scope,
        InboundAccess::Sessions,
        TURN,
        move |origin, wire| {
            Ok(messages::Prompt {
                authority: authority(&origin, &prompt_store, wire.pass)?,
                req: wire.req,
            })
        },
    );
    let submit_store = store.clone();
    session_route::<wire::SubmitInput, messages::SubmitSessionInput, _>(
        router,
        scope,
        InboundAccess::Sessions,
        CONTROL,
        move |origin, wire| {
            Ok(messages::SubmitSessionInput {
                authority: authority(&origin, &submit_store, wire.pass)?,
                input: wire.input,
            })
        },
    );
    let discard_store = store.clone();
    session_route::<wire::DiscardQueuedInput, messages::DiscardQueuedInput, _>(
        router,
        scope,
        InboundAccess::Sessions,
        CONTROL,
        move |origin, wire| {
            Ok(messages::DiscardQueuedInput {
                authority: authority(&origin, &discard_store, None)?,
                input_id: wire.input_id,
            })
        },
    );
    let status_store = store.clone();
    session_route::<wire::GetRuntimeStatus, messages::GetRuntimeStatus, _>(
        router,
        scope,
        InboundAccess::Sessions,
        CONTROL,
        move |origin, _| {
            let mut message = messages::GetRuntimeStatus;
            message.authority = authority(&origin, &status_store, None)?;
            Ok(message)
        },
    );
    session_route::<wire::Cancel, messages::Cancel, _>(
        router,
        scope,
        InboundAccess::Sessions,
        CONTROL,
        move |origin, _| {
            let mut message = messages::Cancel;
            message.authority = authority(&origin, &store, None)?;
            Ok(message)
        },
    );
}

pub(crate) fn register_file_proxy(router: &InboundRouter, scope: SessionScope<'_>) {
    session_route_with::<wire::GetFileIndex, _, _, _, _>(
        router,
        scope,
        InboundAccess::Filesystem,
        |_, _, session| async move {
            peer_file_index(&session, FAST_INDEX)
                .await
                .map_err(wire_failure::<_, FileProxyError>)
        },
    );
    session_route_with::<wire::ReadRemoteFile, _, _, _, _>(
        router,
        scope,
        InboundAccess::Filesystem,
        |_, wire, session| async move {
            let request = messages::ReadRemoteFile {
                path: wire.path,
                offset: wire.offset,
                limit: wire.limit,
            };
            read_peer_file(&session, request, FAST_READ)
                .await
                .map_err(wire_failure::<_, FileProxyError>)
        },
    );
}

/// The session's LLM config as a mesh peer may see it.
///
/// Only a full grant sees the stored provider parameters and endpoint: they
/// can hold the owner's provider-specific credentials, headers, base URL and
/// system prompt, none of which a session grant bounds.
pub(crate) async fn peer_llm_config(
    session: &LocalSession,
    full: bool,
    timeouts: CallTimeouts,
) -> Result<Option<querymt_agent_kernel::session::store::LLMConfig>, LocalCallError<AgentError>> {
    let config = session.call(messages::GetLlmConfig, timeouts).await?;
    Ok(config.map(|mut config| {
        if !full {
            config.params = None;
            config.endpoint.clear();
        }
        config
    }))
}

/// The session's file index as a mesh peer may see it: only shareable paths.
async fn peer_file_index(
    session: &LocalSession,
    timeouts: CallTimeouts,
) -> Result<GetFileIndexResponse, LocalCallError<FileProxyError>> {
    match session.file_index(timeouts).await {
        Ok(mut index) => {
            index
                .files
                .retain(|entry| is_shareable_path(std::path::Path::new(&entry.path)));
            Ok(index)
        }
        #[cfg(target_os = "linux")]
        Err(LocalCallError::Handler(FileProxyError::IndexNotReady)) => {
            let runtime = session_runtime(session, timeouts).await?;
            let root = runtime
                .cwd
                .as_deref()
                .ok_or(LocalCallError::Handler(FileProxyError::NoWorkingDirectory))?;
            let files =
                querymt_agent_services::tools::builtins::read_shared::list_confined_workspace(root)
                    .await
                    .map_err(|error| LocalCallError::Handler(FileProxyError::ReadError(error)))?;
            Ok(GetFileIndexResponse {
                files,
                generated_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
                workspace_root: root.display().to_string(),
            })
        }
        Err(error) => Err(error),
    }
}

/// The runtime state of a session that a peer's file read is anchored to.
async fn session_runtime<E>(
    session: &LocalSession,
    timeouts: CallTimeouts,
) -> Result<Arc<querymt_agent_kernel::agent::core::SessionRuntime>, LocalCallError<E>> {
    let reply = session
        .call(messages::GetRuntime, timeouts)
        .await
        .map_err(|error| error.map_handler(|never| match never {}))?;
    Ok(reply.0)
}

/// Reads a file of the session's workspace for a mesh peer. The read is
/// anchored to the workspace the session already indexed, not to an ancestor
/// found by a fresh scan that files the peer can reach could influence, and
/// only shareable paths are read.
async fn read_peer_file(
    session: &LocalSession,
    request: messages::ReadRemoteFile,
    timeouts: CallTimeouts,
) -> Result<ReadRemoteFileResponse, LocalCallError<FileProxyError>> {
    use querymt_agent_services::tools::builtins::read_shared::{
        DEFAULT_READ_LIMIT, render_confined_file,
    };
    use std::path::Path;

    let denied = |error| LocalCallError::Handler(error);
    let runtime = session_runtime(session, timeouts).await?;
    let cwd = runtime
        .cwd
        .as_deref()
        .ok_or(denied(FileProxyError::NoWorkingDirectory))?;
    let index = runtime
        .workspace_handle
        .get()
        .and_then(|workspace| workspace.file_index());
    let root = index.as_ref().map_or(cwd, |index| index.root.as_path());
    let supplied = Path::new(&request.path);
    let joined = if supplied.is_absolute() {
        supplied.to_owned()
    } else {
        cwd.join(supplied)
    };
    let relative = joined
        .strip_prefix(root)
        .map_err(|_| denied(FileProxyError::AccessDenied))?;
    if !is_shareable_path(relative) {
        return Err(denied(FileProxyError::AccessDenied));
    }
    let blocks = render_confined_file(
        root,
        relative,
        request.offset,
        request.limit.min(DEFAULT_READ_LIMIT),
    )
    .await
    .map_err(|error| denied(FileProxyError::ReadError(error)))?;
    Ok(ReadRemoteFileResponse::from_blocks(blocks))
}

pub(crate) fn register_session_subscriptions(
    router: &InboundRouter,
    mesh: &querymt_remote::MeshHandle,
    store: Arc<dyn GrantStore>,
    scope: SessionScope<'_>,
) {
    let egress = mesh.sharing_egress();
    gateway_route::<wire::Subscribe, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        FAST_INDEX,
        move |origin, message| InstallSubscription {
            message,
            subscriber: PeerSubscription {
                egress: egress.clone(),
                store: store.clone(),
                changes: origin.take_policy_changes(),
                origin,
            },
        },
    );
    gateway_route::<wire::Unsubscribe, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        FAST_INDEX,
        |origin, message| RemoveSubscription {
            message,
            peer: *origin.key().peer.as_peer_id(),
        },
    );
    gateway_route::<wire::VerifyAttachment, _, _>(
        router,
        scope,
        InboundAccess::Sessions,
        FAST_INDEX,
        |origin, message| CheckAttachment {
            message,
            peer: *origin.key().peer.as_peer_id(),
        },
    );
}

// ── Event subscription (design D8, G4, G9) ───────────────────────────────

/// A peer's subscription to the session's live events, with the authenticated
/// subscriber.
pub(crate) struct InstallSubscription {
    pub(crate) message: wire::Subscribe,
    pub(crate) subscriber: PeerSubscription,
}

/// A peer's unsubscription.
pub(crate) struct RemoveSubscription {
    pub(crate) message: wire::Unsubscribe,
    pub(crate) peer: libp2p::PeerId,
}

/// An attaching agent's check of its subscription.
pub(crate) struct CheckAttachment {
    pub(crate) message: wire::VerifyAttachment,
    pub(crate) peer: libp2p::PeerId,
}

/// Success acknowledges that the forwarder is installed, never merely that
/// the request was received. The new forwarder subscribes to the fanout
/// before the one it replaces is dropped, so no event is missed (G9).
impl Message<InstallSubscription> for SessionGateway {
    type Reply = Result<(), AgentError>;

    async fn handle(
        &mut self,
        msg: InstallSubscription,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let InstallSubscription {
            message: msg,
            mut subscriber,
        } = msg;
        // Unsubscribe identifies a relay by sequence ID and peer-scoped name.
        if msg.relay_dht_name.trim().is_empty() {
            return Err(AgentError::RemoteActor(
                "SubscribeEvents requires a non-empty relay_dht_name for unsubscribe identity"
                    .to_string(),
            ));
        }
        let relay_ref = msg.relay_ref.clone();
        let relay_id = relay_ref.id();
        if relay_id.sequence_id() != msg.relay_actor_id
            || relay_id.peer_id() != Some(subscriber.origin.key().peer.as_peer_id())
            || !subscriber.is_current().await
        {
            return Err(AgentError::MeshAccessDenied);
        }
        let session = self
            .session
            .upgrade()
            .filter(LocalSession::is_alive)
            .ok_or_else(|| AgentError::RemoteActor("actor not running".to_string()))?;
        let fanout = session.events().ok_or_else(|| {
            AgentError::RemoteActor("the session has no event stream to subscribe to".to_string())
        })?;
        let session_id = session.session_id().to_owned();
        let egress = subscriber.egress.clone();
        let handle = EventForwarder::start_with_policy(
            fanout,
            relay_ref,
            format!("session:{session_id}"),
            session_id.clone(),
            egress,
            Some(subscriber),
        );
        // The new forwarder is already subscribed: only now is the old one dropped.
        let previous = self
            .forwarders
            .insert(relay_id, (msg.relay_dht_name.clone(), handle));
        drop(previous);
        tracing::debug!(
            session_id,
            relay_actor_id = msg.relay_actor_id,
            "SubscribeEvents installed EventForwarder"
        );
        Ok(())
    }
}

impl Message<RemoveSubscription> for SessionGateway {
    type Reply = Result<(), AgentError>;

    async fn handle(
        &mut self,
        msg: RemoveSubscription,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let id = ActorId::new_with_peer_id(msg.message.relay_actor_id, msg.peer);
        self.remove_forwarder(id, &msg.message.relay_dht_name);
        Ok(())
    }
}

impl Message<CheckAttachment> for SessionGateway {
    type Reply = Result<messages::AttachmentStatus, AgentError>;

    async fn handle(
        &mut self,
        msg: CheckAttachment,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let id = ActorId::new_with_peer_id(msg.message.relay_actor_id, msg.peer);
        // A forwarder that ended (grant lost, relay gone, a handler error from
        // the relay) stays in the map until replaced or unsubscribed, so both
        // checks are needed.
        let subscribed = self.forwarders.get(&id).is_some_and(|(name, handle)| {
            *name == msg.message.relay_dht_name && !handle.is_finished()
        });
        Ok(messages::AttachmentStatus { subscribed })
    }
}
