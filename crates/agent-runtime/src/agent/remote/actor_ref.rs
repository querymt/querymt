//! `SessionActorRef` — location-transparent reference to a `SessionActor`.
//!
//! Every place that currently holds `ActorRef<SessionActor>` switches to
//! `SessionActorRef`. For the `Local` variant, each method delegates to
//! `actor_ref.ask(msg).await`. For the `Remote` variant (behind the `remote`
//! feature), each method delegates to `remote_ref.ask(&msg).await`.

use crate::acp::protocol::{Error as AcpError, PromptRequest, PromptResponse};
use crate::agent::core::AgentMode;
use crate::agent::file_proxy::{FileProxyError, GetFileIndexResponse, ReadRemoteFileResponse};
use crate::agent::messages;
#[cfg(feature = "remote")]
use crate::agent::remote::remote_actor_impl::WireError;
#[cfg(feature = "remote")]
use crate::agent::remote::remote_call::{CallTimeouts, RemoteCallError};
use crate::agent::session_actor::SessionActor;
use crate::agent::session_control::{
    SessionControlState, SessionControlTransition, SessionModelSelection,
};
use crate::agent::undo::{RedoResult, UndoError, UndoResult};
use crate::error::AgentError;
use crate::session::store::LLMConfig;
use kameo::actor::ActorRef;
use querymt::chat::ReasoningEffort;
use querymt_agent_core::events::SessionLimits;
use querymt_agent_core::model::AgentMessage;
use std::time::Duration;

/// Location-transparent reference to a `SessionActor`.
///
/// Wraps either a local `ActorRef<SessionActor>` or (with the `remote` feature)
/// a `RemoteActorRef<SessionActor>`. All public methods have identical signatures
/// regardless of variant — the transport is an implementation detail.
#[derive(Clone, Debug)]
pub enum SessionActorRef {
    /// Actor lives in this process.
    Local(ActorRef<SessionActor>),

    /// Actor lives on a remote node in the kameo mesh.
    #[cfg(feature = "remote")]
    Remote(RemoteSession),
}

/// The error type a session route returns on the wire for message `M`: what
/// the holder decodes. It differs from the reply's own error type for replies
/// that cannot fail, whose routes still report a stopped actor or a refused
/// session as a typed [`AgentError`].
#[cfg(feature = "remote")]
type WireOf<M> = <<<SessionActor as kameo::message::Message<M>>::Reply as kameo::reply::Reply>::Error as WireError>::Wire;

/// A session served by an actor on another node.
#[cfg(feature = "remote")]
#[derive(Clone, Debug)]
pub struct RemoteSession {
    pub actor_ref: kameo::actor::RemoteActorRef<SessionActor>,
    /// Human-readable label for the peer, e.g. "dev-gpu". Used in UI display.
    pub peer_label: String,
    /// Stable node id for routing/identity; display should continue using `peer_label`.
    pub remote_node_id: Option<String>,
    /// Transport used to negotiate sharing with the session owner.
    pub mesh: Option<std::sync::Arc<crate::agent::remote::MeshHandle>>,
    /// The session the owner's actor serves. Every request names it, and the
    /// owner refuses a request for another session.
    pub session_id: String,
}

#[cfg(feature = "remote")]
impl RemoteSession {
    /// The owner's node, for error messages.
    pub(crate) fn node(&self) -> &str {
        self.remote_node_id.as_deref().unwrap_or(&self.peer_label)
    }

    /// Ask the session actor on the owner's node.
    ///
    /// Over the sharing protocol the message travels as
    /// [`messages::ForSession`], so the owner can refuse a reference that now
    /// belongs to another session. Without a mesh handle (a bare reference in
    /// tests) or on a mesh without access policy, the plain Kameo ask carries the
    /// message alone. A mismatch of the message id, or an owner that does not
    /// speak the sharing protocol while this mesh does, means the owner runs an
    /// incompatible build.
    ///
    /// # Errors
    ///
    /// Returns the remote handler error, an access refusal, a typed transport
    /// failure or the incompatible-build error, translated into `T`.
    pub(crate) async fn ask<M, T>(
        &self,
        message: M,
        timeouts: CallTimeouts,
    ) -> Result<<<SessionActor as kameo::message::Message<M>>::Reply as kameo::reply::Reply>::Ok, T>
    where
        SessionActor: kameo::message::Message<M>
            + kameo::remote::RemoteMessage<M>
            + kameo::remote::RemoteMessage<messages::ForSession<M>>,
        M: serde::Serialize + Send + Sync + 'static,
        <<SessionActor as kameo::message::Message<M>>::Reply as kameo::reply::Reply>::Ok:
            serde::de::DeserializeOwned,
        <<SessionActor as kameo::message::Message<M>>::Reply as kameo::reply::Reply>::Error:
            serde::de::DeserializeOwned + WireError,
        WireOf<M>: serde::de::DeserializeOwned + std::fmt::Debug + std::fmt::Display + Into<T>,
        T: RemoteCallError,
    {
        use querymt_remote::peer_access::SharingProtocol;
        use querymt_remote::request_timeout::{
            RemoteAskFailure, SharingAskError, ask_sharing_v1_with_timeouts,
        };

        let message_id = <SessionActor as kameo::remote::RemoteMessage<M>>::REMOTE_ID;
        if let Some(result) = self.loopback_v1::<M>(&message, timeouts).await {
            return result
                .map_err(|failure| translate_failure(self.node(), message_id, timeouts, failure));
        }
        let result: Result<_, RemoteAskFailure<WireOf<M>>> = match self.mesh.as_deref() {
            Some(mesh) => {
                let peer = self.actor_ref.id().peer_id().copied();
                let protocol = match peer {
                    Some(peer) => mesh.select_sharing_protocol(peer, timeouts.reply).await,
                    None => Err(querymt_remote::mesh_ingress::SharingCallError::Unavailable),
                };
                match protocol {
                    Ok(SharingProtocol::V1) => {
                        ask_sharing_v1_with_timeouts::<SessionActor, messages::ForSession<M>, _, _>(
                            mesh,
                            &self.actor_ref,
                            &messages::ForSession {
                                session_id: self.session_id.clone(),
                                message,
                            },
                            timeouts.mailbox,
                            timeouts.reply,
                        )
                        .await
                        .map_err(RemoteAskFailure::from)
                    }
                    // A guarded runtime negotiated the legacy format: the owner
                    // does not speak the sharing protocol, so it runs a build
                    // that cannot check the session id. Never send it a bare
                    // session message.
                    Ok(SharingProtocol::Legacy) if mesh.sharing_enabled() => Err(
                        RemoteAskFailure::Transport(querymt_remote::RemoteTransportFailure::new(
                            querymt_remote::RemoteTransportFailureKind::ProtocolMismatch,
                            querymt_remote::DeliveryCertainty::NotDelivered,
                            "session owner does not speak the sharing protocol",
                        )),
                    ),
                    Ok(SharingProtocol::Legacy) => self
                        .actor_ref
                        .ask(&message)
                        .mailbox_timeout(timeouts.mailbox)
                        .reply_timeout(timeouts.reply)
                        .send()
                        .await
                        .map_err(|error| RemoteAskFailure::from(error.map_err(WireOf::<M>::from))),
                    Err(error) => Err(RemoteAskFailure::from(SharingAskError::<WireOf<M>>::from(
                        error,
                    ))),
                }
            }
            None => self
                .actor_ref
                .ask(&message)
                .mailbox_timeout(timeouts.mailbox)
                .reply_timeout(timeouts.reply)
                .send()
                .await
                .map_err(|error| RemoteAskFailure::from(error.map_err(WireOf::<M>::from))),
        };
        result.map_err(|failure| translate_failure(self.node(), message_id, timeouts, failure))
    }

