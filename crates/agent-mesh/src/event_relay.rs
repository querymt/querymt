//! Event relay actor — receives events from remote sessions and republishes
//! them to the local event bus.
//!
//! Lives on the **local** machine. A remote `SessionActor` forwards events to
//! this actor via `EventForwarder`. This actor then republishes them on the
//! local `EventBus`, making remote session events visible to the local dashboard
//! and other local observers.

use kameo::actor::{Actor, ActorRef, WeakActorRef};
use kameo::error::{ActorStopReason, Infallible};
use kameo::message::{Context, Message};
use querymt_agent_core::events::{
    AgentEvent, AgentEventKind, Durability, EventOrigin, classify_durability,
};
use querymt_agent_runtime::session::remote_sync::RemoteSyncState;
use querymt_agent_services::event_sink::EventSink;
use serde::{Deserialize, Serialize};
use std::ops::ControlFlow;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Event relay actor — receives events from remote sessions and routes
/// them through `EventSink` for proper persistence and fanout.
///
/// Durable events are persisted to the local journal with Remote origin.
/// Ephemeral events are published to fanout only.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct RemoteSessionDisconnect {
    pub session_id: String,
    pub relay_actor_id: u64,
    pub remote_node_id: Option<String>,
    pub reason: String,
}

#[derive(Clone)]
pub struct EventRelayActor {
    /// Local event sink for persist + fanout
    event_sink: Arc<EventSink>,
    /// Session this relay instance is responsible for.
    session_id: String,
    /// Label for the source (e.g., "dev-gpu"), used for logging/debugging
    source_label: String,
    /// Remote node identifier when known.
    remote_node_id: Option<String>,
    /// Sync state of this attachment's session and owner node, taken when
    /// the relay is created. Appends go through it, so once a removal of the
    /// stored copy supersedes it this relay persists nothing more.
    sync_state: Option<Arc<RemoteSyncState>>,
    /// Local relay actor id used to suppress stale disconnect cleanup.
    relay_actor_id: Option<u64>,
    /// Optional cleanup channel for notifying the registry owner.
    disconnect_tx: Option<mpsc::UnboundedSender<RemoteSessionDisconnect>>,
    /// Running count of RelayedEvent messages received — used for loop diagnosis.
    received: u64,
    /// Host session used to fetch events the live relay missed.
    gap_source: Option<std::sync::Arc<dyn querymt_agent_runtime::extension::SessionEndpoint>>,
    /// Highest host `session_seq` relayed so far (`0` = none yet).
    last_session_seq: i64,
    /// Highest host journal sequence persisted through this relay (`0` = unknown).
    last_source_seq: i64,
}

impl Actor for EventRelayActor {
    type Args = Self;
    type Error = Infallible;

    async fn on_start(
        mut args: Self::Args,
        actor_ref: ActorRef<Self>,
    ) -> Result<Self, Self::Error> {
        args.relay_actor_id = Some(actor_ref.id().sequence_id());
        // Test seam: a relay of this process is served through the test mesh's
        // router, as an attachment's relay is, for the owner node (this one).
        #[cfg(any(test, feature = "test-support"))]
        if let Some(mesh) = crate::test_helpers::fixtures::existing_test_mesh() {
            crate::remote_actor_impl::register_session_relay(
                mesh.inbound_router(),
                &actor_ref,
                *mesh.peer_id(),
                &args.session_id,
            );
        }
        Ok(args)
    }

    async fn on_link_died(
        &mut self,
        _actor_ref: WeakActorRef<Self>,
        id: kameo::actor::ActorId,
        reason: ActorStopReason,
    ) -> Result<ControlFlow<ActorStopReason>, Self::Error> {
        let message = format!(
            "remote session link died for '{}' via actor {}: {}",
            self.source_label, id, reason
        );
        self.event_sink.emit_ephemeral_with_origin(
            &self.session_id,
            AgentEventKind::RemoteSessionDisconnected {
                message,
                node_id: self.remote_node_id.clone(),
            },
            EventOrigin::Remote,
            Some(self.source_label.clone()),
        );
        if let (Some(relay_actor_id), Some(disconnect_tx)) =
            (self.relay_actor_id, self.disconnect_tx.as_ref())
        {
            let _ = disconnect_tx.send(RemoteSessionDisconnect {
                session_id: self.session_id.clone(),
                relay_actor_id,
                remote_node_id: self.remote_node_id.clone(),
                reason: reason.to_string(),
            });
        }
        Ok(ControlFlow::Continue(()))
    }
}

