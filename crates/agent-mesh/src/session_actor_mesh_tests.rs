//! Mesh behaviour of the session actor: history transfer, relay, peer-turn
//! authority and stream release, driven against a real actor of the runtime
//! (task 6.6; the fixtures are `querymt_agent_kernel::agent::session_actor::fixtures`).

use std::collections::HashMap;
use std::sync::Arc;

/// The endpoint of the session "test-session" that `actor` serves with `config`
/// (its reads use the session's id).
fn owner_endpoint(
    actor: kameo::actor::ActorRef<SessionActor>,
    config: &Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
) -> Arc<dyn querymt_agent_kernel::extension::SessionEndpoint> {
    Arc::new(
        querymt_agent_kernel::agent::local_session::LocalSession::new(
            "test-session",
            actor,
            config.clone(),
        ),
    )
}

use kameo::actor::Spawn;
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_kernel::AgentError;
use querymt_agent_kernel::agent::core::SessionRuntime;
use querymt_agent_kernel::agent::messages::{ListPendingInteractions, ScheduledPrompt};
use querymt_agent_kernel::agent::session_actor::fixtures::*;
use querymt_agent_kernel::agent::session_actor::*;
use querymt_agent_kernel::agent::turn_control::ActiveRun;
use querymt_agent_kernel::session::backend::StorageBackend;
use querymt_agent_kernel::session::projection::{EventJournal, NewDurableEvent};
use querymt_remote::{
    NodeId,
    peer_access::{
        GrantStore, GrantStoreError, PeerGrant, PeerGrantKey, PeerGrantState, PolicyChange,
        PolicyEffect,
    },
};
use tokio::sync::{Semaphore, broadcast};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::mesh_provider::SessionProviderMeshExt as _;
use crate::peer_turn::PeerTurn;
use crate::test_helpers::SessionActorMeshExt as _;

/// A fixture whose actor joins the test mesh if a test started it first.
async fn actor_fixture() -> ActorFixture {
    let fixture = ActorFixture::new().await;
    if let Some(mesh) = crate::test_helpers::fixtures::existing_test_mesh() {
        fixture.config.provider.set_mesh(Some(mesh.clone()));
    }
    fixture
}

/// Owner (spawned actor) + attaching node (separate sink/journal) for the
/// single-transfer sync tests.
struct SyncRig {
    owner: ActorFixture,
    journal: Arc<dyn EventJournal>,
    sink: Arc<querymt_agent_services::event_sink::EventSink>,
    rx: tokio::sync::broadcast::Receiver<std::sync::Arc<querymt_agent_core::events::EventEnvelope>>,
}

impl SyncRig {
    async fn new(owner_events: usize) -> Self {
        let owner = actor_fixture().await;
        append_owner_events(&owner, owner_events).await;
        let storage = querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect(
            ":memory:".into(),
        )
        .await
        .unwrap();
        let journal = storage.event_journal();
        let fanout = Arc::new(querymt_agent_services::event_fanout::EventFanout::new());
        let rx = fanout.subscribe();
        let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
            journal.clone(),
            fanout,
        ));
        Self {
            owner,
            journal,
            sink,
            rx,
        }
    }

    fn sync(&self) -> crate::event_backfill::RemoteSync {
        crate::event_backfill::RemoteSync::new(
            self.sink.clone(),
            owner_endpoint(self.owner.actor_ref.clone(), &self.owner.config),
            "test-session",
            "node-a",
            "peer-a",
        )
    }

    async fn local_positions(&self) -> Vec<i64> {
        self.journal
            .load_remote_history("test-session", "node-a")
            .await
            .unwrap()
            .into_iter()
            .map(|(position, _)| position)
            .collect()
    }

    async fn owner_tip(&self) -> i64 {
        self.owner
            .config
            .event_sink
            .journal()
            .max_stream_seq("test-session")
            .await
            .unwrap()
    }
}