    /// Test seam: a guarded mesh cannot dial its own peer id, and a process
    /// has one peer id, so a request to a session actor exported by this same
    /// mesh is handed to its ingress as the sharing protocol would deliver it.
    #[cfg(test)]
    async fn loopback_v1<M>(
        &self,
        message: &M,
        timeouts: CallTimeouts,
    ) -> Option<
        Result<
            <<SessionActor as kameo::message::Message<M>>::Reply as kameo::reply::Reply>::Ok,
            querymt_remote::request_timeout::RemoteAskFailure<WireOf<M>>,
        >,
    >
    where
        SessionActor: kameo::message::Message<M>
            + kameo::remote::RemoteMessage<M>
            + kameo::remote::RemoteMessage<messages::ForSession<M>>,
        M: serde::Serialize + Send + Sync + 'static,
        <<SessionActor as kameo::message::Message<M>>::Reply as kameo::reply::Reply>::Ok:
            serde::de::DeserializeOwned,
        <<SessionActor as kameo::message::Message<M>>::Reply as kameo::reply::Reply>::Error:
            WireError,
        WireOf<M>: serde::de::DeserializeOwned + std::fmt::Debug + std::fmt::Display,
    {
        use kameo::error::RemoteSendError;
        use kameo::remote::messaging::{SwarmRequest, SwarmResponse};
        use querymt_remote::mesh_ingress::{MeshIngress, SharingCallError};
        use querymt_remote::request_timeout::{RemoteAskFailure, SharingAskError};

        let mesh = self.mesh.as_deref()?;
        let actor_id = self.actor_ref.id();
        let peer = actor_id.peer_id().copied()?;
        if peer != *mesh.peer_id() || !mesh.sharing_enabled() {
            return None;
        }
        let router = mesh.inbound_router()?;
        let payload = rmp_serde::to_vec_named(&messages::ForSession {
            session_id: self.session_id.clone(),
            message,
        })
        .expect("serialize session request");
        let request = SwarmRequest::Ask {
            actor_id,
            actor_remote_id: <SessionActor as kameo::remote::RemoteActor>::REMOTE_ID.into(),
            message_remote_id: <SessionActor as kameo::remote::RemoteMessage<M>>::REMOTE_ID.into(),
            payload,
            mailbox_timeout: Some(timeouts.mailbox),
            reply_timeout: Some(timeouts.reply),
            immediate: false,
        };
        let outcome: Result<_, SharingAskError<_>> = match router.handle_v1(peer, request).await {
            Err(rejection) => Err(SharingCallError::Rejected(rejection).into()),
            Ok(SwarmResponse::Ask(Ok(bytes))) => {
                rmp_serde::from_slice(&bytes).map_err(|_| SharingCallError::UnexpectedReply.into())
            }
            Ok(SwarmResponse::Ask(Err(RemoteSendError::HandlerError(bytes)))) => {
                match rmp_serde::from_slice(&bytes) {
                    Ok(error) => Err(RemoteSendError::HandlerError(error).into()),
                    Err(error) => {
                        Err(RemoteSendError::DeserializeHandlerError(error.to_string()).into())
                    }
                }
            }
            Ok(SwarmResponse::Ask(Err(error))) => Err(error
                .map_err(|_| unreachable!("handler error handled above"))
                .into()),
            Ok(_) => Err(SharingCallError::UnexpectedReply.into()),
        };
        Some(outcome.map_err(RemoteAskFailure::from))
    }

    #[cfg(not(test))]
    async fn loopback_v1<M>(
        &self,
        _message: &M,
        _timeouts: CallTimeouts,
    ) -> Option<
        Result<
            <<SessionActor as kameo::message::Message<M>>::Reply as kameo::reply::Reply>::Ok,
            querymt_remote::request_timeout::RemoteAskFailure<WireOf<M>>,
        >,
    >
    where
        SessionActor: kameo::message::Message<M>,
        <<SessionActor as kameo::message::Message<M>>::Reply as kameo::reply::Reply>::Error:
            WireError,
        M: Send + 'static,
    {
        None
    }
}