impl EventRelayActor {
    /// Create a new event relay actor that routes through EventSink.
    #[doc(hidden)]
    pub fn new(
        event_sink: Arc<EventSink>,
        session_id: String,
        source_label: String,
        remote_node_id: Option<String>,
        disconnect_tx: Option<mpsc::UnboundedSender<RemoteSessionDisconnect>>,
    ) -> Self {
        let sync_state = remote_node_id
            .as_deref()
            .map(|node_id| event_sink.remote_sync(&session_id, node_id));
        Self {
            event_sink,
            session_id,
            source_label,
            remote_node_id,
            sync_state,
            relay_actor_id: None,
            disconnect_tx,
            received: 0,
            gap_source: None,
            last_session_seq: 0,
            last_source_seq: 0,
        }
    }

    /// Let the relay fetch events it missed from the host when it sees a gap
    /// in the host's `session_seq`.
    pub(crate) fn with_gap_source(
        mut self,
        session_ref: std::sync::Arc<dyn querymt_agent_runtime::extension::SessionEndpoint>,
    ) -> Self {
        self.gap_source = Some(session_ref);
        self
    }

    /// If `session_seq` skips numbers, fetch the missing durable events from
    /// the host before the new event is delivered. Missed ephemeral events are
    /// not recoverable (the journal does not hold them).
    async fn recover_gap(&mut self, session_seq: i64) {
        if session_seq <= 0
            || self.last_session_seq <= 0
            || session_seq <= self.last_session_seq + 1
        {
            return;
        }
        self.recover_from_host(Some(session_seq)).await;
    }

    /// Fetch everything durable the host has beyond what this relay has
    /// persisted. Used when the host reports it dropped events: the loss may
    /// be at the very end of a burst, with no later event to reveal it.
    async fn recover_tail(&mut self) {
        self.recover_from_host(None).await;
    }

    async fn recover_from_host(&mut self, received: Option<i64>) {
        let (Some(session_ref), Some(state)) = (&self.gap_source, &self.sync_state) else {
            return;
        };
        let node_id = state.node_id();
        let mut after = self.last_source_seq;
        if after <= 0 {
            after = self
                .event_sink
                .journal()
                .latest_source_seq(&self.session_id, node_id)
                .await
                .ok()
                .flatten()
                .unwrap_or(0);
        }
        match super::event_backfill::recover_source_gap(
            &self.event_sink,
            session_ref,
            state,
            &self.source_label,
            after,
            received,
        )
        .await
        {
            Ok(tip) => self.last_source_seq = self.last_source_seq.max(tip),
            Err(error) => tracing::warn!(
                target: "remote::event_relay",
                source = %self.source_label,
                session_id = %self.session_id,
                expected = self.last_session_seq + 1,
                received = ?received,
                %error,
                "failed to recover relayed sequence gap from host"
            ),
        }
    }
}

/// Sent by the host's `EventForwarder` when it fell behind the host fanout and
/// dropped `skipped` events.
///
/// The relay cannot notice a loss at the end of a burst by itself (it detects
/// gaps only when a later event arrives), so the forwarder says so explicitly
/// and the relay fetches the durable tail it is missing from the host.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RelayLagged {
    pub session_id: String,
    pub skipped: u64,
}

impl Message<RelayLagged> for EventRelayActor {
    type Reply = ();

    async fn handle(
        &mut self,
        msg: RelayLagged,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if msg.session_id != self.session_id {
            return;
        }
        tracing::debug!(
            target: "remote::event_relay",
            source = %self.source_label,
            session_id = %self.session_id,
            skipped = msg.skipped,
            "host forwarder lagged; fetching the missed durable tail"
        );
        self.recover_tail().await;
    }
}

/// Message containing an event relayed from a remote session.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RelayedEvent {
    /// The event to relay
    pub event: AgentEvent,
}

impl Message<RelayedEvent> for EventRelayActor {
    type Reply = ();