async fn append_owner_events(fixture: &ActorFixture, count: usize) {
    let journal = fixture.config.event_sink.journal();
    for _ in 0..count {
        journal
            .append_durable(&NewDurableEvent {
                session_id: "test-session".into(),
                origin: querymt_agent_core::events::EventOrigin::Local,
                source_node: None,
                source_node_id: None,
                source_seq: None,
                session_seq: None,
                kind: querymt_agent_core::events::AgentEventKind::SessionCreated,
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn first_open_of_a_remote_session() {
    let mut rig = SyncRig::new(4_000).await;
    let sync = rig.sync();
    let tip = rig.owner_tip().await;
    sync.sync_all(false, None).await.unwrap();
    let (requests, received, inserted) = sync.state().transfers();
    assert_eq!(
        (requests, received, inserted),
        (1, tip as u64, tip as u64),
        "4,000 events cross the mesh exactly once, in one request"
    );
    assert_eq!(rig.local_positions().await, (1..=tip).collect::<Vec<_>>());
    // History is persisted without publishing.
    assert!(rig.rx.try_recv().is_err(), "no session/update for history");
}

#[tokio::test]
async fn tail_first_open_reads_in_owner_order_and_resumes_without_gaps() {
    let rig = SyncRig::new(50).await;
    let tip = rig.owner_tip().await;
    let sync = rig.sync().with_window_events(10);
    assert_eq!(sync.open(true).await.unwrap(), 10);
    // Only the covered recent window is visible, in owner order.
    assert_eq!(
        rig.local_positions().await,
        ((tip - 9)..=tip).collect::<Vec<_>>()
    );
    assert_eq!(
        rig.journal
            .remote_sync_cursor("test-session", "node-a")
            .await
            .unwrap(),
        Some(0),
        "cursor only advances over a contiguous prefix"
    );

    // Interrupted before the fill: a restarted node (new sink, same
    // journal) resumes from the persisted coverage.
    let restarted = Arc::new(querymt_agent_services::event_sink::EventSink::new(
        rig.journal.clone(),
        Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
    ));
    let resumed = crate::event_backfill::RemoteSync::new(
        restarted,
        owner_endpoint(rig.owner.actor_ref.clone(), &rig.owner.config),
        "test-session",
        "node-a",
        "peer-a",
    );
    assert_eq!(
        resumed.fill().await.unwrap(),
        crate::event_backfill::Fill::Done((tip - 10) as usize)
    );
    assert_eq!(rig.local_positions().await, (1..=tip).collect::<Vec<_>>());
    assert_eq!(
        rig.journal
            .remote_sync_cursor("test-session", "node-a")
            .await
            .unwrap(),
        Some(tip)
    );
    let stored = rig
        .journal
        .load_session_stream("test-session", None, None)
        .await
        .unwrap();
    assert_eq!(stored.len() as i64, tip, "no duplicates");
}

#[tokio::test]
async fn overlapping_fetches() {
    let rig = SyncRig::new(200).await;
    let tip = rig.owner_tip().await;
    let sync = rig.sync().with_window_events(20);
    sync.open(true).await.unwrap();
    let (fill, demand_a, demand_b) = tokio::join!(
        sync.fill(),
        sync.ensure_covered(1, 100),
        sync.ensure_covered(50, 150)
    );
    fill.unwrap();
    demand_a.unwrap();
    demand_b.unwrap();
    let (_, received, inserted) = sync.state().transfers();
    assert_eq!(inserted, tip as u64);
    assert_eq!(received, tip as u64, "every event crossed the mesh once");
    assert_eq!(rig.local_positions().await, (1..=tip).collect::<Vec<_>>());
}

#[tokio::test]
async fn undo_on_the_owner() {
    let rig = SyncRig::new(30).await;
    let sync = rig.sync();
    sync.sync_all(false, None).await.unwrap();
    assert_eq!(rig.local_positions().await.len(), 30);

    // Owner undoes events 21.. (bumps its history epoch), then continues.
    let owner_journal = rig.owner.config.event_sink.journal();
    owner_journal
        .delete_session_events_from("test-session", 21)
        .await
        .unwrap();
    append_owner_events(&rig.owner, 5).await;
    let tip = rig.owner_tip().await;

    sync.sync_all(false, None).await.unwrap();
    let positions = rig.local_positions().await;
    assert_eq!(positions.len() as i64, 20 + (tip - 30).max(0));
    assert!(positions.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(
        positions.len(),
        owner_journal
            .load_session_stream("test-session", None, None)
            .await
            .unwrap()
            .len(),
        "local copy equals the owner's rewritten history"
    );
    assert_eq!(sync.state().epoch(), Some(1));
}

#[tokio::test]
async fn local_copy_replaced_after_the_owners_undo_keeps_retained_charges_once() {
    use querymt_agent_core::accounting::samples::{sample_settlement, sample_start};
    use querymt_agent_core::events::AgentEventKind;
    use querymt_agent_services::accounting::SessionAccounting;

    let rig = SyncRig::new(0).await;
    let owner_journal = rig.owner.config.event_sink.journal();
    let append = |kind: AgentEventKind| {
        let journal = owner_journal.clone();
        async move {
            journal
                .append_durable(&NewDurableEvent {
                    session_id: "test-session".into(),
                    origin: querymt_agent_core::events::EventOrigin::Local,
                    source_node: None,
                    source_node_id: None,
                    source_seq: None,
                    session_seq: None,
                    kind,
                })
                .await
                .unwrap();
        }
    };
    // Two settled attempts the owner keeps (positions 1-4), then turns the
    // owner later undoes (positions 5-14).
    for id in ["att-1", "att-2"] {
        let mut start = sample_start();
        start.attempt.session_id = "test-session".into();
        start.attempt.attempt_id = id.into();
        start.attempt.operation_id = format!("op-{id}");
        let mut settlement = sample_settlement();
        settlement.attempt = start.attempt.clone();
        append(AgentEventKind::LlmAttemptStarted { start }).await;
        append(AgentEventKind::LlmAttemptSettled { settlement }).await;
    }
    append_owner_events(&rig.owner, 10).await;

    let sync = rig.sync();
    sync.sync_all(false, None).await.unwrap();
    let before = SessionAccounting::hydrate("test-session", rig.journal.clone())
        .await
        .unwrap()
        .read(|r| r.session().clone());
    assert_eq!(before.priced_attempts, 2);

    // The owner undoes everything after its second attempt (bumping the
    // history epoch) and continues, so the attaching node replaces its copy.
    owner_journal
        .delete_session_events_from("test-session", 5)
        .await
        .unwrap();
    append_owner_events(&rig.owner, 3).await;
    sync.sync_all(false, None).await.unwrap();
    assert_eq!(sync.state().epoch(), Some(1), "local copy was replaced");

    let after = SessionAccounting::hydrate("test-session", rig.journal.clone())
        .await
        .unwrap()
        .read(|r| r.session().clone());
    assert_eq!(after.priced_attempts, 2, "retained charges counted once");
    assert!((after.known_subtotal_usd - before.known_subtotal_usd).abs() < 1e-12);
    assert_eq!(after.unresolved_attempts, 0);

    let owner_totals = SessionAccounting::hydrate("test-session", owner_journal.clone())
        .await
        .unwrap()
        .read(|r| r.session().clone());
    assert_eq!(after.priced_attempts, owner_totals.priced_attempts);
    assert!((after.known_subtotal_usd - owner_totals.known_subtotal_usd).abs() < 1e-12);
}

#[tokio::test]
async fn reopening_without_new_activity() {
    let rig = SyncRig::new(100).await;
    let sync = rig.sync();
    sync.sync_all(false, None).await.unwrap();

    let (_, before, _) = sync.state().transfers();
    // Reopen with no changes: no history events cross the mesh.
    assert_eq!(sync.open(false).await.unwrap(), 0);
    assert_eq!(sync.state().transfers().1, before);
}

#[tokio::test]
async fn reopening_after_new_activity() {
    let rig = SyncRig::new(100).await;
    let sync = rig.sync();
    sync.sync_all(false, None).await.unwrap();

    let (_, before, _) = sync.state().transfers();
    // 30 new events: exactly those 30 cross, on the same state (reused
    // attachment) and on a fresh node state after restart.
    append_owner_events(&rig.owner, 30).await;
    assert_eq!(sync.open(false).await.unwrap(), 30);
    assert_eq!(sync.state().transfers().1, before + 30);

    append_owner_events(&rig.owner, 30).await;
    let restarted = Arc::new(querymt_agent_services::event_sink::EventSink::new(
        rig.journal.clone(),
        Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
    ));
    let fresh = crate::event_backfill::RemoteSync::new(
        restarted,
        owner_endpoint(rig.owner.actor_ref.clone(), &rig.owner.config),
        "test-session",
        "node-a",
        "peer-a",
    );
    assert_eq!(fresh.open(false).await.unwrap(), 30);
    assert_eq!(fresh.state().transfers().1, 30);
    let tip = rig.owner_tip().await;
    assert_eq!(rig.local_positions().await, (1..=tip).collect::<Vec<_>>());
}

/// End-to-end backfill loop (plan §16) against a spawned session actor:
/// legacy boundary skips the fetch, a persisted cursor recovers missed
/// events exactly once, and re-running after reaching the tip is a no-op.
#[tokio::test]
async fn backfill_recovers_missed_events_and_dedups_overlap() {
    use crate::event_backfill::RemoteSync;
    let fixture = actor_fixture().await;
    for _ in 0..3 {
        fixture
            .config
            .emit_event_persisted(
                "test-session",
                querymt_agent_core::events::AgentEventKind::SessionCreated,
            )
            .await
            .unwrap();
    }
    let storage =
        querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .unwrap();
    let journal = storage.event_journal();
    let fanout = Arc::new(querymt_agent_services::event_fanout::EventFanout::new());
    let mut rx = fanout.subscribe();
    let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
        journal.clone(),
        fanout,
    ));
    let session_ref = owner_endpoint(fixture.actor_ref.clone(), &fixture.config);

    // Cursorless legacy rows remain stored, but the complete host snapshot
    // supersedes them in the remote read model without guessed identities.
    sink.emit_durable_with_origin(
        "test-session",
        querymt_agent_core::events::AgentEventKind::SessionCreated,
        querymt_agent_core::events::EventOrigin::Remote,
        Some("peer-a".into()),
    )
    .await
    .unwrap();
    rx.recv().await.unwrap();
    let cursor = journal
        .remote_sync_cursor("test-session", "node-a")
        .await
        .unwrap();
    assert_eq!(cursor, None);
    // Deterministically simulate a new live event arriving before backfill.
    sink.emit_durable_from_source(
        "test-session",
        querymt_agent_core::events::AgentEventKind::SessionCreated,
        Some("peer-a".into()),
        "node-a".into(),
        3,
        None,
    )
    .await
    .unwrap();
    rx.recv().await.unwrap();
    assert_eq!(
        journal
            .latest_source_seq("test-session", "node-a")
            .await
            .unwrap(),
        Some(3)
    );
    assert_eq!(
        journal
            .remote_sync_cursor("test-session", "node-a")
            .await
            .unwrap(),
        None
    );

    RemoteSync::new(
        sink.clone(),
        session_ref.clone(),
        "test-session",
        "node-a",
        "peer-a",
    )
    .backfill(1, cursor, false, None)
    .await
    .unwrap();
    assert_eq!(
        journal
            .load_session_stream("test-session", None, None)
            .await
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        journal
            .load_remote_session_stream("test-session", "node-a")
            .await
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        journal
            .remote_sync_cursor("test-session", "node-a")
            .await
            .unwrap(),
        Some(3)
    );
    // History is persisted without publishing: only sync completion is
    // delivered (2 newly persisted events; the live overlap was a no-op).
    assert!(matches!(
        rx.recv().await.unwrap().kind(),
        querymt_agent_core::events::AgentEventKind::RemoteSessionSyncCompleted {
            backfilled: 2,
            boundary: true,
            ..
        }
    ));
    RemoteSync::new(sink, session_ref, "test-session", "node-a", "peer-a")
        .backfill(2, Some(3), false, None)
        .await
        .unwrap();
    assert!(matches!(
        rx.recv().await.unwrap().kind(),
        querymt_agent_core::events::AgentEventKind::RemoteSessionSyncCompleted {
            backfilled: 0,
            boundary: false,
            ..
        }
    ));
    assert!(rx.try_recv().is_err());
}

/// A relayed event whose host `session_seq` skips a number makes the relay
/// fetch the missing durable events from the host before delivering the
/// later one, so the attached node publishes the host's order.
/// A loss at the very end of a burst has no later event to reveal it; the
/// host forwarder's lag signal makes the relay fetch the durable tail.
#[tokio::test]
async fn relay_lag_signal_fetches_missed_tail_without_a_later_event() {
    use crate::event_relay::{EventRelayActor, RelayLagged, RelayedEvent};

    let host = actor_fixture().await;
    for _ in 0..4 {
        host.config
            .emit_event_persisted(
                "test-session",
                querymt_agent_core::events::AgentEventKind::SessionCreated,
            )
            .await
            .unwrap();
    }
    let host_events: Vec<querymt_agent_core::events::AgentEvent> = host
        .config
        .event_sink
        .journal()
        .load_session_stream("test-session", None, None)
        .await
        .unwrap()
        .into_iter()
        .map(Into::into)
        .collect();

    let storage =
        querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .unwrap();
    let journal = storage.event_journal();
    let fanout = Arc::new(querymt_agent_services::event_fanout::EventFanout::new());
    let mut rx = fanout.subscribe();
    let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
        journal.clone(),
        fanout,
    ));
    let relay = EventRelayActor::new(
        sink,
        "test-session".to_string(),
        "peer-a".to_string(),
        Some("node-a".to_string()),
        None,
    )
    .with_gap_source(owner_endpoint(host.actor_ref.clone(), &host.config));
    let relay_ref = <EventRelayActor as kameo::actor::Spawn>::spawn(relay);

    // Only the first two events arrive; 3 and 4 were dropped by the host
    // forwarder and nothing later follows.
    for event in &host_events[..2] {
        relay_ref
            .tell(RelayedEvent {
                event: event.clone(),
            })
            .await
            .unwrap();
    }
    relay_ref
        .tell(RelayLagged {
            session_id: "test-session".to_string(),
            skipped: 2,
        })
        .await
        .unwrap();
    // A signal for another session is ignored.
    relay_ref
        .tell(RelayLagged {
            session_id: "other-session".to_string(),
            skipped: 9,
        })
        .await
        .unwrap();

    let mut published = Vec::new();
    for _ in 0..4 {
        let envelope = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("missed tail is fetched")
            .unwrap();
        published.push(envelope.session_seq());
    }
    assert_eq!(published, vec![1, 2, 3, 4]);
}

#[tokio::test]
async fn relayed_sequence_gap_is_fetched_from_host_before_later_events() {
    use crate::event_relay::{EventRelayActor, RelayedEvent};

    let host = actor_fixture().await;
    for _ in 0..4 {
        host.config
            .emit_event_persisted(
                "test-session",
                querymt_agent_core::events::AgentEventKind::SessionCreated,
            )
            .await
            .unwrap();
    }
    let host_events: Vec<querymt_agent_core::events::AgentEvent> = host
        .config
        .event_sink
        .journal()
        .load_session_stream("test-session", None, None)
        .await
        .unwrap()
        .into_iter()
        .map(Into::into)
        .collect();
    assert_eq!(
        host_events
            .iter()
            .map(|e| e.session_seq)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );

    let storage =
        querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .unwrap();
    let journal = storage.event_journal();
    let fanout = Arc::new(querymt_agent_services::event_fanout::EventFanout::new());
    let mut rx = fanout.subscribe();
    let sink = Arc::new(querymt_agent_services::event_sink::EventSink::new(
        journal.clone(),
        fanout,
    ));
    let relay = EventRelayActor::new(
        sink,
        "test-session".to_string(),
        "peer-a".to_string(),
        Some("node-a".to_string()),
        None,
    )
    .with_gap_source(owner_endpoint(host.actor_ref.clone(), &host.config));
    let relay_ref = <EventRelayActor as kameo::actor::Spawn>::spawn(relay);

    // Events 2 and 3 never reach the relay; 4 arrives after 1.
    for event in [&host_events[0], &host_events[3]] {
        relay_ref
            .tell(RelayedEvent {
                event: event.clone(),
            })
            .await
            .unwrap();
    }

    let mut published = Vec::new();
    for _ in 0..4 {
        let envelope = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("relayed event")
            .unwrap();
        published.push(envelope.session_seq());
    }
    assert_eq!(published, vec![1, 2, 3, 4], "host order, gap filled");
    let stored: Vec<i64> = journal
        .load_session_stream("test-session", None, None)
        .await
        .unwrap()
        .iter()
        .map(|e| e.session_seq)
        .collect();
    assert_eq!(stored, vec![1, 2, 3, 4]);
}

struct PausedInteractionGrantStore {
    started: Semaphore,
    resume: Semaphore,
    changes: broadcast::Sender<PolicyChange>,
}

#[async_trait::async_trait]
impl GrantStore for PausedInteractionGrantStore {
    async fn grant(&self, _: &PeerGrantKey) -> Result<PeerGrantState, GrantStoreError> {
        self.started.add_permits(1);
        self.resume.acquire().await.unwrap().forget();
        Ok(PeerGrantState {
            grant: PeerGrant::Full,
            ..Default::default()
        })
    }

    fn subscribe_changes(&self) -> Option<broadcast::Receiver<PolicyChange>> {
        Some(self.changes.subscribe())
    }

    async fn replace_grant(
        &self,
        _: &PeerGrantKey,
        _: Uuid,
        _: PeerGrant,
    ) -> Result<PeerGrantState, GrantStoreError> {
        unreachable!("test delivers a policy effect directly")
    }

    async fn managed_peers(&self, _: &NodeId) -> Result<Vec<NodeId>, GrantStoreError> {
        unreachable!("interaction handling does not list peers")
    }
}

#[tokio::test]
async fn peer_interaction_policy_reads_leave_map_free_and_revocation_blocks_use() {
    let f = actor_fixture().await;
    let store = Arc::new(PausedInteractionGrantStore {
        started: Semaphore::new(0),
        resume: Semaphore::new(0),
        changes: broadcast::channel(1).0,
    });
    let key = PeerGrantKey {
        host: NodeId::from_peer_id(libp2p::PeerId::random()),
        peer: NodeId::from_peer_id(libp2p::PeerId::random()),
    };
    let peer = PeerTurn::test_peer(key.clone(), PeerGrant::Full, store.clone());
    let mut actor = SessionActor::new(
        f.config.clone(),
        "peer-session".into(),
        SessionRuntime::new(
            None,
            HashMap::new(),
            querymt_agent_kernel::agent::core::McpToolState::empty(),
        ),
    );
    let run_id = querymt_agent_core::model::TurnId::new();
    actor.run = RunSlot::Running(
        ActiveRun::new(run_id, 1, CancellationToken::new()),
        TurnAuthority::External(peer.clone()),
    );
    let actor_ref = SessionActor::spawn(actor);
    let ask = tokio::spawn(async move {
        actor_ref
            .ask(PeerInteraction {
                principal: peer,
                message: ListPendingInteractions {
                    assign_authority: Some("verifier".into()),
                },
            })
            .await
    });

    store.started.acquire().await.unwrap().forget();
    let entries = f
        .config
        .pending_elicitations
        .try_lock()
        .expect("another session can access the map during grant I/O");
    store.resume.add_permits(2);
    store.started.acquire().await.unwrap().forget();
    // Both reads report the earlier Full policy. Its revocation is observed at use.
    store
        .changes
        .send(PolicyChange {
            key,
            effect: PolicyEffect::Grant(PeerGrant::None),
        })
        .unwrap();
    drop(entries);
    assert!(matches!(
        ask.await.unwrap(),
        Err(kameo::error::SendError::HandlerError(
            AgentError::MeshAccessDenied
        ))
    ));
}

/// A stopped session leaves no stream receiver behind; another session's
/// receiver stays.
#[tokio::test]
async fn stopping_a_session_releases_its_stream_receivers() {
    use kameo::actor::Spawn;
    use querymt_remote::RemoteProviderClientTransport;

    let mesh = crate::test_helpers::fixtures::get_test_mesh().await.clone();
    let fixture = SelectionFixture::build(|actor| actor.with_mesh(Some(mesh.clone()))).await;
    let host = crate::provider_host_backend::provider_host_from_config(fixture.config.clone());
    let host = querymt_remote::ProviderHostActor::spawn(host)
        .into_remote_ref()
        .await;
    let transport = querymt_remote::KameoMeshClientTransport::new(mesh.clone());
    let (consumer, _frames) = tokio::sync::mpsc::unbounded_channel();
    for session in [fixture.session_id.as_str(), "another-session"] {
        transport
            .prepare_stream_router(&host, session, "request", consumer.clone())
            .await
            .expect("a receiver is cached for the session");
        assert_eq!(
            querymt_remote::session_stream_receiver_count(&mesh, session).await,
            1
        );
    }

    fixture.actor_ref.stop_gracefully().await.unwrap();
    fixture.actor_ref.wait_for_shutdown().await;
    assert_eq!(
        querymt_remote::session_stream_receiver_count(&mesh, &fixture.session_id).await,
        0
    );
    assert_eq!(
        querymt_remote::session_stream_receiver_count(&mesh, "another-session").await,
        1
    );
    querymt_remote::release_session_stream_receivers(&mesh, "another-session").await;
}

/// A sessions-only peer backed by a real grant store, with its grant state.
async fn sessions_peer(
    dir: &tempfile::TempDir,
) -> (
    Arc<querymt_remote::MeshAccessStore>,
    PeerGrantKey,
    PeerGrantState,
    Arc<PeerTurn>,
) {
    let grants = Arc::new(querymt_remote::MeshAccessStore::new(
        querymt_remote::MeshStateStore::shared(&dir.path().join("mesh_state.json")).unwrap(),
    ));
    let key = PeerGrantKey {
        host: NodeId::from_peer_id(libp2p::PeerId::random()),
        peer: NodeId::from_peer_id(libp2p::PeerId::random()),
    };
    let grant = PeerGrant::Custom {
        sessions: true,
        filesystem: false,
        shell: false,
        providers: vec![],
    };
    let state = grants
        .replace_grant(&key, Uuid::nil(), grant.clone())
        .await
        .unwrap();
    let peer = PeerTurn::test_peer(key.clone(), grant, grants.clone());
    (grants, key, state, peer)
}

fn running(authority: TurnAuthority) -> impl FnOnce(SessionActor) -> SessionActor {
    move |mut actor| {
        actor.run = RunSlot::Running(
            ActiveRun::new(
                querymt_agent_core::model::TurnId::new(),
                1,
                CancellationToken::new(),
            ),
            authority,
        );
        actor
    }
}

#[tokio::test]
async fn peer_shutdown_refuses_a_run_the_peer_cannot_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let (_grants, _, _, peer) = sessions_peer(&dir).await;
    let f = SelectionFixture::build(running(TurnAuthority::Local)).await;

    let stopped = f
        .local_session()
        .shutdown(TurnAuthority::External(peer), TIMEOUTS)
        .await;
    assert!(matches!(
        stopped,
        Err(
            querymt_agent_kernel::agent::local_session::LocalCallError::Handler(
                AgentError::MeshAccessDenied
            )
        )
    ));
    assert!(f.actor_ref.is_alive(), "the owner's run keeps its session");
}

