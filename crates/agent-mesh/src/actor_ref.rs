//! `RemoteSession`: a session served by an actor on another node, as a
//! [`SessionEndpoint`] over the wire messages (`wire::*`; design D9).
//!
//! The kernel reaches sessions through `Arc<dyn SessionEndpoint>`; this is the
//! mesh's implementation of it. The operations that only a session on another
//! node has (event subscription, attachment verification) are inherent
//! methods here.

use crate::remote_actor_impl::WireError;
use crate::remote_call::{CallTimeouts, RemoteCallError};
use crate::session_gateway::SessionGateway;
use crate::wire::{self, ToWire, WireMessage};
use async_trait::async_trait;
use querymt::chat::ReasoningEffort;
use querymt_agent_core::events::{AgentEvent, SessionLimits};
use querymt_agent_core::model::AgentMessage;
use querymt_agent_core::protocol::{Error as AcpError, PromptRequest, PromptResponse};
use querymt_agent_kernel::agent::core::AgentMode;
use querymt_agent_kernel::agent::file_proxy::{
    FileProxyError, GetFileIndexResponse, ReadRemoteFileResponse,
};
use querymt_agent_kernel::agent::local_session::LocalSession;
use querymt_agent_kernel::agent::messages;
use querymt_agent_kernel::agent::session_actor::SessionActor;
use querymt_agent_kernel::agent::session_control::{
    SessionControlState, SessionControlTransition, SessionModelSelection,
};
use querymt_agent_kernel::agent::undo::{RedoResult, UndoError, UndoResult};
use querymt_agent_kernel::error::AgentError;
use querymt_agent_kernel::extension::{RemoteActorKey, SessionEndpoint};
use querymt_agent_kernel::session::store::LLMConfig;
use std::time::Duration;

/// The error type a session route returns on the wire for message `M`: what
/// the holder decodes. It differs from the reply's own error type for replies
/// that cannot fail, whose routes still report a stopped actor or a refused
/// session as a typed [`AgentError`].
type WireOf<M> = <<<SessionActor as kameo::message::Message<M>>::Reply as kameo::reply::Reply>::Error as WireError>::Wire;

/// A session served by an actor on another node.

#[derive(Clone, Debug)]
pub struct RemoteSession {
    pub actor_ref: kameo::actor::RemoteActorRef<SessionGateway>,
    /// Human-readable label for the peer, e.g. "dev-gpu". Used in UI display.
    pub peer_label: String,
    /// Stable node id for routing/identity; display should continue using `peer_label`.
    pub remote_node_id: Option<String>,
    /// Transport used to negotiate sharing with the session owner.
    pub mesh: Option<std::sync::Arc<crate::MeshHandle>>,
    /// The session the owner's actor serves. Every request names it, and the
    /// owner refuses a request for another session.
    pub session_id: String,
}

impl RemoteSession {
    /// The owner's node, for error messages.
    pub(crate) fn node(&self) -> &str {
        self.remote_node_id.as_deref().unwrap_or(&self.peer_label)
    }

    /// Ask the session on the owner's node.
    ///
    /// The message travels as its wire message (`wire::*`), which names the
    /// session, so the owner can refuse a reference that now belongs to another
    /// session. Without a mesh handle (a bare reference in tests) the ask fails
    /// as unavailable. A message id the owner does not know, or an owner that
    /// does not speak the sharing protocol, means the owner runs an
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
        M: ToWire,
        M::Wire: serde::Serialize + Send + Sync + 'static,
        SessionActor: kameo::message::Message<M>,
        SessionGateway: kameo::remote::RemoteMessage<M::Wire>,
        <<SessionActor as kameo::message::Message<M>>::Reply as kameo::reply::Reply>::Ok:
            serde::de::DeserializeOwned,
        <<SessionActor as kameo::message::Message<M>>::Reply as kameo::reply::Reply>::Error:
            serde::de::DeserializeOwned + WireError,
        WireOf<M>: serde::de::DeserializeOwned + std::fmt::Debug + std::fmt::Display + Into<T>,
        T: RemoteCallError,
    {
        self.ask_wire::<M::Wire, _, WireOf<M>, T>(message.to_wire(&self.session_id), timeouts)
            .await
    }

