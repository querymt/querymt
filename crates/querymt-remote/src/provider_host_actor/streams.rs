use super::{RelayQueue, RemoteProviderHostError, validate_item_aware_request};
use crate::{
    ProviderStreamPhase, ProviderStreamRequest, ProviderStreamRouterActor, ProviderStreamStatus,
    RoutedStreamRelayMessage, StreamRelayMessage, should_ack_relay_message,
};
use futures_util::StreamExt;
use kameo::actor::RemoteActorRef;
use parking_lot::Mutex;
use querymt::chat::{ChatCall, ChatStream, StreamChunk, chunk_is_terminal};
use querymt::error::{LLMError, TransportErrorKind};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, oneshot};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;

#[cfg(feature = "kameo-mesh")]
use crate::{
    MeshEgress, mesh_ingress::PeerRequest, metered_provider::MeteredAccess,
    peer_access::PeerGrantKey, request_timeout::ask,
};

pub(super) type StreamRequest = ProviderStreamRequest<RemoteActorRef<ProviderStreamRouterActor>>;
pub(super) type LiveStreams = Arc<Mutex<HashMap<StreamKey, Arc<ActiveStream>>>>;
use super::STREAM_RELAY_TIMEOUT as RELAY_TIMEOUT;
const BATCH_FLUSH_INTERVAL: Duration = Duration::from_millis(25);
const MAX_BATCH_SIZE: usize = 16;

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Owner {
    Local,
    #[cfg(feature = "kameo-mesh")]
    Peer(PeerGrantKey),
}

impl Owner {
    #[cfg(feature = "kameo-mesh")]
    /// Streams belong to the transport-authenticated sender, even when a model
    /// pass makes another peer's grant and quotas apply to them.
    pub(super) fn peer(peer: &PeerRequest) -> Self {
        Self::Peer(peer.sender_key())
    }

    fn guarded(&self) -> bool {
        !matches!(self, Self::Local)
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct StreamKey {
    owner: Owner,
    session_id: String,
    request_id: String,
}

pub(super) struct ActiveStream {
    key: StreamKey,
    provider: String,
    model: String,
    started: Instant,
    progress: Mutex<Progress>,
    cancel: CancellationToken,
    lease_changed: Notify,
    #[cfg(feature = "kameo-mesh")]
    access: Option<MeteredAccess>,
}

struct Progress {
    lease_expires: Instant,
    last_progress: Instant,
    chunks: u64,
    phase: ProviderStreamPhase,
    connected: bool,
    last_error: Option<String>,
}

pub(super) fn matching(
    streams: &LiveStreams,
    owner: &Owner,
    session: &str,
    request: Option<&str>,
) -> Vec<Arc<ActiveStream>> {
    streams
        .lock()
        .iter()
        .filter(|(key, _)| {
            &key.owner == owner
                && key.session_id == session
                && request.is_none_or(|id| key.request_id == id)
        })
        .map(|(_, stream)| stream.clone())
        .collect()
}

impl ActiveStream {
    pub(super) fn status(&self) -> ProviderStreamStatus {
        let progress = self.progress.lock();
        let millis = |duration: Duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        ProviderStreamStatus {
            session_id: self.key.session_id.clone(),
            request_id: self.key.request_id.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            phase: progress.phase,
            elapsed_ms: millis(self.started.elapsed()),
            idle_ms: millis(progress.last_progress.elapsed()),
            chunk_count: progress.chunks,
            receiver_connected: progress.connected,
            lease_expires_in_ms: millis(
                progress
                    .lease_expires
                    .saturating_duration_since(Instant::now()),
            ),
            last_error: progress.last_error.clone(),
        }
    }

    pub(super) fn cancel(&self, reason: Option<&str>) {
        if !self.key.owner.guarded() {
            let mut progress = self.progress.lock();
            progress.phase = ProviderStreamPhase::Cancelling;
            progress.last_error = Some(reason.unwrap_or("cancel requested").to_owned());
        }
        self.cancel.cancel();
    }

    pub(super) fn renew(&self, seconds: u64) -> bool {
        let mut progress = self.progress.lock();
        let now = Instant::now();
        if self.key.owner.guarded() && (now >= progress.lease_expires || self.cancel.is_cancelled())
        {
            return false;
        }
        let Some(deadline) = now.checked_add(Duration::from_secs(seconds.max(1))) else {
            return false;
        };
        progress.lease_expires = deadline;
        self.lease_changed.notify_one();
        true
    }

    /// The peer whose grant applies to this stream, if it is peer-owned.
    #[cfg(feature = "kameo-mesh")]
    pub(super) fn authority(&self) -> Option<crate::NodeId> {
        self.access
            .as_ref()
            .map(|access| access.authority().peer.clone())
    }

    pub(super) async fn authorize(&self) -> Result<(), RemoteProviderHostError> {
        #[cfg(feature = "kameo-mesh")]
        if let Some(access) = &self.access {
            access.check().await.map_err(super::policy_error)?;
        }
        Ok(())
    }

    async fn lease_expired(&self) -> LLMError {
        loop {
            let deadline = {
                // Observe and decide expiration under the same lock as renewal.
                let mut progress = self.progress.lock();
                if Instant::now() >= progress.lease_expires {
                    if self.key.owner.guarded() {
                        return transport(
                            TransportErrorKind::Timeout,
                            "provider stream lease or deadline expired",
                        );
                    }
                    progress.phase = ProviderStreamPhase::LeaseExpired;
                    progress.last_error = Some("stream lease expired".into());
                    return transport(
                        TransportErrorKind::ConnectionClosed,
                        "provider stream cancelled",
                    );
                }
                progress.lease_expires
            };
            tokio::select! {
                _ = time::sleep_until(deadline) => {},
                _ = self.lease_changed.notified() => {},
            }
        }
    }

    async fn interrupted(&self) -> LLMError {
        let revoked = async {
            #[cfg(feature = "kameo-mesh")]
            if let Some(access) = &self.access {
                return access.revocation().await;
            }
            std::future::pending().await
        };
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => transport(TransportErrorKind::ConnectionClosed, "provider stream cancelled"),
            error = revoked => error,
            error = self.lease_expired() => error,
        }
    }
}

pub(super) struct Relay {
    streams: LiveStreams,
    active: Arc<ActiveStream>,
    receiver: RemoteActorRef<ProviderStreamRouterActor>,
    grace: Duration,
    heartbeat: Duration,
    #[cfg(feature = "kameo-mesh")]
    mesh: Option<MeshEgress>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.unregister();
    }
}