#[tokio::test]
async fn peer_shutdown_stops_the_peers_own_run() {
    let dir = tempfile::tempdir().unwrap();
    let (_grants, _, _, peer) = sessions_peer(&dir).await;
    let f = SelectionFixture::build(running(TurnAuthority::External(peer.clone()))).await;

    f.local_session()
        .shutdown(TurnAuthority::External(peer), TIMEOUTS)
        .await
        .expect("stop");
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        f.actor_ref.wait_for_shutdown(),
    )
    .await
    .expect("actor stops");
}

#[tokio::test]
async fn peer_shutdown_rechecks_the_grant_before_stopping() {
    let dir = tempfile::tempdir().unwrap();
    let (grants, key, state, peer) = sessions_peer(&dir).await;
    let f = SelectionFixture::new().await;
    grants
        .replace_grant(&key, state.revision, PeerGrant::None)
        .await
        .unwrap();

    let stopped = f
        .local_session()
        .shutdown(TurnAuthority::External(peer), TIMEOUTS)
        .await;
    assert!(matches!(
        stopped,
        Err(
            querymt_agent_kernel::agent::local_session::LocalCallError::Handler(
                AgentError::MeshAccessDenied
            )
        )
    ));
    assert!(f.actor_ref.is_alive());
}

/// A due schedule of a peer is authorised against the peer's current
/// grant: once the grant no longer permits sessions the schedule does not
/// run, and the failure is reported.
#[tokio::test]
async fn schedule_of_a_peer_that_lost_access() {
    use querymt_agent_kernel::session::domain_schedule::ScheduleOrigin;

    let mesh = crate::test_helpers::fixtures::get_test_mesh().await.clone();
    let f = SelectionFixture::build(|actor| actor.with_mesh(Some(mesh.clone()))).await;
    let key = PeerGrantKey {
        host: NodeId::from_peer_id(*mesh.peer_id()),
        peer: NodeId::from_peer_id(libp2p::PeerId::random()),
    };
    let store = mesh.quota_store();
    let initial = store.grant(&key).await.unwrap();
    let allowed = store
        .replace_grant(
            &key,
            initial.revision,
            PeerGrant::Custom {
                sessions: true,
                filesystem: false,
                shell: false,
                providers: vec![],
            },
        )
        .await
        .unwrap();
    let origin = ScheduleOrigin::Peer {
        host: key.host.to_string(),
        peer: key.peer.to_string(),
    };
    // With the grant in place the schedule is admitted as the peer's.
    crate::peer_turn::stored_authority(origin.clone(), Some(&mesh))
        .await
        .expect("authority")
        .check()
        .await
        .expect("a peer with a sessions grant is admitted");

    store
        .replace_grant(&key, allowed.revision, PeerGrant::None)
        .await
        .unwrap();
    let mut events = f.config.subscribe_events();
    let prompt = ScheduledPrompt {
        schedule_public_id: "schedule-lost-access".into(),
        turn_id: querymt_agent_core::model::TurnId::new(),
        task_public_id: "task-1".into(),
        prompt_text: "scheduled work".into(),
        execution_limits: None,
        origin,
    };
    let turn_id = prompt.turn_id.to_string();
    assert!(matches!(
        f.actor_ref.ask(prompt).await,
        Err(kameo::error::SendError::HandlerError(
            AgentError::MeshAccessDenied
        ))
    ));
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let AgentEventKind::ScheduledExecutionFailed {
                schedule_public_id,
                turn_id: failed,
                ..
            } = events.recv().await.unwrap().kind()
                && schedule_public_id == "schedule-lost-access"
            {
                assert_eq!(failed.as_deref(), Some(turn_id.as_str()));
                break;
            }
        }
    })
    .await
    .expect("the failed execution is reported");
}