    /// [`Self::ask`] for a wire message built by the caller (it carries more
    /// than the kernel message does, as a prompt's model pass).
    ///
    /// # Errors
    ///
    /// As [`Self::ask`].
    pub(crate) async fn ask_as<W, T>(
        &self,
        message: W,
        timeouts: CallTimeouts,
    ) -> Result<
        <<SessionActor as kameo::message::Message<W::Local>>::Reply as kameo::reply::Reply>::Ok,
        T,
    >
    where
        W: WireMessage + serde::Serialize + Send + Sync + 'static,
        SessionActor: kameo::message::Message<W::Local>,
        SessionGateway: kameo::remote::RemoteMessage<W>,
        <<SessionActor as kameo::message::Message<W::Local>>::Reply as kameo::reply::Reply>::Ok:
            serde::de::DeserializeOwned,
        <<SessionActor as kameo::message::Message<W::Local>>::Reply as kameo::reply::Reply>::Error:
            serde::de::DeserializeOwned + WireError,
        WireOf<W::Local>:
            serde::de::DeserializeOwned + std::fmt::Debug + std::fmt::Display + Into<T>,
        T: RemoteCallError,
    {
        self.ask_wire::<W, _, WireOf<W::Local>, T>(message, timeouts)
            .await
    }

    /// [`Self::ask`] for a plain read that the session's actor has no handler
    /// for (deviations.md DEV-170): the reply's types are named by the caller,
    /// `R` for the answer and `E` for the error the route puts on the wire.
    ///
    /// # Errors
    ///
    /// As [`Self::ask`].
    pub(crate) async fn ask_read<M, R, E, T>(
        &self,
        message: M,
        timeouts: CallTimeouts,
    ) -> Result<R, T>
    where
        M: ToWire,
        M::Wire: serde::Serialize + Send + Sync + 'static,
        SessionGateway: kameo::remote::RemoteMessage<M::Wire>,
        R: serde::de::DeserializeOwned,
        E: serde::de::DeserializeOwned + std::fmt::Debug + std::fmt::Display + Into<T>,
        T: RemoteCallError,
    {
        self.ask_wire::<M::Wire, R, E, T>(message.to_wire(&self.session_id), timeouts)
            .await
    }

    /// Ask the gateway of the session for a message the gateway itself handles
    /// (the subscription messages), which the session actor has no handler for.
    ///
    /// # Errors
    ///
    /// As [`Self::ask`].
    pub(crate) async fn ask_gateway<W, R, T>(
        &self,
        message: W,
        timeouts: CallTimeouts,
    ) -> Result<R, T>
    where
        SessionGateway: kameo::remote::RemoteMessage<W>,
        W: serde::Serialize + Send + Sync + 'static,
        R: serde::de::DeserializeOwned,
        AgentError: Into<T>,
        T: RemoteCallError,
    {
        self.ask_wire::<W, R, AgentError, T>(message, timeouts)
            .await
    }

    async fn ask_wire<W, R, E, T>(&self, message: W, timeouts: CallTimeouts) -> Result<R, T>
    where
        SessionGateway: kameo::remote::RemoteMessage<W>,
        W: serde::Serialize + Send + Sync + 'static,
        R: serde::de::DeserializeOwned,
        E: serde::de::DeserializeOwned + std::fmt::Debug + std::fmt::Display + Into<T>,
        T: RemoteCallError,
    {
        use querymt_remote::mesh_ingress::SharingCallError;
        use querymt_remote::request_timeout::{RemoteAskFailure, SharingAskError, ask};

        let message_id = <SessionGateway as kameo::remote::RemoteMessage<W>>::REMOTE_ID;
        let result: Result<R, RemoteAskFailure<E>> = match self.mesh.as_deref() {
            Some(mesh) => ask::<SessionGateway, W, _, _>(
                mesh,
                &self.actor_ref,
                &message,
                timeouts.mailbox,
                timeouts.reply,
            )
            .await
            .map_err(RemoteAskFailure::from),
            // A bare reference has no transport to send on.
            None => Err(RemoteAskFailure::from(SharingAskError::<E>::from(
                SharingCallError::Unavailable,
            ))),
        };
        result.map_err(|failure| translate_failure(self.node(), message_id, timeouts, failure))
    }
}

// ── Constructors ─────────────────────────────────────────────────────────