impl Relay {
    pub(super) fn new(
        streams: LiveStreams,
        req: &StreamRequest,
        owner: Owner,
        cancel: CancellationToken,
        #[cfg(feature = "kameo-mesh")] guarded: Option<(MeshEgress, MeteredAccess)>,
    ) -> Result<Self, RemoteProviderHostError> {
        let now = Instant::now();
        let lease = Duration::from_secs(req.lease_ttl_secs.max(1));
        let grace = Duration::from_secs(req.reconnect_grace_secs.max(1));
        let heartbeat = Duration::from_secs(req.heartbeat_interval_secs.max(1));
        let lease_expires = now.checked_add(lease).ok_or_else(|| {
            RemoteProviderHostError::provider_chat_message(
                "chat_stream",
                "unrepresentable stream lease",
            )
        })?;
        #[cfg(feature = "kameo-mesh")]
        let (mesh, access) = guarded.unzip();
        let key = StreamKey {
            owner,
            session_id: req.session_id.clone(),
            request_id: req.request_id.clone(),
        };
        let active = Arc::new(ActiveStream {
            key: key.clone(),
            provider: req.provider.clone(),
            model: req.model.clone(),
            started: now,
            cancel,
            lease_changed: Notify::new(),
            progress: Mutex::new(Progress {
                lease_expires,
                last_progress: now,
                chunks: 0,
                phase: ProviderStreamPhase::OpeningUpstream,
                connected: true,
                last_error: None,
            }),
            #[cfg(feature = "kameo-mesh")]
            access,
        });
        {
            let mut lock = streams.lock();
            match lock.entry(key) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(active.clone());
                }
                std::collections::hash_map::Entry::Occupied(_) => {
                    return Err(RemoteProviderHostError::provider_chat_message(
                        "chat_stream",
                        "provider stream already active",
                    ));
                }
            }
        }
        Ok(Self {
            streams,
            active,
            receiver: req.stream_router_ref.clone(),
            grace,
            heartbeat,
            #[cfg(feature = "kameo-mesh")]
            mesh,
        })
    }

    fn unregister(&self) {
        let mut streams = self.streams.lock();
        if let std::collections::hash_map::Entry::Occupied(entry) =
            streams.entry(self.active.key.clone())
            && Arc::ptr_eq(entry.get(), &self.active)
        {
            entry.remove();
        }
    }

    fn guarded(&self) -> bool {
        self.active.key.owner.guarded()
    }

    pub(super) async fn open_local(
        &self,
        backend: &dyn crate::RemoteProviderBackend<Error = RemoteProviderHostError>,
        msg: StreamRequest,
    ) -> Result<ChatStream, RemoteProviderHostError> {
        tokio::select! {
            biased;
            error = self.active.interrupted() => Err(host_error(&error)),
            result = async {
                validate_item_aware_request(&msg.messages, msg.item_aware_contract_version)?;
                let provider = crate::build_provider_for_request(backend, &msg.provider, &msg.model, msg.params.as_ref()).await?;
                provider.chat_stream(&call(&msg)).await.map_err(|error| host_error(&error))
            } => result,
        }
    }

    pub(super) fn local_open_failed(&self, error: RemoteProviderHostError) {
        let _ = self
            .receiver
            .tell(&self.frame(
                StreamRelayMessage::ProviderError {
                    error: error.to_payload(),
                },
                Some(0),
            ))
            .send();
    }

    #[tracing::instrument(name = "remote.provider_host.stream.relay", skip_all, fields(
        provider = %self.active.provider,
        model = %self.active.model,
        session_id = %self.active.key.session_id,
        request_id = %self.active.key.request_id,
    ))]
    pub(super) async fn run(
        self,
        open: impl Future<Output = Result<ChatStream, RemoteProviderHostError>>,
        settled: Option<oneshot::Receiver<()>>,
    ) {
        let mut delivery = Delivery::default();
        let outcome = tokio::select! {
            biased;
            error = self.active.interrupted() => Err((host_error(&error), true)),
            result = async {
                let stream = open.await.map_err(|error| (error, false))?;
                self.forward(stream, &mut delivery).await.map_err(|error| (error, false))
            } => result,
        };
        // The quota guard owns accounting even after the relay lease expires.
        // Wait for confirmation only while the lease still permits the relay.
        let outcome = if let Some(settled) = settled {
            let result = tokio::select! {
                biased;
                result = settled => result.map_err(crate_quota_error),
                error = self.active.lease_expired() => Err(error),
            };
            match (outcome, result) {
                (Ok(_), Err(error)) => Err((host_error(&error), false)),
                (outcome, _) => outcome,
            }
        } else {
            outcome
        };
        if self.guarded() {
            // Guarded failures must pass a held gap, without replaying data.
            delivery.queue.clear();
        }
        if delivery.receiver_gone {
            // The receiver refused the relay: there is nobody to send the
            // terminal to. Release the stream; dropping the provider stream
            // cancels the request behind it.
            if self.guarded() {
                self.unregister();
            }
            return;
        }
        let (terminal, sequenced) = match outcome {
            Ok(Some(message)) => (message, true),
            Ok(None) => return,
            Err((error, interrupted)) => {
                let terminal = if !self.guarded() && interrupted {
                    if !delivery.batch.is_empty() {
                        delivery.queue.push_sequenced(
                            self.batch_message(std::mem::take(&mut delivery.batch)),
                        );
                    }
                    StreamRelayMessage::TransportFailed {
                        error: error.to_payload(),
                    }
                } else {
                    StreamRelayMessage::ProviderError {
                        error: error.to_payload(),
                    }
                };
                (terminal, !self.guarded())
            }
        };
        if self.guarded() {
            self.unregister();
            if delivery.grace_expired
                || delivery
                    .disconnected_at
                    .is_some_and(|at| at.elapsed() >= self.grace)
            {
                // Grace may expire while accounting settles. Do not restart
                // replay; only the scoped error gets one bounded send.
                if !sequenced {
                    let _ = self.send(self.frame(terminal, None), true).await;
                }
                return;
            }
        } else if delivery.grace_expired {
            return;
        }
        let _ = self.deliver(&mut delivery, terminal, sequenced).await;
    }

    async fn forward(
        &self,
        mut stream: ChatStream,
        delivery: &mut Delivery,
    ) -> Result<Option<StreamRelayMessage>, RemoteProviderHostError> {
        self.active.progress.lock().phase = ProviderStreamPhase::WaitingFirstChunk;
        let first_heartbeat = Instant::now().checked_add(self.heartbeat).ok_or_else(|| {
            RemoteProviderHostError::provider_chat_message(
                "chat_stream",
                "unrepresentable heartbeat interval",
            )
        })?;
        let mut heartbeat = time::interval_at(first_heartbeat, self.heartbeat);
        heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        let mut flush_at = Instant::now();
        loop {
            tokio::select! {
                _ = heartbeat.tick(), if delivery.batch.is_empty() => {
                    let status = self.active.status();
                    self.deliver(delivery, StreamRelayMessage::Heartbeat { phase: status.phase, elapsed_ms: status.elapsed_ms, idle_ms: status.idle_ms, chunk_count: status.chunk_count }, false).await?;
                }
                _ = time::sleep_until(flush_at), if !delivery.batch.is_empty() => {
                    self.flush(delivery).await?;
                }
                item = stream.next() => match item {
                    Some(Ok(chunk)) => {
                        if delivery.batch.is_empty() { flush_at = Instant::now() + BATCH_FLUSH_INTERVAL; }
                        let terminal = chunk_is_terminal(&chunk);
                        delivery.batch.push(chunk);
                        if terminal {
                            if !self.guarded() { self.active.progress.lock().phase = ProviderStreamPhase::Completed; }
                            return Ok(Some(self.batch_message(std::mem::take(&mut delivery.batch))));
                        }
                        if delivery.batch.len() >= MAX_BATCH_SIZE { self.flush(delivery).await?; }
                    }
                    Some(Err(error)) => {
                        self.flush(delivery).await?;
                        if !self.guarded() {
                            let mut progress = self.active.progress.lock();
                            progress.phase = ProviderStreamPhase::Failed;
                            progress.last_error = Some(error.to_string());
                        }
                        return Err(host_error(&error));
                    }
                    None => {
                        self.flush(delivery).await?;
                        return if self.guarded() {
                            Err(host_error(&transport(TransportErrorKind::ConnectionClosed, "provider ended without a terminal chunk")))
                        } else { Ok(None) };
                    }
                }
            }
        }
    }

    fn batch_message(&self, mut batch: Vec<StreamChunk>) -> StreamRelayMessage {
        if !self.guarded() && batch.len() == 1 {
            StreamRelayMessage::Chunk(batch.pop().expect("batch contains one chunk"))
        } else {
            StreamRelayMessage::ChunkBatch(batch)
        }
    }

    async fn flush(&self, delivery: &mut Delivery) -> Result<(), RemoteProviderHostError> {
        if !delivery.batch.is_empty() {
            let count = delivery.batch.len() as u64;
            let message = self.batch_message(std::mem::take(&mut delivery.batch));
            self.deliver(delivery, message, true).await?;
            let mut progress = self.active.progress.lock();
            progress.phase = ProviderStreamPhase::Streaming;
            progress.last_progress = Instant::now();
            progress.chunks = progress.chunks.saturating_add(count);
        }
        Ok(())
    }

    async fn deliver(
        &self,
        delivery: &mut Delivery,
        message: StreamRelayMessage,
        sequenced: bool,
    ) -> Result<(), RemoteProviderHostError> {
        if sequenced {
            delivery.queue.push_sequenced(message);
        } else {
            delivery.queue.push_unsequenced(message);
        }
        while let Some((seq, message)) = delivery.queue.front_cloned() {
            self.deliver_front(delivery, seq, &message).await?;
            delivery.queue.pop_front();
        }
        Ok(())
    }

    async fn deliver_front(
        &self,
        delivery: &mut Delivery,
        seq: Option<u64>,
        message: &StreamRelayMessage,
    ) -> Result<(), RemoteProviderHostError> {
        let mut authorization_error = None;
        loop {
            let remaining = delivery
                .disconnected_at
                .map(|at| self.grace.saturating_sub(at.elapsed()));
            if remaining.is_some_and(|remaining| remaining.is_zero()) {
                delivery.grace_expired = true;
                if !self.guarded() {
                    self.active.progress.lock().phase = ProviderStreamPhase::GraceExpired;
                }
                return Err(host_error(&transport(
                    TransportErrorKind::Timeout,
                    "provider stream reconnect grace expired",
                )));
            }
            let connected = self.active.progress.lock().connected;
            let mut ready = connected;
            if !connected {
                let notice = StreamRelayMessage::TransportReconnected {
                    buffered_chunks: if self.guarded() {
                        usize::from(seq.is_some() && authorization_error.is_none())
                    } else {
                        delivery.queue.replayable_count()
                    },
                };
                match self
                    .send_with_grace(delivery, self.frame(notice, None), true)
                    .await
                {
                    Ok(()) => {
                        delivery.acknowledged();
                        ready = true;
                    }
                    Err(RelaySendError::Gone(reason)) => {
                        return Err(self.receiver_gone(delivery, reason));
                    }
                    Err(RelaySendError::Transient(_)) => {}
                }
            }
            if ready {
                // The final batch is sent after the forwarder's revocation select ends.
                if self.guarded()
                    && crate::relay_message_is_terminal(message)
                    && seq.is_some()
                    && authorization_error.is_none()
                {
                    let budget = delivery.disconnected_at.map_or(RELAY_TIMEOUT, |at| {
                        RELAY_TIMEOUT.min(self.grace.saturating_sub(at.elapsed()))
                    });
                    let result = time::timeout(budget, self.active.authorize())
                        .await
                        .unwrap_or_else(|_| {
                            Err(host_error(&transport(
                                TransportErrorKind::Timeout,
                                "provider stream authorization timed out",
                            )))
                        });
                    if let Err(error) = result {
                        // Latch the first failure. Retrying delivery must never
                        // replay the protected terminal, even if policy recovers.
                        authorization_error = Some(StreamRelayMessage::ProviderError {
                            error: error.to_payload(),
                        });
                    }
                }
                let (seq, message) = authorization_error
                    .as_ref()
                    .map_or((seq, message), |error| (None, error));
                let ack = should_ack_relay_message(
                    message,
                    delivery.unacked,
                    delivery.last_ack.elapsed(),
                    8,
                    Duration::from_millis(40),
                );
                match self
                    .send_with_grace(delivery, self.frame(message.clone(), seq), ack)
                    .await
                {
                    Ok(()) => {
                        if ack
                            || !matches!(
                                message,
                                StreamRelayMessage::Chunk(_) | StreamRelayMessage::ChunkBatch(_)
                            )
                        {
                            delivery.acknowledged();
                        } else {
                            delivery.unacked = delivery.unacked.saturating_add(1);
                        }
                        let mut progress = self.active.progress.lock();
                        progress.connected = true;
                        if progress.phase == ProviderStreamPhase::ReceiverDisconnected {
                            progress.phase = if progress.chunks == 0 {
                                ProviderStreamPhase::WaitingFirstChunk
                            } else {
                                ProviderStreamPhase::Streaming
                            };
                        }
                        delivery.disconnected_at = None;
                        return Ok(());
                    }
                    Err(RelaySendError::Gone(reason)) => {
                        return Err(self.receiver_gone(delivery, reason));
                    }
                    Err(error) if connected && !self.guarded() => {
                        let reason = error.reason();
                        let _ = self
                            .receiver
                            .tell(&self.frame(
                                StreamRelayMessage::TransportDisconnected {
                                    reason: reason.clone(),
                                },
                                None,
                            ))
                            .send();
                        let mut progress = self.active.progress.lock();
                        progress.phase = ProviderStreamPhase::ReceiverDisconnected;
                        progress.last_error = Some(reason);
                    }
                    Err(_) => {}
                }
            }
            self.active.progress.lock().connected = false;
            let disconnected = *delivery.disconnected_at.get_or_insert_with(Instant::now);
            time::sleep(
                Duration::from_millis(250).min(self.grace.saturating_sub(disconnected.elapsed())),
            )
            .await;
        }
    }

    /// The receiving node reported that the receiver no longer exists. Take the
    /// exit of an expired reconnect grace at once, and send nothing more.
    fn receiver_gone(&self, delivery: &mut Delivery, reason: String) -> RemoteProviderHostError {
        tracing::debug!(
            request_id = %self.active.key.request_id,
            reason,
            "provider stream receiver no longer exists; ending the relay"
        );
        delivery.grace_expired = true;
        delivery.receiver_gone = true;
        self.active.progress.lock().connected = false;
        if !self.guarded() {
            self.active.progress.lock().phase = ProviderStreamPhase::GraceExpired;
        }
        host_error(&transport(
            TransportErrorKind::ConnectionClosed,
            "provider stream receiver no longer exists",
        ))
    }

    fn frame(&self, message: StreamRelayMessage, seq: Option<u64>) -> RoutedStreamRelayMessage {
        RoutedStreamRelayMessage {
            request_id: self.active.key.request_id.clone(),
            message,
            seq,
        }
    }

    async fn send_with_grace(
        &self,
        delivery: &Delivery,
        frame: RoutedStreamRelayMessage,
        ack: bool,
    ) -> Result<(), RelaySendError> {
        if self.guarded()
            && let Some(at) = delivery.disconnected_at
        {
            let remaining = self.grace.saturating_sub(at.elapsed());
            if remaining.is_zero() {
                return Err(RelaySendError::Transient(
                    "provider stream reconnect grace expired".into(),
                ));
            }
            return time::timeout(remaining, self.send(frame, ack))
                .await
                .map_err(|error| RelaySendError::Transient(error.to_string()))?;
        }
        self.send(frame, ack).await
    }

    async fn send(&self, frame: RoutedStreamRelayMessage, ack: bool) -> Result<(), RelaySendError> {
        #[cfg(feature = "kameo-mesh")]
        if let Owner::Peer(_) = &self.active.key.owner {
            let mesh = self.mesh.as_ref().expect("a peer relay has a mesh handle");
            return ask::<_, _, (), String>(
                mesh,
                &self.receiver,
                &frame,
                RELAY_TIMEOUT,
                RELAY_TIMEOUT,
            )
            .await
            .map_err(|error| {
                let gone = matches!(
                    &error,
                    crate::request_timeout::SharingAskError::Actor(error)
                        if crate::destination_is_gone(error)
                );
                RelaySendError::new(gone, error.to_string())
            });
        }
        let tell = self.receiver.tell(&frame);
        if !ack {
            tell.send().map_err(RelaySendError::from_remote)
        } else if self.guarded() {
            time::timeout(RELAY_TIMEOUT, tell.send_ack())
                .await
                .map_err(|error| RelaySendError::Transient(error.to_string()))?
                .map_err(RelaySendError::from_remote)
        } else {
            tell.send_ack().await.map_err(RelaySendError::from_remote)
        }
    }
}