    async fn handle(
        &mut self,
        msg: RelayedEvent,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.received += 1;
        tracing::trace!(
            target: "remote::event_relay",
            source = %self.source_label,
            received_count = self.received,
            seq = msg.event.seq,
            session_id = %msg.event.session_id,
            kind = ?msg.event.kind,
            "relaying event through EventSink"
        );

        // Each relay instance is session-scoped; ignore misrouted events instead
        // of leaking them into another session's local event stream.
        if msg.event.session_id != self.session_id {
            tracing::warn!(
                target: "remote::event_relay",
                expected_session_id = %self.session_id,
                actual_session_id = %msg.event.session_id,
                source = %self.source_label,
                "ignoring relayed event for unexpected session"
            );
            return;
        }

        // A skipped host `session_seq` means events were lost between the host
        // forwarder and this relay (forwarder lag, transport). Repair the
        // durable part from the host before delivering anything later.
        self.recover_gap(msg.event.session_seq).await;
        self.last_session_seq = self.last_session_seq.max(msg.event.session_seq);
        if msg.event.seq > 0 {
            self.last_source_seq = self.last_source_seq.max(msg.event.seq);
        }

        // Set remote provenance metadata.
        let mut event = msg.event;
        event.origin = EventOrigin::Remote;
        if event.source_node.is_none() {
            event.source_node = Some(self.source_label.clone());
        }

        let source_node = event.source_node.clone();

        // Route through EventSink: durable events are persisted + published,
        // ephemeral events are published to fanout only.
        match classify_durability(&event.kind) {
            Durability::Durable => {
                // Source identity (plan §15/§16): the host journal sequence
                // rides in `AgentEvent.seq` and the bookmark node id is the
                // stable dedup key (`source_node`/hostname is display
                // metadata only). With identity, persistence is idempotent
                // per `(session_id, source_node_id, source_seq)`, so overlap
                // between the live relay and reconnect backfill is a no-op.
                let source_seq = (event.seq > 0).then_some(event.seq);
                // The host's per-session sequence is kept as-is, so one cursor
                // describes the session on every node.
                let host_session_seq = (event.session_seq > 0).then_some(event.session_seq);
                let result = match (&self.sync_state, source_seq) {
                    (Some(state), Some(seq)) => self
                        .event_sink
                        .emit_durable_from_source_current(
                            state,
                            event.kind,
                            source_node,
                            seq,
                            host_session_seq,
                        )
                        .await
                        .map(|inserted| {
                            if inserted.is_none() {
                                tracing::trace!(
                                    target: "remote::event_relay",
                                    source = %self.source_label,
                                    source_seq = seq,
                                    session_id = %event.session_id,
                                    "duplicate relayed durable event ignored (source identity already persisted)"
                                );
                            }
                        }),
                    // No stable identity available (pre-bookmark attachment or
                    // legacy host): fall back to non-idempotent persistence.
                    _ => self
                        .event_sink
                        .emit_durable_with_origin(
                            &event.session_id,
                            event.kind,
                            EventOrigin::Remote,
                            source_node,
                        )
                        .await
                        .map(|_| ()),
                };
                // A persisted live event extends the covered range once a sync
                // anchored the live stream (see `RemoteSyncState::note_live`).
                if result.is_ok()
                    && let (Some(state), Some(seq)) = (&self.sync_state, source_seq)
                    && let Err(e) = state.note_live(seq).await
                {
                    log::warn!(
                        "EventRelayActor({}): failed to record live coverage: {}",
                        self.source_label,
                        e
                    );
                }
                if let Err(e) = result {
                    log::warn!(
                        "EventRelayActor({}): failed to persist relayed durable event: {}",
                        self.source_label,
                        e
                    );
                }
            }
            Durability::Ephemeral => {
                self.event_sink.emit_ephemeral_relayed(
                    &event.session_id,
                    event.kind,
                    source_node,
                    event.session_seq,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt_agent_core::events::{AgentEventKind, EventEnvelope, EventOrigin};
    use querymt_agent_runtime::session::backend::StorageBackend;
    use querymt_agent_runtime::session::sqlite_storage::SqliteStorage;
    use querymt_agent_services::event_fanout::EventFanout;
    use querymt_agent_services::event_sink::EventSink;
    use tokio::sync::mpsc;

    async fn make_relay_with_sink(
        _label: &str,
    ) -> (
        Arc<EventSink>,
        Arc<dyn querymt_agent_runtime::session::projection::EventJournal>,
    ) {
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let journal = storage.event_journal();
        let fanout = Arc::new(EventFanout::new());
        let sink = Arc::new(EventSink::new(journal.clone(), fanout));
        (sink, journal)
    }

    #[tokio::test]
    async fn test_event_relay_republishes_to_fanout() {
        let (sink, _journal) = make_relay_with_sink("test-remote").await;
        let relay = EventRelayActor::new(
            sink.clone(),
            "test-session".to_string(),
            "test-remote".to_string(),
            None,
            None,
        );
        let relay_ref = <EventRelayActor as kameo::actor::Spawn>::spawn(relay);

        // Subscribe to the fanout
        let mut rx = sink.fanout().subscribe();

        // Send a relayed durable event
        let test_event = AgentEvent {
            session_seq: 0,
            seq: 42,
            timestamp: 1234567890,
            session_id: "test-session".to_string(),
            origin: EventOrigin::Remote,
            source_node: Some("remote-a".to_string()),
            kind: querymt_agent_core::events::AgentEventKind::SessionCreated,
        };

        relay_ref
            .tell(RelayedEvent {
                event: test_event.clone(),
            })
            .await
            .expect("tell should succeed");

        // Should receive the event on the fanout
        let received = tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv())
            .await
            .expect("Should receive event within timeout")
            .expect("Should successfully receive event");

        assert_eq!(received.session_id(), "test-session");
        if let Some(de) = received.as_durable() {
            assert!(matches!(de.origin, EventOrigin::Remote));
            assert_eq!(de.source_node.as_deref(), Some("remote-a"));
            assert!(matches!(
                de.kind,
                querymt_agent_core::events::AgentEventKind::SessionCreated
            ));
        } else {
            panic!("expected durable event envelope");
        }
    }

    /// Relayed durable events persist remote source identity (plan §15):
    /// the bookmark node id is the stable dedup key and `AgentEvent.seq` is
    /// the source-side cursor. A duplicate replay of the same identity is a
    /// no-op — exactly one journal row.
    #[tokio::test]
    async fn relayed_durable_event_persists_source_identity_and_dedups() {
        let (sink, journal) = make_relay_with_sink("test-remote").await;
        let relay = EventRelayActor::new(
            sink.clone(),
            "test-session".to_string(),
            "test-remote".to_string(),
            Some("node-a".to_string()),
            None,
        );
        let relay_ref = <EventRelayActor as kameo::actor::Spawn>::spawn(relay);

        let event = AgentEvent {
            session_seq: 0,
            seq: 7,
            timestamp: 1234567890,
            session_id: "test-session".to_string(),
            origin: EventOrigin::Remote,
            source_node: Some("remote-a".to_string()),
            kind: AgentEventKind::SessionCreated,
        };

        // ask() awaits handler completion, so both deliveries are processed
        // deterministically before assertions.
        relay_ref
            .ask(RelayedEvent {
                event: event.clone(),
            })
            .await
            .expect("first relay processed");
        relay_ref
            .ask(RelayedEvent { event })
            .await
            .expect("duplicate relay processed");

        // Source identity persisted: cursor query sees the host sequence.
        assert_eq!(
            journal
                .latest_source_seq("test-session", "node-a")
                .await
                .unwrap(),
            Some(7)
        );
        let stream = journal
            .load_session_stream("test-session", None, None)
            .await
            .unwrap();
        assert_eq!(stream.len(), 1, "duplicate replay must not double-persist");
        assert_eq!(stream[0].source_node.as_deref(), Some("remote-a"));
        assert!(matches!(stream[0].origin, EventOrigin::Remote));
    }

    /// Relayed durable events without a stable node id (legacy attachments)
    /// keep the pre-Phase-10 behavior: persisted with origin metadata but no
    /// source cursor.
    #[tokio::test]
    async fn relayed_durable_event_without_node_id_has_no_source_cursor() {
        let (sink, journal) = make_relay_with_sink("test-remote").await;
        let relay = EventRelayActor::new(
            sink,
            "test-session".to_string(),
            "test-remote".to_string(),
            None,
            None,
        );
        let relay_ref = <EventRelayActor as kameo::actor::Spawn>::spawn(relay);

        let event = AgentEvent {
            session_seq: 0,
            seq: 5,
            timestamp: 1234567890,
            session_id: "test-session".to_string(),
            origin: EventOrigin::Remote,
            source_node: Some("remote-a".to_string()),
            kind: AgentEventKind::SessionCreated,
        };
        relay_ref
            .ask(RelayedEvent { event })
            .await
            .expect("relay processed");

        assert_eq!(
            journal
                .latest_source_seq("test-session", "node-a")
                .await
                .unwrap(),
            None,
            "no stable node id → no source cursor"
        );
        let stream = journal
            .load_session_stream("test-session", None, None)
            .await
            .unwrap();
        assert_eq!(stream.len(), 1, "event still persisted");
    }

    /// Remote durable events relayed through EventRelayActor must be persisted
    /// to the local journal with origin=Remote and source_node preserved.
    #[tokio::test]
    async fn relayed_durable_event_persisted_to_journal_with_remote_origin() {
        let (sink, journal) = make_relay_with_sink("gpu-box").await;
        let relay = EventRelayActor::new(
            sink,
            "remote-sess".to_string(),
            "gpu-box".to_string(),
            None,
            None,
        );
        let relay_ref = <EventRelayActor as kameo::actor::Spawn>::spawn(relay);

        let test_event = AgentEvent {
            session_seq: 0,
            seq: 99,
            timestamp: 1700000000,
            session_id: "remote-sess".to_string(),
            origin: EventOrigin::Remote,
            source_node: Some("gpu-box".to_string()),
            kind: querymt_agent_core::events::AgentEventKind::SessionCreated,
        };

        relay_ref
            .tell(RelayedEvent { event: test_event })
            .await
            .expect("tell should succeed");

        // Allow async persistence to complete
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Event must be in the journal with remote origin
        let events = journal
            .load_session_stream("remote-sess", None, None)
            .await
            .unwrap();
        assert_eq!(events.len(), 1, "relayed event must be in journal");
        assert!(matches!(events[0].origin, EventOrigin::Remote));
        assert_eq!(events[0].source_node.as_deref(), Some("gpu-box"));
    }

    /// Ephemeral events relayed through EventRelayActor must NOT appear in the journal.
    /// They should only be published to the fanout.
    #[tokio::test]
    async fn relayed_ephemeral_event_not_persisted_to_journal() {
        let (sink, journal) = make_relay_with_sink("eph-test").await;
        let mut rx = sink.fanout().subscribe();
        let relay = EventRelayActor::new(
            sink,
            "s-eph".to_string(),
            "eph-test".to_string(),
            None,
            None,
        );
        let relay_ref = <EventRelayActor as kameo::actor::Spawn>::spawn(relay);

        let ephemeral_event = AgentEvent {
            session_seq: 0,
            seq: 0,
            timestamp: 1700000000,
            session_id: "s-eph".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: querymt_agent_core::events::AgentEventKind::AssistantContentDelta {
                content: "token".into(),
                message_id: "m1".into(),
            },
        };

        relay_ref
            .tell(RelayedEvent {
                event: ephemeral_event,
            })
            .await
            .expect("tell should succeed");

        // Should arrive on fanout
        let env = tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv())
            .await
            .expect("timeout — ephemeral should arrive on fanout")
            .expect("recv");
        assert!(env.is_ephemeral());

        // Must NOT be in journal
        let events = journal
            .load_session_stream("s-eph", None, None)
            .await
            .unwrap();
        assert!(
            events.is_empty(),
            "ephemeral events must never appear in journal"
        );
    }

    /// When the incoming event has no source_node, the relay should use
    /// its own source_label as the source_node.
    #[tokio::test]
    async fn relayed_event_defaults_source_node_to_label() {
        let (sink, journal) = make_relay_with_sink("my-gpu").await;
        let relay = EventRelayActor::new(
            sink,
            "s-default".to_string(),
            "my-gpu".to_string(),
            None,
            None,
        );
        let relay_ref = <EventRelayActor as kameo::actor::Spawn>::spawn(relay);

        let event = AgentEvent {
            session_seq: 0,
            seq: 1,
            timestamp: 100,
            session_id: "s-default".to_string(),
            origin: EventOrigin::Local,
            source_node: None, // no source_node set
            kind: querymt_agent_core::events::AgentEventKind::SessionCreated,
        };

        relay_ref
            .tell(RelayedEvent { event })
            .await
            .expect("tell should succeed");

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let events = journal
            .load_session_stream("s-default", None, None)
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].source_node.as_deref(),
            Some("my-gpu"),
            "source_node should default to the relay's source_label"
        );
        assert!(matches!(events[0].origin, EventOrigin::Remote));
    }

