use super::*;
use crate::peer_access::{GrantStoreError, PeerGrantState, PolicyChange, PolicyEffect};
use serde::Deserialize;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;
use tokio::sync::broadcast;
use uuid::Uuid;

struct TestStore {
    entries: RwLock<HashMap<PeerGrantKey, PeerGrantState>>,
    unavailable: AtomicBool,
    changes: broadcast::Sender<PolicyChange>,
    /// Suspends the next grant read after it took its snapshot: it signals the
    /// first notify, then waits for the second.
    pause: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
}

impl Default for TestStore {
    fn default() -> Self {
        Self {
            entries: Default::default(),
            unavailable: Default::default(),
            changes: broadcast::channel(8).0,
            pause: Default::default(),
        }
    }
}

#[async_trait]
impl GrantStore for TestStore {
    async fn grant(&self, key: &PeerGrantKey) -> Result<PeerGrantState, GrantStoreError> {
        if self.unavailable.load(Ordering::Relaxed) {
            return Err(GrantStoreError::Backend(Box::new(std::io::Error::other(
                "offline fixture",
            ))));
        }
        let snapshot = self.entries.read().get(key).cloned().unwrap_or_default();
        let pause = self.pause.lock().take();
        if let Some((reached, release)) = pause {
            reached.notify_one();
            release.notified().await;
        }
        Ok(snapshot)
    }

    async fn replace_grant(
        &self,
        key: &PeerGrantKey,
        expected: Uuid,
        grant: PeerGrant,
    ) -> Result<PeerGrantState, GrantStoreError> {
        let mut entries = self.entries.write();
        let actual = entries.get(key).map_or(Uuid::nil(), |state| state.revision);
        if actual != expected {
            return Err(GrantStoreError::Conflict { expected, actual });
        }
        let state = PeerGrantState {
            grant,
            revision: Uuid::now_v7(),
        };
        entries.insert(key.clone(), state.clone());
        let _ = self.changes.send(PolicyChange {
            key: key.clone(),
            effect: PolicyEffect::Grant(state.grant.clone()),
        });
        Ok(state)
    }

    fn subscribe_changes(&self) -> Option<broadcast::Receiver<PolicyChange>> {
        Some(self.changes.subscribe())
    }

    async fn managed_peers(&self, host: &NodeId) -> Result<Vec<NodeId>, GrantStoreError> {
        Ok(self
            .entries
            .read()
            .keys()
            .filter(|key| &key.host == host)
            .map(|key| key.peer.clone())
            .collect())
    }
}

#[derive(kameo::Actor)]
struct FixtureActor;

impl RemoteActor for FixtureActor {
    const REMOTE_ID: &'static str = "fixture::Actor";
}

#[derive(Serialize, Deserialize)]
struct Echo {
    claimed: String,
}

impl RemoteMessage<Echo> for FixtureActor {
    const REMOTE_ID: &'static str = "fixture::Echo";
}

fn request(to: ActorId, claimed: PeerId) -> SwarmRequest {
    SwarmRequest::Ask {
        actor_id: to,
        actor_remote_id: <FixtureActor as RemoteActor>::REMOTE_ID.into(),
        message_remote_id: <FixtureActor as RemoteMessage<Echo>>::REMOTE_ID.into(),
        payload: rmp_serde::to_vec_named(&Echo {
            claimed: claimed.to_string(),
        })
        .unwrap(),
        mailbox_timeout: None,
        reply_timeout: None,
        immediate: false,
    }
}

fn key(host: PeerId, peer: PeerId) -> PeerGrantKey {
    PeerGrantKey {
        host: NodeId::from_peer_id(host),
        peer: NodeId::from_peer_id(peer),
    }
}