// ── Constructors ─────────────────────────────────────────────────────────

/// The node of a session model that is neither the session host nor this node.
/// Only such a model needs a model pass: the host reaches the others directly.
#[cfg(feature = "remote")]
pub(crate) fn third_node(
    host: &libp2p::PeerId,
    own: &libp2p::PeerId,
    binding: &querymt_agent_core::session_control::SessionModelBinding,
) -> Option<querymt_remote::NodeId> {
    let node = querymt_remote::NodeId::parse(binding.provider_node_id.as_deref()?).ok()?;
    (node.as_peer_id() != host && node.as_peer_id() != own).then_some(node)
}

/// Sign the pass for the session `session_id` hosted by `host`, whose model is
/// on `node`, with this node's mesh identity.
#[cfg(feature = "remote")]
pub(crate) fn sign_owner_pass(
    keypair: &libp2p::identity::Keypair,
    host: &libp2p::PeerId,
    node: &querymt_remote::NodeId,
    binding: &querymt_agent_core::session_control::SessionModelBinding,
    session_id: &str,
) -> Option<querymt_remote::ModelPass> {
    let (audience, model_node) = (host.to_string(), node.to_string());
    querymt_remote::ModelPass::issue_now(
        keypair,
        querymt_remote::ModelPassClaim {
            audience: &audience,
            model_node: &model_node,
            provider: &binding.provider,
            model: &binding.model,
            session_id,
        },
    )
    .inspect_err(|error| tracing::warn!(%error, "cannot sign a model pass"))
    .ok()
}

/// Translate a failed remote ask into the caller's error type.
///
/// A mismatch of the message id (`ProtocolMismatch`) means the owner's node
/// runs an incompatible build: it is reported as such, whatever the request.
/// Nothing is remembered about the node, so the next request is sent as usual.
#[cfg(feature = "remote")]
fn translate_failure<E, T>(
    node: &str,
    message_id: &str,
    timeouts: CallTimeouts,
    failure: querymt_remote::request_timeout::RemoteAskFailure<E>,
) -> T
where
    E: Into<T>,
    T: RemoteCallError,
{
    use querymt_remote::RemoteTransportFailureKind;
    use querymt_remote::request_timeout::RemoteAskFailure;

    match failure {
        RemoteAskFailure::Transport(mut transport) => {
            if transport.kind == RemoteTransportFailureKind::ReplyTimeout {
                transport.message = format!(
                    "{message_id} timed out (mailbox={}s, reply={}s)",
                    timeouts.mailbox.as_secs(),
                    timeouts.reply.as_secs()
                );
            }
            tracing::debug!(
                message = message_id,
                kind = %transport.kind,
                delivery = %transport.delivery,
                error = %transport.message,
                "remote ask failed in transport"
            );
            if transport.kind == RemoteTransportFailureKind::ProtocolMismatch {
                T::incompatible_build(node, transport)
            } else {
                T::transport(transport)
            }
        }
        RemoteAskFailure::AccessDenied => {
            tracing::debug!(message = message_id, "remote ask refused by owner policy");
            T::access_denied()
        }
        RemoteAskFailure::Handler(error) => error.into(),
    }
}

#[cfg(all(feature = "remote", test))]
pub(super) fn translate_failure_for_test<E, T>(
    node: &str,
    timeouts: CallTimeouts,
    failure: querymt_remote::request_timeout::RemoteAskFailure<E>,
) -> T
where
    E: Into<T>,
    T: RemoteCallError,
{
    translate_failure(node, "querymt::Test", timeouts, failure)
}

impl From<ActorRef<SessionActor>> for SessionActorRef {
    fn from(actor_ref: ActorRef<SessionActor>) -> Self {
        Self::Local(actor_ref)
    }
}

#[cfg(feature = "remote")]
impl SessionActorRef {
    /// Create a remote session actor reference.
    pub fn remote(
        actor_ref: kameo::actor::RemoteActorRef<SessionActor>,
        peer_label: String,
        session_id: String,
    ) -> Self {
        Self::Remote(RemoteSession {
            actor_ref,
            peer_label,
            remote_node_id: None,
            mesh: None,
            session_id,
        })
    }

    /// Check the current grant without transferring history before serving a cached read.
    pub(crate) async fn check_history_access(&self) -> Result<(), AgentError> {
        if self.is_remote() {
            // Past any real sequence: the owner answers with an empty chunk,
            // or refuses the history read.
            self.get_event_stream_chunk(messages::GetEventStreamChunk {
                after_source_seq: Some(i64::MAX),
                before_source_seq: None,
                tail: false,
                max_events: 1,
                max_bytes: messages::MAX_EVENT_STREAM_CHUNK_BYTES,
            })
            .await?;
        }
        Ok(())
    }
}

// ── Identification ───────────────────────────────────────────────────────

impl SessionActorRef {
    /// Whether this reference points to a remote actor.
    pub fn is_remote(&self) -> bool {
        match self {
            Self::Local(_) => false,
            #[cfg(feature = "remote")]
            Self::Remote(_) => true,
        }
    }

    /// Human-readable label for the node hosting this session.
    pub fn node_label(&self) -> &str {
        match self {
            Self::Local(_) => "local",
            #[cfg(feature = "remote")]
            Self::Remote(remote) => &remote.peer_label,
        }
    }

    #[cfg(feature = "remote")]
    pub fn remote_node_id(&self) -> Option<&str> {
        match self {
            Self::Remote(remote) => remote.remote_node_id.as_deref(),
            Self::Local(_) => None,
        }
    }
}