#[tokio::test]
async fn peer_llm_config_hides_provider_parameters_below_full_grant() {
    let f = SelectionFixture::new().await;
    f.control().await;
    let session = f.local_session();
    let full = crate::session_gateway::peer_llm_config(&session, true, TIMEOUTS)
        .await
        .unwrap()
        .expect("bound config");
    assert!(full.params.is_some(), "fixture profile stores parameters");

    let restricted = crate::session_gateway::peer_llm_config(&session, false, TIMEOUTS)
        .await
        .unwrap()
        .expect("bound config");
    assert_eq!(
        (restricted.provider.as_str(), restricted.model.as_str()),
        (full.provider.as_str(), full.model.as_str())
    );
    assert!(restricted.params.is_none());
    assert!(restricted.endpoint.is_empty());
}

#[tokio::test]
async fn reselecting_current_binding_is_noop_for_own_peer_id() {
    let mesh = crate::test_helpers::fixtures::get_test_mesh().await;
    let own_id = mesh.peer_id().to_string();
    let f = SelectionFixture::build(|actor| actor.with_mesh(Some(mesh.clone()))).await;
    let before = f.control().await;
    let mut rx = f.config.event_sink.fanout().subscribe();

    let transition = f.select_on("capture/M", Some(&own_id)).await;

    assert_eq!(transition.current, before);
    assert_eq!(drain_provider_changes(&mut rx), 0);
}