#[tokio::test]
async fn session_handler_receives_policy_watch_started_at_admission() {
    let host = PeerId::random();
    let peer = PeerId::random();
    let actor = ActorId::new_with_peer_id(1, host);
    let store = Arc::new(TestStore::default());
    let key = key(host, peer);
    let revision = store
        .replace_grant(&key, Uuid::nil(), PeerGrant::Full)
        .await
        .unwrap()
        .revision;
    let router = InboundRouter::new(host, store.clone());
    router.register::<FixtureActor, Echo, _, (), _, _>(
        actor,
        InboundAccess::Sessions,
        move |origin, _| {
            let store = store.clone();
            let key = key.clone();
            async move {
                // An uninterrupted grant should stay authorized; the handler
                // still needs to observe changes before it took ownership.
                store
                    .replace_grant(&key, revision, PeerGrant::Full)
                    .await
                    .unwrap();
                let mut changes = origin.take_policy_changes().unwrap();
                assert!(matches!(changes.try_recv(), Ok(change) if change.key == key));
                Ok(())
            }
        },
    );
    assert!(matches!(
        router.handle_v1(peer, request(actor, peer)).await,
        Ok(SwarmResponse::Ask(Ok(_)))
    ));
}

/// The reply bound a caller advertises reaches the handler, so a handler that
/// must answer before the caller gives up can apply it; a request that
/// advertises none leaves the handler without one.
#[tokio::test]
async fn handler_sees_the_reply_bound_the_caller_advertised() {
    let host = PeerId::random();
    let peer = PeerId::random();
    let actor = ActorId::new_with_peer_id(21, host);
    let store = Arc::new(TestStore::default());
    store
        .replace_grant(&key(host, peer), Uuid::nil(), PeerGrant::Full)
        .await
        .unwrap();
    let router = InboundRouter::new(host, store);
    router.register::<FixtureActor, Echo, _, Option<u64>, _, _>(
        actor,
        InboundAccess::Sessions,
        |origin, _| async move {
            Ok(origin
                .reply_bound()
                .map(|(bound, _)| bound.as_millis() as u64))
        },
    );
    let with_bound = |reply_timeout| {
        let SwarmRequest::Ask {
            actor_id,
            actor_remote_id,
            message_remote_id,
            payload,
            ..
        } = request(actor, peer)
        else {
            unreachable!()
        };
        SwarmRequest::Ask {
            actor_id,
            actor_remote_id,
            message_remote_id,
            payload,
            mailbox_timeout: None,
            reply_timeout,
            immediate: false,
        }
    };
    let reply = |response: Result<SwarmResponse, SharingRejection>| match response {
        Ok(SwarmResponse::Ask(Ok(bytes))) => rmp_serde::from_slice::<Option<u64>>(&bytes).unwrap(),
        other => panic!("unexpected response: {other:?}"),
    };
    let advertised = Some(std::time::Duration::from_millis(250));
    assert_eq!(
        reply(router.handle_v1(peer, with_bound(advertised)).await),
        Some(250)
    );
    assert_eq!(reply(router.handle_v1(peer, with_bound(None)).await), None);
}

#[tokio::test]
async fn route_authorizes_custom_sessions() {
    let host = PeerId::random();
    let peer = PeerId::random();
    let actor = ActorId::new_with_peer_id(17, host);
    let store = Arc::new(TestStore::default());
    let router = InboundRouter::new(host, store.clone());
    router.register::<FixtureActor, Echo, _, String, _, _>(
        actor,
        InboundAccess::Sessions,
        |origin, _| async move { Ok(origin.key().peer.to_string()) },
    );
    assert!(matches!(
        router.handle_v1(peer, request(actor, peer)).await,
        Err(SharingRejection::Denied)
    ));
    store
        .replace_grant(
            &key(host, peer),
            Uuid::nil(),
            PeerGrant::Custom {
                sessions: true,
                filesystem: false,
                shell: false,
                providers: vec![],
            },
        )
        .await
        .unwrap();
    let SwarmResponse::Ask(Ok(reply)) = router.handle_v1(peer, request(actor, peer)).await.unwrap()
    else {
        panic!("expected the granted session route to succeed");
    };
    assert_eq!(
        rmp_serde::from_slice::<String>(&reply).unwrap(),
        peer.to_string()
    );
}