/// The node `node` of a session model, when it is neither the session host nor this node.
/// Only such a model needs a model pass: the host reaches the others directly.
pub(crate) fn third_node(
    host: &libp2p::PeerId,
    own: &libp2p::PeerId,
    node: Option<&str>,
) -> Option<querymt_remote::NodeId> {
    let node = querymt_remote::NodeId::parse(node?).ok()?;
    (node.as_peer_id() != host && node.as_peer_id() != own).then_some(node)
}

/// Sign the pass for the session `session_id` hosted by `host`, whose model is
/// on `node`, with this node's mesh identity.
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

#[cfg(test)]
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

#[expect(
    clippy::multiple_inherent_impl,
    reason = "baseline debt; split, do not copy"
)]
impl RemoteSession {
    const CONTROL: CallTimeouts = CallTimeouts::uniform(Duration::from_secs(10));
    /// Controls that may wait for the owner's provider or filesystem.
    const SLOW_CONTROL: CallTimeouts =
        CallTimeouts::new(Duration::from_secs(10), Duration::from_secs(30));
    const PROMPT: CallTimeouts =
        CallTimeouts::new(Duration::from_secs(10), Duration::from_secs(600));
    const HISTORY: CallTimeouts = CallTimeouts::uniform(Duration::from_secs(60));
    const IO: CallTimeouts = CallTimeouts::uniform(Duration::from_secs(30));