    /// When the incoming event already has a source_node, it should be preserved.
    #[tokio::test]
    async fn relayed_event_preserves_existing_source_node() {
        let (sink, journal) = make_relay_with_sink("relay-x").await;
        let relay = EventRelayActor::new(
            sink,
            "s-preserve".to_string(),
            "relay-x".to_string(),
            None,
            None,
        );
        let relay_ref = <EventRelayActor as kameo::actor::Spawn>::spawn(relay);

        let event = AgentEvent {
            session_seq: 0,
            seq: 1,
            timestamp: 100,
            session_id: "s-preserve".to_string(),
            origin: EventOrigin::Remote,
            source_node: Some("original-peer".to_string()),
            kind: querymt_agent_core::events::AgentEventKind::SessionCreated,
        };

        relay_ref
            .tell(RelayedEvent { event })
            .await
            .expect("tell should succeed");

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let events = journal
            .load_session_stream("s-preserve", None, None)
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].source_node.as_deref(),
            Some("original-peer"),
            "existing source_node must be preserved, not overwritten by relay label"
        );
    }

    #[tokio::test]
    async fn relayed_event_ignores_wrong_session_id() {
        let (sink, journal) = make_relay_with_sink("wrong-session").await;
        let relay = EventRelayActor::new(
            sink.clone(),
            "expected-session".to_string(),
            "wrong-session".to_string(),
            None,
            None,
        );
        let relay_ref = <EventRelayActor as kameo::actor::Spawn>::spawn(relay);
        let mut rx = sink.fanout().subscribe();

        relay_ref
            .tell(RelayedEvent {
                event: AgentEvent {
                    session_seq: 0,
                    seq: 1,
                    timestamp: 100,
                    session_id: "other-session".to_string(),
                    origin: EventOrigin::Remote,
                    source_node: None,
                    kind: AgentEventKind::SessionCreated,
                },
            })
            .await
            .expect("tell should succeed");

        let received = tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await;
        assert!(
            received.is_err(),
            "wrong-session event should not reach fanout"
        );

        let events = journal
            .load_session_stream("expected-session", None, None)
            .await
            .unwrap();
        assert!(
            events.is_empty(),
            "wrong-session event should not be persisted"
        );
    }

    #[tokio::test]
    async fn link_death_emits_remote_session_disconnected_event() {
        let (sink, _journal) = make_relay_with_sink("disconnect-node").await;
        let mut rx = sink.fanout().subscribe();
        let (disconnect_tx, mut disconnect_rx) = mpsc::unbounded_channel();
        let mut relay = EventRelayActor::new(
            sink,
            "session-disconnect".to_string(),
            "disconnect-node".to_string(),
            Some("node-123".to_string()),
            Some(disconnect_tx),
        );

        let actor_ref = <EventRelayActor as kameo::actor::Spawn>::spawn(relay.clone());
        relay.relay_actor_id = Some(actor_ref.id().sequence_id());
        let result = relay
            .on_link_died(
                actor_ref.downgrade(),
                kameo::actor::ActorId::new(1),
                kameo::error::ActorStopReason::PeerDisconnected,
            )
            .await;
        assert!(matches!(result, Ok(std::ops::ControlFlow::Continue(()))));

        let received = tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv())
            .await
            .expect("timeout")
            .expect("recv");
        match std::sync::Arc::unwrap_or_clone(received) {
            EventEnvelope::Ephemeral(event) => match event.kind {
                AgentEventKind::RemoteSessionDisconnected { message, node_id } => {
                    assert!(message.contains("disconnect-node"));
                    assert_eq!(node_id.as_deref(), Some("node-123"));
                    assert!(matches!(event.origin, EventOrigin::Remote));
                }
                other => panic!("expected RemoteSessionDisconnected, got {:?}", other),
            },
            other => panic!("expected ephemeral event, got {:?}", other),
        }

        let disconnect = disconnect_rx.recv().await.expect("disconnect message");
        assert_eq!(disconnect.session_id, "session-disconnect");
        assert_eq!(disconnect.relay_actor_id, actor_ref.id().sequence_id());
        assert_eq!(disconnect.remote_node_id.as_deref(), Some("node-123"));
        assert!(disconnect.reason.contains("peer disconnected"));
    }
}