#[tokio::test]
async fn provider_relay_requires_expected_host_and_active_request_without_reverse_grant() {
    use crate::StreamRelayMessage;
    use crate::provider_stream_router::{
        AttachStreamConsumer, ProviderStreamRouterActor, RegisterRequest, register_peer_relay,
    };
    use crate::stream_router_protocol::RoutedStreamRelayMessage;
    use kameo::actor::Spawn;
    use querymt::chat::StreamChunk;

    let client = PeerId::random();
    let host = PeerId::random();
    let ingress = InboundRouter::new(client, Arc::new(TestStore::default()));
    let actor = ProviderStreamRouterActor::spawn(ProviderStreamRouterActor::new(None, None));
    let actor_id = ActorId::new_with_peer_id(actor.id().sequence_id(), client);
    register_peer_relay(&ingress, actor_id, &actor, host);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    actor
        .ask(RegisterRequest {
            request_id: "active".into(),
        })
        .await
        .unwrap();
    actor
        .ask(AttachStreamConsumer {
            request_id: "active".into(),
            consumer_tx: tx,
        })
        .await
        .unwrap();

    let relay = |request_id: &str, text: &str| SwarmRequest::Tell {
        actor_id,
        actor_remote_id: <ProviderStreamRouterActor as RemoteActor>::REMOTE_ID.into(),
        message_remote_id:
            <ProviderStreamRouterActor as RemoteMessage<RoutedStreamRelayMessage>>::REMOTE_ID.into(),
        payload: rmp_serde::to_vec_named(&RoutedStreamRelayMessage {
            request_id: request_id.into(),
            message: StreamRelayMessage::Chunk(StreamChunk::Text(text.into())),
            seq: None,
        })
        .unwrap(),
        mailbox_timeout: None,
        immediate: false,
    };
    let ask = |request_id: &str| {
        let SwarmRequest::Tell {
            actor_id,
            actor_remote_id,
            message_remote_id,
            payload,
            ..
        } = relay(request_id, "V1 data")
        else {
            unreachable!()
        };
        SwarmRequest::Ask {
            actor_id,
            actor_remote_id,
            message_remote_id,
            payload,
            mailbox_timeout: None,
            reply_timeout: None,
            immediate: false,
        }
    };
    assert!(matches!(
        ingress.handle_v1(PeerId::random(), ask("active")).await,
        Ok(SwarmResponse::Ask(Err(RemoteSendError::HandlerError(_))))
    ));
    assert!(matches!(
        ingress.handle_v1(host, ask("missing")).await,
        Ok(SwarmResponse::Ask(Err(RemoteSendError::HandlerError(_))))
    ));
    assert!(rx.try_recv().is_err());
    assert!(matches!(
        ingress.handle_v1(host, ask("active")).await,
        Ok(SwarmResponse::Ask(Ok(_)))
    ));
    assert!(
        matches!(rx.try_recv(), Ok(StreamRelayMessage::Chunk(StreamChunk::Text(text))) if text == "V1 data")
    );
}

#[tokio::test]
async fn router_refuses_reply_if_admission_policy_history_is_incomplete() {
    let host = PeerId::random();
    let peer = PeerId::random();
    let actor = ActorId::new_with_peer_id(17, host);
    let store = Arc::new(TestStore::default());
    store
        .replace_grant(&key(host, peer), Uuid::nil(), PeerGrant::Full)
        .await
        .unwrap();
    let router = InboundRouter::new(host, store.clone());
    router.register::<FixtureActor, Echo, _, String, _, _>(
        actor,
        InboundAccess::Full,
        move |origin, _| {
            let store = store.clone();
            async move {
                // Unrelated grants suffice to make the history incomplete;
                // this request itself remains allowed by the current snapshot.
                for _ in 0..9 {
                    store
                        .replace_grant(&key(host, PeerId::random()), Uuid::nil(), PeerGrant::Full)
                        .await
                        .unwrap();
                }
                let mut history = origin.take_policy_changes().unwrap();
                assert!(matches!(
                    history.try_recv(),
                    Err(broadcast::error::TryRecvError::Lagged(_))
                ));
                assert!(origin.take_policy_changes().is_none());
                Ok(())
            }
        },
    );
    assert!(matches!(
        router.handle_v1(peer, request(actor, peer)).await,
        Err(SharingRejection::Changed)
    ));
}