    /// A session served by `actor_ref` on another node, without a transport
    /// (a bare reference, for tests).
    pub fn new(
        actor_ref: kameo::actor::RemoteActorRef<SessionGateway>,
        peer_label: String,
        session_id: String,
    ) -> Self {
        Self {
            actor_ref,
            peer_label,
            remote_node_id: None,
            mesh: None,
            session_id,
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
    async fn pass_for_owner_turn(&self, session_id: &str) -> Option<querymt_remote::ModelPass> {
        let mesh = self.mesh.as_deref()?;
        let actor_id = self.actor_ref.id();
        let host = actor_id.peer_id()?;
        let binding = self.get_session_control().await.ok()?.effective_model;
        let node = third_node(host, mesh.peer_id(), binding.provider_node_id.as_deref())?;
        // Attach a pass only when the model node reports access to the model,
        // decided before sending and never after a denial.
        if !crate::handle::ext_mesh::model_node_reports_access(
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

    /// Whether this node found that the recipe `selection` names on a third node
    /// can run. The turns run under this node's access there, by its model pass,
    /// so the session host, which may have none, need not see the recipe.
    ///
    /// `false` for every other selection, and for a recipe this node does not
    /// see: the host then checks it with its own access, as a turn without a
    /// pass would use.
    ///
    /// # Errors
    ///
    /// The model node's refusal, when the recipe itself cannot run.
    async fn recipe_checked(&self, selection: &SessionModelSelection) -> Result<bool, AgentError> {
        let actor_id = self.actor_ref.id();
        let (Some(mesh), Some(host)) = (self.mesh.as_deref(), actor_id.peer_id()) else {
            return Ok(false);
        };
        let Some(node) = third_node(host, mesh.peer_id(), selection.provider_node_id.as_deref())
        else {
            return Ok(false);
        };
        let Some((provider, model)) = selection.model_id.split_once('/') else {
            return Ok(false);
        };
        if querymt_remote::parse_recipe_model(model).is_none() {
            return Ok(false);
        }
        let node = node.to_string();
        match crate::mesh_provider::check_peer_recipe(Some(mesh), &node, provider, model).await {
            Ok(()) => Ok(true),
            Err(error) if crate::mesh_provider::recipe_not_seen(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Subscribe a relay of this node to the live events of this session, with
    /// a direct reference to the relay (the owner's gateway installs the
    /// delivery).
    ///
    /// `relay_dht_name` is the peer-scoped name of the relay, which with the
    /// relay's actor id identifies the subscription.
    #[tracing::instrument(
        name = "remote.session_ref.subscribe_events",
        skip(self, relay_ref),
        fields(
            is_remote = true,
            peer_label = %self.peer_label,
            relay_actor_id,
            relay_dht_name = %relay_dht_name,
        )
    )]
    pub async fn subscribe_events_direct(
        &self,
        relay_actor_id: u64,
        relay_ref: kameo::actor::RemoteActorRef<crate::EventRelayActor>,
        relay_dht_name: String,
    ) -> Result<(), AcpError> {
        self.ask_gateway::<_, (), AgentError>(
            wire::Subscribe {
                session_id: self.session_id.clone(),
                relay_actor_id,
                relay_ref,
                relay_dht_name,
            },
            Self::CONTROL,
        )
        .await
        .map_err(AcpError::from)
    }

    /// Unsubscribe from events (remove the event forwarder on the owner).
    pub async fn unsubscribe_events(
        &self,
        relay_actor_id: u64,
        relay_dht_name: String,
    ) -> Result<(), AcpError> {
        self.ask_gateway::<_, (), AgentError>(
            wire::Unsubscribe {
                session_id: self.session_id.clone(),
                relay_actor_id,
                relay_dht_name,
            },
            Self::CONTROL,
        )
        .await
        .map_err(AcpError::from)
    }

    /// Ask the owner whether the relay `(relay_actor_id, relay_dht_name)` of
    /// this node is still subscribed to the session's events.
    pub async fn verify_attachment(
        &self,
        relay_actor_id: u64,
        relay_dht_name: String,
    ) -> Result<messages::AttachmentStatus, AgentError> {
        self.ask_gateway(
            wire::VerifyAttachment {
                session_id: self.session_id.clone(),
                relay_actor_id,
                relay_dht_name,
            },
            Self::CONTROL,
        )
        .await
    }
}

#[async_trait]
impl SessionEndpoint for RemoteSession {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn local(&self) -> Option<&LocalSession> {
        None
    }

    fn node_label(&self) -> &str {
        &self.peer_label
    }

    fn remote_node_id(&self) -> Option<&str> {
        self.remote_node_id.as_deref()
    }

    fn remote_actor(&self) -> Option<RemoteActorKey> {
        let id = self.actor_ref.id();
        Some(RemoteActorKey {
            peer: id.peer_id().map(ToString::to_string),
            actor: id.sequence_id(),
            node: self.remote_node_id.clone(),
        })
    }

    #[tracing::instrument(
        name = "remote.session_ref.prompt",
        skip(self, req),
        fields(
            is_remote = true,
            peer_label = %self.peer_label,
            timed_out = tracing::field::Empty,
        )
    )]
    async fn prompt_agent(&self, req: PromptRequest) -> Result<PromptResponse, AgentError> {
        let pass = self.pass_for_owner_turn(&req.session_id.to_string()).await;
        // Reply loss stays ambiguous (`delivery=unknown`); a prompt must
        // never be auto-replayed after such a failure.
        self.ask_as(
            wire::Prompt {
                session_id: self.session_id.clone(),
                req,
                pass,
            },
            Self::PROMPT,
        )
        .await
        .inspect_err(|error: &AgentError| {
            let timed_out = error.transport_failure().is_some_and(|failure| {
                failure.kind == querymt_remote::RemoteTransportFailureKind::ReplyTimeout
            });
            tracing::Span::current().record("timed_out", timed_out);
        })
    }

    async fn submit_input(
        &self,
        input: messages::SubmitInput,
    ) -> Result<messages::SubmitInputResult, AgentError> {
        let pass = self.pass_for_owner_turn(&input.session_id).await;
        self.ask_as(
            wire::SubmitInput {
                session_id: self.session_id.clone(),
                input,
                pass,
            },
            Self::CONTROL,
        )
        .await
    }

    async fn discard_queued_input(
        &self,
        input_id: String,
    ) -> Result<messages::DiscardQueuedInputResult, AgentError> {
        self.ask(messages::DiscardQueuedInput::new(input_id), Self::CONTROL)
            .await
    }

    /// A remote owner acknowledges the cancellation, so a refusal is not
    /// silently lost.
    async fn cancel(&self) -> Result<(), AgentError> {
        self.ask(messages::Cancel, Self::CONTROL).await
    }

    async fn list_pending_interactions(
        &self,
        assign_authority: Option<String>,
    ) -> Result<Vec<querymt_agent_kernel::elicitation::PendingElicitationSnapshot>, AgentError>
    {
        self.ask(
            messages::ListPendingInteractions { assign_authority },
            Self::CONTROL,
        )
        .await
    }

    async fn claim_interaction_delivery(
        &self,
        interaction_id: Option<String>,
        connection_id: String,
        authority: Option<String>,
    ) -> Result<Vec<querymt_agent_kernel::elicitation::ClaimedElicitationDelivery>, AgentError>
    {
        self.ask(
            messages::ClaimInteractionDelivery {
                interaction_id,
                connection_id,
                authority,
            },
            Self::CONTROL,
        )
        .await
    }

    async fn resolve_interaction(
        &self,
        interaction_id: String,
        connection_id: String,
        delivery_generation: Option<u64>,
        response: querymt_agent_kernel::elicitation::ElicitationResponse,
    ) -> Result<querymt_agent_kernel::elicitation::ElicitationResolution, AgentError> {
        self.ask(
            messages::ResolveInteraction {
                interaction_id,
                connection_id,
                delivery_generation,
                response,
            },
            Self::CONTROL,
        )
        .await
    }

    async fn set_mode(&self, mode: AgentMode) -> Result<SessionControlTransition, AgentError> {
        self.ask(messages::SetMode { mode }, Self::SLOW_CONTROL)
            .await
    }

    async fn get_mode(&self) -> Result<AgentMode, AgentError> {
        self.ask(messages::GetMode, Self::CONTROL).await
    }

    async fn set_reasoning_effort(
        &self,
        effort: Option<ReasoningEffort>,
    ) -> Result<SessionControlTransition, AgentError> {
        self.ask(messages::SetReasoningEffort { effort }, Self::CONTROL)
            .await
    }

    async fn get_reasoning_effort(&self) -> Result<Option<ReasoningEffort>, AgentError> {
        self.ask(messages::GetReasoningEffort, Self::CONTROL).await
    }

    async fn get_session_control(&self) -> Result<SessionControlState, AgentError> {
        self.ask(messages::GetSessionControl, Self::CONTROL).await
    }

    async fn set_llm_config(
        &self,
        config: querymt::LLMParams,
        provider_node_id: Option<String>,
    ) -> Result<(), AgentError> {
        self.ask(
            messages::SetLlmConfig {
                config,
                provider_node_id,
            },
            Self::SLOW_CONTROL,
        )
        .await
    }

    async fn set_session_model(
        &self,
        selection: SessionModelSelection,
    ) -> Result<SessionControlTransition, AgentError> {
        let recipe_checked = self.recipe_checked(&selection).await?;
        self.ask(
            messages::SetSessionModel {
                selection,
                recipe_checked,
            },
            Self::SLOW_CONTROL,
        )
        .await
    }

    /// The handler runs on the owner, where the filesystem lives.
    async fn undo(&self, message_id: String) -> Result<UndoResult, UndoError> {
        self.ask(messages::Undo { message_id }, Self::SLOW_CONTROL)
            .await
    }

    /// The handler runs on the owner, where the filesystem lives.
    async fn redo(&self) -> Result<RedoResult, UndoError> {
        self.ask(messages::Redo, Self::SLOW_CONTROL).await
    }

    #[tracing::instrument(
        name = "remote.session_ref.get_history",
        skip(self),
        fields(is_remote = true, peer_label = %self.peer_label)
    )]
    async fn get_history(&self) -> Result<Vec<AgentMessage>, AcpError> {
        self.ask_read::<_, _, AgentError, AgentError>(messages::GetHistory, Self::HISTORY)
            .await
            .map_err(AcpError::from)
    }

    #[tracing::instrument(
        name = "remote.session_ref.get_user_prompts",
        skip(self, message_ids),
        fields(is_remote = true, peer_label = %self.peer_label)
    )]
    async fn get_user_prompts(
        &self,
        message_ids: Option<Vec<String>>,
    ) -> Result<Vec<querymt_agent_kernel::session::load_snapshot::UserPromptRecord>, AgentError>
    {
        self.ask_read::<_, _, AgentError, _>(
            messages::GetUserPrompts { message_ids },
            Self::HISTORY,
        )
        .await
    }

    #[tracing::instrument(
        name = "remote.session_ref.get_tool_image",
        skip(self),
        fields(is_remote = true, peer_label = %self.peer_label)
    )]
    async fn get_tool_image(
        &self,
        call_id: String,
    ) -> Result<Option<querymt_agent_core::session::store::ToolImage>, AgentError> {
        self.ask_read::<_, _, AgentError, _>(messages::GetToolImage { call_id }, Self::HISTORY)
            .await
    }

    #[tracing::instrument(
        name = "remote.session_ref.get_event_stream",
        skip(self),
        fields(is_remote = true, peer_label = %self.peer_label)
    )]
    async fn get_event_stream(&self) -> Result<Vec<AgentEvent>, AcpError> {
        let invalid = || AcpError::from(AgentError::Internal("invalid history chunk".into()));
        let mut events = Vec::new();
        let mut after = 0;
        // Fix the boundary on the first chunk, rather than chasing events the
        // owner writes meanwhile.
        let mut boundary: Option<i64> = None;
        // An undo on the owner rewrites history and bumps the epoch: chunks of
        // two epochs must not be joined into one history.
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
                if event.seq <= previous || event.session_id != self.session_id {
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

    /// The only history message between nodes. An owner that does not serve
    /// it runs an incompatible build, which fails as such.
    #[tracing::instrument(
        name = "remote.session_ref.get_event_stream_chunk",
        skip(self, request),
        fields(is_remote = true, peer_label = %self.peer_label)
    )]
    async fn get_event_stream_chunk(
        &self,
        request: messages::GetEventStreamChunk,
    ) -> Result<messages::EventStreamChunk, AgentError> {
        let chunk: messages::EventStreamChunk = self
            .ask_read::<_, _, AgentError, AgentError>(request, Self::HISTORY)
            .await?;
        querymt_agent_kernel::agent::load_telemetry::record_mesh_history_request(
            chunk.events.len(),
        );
        Ok(chunk)
    }

    async fn get_llm_config(&self) -> Result<Option<LLMConfig>, AcpError> {
        self.ask::<_, AgentError>(messages::GetLlmConfig, Self::CONTROL)
            .await
            .map_err(AcpError::from)
    }

    async fn get_session_limits(&self) -> Result<Option<SessionLimits>, AgentError> {
        self.ask_read::<_, _, AgentError, _>(messages::GetSessionLimits, Self::CONTROL)
            .await
    }

    async fn get_runtime_status(&self) -> Result<messages::SessionRuntimeStatus, AgentError> {
        self.ask(messages::GetRuntimeStatus, Self::CONTROL).await
    }

    async fn get_runtime_status_with_timeout(
        &self,
        mailbox_timeout: Duration,
        reply_timeout: Duration,
    ) -> Result<messages::SessionRuntimeStatus, AgentError> {
        self.ask(
            messages::GetRuntimeStatus,
            CallTimeouts::new(mailbox_timeout, reply_timeout),
        )
        .await
    }

    async fn session_delivery_barrier(
        &self,
    ) -> Result<messages::SessionDeliveryObservation, AgentError> {
        self.ask(messages::SessionDeliveryBarrier, Self::CONTROL)
            .await
    }

    async fn set_planning_context(&self, summary: String) -> Result<(), AcpError> {
        self.ask::<_, AgentError>(messages::SetPlanningContext { summary }, Self::CONTROL)
            .await
            .map_err(AcpError::from)?;
        Ok(())
    }

    #[tracing::instrument(
        name = "remote.session_ref.get_file_index",
        skip(self),
        fields(is_remote = true, peer_label = %self.peer_label)
    )]
    async fn get_file_index(&self) -> Result<GetFileIndexResponse, FileProxyError> {
        self.ask_read::<_, _, FileProxyError, _>(messages::GetFileIndex, Self::IO)
            .await
    }

    #[tracing::instrument(
        name = "remote.session_ref.read_remote_file",
        skip(self),
        fields(
            is_remote = true,
            peer_label = %self.peer_label,
            path = %path,
            offset,
            limit,
        )
    )]
    async fn read_remote_file(
        &self,
        path: String,
        offset: usize,
        limit: usize,
    ) -> Result<ReadRemoteFileResponse, FileProxyError> {
        self.ask_read::<_, _, FileProxyError, _>(
            messages::ReadRemoteFile {
                path,
                offset,
                limit,
            },
            Self::IO,
        )
        .await
    }

    async fn shutdown(&self) -> Result<(), AgentError> {
        log::warn!("shutdown called on a remote session — not yet supported");
        Ok(())
    }

    async fn shutdown_for_delete(&self, _run_wait: Duration) -> Result<(), AgentError> {
        log::warn!("shutdown_for_delete called on a remote session — not supported");
        Ok(())
    }

    async fn shutdown_with_timeout(
        &self,
        _mailbox_timeout: Duration,
        _reply_timeout: Duration,
    ) -> Result<(), AgentError> {
        log::warn!("shutdown_with_timeout called on a remote session — not yet supported");
        Ok(())
    }
}