/// Another peer cannot withdraw the owner's steer: as for a queued
/// input, the request reports not pending and the steer stays.
#[tokio::test]
async fn a_peer_cannot_withdraw_the_owners_steer() {
    let fixture = ActorFixture::new().await;
    let session_id = fixture._session_id.clone();
    let run_id = querymt_agent_core::model::TurnId::new();
    let mut actor = SessionActor::new(
        fixture.config.clone(),
        session_id.clone(),
        SessionRuntime::new(
            None,
            HashMap::new(),
            querymt_agent_kernel::agent::core::McpToolState::empty(),
        ),
    );
    actor.run = RunSlot::Running(
        ActiveRun::new(run_id, 1, CancellationToken::new()),
        TurnAuthority::Local,
    );
    let actor_ref = SessionActor::spawn(actor);
    actor_ref
        .ask(
            querymt_agent_kernel::agent::messages::SubmitSessionInput::new(
                querymt_agent_kernel::agent::turn_control::SubmitInput {
                    session_id: session_id.clone(),
                    client_input_id: Some("owner".into()),
                    expected_run_id: Some(run_id.to_string()),
                    delivery: querymt_agent_kernel::agent::turn_control::InputDelivery::Steer,
                    prompt: vec![querymt_agent_kernel::acp::protocol::ContentBlock::from(
                        "owner",
                    )],
                },
            ),
        )
        .await
        .expect("owner steers");
    let store = Arc::new(PausedInteractionGrantStore {
        started: Semaphore::new(0),
        resume: Semaphore::new(64),
        changes: broadcast::channel(1).0,
    });
    let mut discard =
        querymt_agent_kernel::agent::messages::DiscardQueuedInput::new("owner".into());
    discard.authority = PeerTurn::test_authority(PeerGrant::Full, store);
    assert_eq!(
        actor_ref.ask(discard).await.unwrap(),
        querymt_agent_kernel::agent::messages::DiscardQueuedInputResult::NotPending {
            input_id: "owner".into()
        }
    );
    let status = actor_ref
        .ask(querymt_agent_kernel::agent::messages::GetRuntimeStatus)
        .await
        .unwrap();
    assert_eq!(status.pending_steering_count, 1, "the owner's steer stays");
    actor_ref
        .tell(querymt_agent_kernel::agent::messages::Shutdown)
        .await
        .expect("shutdown actor");
}