// ── Message dispatch ─────────────────────────────────────────────────────
//
// Each method mirrors an `actor_ref.ask(Msg)` or `actor_ref.tell(Msg)` call.
// For the Local variant we forward directly. For Remote, we forward through
// the kameo remote transport.
//
// Error handling: remote `RemoteSendError` transport variants are classified into
// `AgentError::RemoteTransport` (see `querymt_remote::classify_remote_send_error`)
// so the operation layer can make safe retry decisions from the failure kind and
// delivery certainty; remote handler errors pass through unchanged. Local
// `SendError` failures are in-process and keep mapping to `AgentError::RemoteActor`.

impl SessionActorRef {
    #[cfg(feature = "remote")]
    const CONTROL: CallTimeouts = CallTimeouts::uniform(Duration::from_secs(10));
    /// Controls that may wait for the owner's provider or filesystem.
    #[cfg(feature = "remote")]
    const SLOW_CONTROL: CallTimeouts =
        CallTimeouts::new(Duration::from_secs(10), Duration::from_secs(30));
    #[cfg(feature = "remote")]
    const PROMPT: CallTimeouts =
        CallTimeouts::new(Duration::from_secs(10), Duration::from_secs(600));
    #[cfg(feature = "remote")]
    const HISTORY: CallTimeouts = CallTimeouts::uniform(Duration::from_secs(60));
    #[cfg(feature = "remote")]
    const IO: CallTimeouts = CallTimeouts::uniform(Duration::from_secs(30));

    #[cfg(test)]
    pub(super) fn map_local_prompt_send_error(
        error: kameo::error::SendError<messages::Prompt, AgentError>,
    ) -> AcpError {
        AcpError::from(Self::map_local_agent_send_error(error))
    }

    fn map_local_agent_send_error<M>(error: kameo::error::SendError<M, AgentError>) -> AgentError {
        match error {
            kameo::error::SendError::HandlerError(err) => err,
            other => AgentError::RemoteActor(other.to_string()),
        }
    }