#[tokio::test]
async fn router_suppresses_reply_after_grant_changes() {
    let host = PeerId::random();
    let peer = PeerId::random();
    let actor = ActorId::new_with_peer_id(17, host);
    let store = Arc::new(TestStore::default());
    let router = Arc::new(InboundRouter::new(host, store.clone()));
    let peer_key = key(host, peer);
    let full = store
        .replace_grant(&peer_key, Uuid::nil(), PeerGrant::Full)
        .await
        .unwrap();
    let started = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    router.register::<FixtureActor, Echo, _, String, _, _>(actor, InboundAccess::Full, {
        let started = Arc::clone(&started);
        let finish = Arc::clone(&finish);
        move |_, _| {
            let started = Arc::clone(&started);
            let finish = Arc::clone(&finish);
            async move {
                started.notify_one();
                finish.notified().await;
                Ok("protected".to_owned())
            }
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let task = tokio::spawn(async move { router.handle_v1(peer, request(actor, peer)).await });
        started.notified().await;
        let revoked = store
            .replace_grant(&peer_key, full.revision, PeerGrant::None)
            .await
            .unwrap();
        store
            .replace_grant(&peer_key, revoked.revision, PeerGrant::Full)
            .await
            .unwrap();
        finish.notify_one();
        assert!(matches!(
            task.await.unwrap(),
            Err(SharingRejection::Changed)
        ));
    })
    .await
    .unwrap();
}

/// A handler route authorizes inside the handler, and its grant read may be
/// suspended while the grant is revoked and restored. The router must still
/// see that history before it delivers the reply.
async fn handler_route_outcome(
    revoke_and_restore: bool,
) -> Result<SwarmResponse, SharingRejection> {
    let host = PeerId::random();
    let peer = PeerId::random();
    let actor = ActorId::new_with_peer_id(18, host);
    let store = Arc::new(TestStore::default());
    let peer_key = key(host, peer);
    let full = store
        .replace_grant(&peer_key, Uuid::nil(), PeerGrant::Full)
        .await
        .unwrap();
    let router = InboundRouter::new(host, store.clone());
    router.register::<FixtureActor, Echo, _, (), _, _>(
        actor,
        InboundAccess::Handler,
        move |origin, _| {
            let store = store.clone();
            let peer_key = peer_key.clone();
            async move {
                let reached = Arc::new(Notify::new());
                let release = Arc::new(Notify::new());
                *store.pause.lock() = Some((reached.clone(), release.clone()));
                let (authorized, ()) =
                    tokio::join!(origin.authorize_as(None, InboundAccess::Providers), async {
                        reached.notified().await;
                        if revoke_and_restore {
                            let revoked = store
                                .replace_grant(&peer_key, full.revision, PeerGrant::None)
                                .await
                                .unwrap();
                            store
                                .replace_grant(&peer_key, revoked.revision, PeerGrant::Full)
                                .await
                                .unwrap();
                        }
                        release.notify_one();
                    });
                // The suspended read returned the snapshot from before the change.
                authorized.unwrap();
                Ok(())
            }
        },
    );
    router.handle_v1(peer, request(actor, peer)).await
}

#[tokio::test]
async fn handler_route_refuses_reply_after_revoke_and_restore_during_the_grant_read() {
    assert!(matches!(
        handler_route_outcome(true).await,
        Err(SharingRejection::Changed)
    ));
}

#[tokio::test]
async fn handler_route_delivers_when_the_grant_is_unchanged_during_the_read() {
    assert!(matches!(
        handler_route_outcome(false).await,
        Ok(SwarmResponse::Ask(Ok(_)))
    ));
}

#[derive(kameo::Actor)]
struct OtherKindActor;

impl RemoteActor for OtherKindActor {
    const REMOTE_ID: &'static str = "fixture::OtherKind";
}

impl RemoteMessage<Echo> for OtherKindActor {
    const REMOTE_ID: &'static str = "fixture::Echo";
}

#[derive(Serialize, Deserialize)]
struct Unserved;

impl RemoteMessage<Unserved> for FixtureActor {
    const REMOTE_ID: &'static str = "fixture::Unserved";
}

async fn router_with_full_peer() -> (InboundRouter, PeerId, PeerId, Arc<AtomicBool>) {
    let host = PeerId::random();
    let peer = PeerId::random();
    let store = Arc::new(TestStore::default());
    store
        .replace_grant(&key(host, peer), Uuid::nil(), PeerGrant::Full)
        .await
        .unwrap();
    (
        InboundRouter::new(host, store),
        host,
        peer,
        Arc::new(AtomicBool::new(false)),
    )
}

#[tokio::test]
async fn reference_reused_by_an_actor_of_another_kind() {
    let (router, host, peer, ran) = router_with_full_peer().await;
    let actor = ActorId::new_with_peer_id(3, host);
    let ran_in_handler = ran.clone();
    // The id now belongs to an actor of another kind, as after a restart.
    router.register::<OtherKindActor, Echo, _, (), _, _>(
        actor,
        InboundAccess::Sessions,
        move |_, _| {
            let ran = ran_in_handler.clone();
            async move {
                ran.store(true, Ordering::SeqCst);
                Ok(())
            }
        },
    );
    // A request for the previous kind of actor, with a message that the new
    // actor also serves, is refused as not running.
    assert!(matches!(
        router.handle_v1(peer, request(actor, peer)).await,
        Ok(SwarmResponse::Ask(Err(RemoteSendError::ActorNotRunning)))
    ));
    assert!(!ran.load(Ordering::SeqCst));
}

#[tokio::test]
async fn reference_unknown_after_a_restart() {
    let (router, host, peer, ran) = router_with_full_peer().await;
    let registered = ActorId::new_with_peer_id(1, host);
    let ran_in_handler = ran.clone();
    router.register::<FixtureActor, Echo, _, (), _, _>(
        registered,
        InboundAccess::Sessions,
        move |_, _| {
            let ran = ran_in_handler.clone();
            async move {
                ran.store(true, Ordering::SeqCst);
                Ok(())
            }
        },
    );
    let unknown = ActorId::new_with_peer_id(2, host);
    assert!(matches!(
        router.handle_v1(peer, request(unknown, peer)).await,
        Ok(SwarmResponse::Ask(Err(RemoteSendError::ActorNotRunning)))
    ));
    assert!(!ran.load(Ordering::SeqCst));
}

#[tokio::test]
async fn unknown_message_for_a_live_actor() {
    let (router, host, peer, ran) = router_with_full_peer().await;
    let actor = ActorId::new_with_peer_id(1, host);
    let ran_in_handler = ran.clone();
    router.register::<FixtureActor, Echo, _, (), _, _>(
        actor,
        InboundAccess::Sessions,
        move |_, _| {
            let ran = ran_in_handler.clone();
            async move {
                ran.store(true, Ordering::SeqCst);
                Ok(())
            }
        },
    );
    let mut unserved = request(actor, peer);
    if let SwarmRequest::Ask {
        message_remote_id, ..
    } = &mut unserved
    {
        *message_remote_id = <FixtureActor as RemoteMessage<Unserved>>::REMOTE_ID.into();
    }
    assert!(matches!(
        router.handle_v1(peer, unserved).await,
        Ok(SwarmResponse::Ask(Err(
            RemoteSendError::UnknownMessage { .. }
        )))
    ));
    assert!(!ran.load(Ordering::SeqCst));
}