/// Why a relay message could not be sent to the receiving node.
#[derive(Debug)]
enum RelaySendError {
    /// The receiving node answered that the receiver, or the message on it,
    /// does not exist. Retrying cannot help.
    Gone(String),
    /// The receiver's existence is unknown (timeout, closed connection, ...).
    Transient(String),
}

impl RelaySendError {
    fn new(gone: bool, reason: String) -> Self {
        if gone {
            Self::Gone(reason)
        } else {
            Self::Transient(reason)
        }
    }

    fn from_remote<E: std::fmt::Display>(error: kameo::error::RemoteSendError<E>) -> Self {
        Self::new(crate::destination_is_gone(&error), error.to_string())
    }

    fn reason(self) -> String {
        match self {
            Self::Gone(reason) | Self::Transient(reason) => reason,
        }
    }
}

struct Delivery {
    queue: RelayQueue,
    batch: Vec<StreamChunk>,
    disconnected_at: Option<Instant>,
    grace_expired: bool,
    /// The receiving node refused a relay message as "not running".
    receiver_gone: bool,
    unacked: u32,
    last_ack: Instant,
}

impl Default for Delivery {
    fn default() -> Self {
        Self {
            queue: RelayQueue::default(),
            batch: Vec::with_capacity(MAX_BATCH_SIZE),
            disconnected_at: None,
            grace_expired: false,
            receiver_gone: false,
            unacked: 0,
            last_ack: Instant::now(),
        }
    }
}