    /// Send a prompt to the session and wait for completion.
    #[tracing::instrument(
        name = "remote.session_ref.prompt",
        skip(self, req),
        fields(
            is_remote = self.is_remote(),
            peer_label = %self.node_label(),
            timed_out = tracing::field::Empty,
        )
    )]
    pub async fn prompt_agent(&self, req: PromptRequest) -> Result<PromptResponse, AgentError> {
        #[cfg(feature = "remote")]
        let pass = self.pass_for_owner_turn(&req.session_id.to_string()).await;
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::Prompt::new(req))
                .await
                .map_err(Self::map_local_agent_send_error),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => {
                // Reply loss stays ambiguous (`delivery=unknown`); a prompt must
                // never be auto-replayed after such a failure.
                let mut message = messages::Prompt::new(req);
                message.pass = pass;
                remote
                    .ask(message, Self::PROMPT)
                    .await
                    .inspect_err(|error: &AgentError| {
                        let timed_out = error.transport_failure().is_some_and(|failure| {
                            failure.kind == querymt_remote::RemoteTransportFailureKind::ReplyTimeout
                        });
                        tracing::Span::current().record("timed_out", timed_out);
                    })
            }
        }
    }

    /// Sign a model pass for a turn this node's own owner submits to a remote
    /// session whose model is on a third node, when that node reports that it
    /// shares the model with this node. Returns `None` for every other case, so
    /// the session host falls back to the submitter's grant on the host alone.
    ///
    /// This is only reachable from the owner's prompt and input paths. A turn
    /// that runs under a peer's authority is refused before it reaches a remote
    /// session (`prompt_with_authority`), so a node issues no pass for a peer.
    #[cfg(feature = "remote")]
    async fn pass_for_owner_turn(&self, session_id: &str) -> Option<querymt_remote::ModelPass> {
        let Self::Remote(RemoteSession {
            actor_ref,
            mesh: Some(mesh),
            ..
        }) = self
        else {
            return None;
        };
        let actor_id = actor_ref.id();
        let host = actor_id.peer_id()?;
        let binding = self.get_session_control().await.ok()?.effective_model;
        let node = third_node(host, mesh.peer_id(), &binding)?;
        // Attach a pass only when the model node reports access to the model,
        // decided before sending and never after a denial.
        if !crate::agent::handle::ext_mesh::model_node_reports_access(
            mesh,
            &node,
            &binding.provider,
            &binding.model,
        )
        .await
        {
            return None;
        }
        sign_owner_pass(mesh.keypair(), host, &node, &binding, session_id)
    }

    pub(crate) async fn prompt_with_authority(
        &self,
        req: PromptRequest,
        authority: &crate::agent::session_actor::TurnAuthority,
    ) -> Result<PromptResponse, AcpError> {
        #[cfg(feature = "remote")]
        if let crate::agent::session_actor::TurnAuthority::Peer(_) = authority {
            let Self::Local(actor) = self else {
                return Err(AcpError::from(AgentError::MeshAccessDenied));
            };
            let mut message = messages::Prompt::new(req);
            message.authority = authority.clone();
            return actor
                .ask(message)
                .await
                .map_err(Self::map_local_agent_send_error)
                .map_err(AcpError::from);
        }
        let _ = authority;
        self.prompt(req).await
    }

    pub async fn prompt(&self, req: PromptRequest) -> Result<PromptResponse, AcpError> {
        self.prompt_agent(req).await.map_err(AcpError::from)
    }

    pub async fn submit_input(
        &self,
        input: messages::SubmitInput,
    ) -> Result<messages::SubmitInputResult, AgentError> {
        #[cfg(feature = "remote")]
        let pass = self.pass_for_owner_turn(&input.session_id).await;
        #[cfg_attr(not(feature = "remote"), allow(unused_mut))]
        let mut message = messages::SubmitSessionInput::new(input);
        #[cfg(feature = "remote")]
        {
            message.pass = pass;
        }
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(Self::map_local_agent_send_error),
            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(message, Self::CONTROL).await,
        }
    }

    /// Ask an interaction message.
    #[cfg(feature = "remote")]
    async fn ask_interaction<M, R>(&self, message: M) -> Result<R, AgentError>
    where
        SessionActor: kameo::message::Message<M, Reply = Result<R, AgentError>>
            + kameo::remote::RemoteMessage<M>,
        M: serde::Serialize + Send + Sync + 'static,
        R: serde::de::DeserializeOwned + Send + 'static,
    {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(Self::map_local_agent_send_error),
            Self::Remote(remote) => remote.ask(message, Self::CONTROL).await,
        }
    }

    /// Snapshot this session's pending interactions (see
    /// [`messages::ListPendingInteractions`]).
    pub async fn list_pending_interactions(
        &self,
        assign_authority: Option<String>,
    ) -> Result<Vec<crate::elicitation::PendingElicitationSnapshot>, AgentError> {
        let message = messages::ListPendingInteractions { assign_authority };
        #[cfg(feature = "remote")]
        return self.ask_interaction(message).await;
        #[cfg(not(feature = "remote"))]
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(Self::map_local_agent_send_error),
        }
    }

    /// Claim delivery of pending interactions for a connection (see
    /// [`messages::ClaimInteractionDelivery`]).
    pub async fn claim_interaction_delivery(
        &self,
        interaction_id: Option<String>,
        connection_id: String,
        authority: Option<String>,
    ) -> Result<Vec<crate::elicitation::ClaimedElicitationDelivery>, AgentError> {
        let message = messages::ClaimInteractionDelivery {
            interaction_id,
            connection_id,
            authority,
        };
        #[cfg(feature = "remote")]
        return self.ask_interaction(message).await;
        #[cfg(not(feature = "remote"))]
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(Self::map_local_agent_send_error),
        }
    }

    /// Resolve a pending interaction (see [`messages::ResolveInteraction`]).
    pub async fn resolve_interaction(
        &self,
        interaction_id: String,
        connection_id: String,
        delivery_generation: Option<u64>,
        response: crate::elicitation::ElicitationResponse,
    ) -> Result<crate::elicitation::ElicitationResolution, AgentError> {
        let message = messages::ResolveInteraction {
            interaction_id,
            connection_id,
            delivery_generation,
            response,
        };
        #[cfg(feature = "remote")]
        return self.ask_interaction(message).await;
        #[cfg(not(feature = "remote"))]
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(Self::map_local_agent_send_error),
        }
    }

    pub async fn discard_queued_input(
        &self,
        input_id: String,
    ) -> Result<messages::DiscardQueuedInputResult, AgentError> {
        let message = messages::DiscardQueuedInput::new(input_id);
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(Self::map_local_agent_send_error),
            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(message, Self::CONTROL).await,
        }
    }

    pub async fn steer(
        &self,
        session_id: String,
        expected_run_id: String,
        prompt: Vec<crate::acp::protocol::ContentBlock>,
    ) -> Result<messages::SubmitInputResult, AgentError> {
        self.submit_input(messages::SubmitInput {
            session_id,
            client_input_id: None,
            expected_run_id: Some(expected_run_id),
            delivery: messages::InputDelivery::Steer,
            prompt,
        })
        .await
    }

    pub async fn queue(
        &self,
        session_id: String,
        prompt: Vec<crate::acp::protocol::ContentBlock>,
    ) -> Result<messages::SubmitInputResult, AgentError> {
        self.submit_input(messages::SubmitInput {
            session_id,
            client_input_id: None,
            expected_run_id: None,
            delivery: messages::InputDelivery::Queue,
            prompt,
        })
        .await
    }

    /// Cancel the running turn. Local cancellation is fire-and-forget; a
    /// remote owner acknowledges it so a refusal is not silently lost.
    pub async fn cancel(&self) -> Result<(), AgentError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .tell(messages::Cancel)
                .await
                .map_err(|e| AgentError::RemoteActor(e.to_string())),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(messages::Cancel, Self::CONTROL).await,
        }
    }

    /// Set the agent mode for this session.
    pub async fn set_mode(&self, mode: AgentMode) -> Result<SessionControlTransition, AgentError> {
        let message = messages::SetMode { mode };
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(Self::map_local_agent_send_error),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(message, Self::SLOW_CONTROL).await,
        }
    }

    /// Get the current agent mode.
    pub async fn get_mode(&self) -> Result<AgentMode, AgentError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::GetMode)
                .await
                .map_err(|e| AgentError::RemoteActor(e.to_string())),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(messages::GetMode, Self::CONTROL).await,
        }
    }

    /// Set the reasoning effort for this session.
    /// Pass `None` to clear the override and restore model/provider defaults.
    pub async fn set_reasoning_effort(
        &self,
        effort: Option<ReasoningEffort>,
    ) -> Result<SessionControlTransition, AgentError> {
        let message = messages::SetReasoningEffort { effort };
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(Self::map_local_agent_send_error),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(message, Self::CONTROL).await,
        }
    }

    /// Get the complete authoritative session control state.
    pub async fn get_session_control(&self) -> Result<SessionControlState, AgentError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::GetSessionControl)
                .await
                .map_err(Self::map_local_agent_send_error),
            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(messages::GetSessionControl, Self::CONTROL).await,
        }
    }

    /// Apply a complete LLM configuration through the same atomic control path.
    pub async fn set_llm_config(
        &self,
        config: querymt::LLMParams,
        provider_node_id: Option<String>,
    ) -> Result<(), AgentError> {
        let message = messages::SetLlmConfig {
            config,
            provider_node_id,
        };
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(Self::map_local_agent_send_error),
            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(message, Self::SLOW_CONTROL).await,
        }
    }

    /// Get the current reasoning effort.
    pub async fn get_reasoning_effort(&self) -> Result<Option<ReasoningEffort>, AgentError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::GetReasoningEffort)
                .await
                .map_err(|e| AgentError::RemoteActor(e.to_string())),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => {
                remote
                    .ask(messages::GetReasoningEffort, Self::CONTROL)
                    .await
            }
        }
    }

    /// Undo filesystem changes back to a specific message.
    ///
    /// For remote sessions the handler runs on the owner, where the
    /// filesystem lives.
    pub async fn undo(&self, message_id: String) -> Result<UndoResult, UndoError> {
        let message = messages::Undo { message_id };
        match self {
            Self::Local(actor_ref) => actor_ref.ask(message).await.map_err(|e| match e {
                kameo::error::SendError::HandlerError(error) => error,
                error => UndoError::ActorSend(error.to_string()),
            }),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(message, Self::SLOW_CONTROL).await,
        }
    }

    /// Redo: restore to pre-undo state.
    ///
    /// For remote sessions the handler runs on the owner, where the
    /// filesystem lives.
    pub async fn redo(&self) -> Result<RedoResult, UndoError> {
        match self {
            Self::Local(actor_ref) => actor_ref.ask(messages::Redo).await.map_err(|e| match e {
                kameo::error::SendError::HandlerError(error) => error,
                error => UndoError::ActorSend(error.to_string()),
            }),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(messages::Redo, Self::SLOW_CONTROL).await,
        }
    }

    /// Set the effective model and remember it for the current session mode.
    pub async fn set_session_model(
        &self,
        selection: SessionModelSelection,
    ) -> Result<SessionControlTransition, AgentError> {
        let message = messages::SetSessionModel { selection };
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(Self::map_local_agent_send_error),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(message, Self::SLOW_CONTROL).await,
        }
    }

    /// Get session history. Works for both local and remote sessions.
    #[tracing::instrument(
        name = "remote.session_ref.get_history",
        skip(self),
        fields(is_remote = self.is_remote(), peer_label = %self.node_label())
    )]
    pub async fn get_history(&self) -> Result<Vec<AgentMessage>, AcpError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::GetHistory)
                .await
                .map_err(|e| AcpError::from(AgentError::RemoteActor(e.to_string()))),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote
                .ask::<_, AgentError>(messages::GetHistory, Self::HISTORY)
                .await
                .map_err(AcpError::from),
        }
    }

    /// Structured user prompt records of this session, optionally restricted
    /// to `message_ids`.
    #[tracing::instrument(
        name = "remote.session_ref.get_user_prompts",
        skip(self, message_ids),
        fields(is_remote = self.is_remote(), peer_label = %self.node_label())
    )]
    pub async fn get_user_prompts(
        &self,
        message_ids: Option<Vec<String>>,
    ) -> Result<Vec<crate::session::load_snapshot::UserPromptRecord>, AgentError> {
        let request = messages::GetUserPrompts { message_ids };
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(request)
                .await
                .map_err(Self::map_local_agent_send_error),
            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(request, Self::HISTORY).await,
        }
    }

    /// Get the full durable event stream for this session.
    ///
    /// Returns all persisted `AgentEvent` entries, ordered by sequence number.
    /// Used to replay remote session history on first attach.
    #[tracing::instrument(
        name = "remote.session_ref.get_event_stream",
        skip(self),
        fields(is_remote = self.is_remote(), peer_label = %self.node_label())
    )]
    pub async fn get_event_stream(
        &self,
    ) -> Result<Vec<querymt_agent_core::events::AgentEvent>, AcpError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::GetEventStream)
                .await
                .map_err(|e| AcpError::from(AgentError::RemoteActor(e.to_string()))),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => {
                let invalid =
                    || AcpError::from(AgentError::Internal("invalid history chunk".into()));
                let mut events = Vec::new();
                let mut after = 0;
                // Fix the boundary on the first chunk, rather than chasing
                // events the owner writes meanwhile.
                let mut boundary: Option<i64> = None;
                // An undo on the owner rewrites history and bumps the epoch:
                // chunks of two epochs must not be joined into one history.
                let mut epoch: Option<u64> = None;
                loop {
                    let chunk = self
                        .get_event_stream_chunk(messages::GetEventStreamChunk {
                            after_source_seq: Some(after),
                            before_source_seq: boundary.map(|tip| tip.saturating_add(1)),
                            tail: false,
                            max_events: messages::MAX_EVENT_STREAM_CHUNK_EVENTS,
                            max_bytes: messages::MAX_EVENT_STREAM_CHUNK_BYTES,
                        })
                        .await
                        .map_err(AcpError::from)?;
                    if *epoch.get_or_insert(chunk.history_epoch) != chunk.history_epoch {
                        return Err(AcpError::from(AgentError::Internal(
                            "remote history was rewritten during the transfer".into(),
                        )));
                    }
                    let tip = *boundary.get_or_insert(chunk.latest_source_seq);
                    let mut previous = after;
                    for event in &chunk.events {
                        if event.seq <= previous || event.session_id != remote.session_id {
                            return Err(invalid());
                        }
                        previous = event.seq;
                    }
                    let advanced = previous > after;
                    events.extend(chunk.events.into_iter().filter(|event| event.seq <= tip));
                    if !advanced || previous >= tip || !chunk.has_more {
                        return Ok(events);
                    }
                    after = previous;
                }
            }
        }
    }

    /// Get one size-bounded chunk of the durable event stream: the only
    /// history message between nodes. An owner that does not serve it runs an
    /// incompatible build, which fails as such.
    #[tracing::instrument(
        name = "remote.session_ref.get_event_stream_chunk",
        skip(self, request),
        fields(is_remote = self.is_remote(), peer_label = %self.node_label())
    )]
    pub async fn get_event_stream_chunk(
        &self,
        request: messages::GetEventStreamChunk,
    ) -> Result<messages::EventStreamChunk, AgentError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(request)
                .await
                .map_err(Self::map_local_agent_send_error),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => {
                let chunk: messages::EventStreamChunk =
                    remote.ask::<_, AgentError>(request, Self::HISTORY).await?;
                crate::agent::load_telemetry::record_mesh_history_request(chunk.events.len());
                Ok(chunk)
            }
        }
    }

    /// Get current LLM config for this session.
    pub async fn get_llm_config(&self) -> Result<Option<LLMConfig>, AcpError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::GetLlmConfig)
                .await
                .map_err(|e| AcpError::from(AgentError::RemoteActor(e.to_string()))),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote
                .ask::<_, AgentError>(messages::GetLlmConfig, Self::CONTROL)
                .await
                .map_err(AcpError::from),
        }
    }

    /// Get session limits.
    pub async fn get_session_limits(&self) -> Result<Option<SessionLimits>, AgentError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::GetSessionLimits)
                .await
                .map_err(|e| AgentError::RemoteActor(e.to_string())),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(messages::GetSessionLimits, Self::CONTROL).await,
        }
    }

    /// Query current runtime status for stop orchestration.
    pub async fn get_runtime_status(&self) -> Result<messages::SessionRuntimeStatus, AgentError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::GetRuntimeStatus)
                .await
                .map_err(|e| AgentError::RemoteActor(e.to_string())),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(messages::GetRuntimeStatus, Self::CONTROL).await,
        }
    }

    pub(crate) async fn session_delivery_barrier(
        &self,
    ) -> Result<messages::SessionDeliveryObservation, AgentError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::SessionDeliveryBarrier)
                .await
                .map_err(|error| AgentError::RemoteActor(error.to_string())),
            #[cfg(feature = "remote")]
            Self::Remote(remote) => {
                remote
                    .ask(messages::SessionDeliveryBarrier, Self::CONTROL)
                    .await
            }
        }
    }

    /// Query current runtime status with bounded mailbox and reply timeouts.
    pub async fn get_runtime_status_with_timeout(
        &self,
        mailbox_timeout: Duration,
        reply_timeout: Duration,
    ) -> Result<messages::SessionRuntimeStatus, AgentError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::GetRuntimeStatus)
                .mailbox_timeout(mailbox_timeout)
                .reply_timeout(reply_timeout)
                .send()
                .await
                .map_err(|e| match e {
                    kameo::error::SendError::HandlerError(err) => match err {},
                    kameo::error::SendError::Timeout(_) => AgentError::SessionTimeout {
                        details: format!(
                            "GetRuntimeStatus timed out (mailbox={}ms, reply={}ms)",
                            mailbox_timeout.as_millis(),
                            reply_timeout.as_millis()
                        ),
                    },
                    other => AgentError::RemoteActor(other.to_string()),
                }),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => {
                remote
                    .ask(
                        messages::GetRuntimeStatus,
                        CallTimeouts::new(mailbox_timeout, reply_timeout),
                    )
                    .await
            }
        }
    }

    /// The runtime of a local session actor. A remote actor has none here.
    pub async fn runtime(
        &self,
    ) -> Result<std::sync::Arc<crate::agent::core::SessionRuntime>, AgentError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::GetRuntime)
                .await
                .map(|reply| reply.0)
                .map_err(|e| AgentError::RemoteActor(e.to_string())),

            #[cfg(feature = "remote")]
            Self::Remote(_) => Err(AgentError::Internal(
                "the runtime of a session hosted on another node is not available".into(),
            )),
        }
    }

    /// The tool inventory of a local session actor. A remote actor has none
    /// here.
    pub async fn tool_inventory(
        &self,
    ) -> Result<crate::control::tool_inventory::ToolInventoryResponse, AgentError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::GetToolInventory)
                .await
                .map(|reply| reply.0)
                .map_err(|e| AgentError::RemoteActor(e.to_string())),

            #[cfg(feature = "remote")]
            Self::Remote(_) => Err(AgentError::Internal(
                "the tools of a session hosted on another node cannot be read".into(),
            )),
        }
    }

    /// Shutdown this session actor gracefully (local only for now).
    pub async fn shutdown(&self) -> Result<(), AgentError> {
        match self {
            Self::Local(actor_ref) => {
                actor_ref
                    .tell(messages::Shutdown)
                    .await
                    .map_err(|e| AgentError::RemoteActor(e.to_string()))?;
                actor_ref
                    .wait_for_shutdown_result()
                    .await
                    .map(|_| ())
                    .map_err(|e| AgentError::RemoteActor(e.to_string()))
            }

            #[cfg(feature = "remote")]
            Self::Remote(_) => {
                log::warn!("shutdown called on remote SessionActorRef — not yet supported");
                Ok(())
            }
        }
    }

    /// Shutdown this session actor gracefully with a bounded wait for local shutdown.
    pub async fn shutdown_with_timeout(
        &self,
        mailbox_timeout: Duration,
        reply_timeout: Duration,
    ) -> Result<(), AgentError> {
        match self {
            Self::Local(actor_ref) => {
                actor_ref
                    .tell(messages::Shutdown)
                    .mailbox_timeout(mailbox_timeout)
                    .send()
                    .await
                    .map_err(|e| AgentError::RemoteActor(e.to_string()))?;
                tokio::time::timeout(reply_timeout, actor_ref.wait_for_shutdown_result())
                    .await
                    .map_err(|_| AgentError::SessionTimeout {
                        details: format!(
                            "Shutdown timed out waiting for actor stop (reply={}ms)",
                            reply_timeout.as_millis()
                        ),
                    })?
                    .map(|_| ())
                    .map_err(|e| AgentError::RemoteActor(e.to_string()))
            }

            #[cfg(feature = "remote")]
            Self::Remote(_) => {
                log::warn!(
                    "shutdown_with_timeout called on remote SessionActorRef — not yet supported"
                );
                Ok(())
            }
        }
    }

    /// Subscribe to events from this session (for remote event relay).
    ///
    /// Registers an event forwarder on the session that sends events to the
    /// specified relay actor (identified by its ActorId as u64).
    ///
    /// `relay_dht_name` is the peer-scoped DHT name under which the relay
    /// actor is registered, so the remote `SessionActor` can look up the
    /// correct per-peer relay.
    #[tracing::instrument(
        name = "remote.session_ref.subscribe_events",
        skip(self),
        fields(
            is_remote = self.is_remote(),
            peer_label = %self.node_label(),
            relay_actor_id,
            relay_dht_name = %relay_dht_name,
        )
    )]
    pub async fn subscribe_events(
        &self,
        relay_actor_id: u64,
        relay_dht_name: String,
    ) -> Result<(), AcpError> {
        self.subscribe_events_message(messages::SubscribeEvents {
            relay_actor_id,
            #[cfg(feature = "remote")]
            relay_ref: None,
            relay_dht_name: Some(relay_dht_name),
            after_source_seq: None,
        })
        .await
    }

    #[cfg(feature = "remote")]
    pub async fn subscribe_events_direct(
        &self,
        relay_actor_id: u64,
        relay_ref: kameo::actor::RemoteActorRef<crate::agent::remote::EventRelayActor>,
        relay_dht_name: String,
    ) -> Result<(), AcpError> {
        self.subscribe_events_message(messages::SubscribeEvents {
            relay_actor_id,
            relay_ref: Some(relay_ref),
            relay_dht_name: Some(relay_dht_name),
            after_source_seq: None,
        })
        .await
    }

    async fn subscribe_events_message(
        &self,
        message: messages::SubscribeEvents,
    ) -> Result<(), AcpError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(|e| AcpError::from(AgentError::RemoteActor(e.to_string()))),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote
                .ask::<_, AgentError>(message, Self::CONTROL)
                .await
                .map_err(AcpError::from),
        }
    }

    /// Set planning context on a delegate session.
    ///
    /// Injects the parent session's planning summary into this session's system prompt.
    /// Used by the delegation orchestrator to provide context without requiring direct
    /// access to the child's `SessionStore`.
    pub async fn set_planning_context(&self, summary: String) -> Result<(), AcpError> {
        let message = messages::SetPlanningContext { summary };
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(|e| AcpError::from(AgentError::RemoteActor(e.to_string())))?,

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote
                .ask::<_, AgentError>(message, Self::CONTROL)
                .await
                .map_err(AcpError::from)?,
        }
        Ok(())
    }

    /// Unsubscribe from events (remove event forwarder).
    pub async fn unsubscribe_events(
        &self,
        relay_actor_id: u64,
        relay_dht_name: String,
    ) -> Result<(), AcpError> {
        let message = messages::UnsubscribeEvents {
            relay_actor_id,
            relay_dht_name,
        };
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(|e| AcpError::from(AgentError::RemoteActor(e.to_string()))),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote
                .ask::<_, AgentError>(message, Self::CONTROL)
                .await
                .map_err(AcpError::from),
        }
    }

    /// Ask the owner whether the relay `(relay_actor_id, relay_dht_name)` of
    /// this node is still subscribed to the session's events.
    #[cfg(feature = "remote")]
    pub async fn verify_attachment(
        &self,
        relay_actor_id: u64,
        relay_dht_name: String,
    ) -> Result<messages::AttachmentStatus, AgentError> {
        let message = messages::VerifyAttachment {
            relay_actor_id,
            relay_dht_name,
        };
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(Self::map_local_agent_send_error),
            Self::Remote(remote) => remote.ask(message, Self::CONTROL).await,
        }
    }

    /// Get the file index from this session's workspace.
    ///
    /// Works for both local and remote sessions. For remote sessions the handler
    /// reads the workspace index on the remote node and returns it over the mesh.
    #[tracing::instrument(
        name = "remote.session_ref.get_file_index",
        skip(self),
        fields(is_remote = self.is_remote(), peer_label = %self.node_label())
    )]
    pub async fn get_file_index(&self) -> Result<GetFileIndexResponse, FileProxyError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(messages::GetFileIndex)
                .await
                .map_err(|e| FileProxyError::ActorSend(e.to_string())),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(messages::GetFileIndex, Self::IO).await,
        }
    }

    /// Read a file or directory on this session's node.
    ///
    /// Works for both local and remote sessions. For remote sessions the handler
    /// reads from the remote filesystem and returns content over the mesh.
    #[tracing::instrument(
        name = "remote.session_ref.read_remote_file",
        skip(self),
        fields(
            is_remote = self.is_remote(),
            peer_label = %self.node_label(),
            path = %path,
            offset,
            limit,
        )
    )]
    pub async fn read_remote_file(
        &self,
        path: String,
        offset: usize,
        limit: usize,
    ) -> Result<ReadRemoteFileResponse, FileProxyError> {
        let message = messages::ReadRemoteFile {
            path,
            offset,
            limit,
        };
        match self {
            Self::Local(actor_ref) => actor_ref
                .ask(message)
                .await
                .map_err(|e| FileProxyError::ActorSend(e.to_string())),

            #[cfg(feature = "remote")]
            Self::Remote(remote) => remote.ask(message, Self::IO).await,
        }
    }

    /// Send a scheduled prompt to this session (local only).
    ///
    /// Scheduled execution is always local to the scheduler leader node.
    /// Remote sessions cannot receive `ScheduledPrompt` messages.
    pub async fn tell_scheduled_prompt(
        &self,
        msg: messages::ScheduledPrompt,
    ) -> Result<(), AgentError> {
        match self {
            Self::Local(actor_ref) => actor_ref
                .tell(msg)
                .await
                .map_err(|e| AgentError::RemoteActor(e.to_string())),

            #[cfg(feature = "remote")]
            Self::Remote(_) => {
                log::warn!(
                    "tell_scheduled_prompt called on remote SessionActorRef — not supported"
                );
                Err(AgentError::Internal(
                    "ScheduledPrompt cannot be sent to remote sessions".to_string(),
                ))
            }
        }
    }
}