impl Delivery {
    fn acknowledged(&mut self) {
        self.unacked = 0;
        self.last_ack = Instant::now();
    }
}

pub(super) fn call(msg: &StreamRequest) -> ChatCall<'_> {
    ChatCall::new(&msg.messages)
        .maybe_tools(msg.tools.as_deref())
        .options(msg.options.unwrap_or_default())
}

fn host_error(error: &LLMError) -> RemoteProviderHostError {
    RemoteProviderHostError::provider_chat("chat_stream", error)
}

fn crate_quota_error(error: oneshot::error::RecvError) -> LLMError {
    crate::peer_access::quota::QuotaError::Store(crate::peer_access::GrantStoreError::Backend(
        Box::new(error),
    ))
    .into_provider_error()
}

fn transport(kind: TransportErrorKind, message: &str) -> LLMError {
    LLMError::Transport {
        kind,
        message: message.to_owned(),
    }
}

#[cfg(all(test, feature = "kameo-mesh"))]
mod tests {
    use super::*;
    use crate::{
        AttachStreamConsumer, CancelProviderStreamRequest, GetProviderStreamStatus,
        ProviderBuildRequest, ProviderHostActor, RegisterRequest, RemoteProviderBackend,
        RenewProviderStreamLease,
    };
    use async_trait::async_trait;
    use kameo::actor::{ActorRef, Spawn};
    use querymt::LLMProvider;
    use querymt::chat::{ChatOutput, ChatProvider, FinishReason};
    use querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
    use querymt::embedding::EmbeddingProvider;
    use tokio::sync::mpsc;

    struct FixtureProvider(Mutex<Option<ChatStream>>);

    #[async_trait]
    impl ChatProvider for FixtureProvider {
        async fn chat(&self, _: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
            panic!("fixture expects a streaming call")
        }

        async fn chat_stream(&self, _: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
            self.0
                .lock()
                .take()
                .ok_or_else(|| LLMError::ProviderError("no such fixture provider".into()))
        }
    }

    #[async_trait]
    impl CompletionProvider for FixtureProvider {
        async fn complete(&self, _: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
            panic!("fixture expects a streaming call")
        }
    }

    #[async_trait]
    impl EmbeddingProvider for FixtureProvider {
        async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
            panic!("fixture expects a streaming call")
        }
    }

    impl LLMProvider for FixtureProvider {}

    struct FixtureBackend(Option<Arc<FixtureProvider>>);

    #[async_trait]
    impl RemoteProviderBackend for FixtureBackend {
        type Error = RemoteProviderHostError;

        async fn build_provider(
            &self,
            _: ProviderBuildRequest,
        ) -> Result<Arc<dyn LLMProvider>, Self::Error> {
            match &self.0 {
                Some(provider) => Ok(provider.clone()),
                None => Err(RemoteProviderHostError::Internal(
                    "no such fixture provider".into(),
                )),
            }
        }
    }

    /// A node that hosts the provider and receives the stream itself: every
    /// request and relay frame travels through the sharing protocol into the
    /// node's own inbound router, as it would from a peer.
    struct Fixture {
        mesh: crate::MeshHandle,
        host: kameo::actor::RemoteActorRef<ProviderHostActor>,
        _share: crate::provider_share::ProviderShare,
        router: ActorRef<ProviderStreamRouterActor>,
        request: StreamRequest,
        consumer: mpsc::UnboundedReceiver<StreamRelayMessage>,
    }

    impl Fixture {
        async fn new(stream: Option<ChatStream>) -> Self {
            let swarm_peer = super::super::tests::init_local_actor_swarm();
            let mesh = crate::MeshHandle::new_loopback_for_test(swarm_peer).await;
            let router =
                ProviderStreamRouterActor::spawn(ProviderStreamRouterActor::new(None, None));
            crate::provider_stream_router::register_peer_relay(
                mesh.inbound_router(),
                router.id(),
                &router,
                swarm_peer,
            );
            let request_id = uuid::Uuid::now_v7().to_string();
            router
                .ask(RegisterRequest {
                    request_id: request_id.clone(),
                })
                .await
                .unwrap();
            let (tx, consumer) = mpsc::unbounded_channel();
            router
                .ask(AttachStreamConsumer {
                    request_id: request_id.clone(),
                    consumer_tx: tx,
                })
                .await
                .unwrap();
            let request = ProviderStreamRequest {
                provider: "fixture".into(),
                model: "fixture-model".into(),
                messages: Vec::new(),
                tools: None,
                session_id: "session".into(),
                request_id,
                stream_router_ref: router.into_remote_ref().await,
                reconnect_grace_secs: 1,
                heartbeat_interval_secs: 1,
                lease_ttl_secs: 60,
                params: None,
                item_aware_contract_version: None,
                options: None,
                pass: None,
            };
            let backend = FixtureBackend(Some(Arc::new(FixtureProvider(Mutex::new(stream)))));
            let share = crate::provider_share::ProviderShare::new(
                Arc::new(backend),
                Arc::new(crate::StaticCatalogBackend::provider_model(
                    swarm_peer.to_string(),
                    None,
                    "fixture",
                    "fixture-model",
                )),
            );
            share.install_guarded(&mesh);
            let host = share.provider_host().clone().into_remote_ref().await;
            Self {
                mesh,
                host,
                _share: share,
                router,
                request,
                consumer,
            }
        }

        async fn ask_host<M, R>(
            &self,
            message: &M,
        ) -> Result<R, crate::request_timeout::SharingAskError<RemoteProviderHostError>>
        where
            ProviderHostActor: kameo::remote::RemoteMessage<M>,
            M: serde::Serialize + Send + Sync + 'static,
            R: serde::de::DeserializeOwned,
        {
            let timeout = Duration::from_secs(5);
            crate::request_timeout::ask(&self.mesh, &self.host, message, timeout, timeout).await
        }

        async fn start(&self) {
            self.ask_host::<_, ()>(&self.request)
                .await
                .expect("stream accepted");
        }

        async fn next(&mut self) -> StreamRelayMessage {
            time::timeout(Duration::from_secs(5), self.consumer.recv())
                .await
                .expect("relay must deliver before the router gap timeout")
                .expect("consumer closed before the expected frame")
        }

        async fn status(&self) -> Option<ProviderStreamStatus> {
            self.ask_host(&GetProviderStreamStatus {
                session_id: self.request.session_id.clone(),
                request_id: Some(self.request.request_id.clone()),
            })
            .await
            .unwrap()
        }

        async fn assert_unregistered(&self) {
            time::timeout(Duration::from_secs(2), async {
                while self.status().await.is_some() {
                    time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("finished stream must unregister");
        }
    }

    #[tokio::test]
    async fn host_numbers_stream_messages_contiguously_from_zero() {
        let upstream = (0..MAX_BATCH_SIZE)
            .map(|i| Ok(StreamChunk::Text(i.to_string())))
            .chain([Ok(StreamChunk::Done {
                finish_reason: FinishReason::Stop,
            })]);
        let mut fixture = Fixture::new(Some(Box::pin(futures_util::stream::iter(upstream)))).await;
        fixture.start().await;

        let StreamRelayMessage::ChunkBatch(chunks) = fixture.next().await else {
            panic!("expected data batch before the terminal");
        };
        assert_eq!(chunks.len(), MAX_BATCH_SIZE);
        for (i, chunk) in chunks.iter().enumerate() {
            assert!(matches!(chunk, StreamChunk::Text(text) if text == &i.to_string()));
        }
        // The guarded terminal travels in its own batch, numbered after the data.
        assert!(matches!(
            fixture.next().await,
            StreamRelayMessage::ChunkBatch(chunks)
                if matches!(chunks.as_slice(), [StreamChunk::Done { finish_reason: FinishReason::Stop }])
        ));
        fixture.assert_unregistered().await;
    }

    #[tokio::test]
    async fn host_setup_failure_reaches_consumer_as_sequenced_provider_error() {
        let mut fixture = Fixture::new(None).await;
        fixture.start().await;

        let StreamRelayMessage::ProviderError { error } = fixture.next().await else {
            panic!("expected a provider setup error");
        };
        assert!(
            LLMError::from_payload(error)
                .to_string()
                .contains("no such fixture provider")
        );
        fixture.assert_unregistered().await;
    }

    #[tokio::test]
    async fn upstream_error_flushes_pending_data_before_the_typed_terminal() {
        let upstream = futures_util::stream::iter([
            Ok(StreamChunk::Text("partial answer".into())),
            Err(LLMError::RateLimited {
                message: "fixture limit".into(),
                retry_after_secs: Some(7),
            }),
        ]);
        let mut fixture = Fixture::new(Some(Box::pin(upstream))).await;
        fixture.start().await;

        assert!(
            matches!(fixture.next().await, StreamRelayMessage::ChunkBatch(chunks) if matches!(chunks.as_slice(), [StreamChunk::Text(text)] if text == "partial answer"))
        );
        let StreamRelayMessage::ProviderError { error } = fixture.next().await else {
            panic!("expected an upstream error after the partial answer");
        };
        assert!(
            matches!(LLMError::from_payload(error), LLMError::RateLimited { message, retry_after_secs: Some(7) } if message == "fixture limit")
        );
        fixture.assert_unregistered().await;
    }

    #[tokio::test]
    async fn live_stream_reports_progress_and_honors_scoped_controls() {
        let (tx, rx) = mpsc::unbounded_channel();
        let upstream = tokio_stream::wrappers::UnboundedReceiverStream::new(rx);
        let mut fixture = Fixture::new(Some(Box::pin(upstream))).await;
        fixture.start().await;
        let duplicate = fixture
            .ask_host::<_, ()>(&fixture.request)
            .await
            .unwrap_err();
        assert!(
            format!("{duplicate:?}").contains("mesh_quota_duplicate_attempt"),
            "{duplicate:?}"
        );

        assert!(matches!(
            fixture.next().await,
            StreamRelayMessage::Heartbeat {
                phase: ProviderStreamPhase::WaitingFirstChunk,
                chunk_count: 0,
                ..
            }
        ));
        let before = fixture.status().await.unwrap();
        assert_eq!(before.phase, ProviderStreamPhase::WaitingFirstChunk);
        assert!(before.receiver_connected);
        for (ttl, expected) in [(u64::MAX, false), (120, true)] {
            let renewed: bool = fixture
                .ask_host(&RenewProviderStreamLease {
                    session_id: fixture.request.session_id.clone(),
                    request_id: fixture.request.request_id.clone(),
                    lease_ttl_secs: ttl,
                })
                .await
                .unwrap();
            assert_eq!(renewed, expected);
        }
        assert!(fixture.status().await.unwrap().lease_expires_in_ms > before.lease_expires_in_ms);

        tx.send(Ok(StreamChunk::Text("first".into()))).unwrap();
        assert!(
            matches!(fixture.next().await, StreamRelayMessage::ChunkBatch(chunks) if matches!(chunks.as_slice(), [StreamChunk::Text(text)] if text == "first"))
        );
        let status = fixture.status().await.unwrap();
        assert_eq!(status.phase, ProviderStreamPhase::Streaming);
        assert_eq!(status.chunk_count, 1);
        for (session_id, request_id, expected) in [
            ("other-session", None, 0),
            ("session", Some("other-request"), 0),
            ("session", None, 1),
        ] {
            let cancelled: usize = fixture
                .ask_host(&CancelProviderStreamRequest {
                    session_id: session_id.into(),
                    request_id: request_id.map(str::to_owned),
                    reason: Some("fixture stopped".into()),
                })
                .await
                .unwrap();
            assert_eq!(cancelled, expected);
        }
        let frame = fixture.next().await;
        let StreamRelayMessage::ProviderError { error } = frame else {
            panic!("expected cancellation to reach the stream consumer: {frame:?}");
        };
        assert!(matches!(
            LLMError::from_payload(error),
            LLMError::Transport {
                kind: TransportErrorKind::ConnectionClosed,
                ..
            }
        ));
        fixture.assert_unregistered().await;
        assert!(tx.is_closed(), "cancellation must drop the upstream reader");
    }

    #[tokio::test]
    async fn expired_lease_interrupts_a_silent_upstream() {
        let mut fixture = Fixture::new(Some(Box::pin(futures_util::stream::pending()))).await;
        fixture.request.lease_ttl_secs = 1;
        fixture.request.heartbeat_interval_secs = 60;
        fixture.start().await;
        let StreamRelayMessage::ProviderError { error } = fixture.next().await else {
            panic!("expected lease expiry to reach the stream consumer");
        };
        assert!(matches!(
            LLMError::from_payload(error),
            LLMError::Transport {
                kind: TransportErrorKind::Timeout,
                ..
            }
        ));
        fixture.assert_unregistered().await;
    }

    /// The receiving node restarted: its answer to the relay is "actor not
    /// running". The host ends the relay at once instead of retrying for the
    /// reconnect grace.
    #[tokio::test]
    async fn client_restarts_mid_stream() {
        let fixture = Fixture::new(None).await;
        fixture.router.kill();
        fixture.router.wait_for_shutdown().await;
        let streams = LiveStreams::default();
        let relay = Relay::new(
            streams.clone(),
            &fixture.request,
            Owner::Local,
            CancellationToken::new(),
            None,
        )
        .unwrap();
        let mut delivery = Delivery::default();
        let started = Instant::now();
        let error = time::timeout(
            relay.grace / 2,
            relay.deliver(
                &mut delivery,
                StreamRelayMessage::Chunk(StreamChunk::Done {
                    finish_reason: FinishReason::Stop,
                }),
                true,
            ),
        )
        .await
        .expect("a refused relay must end without waiting for the reconnect grace")
        .unwrap_err();
        assert!(started.elapsed() < relay.grace);
        assert!(matches!(
            LLMError::from_payload(error.to_payload()),
            LLMError::Transport {
                kind: TransportErrorKind::ConnectionClosed,
                ..
            }
        ));
        // The relay sends nothing more: `run` ends without a terminal send.
        assert!(delivery.receiver_gone && delivery.grace_expired);
        let status = relay.active.status();
        assert_eq!(status.phase, ProviderStreamPhase::GraceExpired);
        assert!(!status.receiver_connected);
        drop(relay);
        assert!(streams.lock().is_empty());

        // The provider request behind the relay is cancelled: `run` ends at
        // the first refusal and drops the upstream reader.
        let (tx, rx) = mpsc::unbounded_channel();
        let upstream: ChatStream =
            Box::pin(tokio_stream::wrappers::UnboundedReceiverStream::new(rx));
        let relay = Relay::new(
            streams.clone(),
            &fixture.request,
            Owner::Local,
            CancellationToken::new(),
            None,
        )
        .unwrap();
        let grace = relay.grace;
        // Data frames are acknowledged only now and then, so the refusal
        // surfaces on a later one.
        tx.send(Ok(StreamChunk::Text("first".into()))).unwrap();
        let more = tx.clone();
        tokio::spawn(async move {
            time::sleep(Duration::from_millis(100)).await;
            let _ = more.send(Ok(StreamChunk::Text("second".into())));
        });
        let started = Instant::now();
        time::timeout(grace / 2, relay.run(async move { Ok(upstream) }, None))
            .await
            .expect("a refused relay must end without waiting for the reconnect grace");
        assert!(started.elapsed() < grace);
        assert!(tx.is_closed(), "the provider request must be cancelled");
        assert!(streams.lock().is_empty());
    }
}
