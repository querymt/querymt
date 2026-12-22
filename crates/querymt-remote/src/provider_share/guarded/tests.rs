use super::*;
use crate::mesh_ingress::{
    MeshIngress, ResponseSender, SharingCallError, SharingRejection, SharingRequest,
    SharingResponse,
};
use crate::mesh_runtime_support::SwarmCommand;
use crate::model_pass::ModelPass;
use crate::peer_access::quota::{
    AccessEdit, AttemptUsage, QuotaAttempt, QuotaEstimate, QuotaSettlement, QuotaStatus,
    ReservationId, ReservedAttempt,
};
use crate::peer_access::{
    GrantStore, GrantStoreError, ModelSelection, PeerGrantKey, ProviderGrant,
};
use crate::{
    CancelProviderStreamRequest, GetProviderStreamStatus, MeshHandle, MeshTransportMode, NodeId,
    ProviderStreamPhase, ProviderStreamRequest, ProviderStreamStatus, RenewProviderStreamLease,
    RoutedStreamRelayMessage, StaticCatalogBackend, StreamRelayMessage,
};
use async_trait::async_trait;
use kameo::actor::{ActorRef, Spawn};
use kameo::error::RemoteSendError;
use kameo::remote::{
    RemoteActor, RemoteMessage,
    messaging::{SwarmRequest, SwarmResponse},
};
use libp2p::PeerId;
use parking_lot::Mutex;
use querymt::chat::{
    ChatCapabilities, ChatOutput, ChatProvider, ChatStream, FinishReason, StreamChunk,
};
use querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
use querymt::embedding::EmbeddingProvider;
use querymt::error::TransportErrorKind;
use querymt::{LLMProvider, Usage};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, broadcast, mpsc, oneshot};

fn estimate() -> QuotaEstimate {
    QuotaEstimate {
        reserved_tokens: 25,
        prompt_tokens: 10,
    }
}
use tokio::time::timeout;

struct Store {
    grants: Mutex<HashMap<PeerGrantKey, PeerGrantState>>,
    attempts: Mutex<HashMap<(PeerGrantKey, Uuid), ReservationId>>,
    /// `(provider, model)` of every reservation the store was asked for.
    reserved: Mutex<Vec<(String, String)>>,
    settled: Mutex<Vec<(ReservationId, AttemptUsage)>>,
    fail_settlement: AtomicBool,
    settlement_failed: Notify,
    settlement_recorded: Notify,
    pause_reserve: Mutex<Option<PauseReserve>>,
    pause_settle: Mutex<Option<PauseReserve>>,
    reserve_calls: AtomicUsize,
    released: Notify,
    fail_next_grant_read: AtomicBool,
    pause_grant_read: Mutex<Option<(usize, PauseReserve)>>,
    changes: broadcast::Sender<crate::peer_access::PolicyChange>,
    watchless: bool,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            grants: Default::default(),
            attempts: Default::default(),
            reserved: Default::default(),
            settled: Default::default(),
            fail_settlement: Default::default(),
            settlement_failed: Default::default(),
            settlement_recorded: Default::default(),
            pause_reserve: Default::default(),
            pause_settle: Default::default(),
            reserve_calls: Default::default(),
            released: Default::default(),
            fail_next_grant_read: Default::default(),
            pause_grant_read: Default::default(),
            changes: broadcast::channel(16).0,
            watchless: false,
        }
    }
}

#[async_trait]
impl GrantStore for Store {
    async fn grant(&self, key: &PeerGrantKey) -> Result<PeerGrantState, GrantStoreError> {
        let pause = {
            let mut slot = self.pause_grant_read.lock();
            match slot.as_mut() {
                Some((0, _)) => slot.take().map(|(_, pause)| pause),
                Some((remaining, _)) => {
                    *remaining -= 1;
                    None
                }
                None => None,
            }
        };
        if let Some(pause) = pause {
            pause.committed.send(()).unwrap();
            let _ = pause.resume.await;
        }
        if self.fail_next_grant_read.swap(false, Ordering::Relaxed) {
            return Err(GrantStoreError::Backend(Box::new(std::io::Error::other(
                "fixture grant read failed",
            ))));
        }
        Ok(self.grants.lock().get(key).cloned().unwrap_or_default())
    }
    async fn replace_grant(
        &self,
        key: &PeerGrantKey,
        expected: Uuid,
        grant: PeerGrant,
    ) -> Result<PeerGrantState, GrantStoreError> {
        let mut grants = self.grants.lock();
        let state = grants.entry(key.clone()).or_default();
        if state.revision != expected {
            return Err(GrantStoreError::Conflict {
                expected,
                actual: state.revision,
            });
        }
        *state = PeerGrantState {
            grant,
            revision: Uuid::now_v7(),
        };
        let state = state.clone();
        drop(grants);
        let _ = self.changes.send(crate::peer_access::PolicyChange {
            key: key.clone(),
            effect: crate::peer_access::PolicyEffect::Grant(state.grant.clone()),
        });
        Ok(state)
    }
    fn subscribe_changes(&self) -> Option<broadcast::Receiver<crate::peer_access::PolicyChange>> {
        (!self.watchless).then(|| self.changes.subscribe())
    }
    async fn managed_peers(&self, _: &NodeId) -> Result<Vec<NodeId>, GrantStoreError> {
        unreachable!("not needed for provider requests")
    }
}

#[async_trait]
impl QuotaStore for Store {
    async fn edit_access(
        &self,
        _: &PeerGrantKey,
        _: Uuid,
        _: AccessEdit,
        _: i64,
    ) -> Result<(PeerGrantState, Vec<QuotaStatus>), QuotaError> {
        unreachable!("fixture has immutable policy")
    }
    async fn reserve(&self, attempt: QuotaAttempt) -> Result<ReservationId, QuotaError> {
        self.reserve_calls.fetch_add(1, Ordering::Relaxed);
        self.reserved
            .lock()
            .push((attempt.provider_id.clone(), attempt.model_id.clone()));
        if !self.grants.lock()[&attempt.peer]
            .grant
            .allows_model(&attempt.provider_id, &attempt.model_id)
        {
            return Err(QuotaError::Denied);
        }
        assert_eq!(attempt.provider_id, "fixture");
        assert!(["allowed", WEIGHTS, "hf:o/q:m.gguf"].contains(&attempt.model_id.as_str()));
        assert_eq!(attempt.estimate.reserved_tokens, 25);
        use std::collections::hash_map::Entry;
        let id = match self
            .attempts
            .lock()
            .entry((attempt.peer, attempt.request_id))
        {
            Entry::Occupied(_) => return Err(QuotaError::DuplicateAttempt),
            Entry::Vacant(entry) => *entry.insert(ReservationId(Uuid::now_v7())),
        };
        let pause = self.pause_reserve.lock().take();
        if let Some(PauseReserve { committed, resume }) = pause {
            committed.send(()).unwrap();
            resume.await.unwrap();
        }
        Ok(id)
    }
    async fn reserve_with_policy(
        &self,
        attempt: QuotaAttempt,
        mut history: broadcast::Receiver<crate::peer_access::PolicyChange>,
        require_sessions: bool,
    ) -> Result<ReservationId, QuotaError> {
        loop {
            match history.try_recv() {
                Ok(change) if change.key == attempt.peer => {
                    let crate::peer_access::PolicyEffect::Grant(grant) = change.effect;
                    if !grant.allows_model(&attempt.provider_id, &attempt.model_id)
                        || require_sessions && !grant.allows_sessions()
                    {
                        return Err(QuotaError::Denied);
                    }
                }
                Ok(_) => {}
                Err(broadcast::error::TryRecvError::Empty) => break,
                Err(_) => return Err(QuotaError::Denied),
            }
        }
        self.reserve(attempt).await
    }
    async fn mark_dispatched(&self, id: ReservationId) -> Result<(), QuotaError> {
        assert!(self.attempts.lock().values().any(|attempt| *attempt == id));
        Ok(())
    }
    async fn release_unused(&self, id: ReservationId) -> Result<(), QuotaError> {
        let mut attempts = self.attempts.lock();
        let before = attempts.len();
        attempts.retain(|_, reservation| *reservation != id);
        assert_eq!(before, attempts.len() + 1);
        self.released.notify_one();
        Ok(())
    }
    async fn settle(
        &self,
        id: ReservationId,
        usage: AttemptUsage,
    ) -> Result<QuotaSettlement, QuotaError> {
        assert!(self.attempts.lock().values().any(|attempt| *attempt == id));
        if self.fail_settlement.load(Ordering::Relaxed) {
            self.settlement_failed.notify_one();
            return Err(QuotaError::Store(GrantStoreError::Backend(Box::new(
                std::io::Error::other("fixture settlement unavailable"),
            ))));
        }
        self.settled.lock().push((id, usage));
        self.settlement_recorded.notify_one();
        let pause = self.pause_settle.lock().take();
        if let Some(PauseReserve { committed, resume }) = pause {
            committed.send(()).unwrap();
            resume.await.unwrap();
        }
        Ok(QuotaSettlement::Recorded)
    }
    async fn reconcile_startup(&self, _: &NodeId) -> Result<(), QuotaError> {
        unreachable!("no persisted state")
    }
}

// Pause after the accounting write, while its caller is still awaiting the result.
struct PauseReserve {
    committed: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
}

impl Store {
    fn pause_grant_after(&self, reads: usize) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (arrived, read) = oneshot::channel();
        let (resume, wait) = oneshot::channel();
        *self.pause_grant_read.lock() = Some((
            reads,
            PauseReserve {
                committed: arrived,
                resume: wait,
            },
        ));
        (read, resume)
    }

    fn pause_reserve(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (committed_tx, committed) = oneshot::channel();
        let (resume, resume_rx) = oneshot::channel();
        *self.pause_reserve.lock() = Some(PauseReserve {
            committed: committed_tx,
            resume: resume_rx,
        });
        (committed, resume)
    }
}

#[derive(Clone, Copy, Default)]
enum StreamEnding {
    #[default]
    Done,
    Eof,
    Error,
    OpenError,
    OverBound,
}

struct BlockPreparation {
    started: tokio::sync::oneshot::Sender<()>,
    dropped: tokio::sync::oneshot::Sender<()>,
}

#[derive(Default)]
struct Backend {
    builds: Mutex<Vec<ProviderBuildRequest>>,
    /// The model names `resolve_model` was asked about.
    resolved: Mutex<Vec<String>>,
    /// What `recipe:r` runs once its recipe was edited.
    retargeted: Mutex<Option<String>>,
    block_preparation: Mutex<Option<BlockPreparation>>,
    calls: Arc<AtomicUsize>,
    finish_stream: Arc<tokio::sync::Notify>,
    stream_ending: StreamEnding,
}

#[async_trait]
impl RemoteProviderBackend for Backend {
    type Error = RemoteProviderHostError;

    fn host_default_params(&self, _: &str, _: &str) -> Option<Value> {
        Some(serde_json::json!({"base_url": "https://example.test/provider", "max_tokens": 20}))
    }

    /// `recipe:r` runs `hf:o/r:m.gguf` with the recipe's options, under the
    /// request's own; `recipe:gone` and `recipe:moved` do not resolve.
    async fn resolve_model(
        &self,
        _: &str,
        model: &str,
        params: Option<&Value>,
    ) -> Result<crate::ResolvedModel, crate::ModelNotResolved<Self::Error>> {
        self.resolved.lock().push(model.to_owned());
        match model {
            "recipe:r" => {
                let mut options = serde_json::json!({"n_ctx": 65536, "temperature": 0.6});
                for (key, value) in params.and_then(Value::as_object).into_iter().flatten() {
                    options[key] = value.clone();
                }
                let edited = self.retargeted.lock().clone();
                Ok(crate::ResolvedModel {
                    model: edited.unwrap_or_else(|| WEIGHTS.into()),
                    params: Some(options),
                    recipe: true,
                })
            }
            "recipe:gone" => Err(crate::ModelNotResolved {
                model: None,
                error: failure(
                    ProviderErrorKind::InvalidRequest,
                    "recipe_unknown",
                    "no recipe with the id `gone`",
                ),
            }),
            // A recipe that now runs `hf:o/new:m.gguf`, whose files are missing.
            "recipe:moved" => Err(crate::ModelNotResolved {
                model: Some("hf:o/new:m.gguf".into()),
                error: failure(
                    ProviderErrorKind::InvalidRequest,
                    "recipe_not_downloaded",
                    "the files of recipe `moved` are not downloaded",
                ),
            }),
            _ => Ok(crate::ResolvedModel {
                model: model.to_owned(),
                params: params.cloned(),
                recipe: false,
            }),
        }
    }

    async fn prepare_chat(
        &self,
        request: ProviderBuildRequest,
        _: &ChatCall<'_>,
    ) -> Result<(Arc<dyn LLMProvider>, QuotaEstimate), Self::Error> {
        Ok((self.build_provider(request).await?, estimate()))
    }

    async fn build_provider(
        &self,
        request: ProviderBuildRequest,
    ) -> Result<Arc<dyn LLMProvider>, Self::Error> {
        self.builds.lock().push(request);
        let block = self.block_preparation.lock().take();
        if let Some(BlockPreparation { started, dropped }) = block {
            let _ = started.send(());
            std::future::pending::<()>().await;
            drop(dropped);
        }
        Ok(Arc::new(Provider {
            calls: self.calls.clone(),
            finish_stream: self.finish_stream.clone(),
            stream_ending: self.stream_ending,
        }))
    }
}

struct Provider {
    calls: Arc<AtomicUsize>,
    finish_stream: Arc<tokio::sync::Notify>,
    stream_ending: StreamEnding,
}

#[async_trait]
impl ChatProvider for Provider {
    fn capabilities(&self) -> ChatCapabilities {
        ChatCapabilities::NONE.with_streaming(true)
    }

    async fn chat(&self, _: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(ChatOutput {
            usage: Some(Usage {
                input_tokens: 8,
                output_tokens: 4,
                reasoning_tokens: 2,
                cache_read: 3,
                cache_write: 1,
                ..Usage::default()
            }),
            ..ChatOutput::default()
        })
    }

    async fn chat_stream(&self, _: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
        use futures_util::{StreamExt, stream};
        self.calls.fetch_add(1, Ordering::Relaxed);
        if matches!(self.stream_ending, StreamEnding::OpenError) {
            return Err(LLMError::Transport {
                kind: TransportErrorKind::ConnectionClosed,
                message: "fixture stream failed to open".into(),
            });
        }
        let finish = self.finish_stream.clone();
        let initial = stream::iter([
            Ok(StreamChunk::Text("started".into())),
            Ok(StreamChunk::Usage(Usage {
                input_tokens: 8,
                ..Usage::default()
            })),
        ]);
        let ending = self.stream_ending;
        let complete = stream::once(async move {
            finish.notified().await;
            stream::iter(match ending {
                StreamEnding::Done | StreamEnding::OverBound => vec![
                    Ok(StreamChunk::Usage(Usage {
                        input_tokens: if matches!(ending, StreamEnding::OverBound) {
                            25
                        } else {
                            8
                        },
                        output_tokens: 4,
                        reasoning_tokens: 2,
                        cache_read: 3,
                        cache_write: 1,
                        ..Usage::default()
                    })),
                    Ok(StreamChunk::Done {
                        finish_reason: FinishReason::Stop,
                    }),
                ],
                StreamEnding::Eof => vec![],
                StreamEnding::Error => vec![Err(LLMError::Transport {
                    kind: TransportErrorKind::ConnectionClosed,
                    message: "fixture upstream error".into(),
                })],
                StreamEnding::OpenError => unreachable!("stream did not open"),
            })
        })
        .flatten();
        Ok(Box::pin(initial.chain(complete)))
    }
}

#[async_trait]
impl CompletionProvider for Provider {
    async fn complete(&self, _: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
        unreachable!("chat only")
    }
}

#[async_trait]
impl EmbeddingProvider for Provider {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        unreachable!("chat only")
    }
}
impl LLMProvider for Provider {}

fn ask_request<A: RemoteActor + RemoteMessage<M>, M: Serialize>(
    actor_id: ActorId,
    request: &M,
) -> SwarmRequest {
    SwarmRequest::Ask {
        actor_id,
        actor_remote_id: <A as RemoteActor>::REMOTE_ID.into(),
        message_remote_id: <A as RemoteMessage<M>>::REMOTE_ID.into(),
        payload: rmp_serde::to_vec_named(request).unwrap(),
        mailbox_timeout: None,
        reply_timeout: None,
        immediate: false,
    }
}

async fn ask<
    A: RemoteActor + RemoteMessage<M>,
    M: Serialize,
    R: serde::de::DeserializeOwned,
    E: serde::de::DeserializeOwned,
>(
    router: &InboundRouter,
    caller: PeerId,
    actor_id: ActorId,
    request: &M,
) -> Result<R, E> {
    decode_ask(
        router
            .handle_v1(caller, ask_request::<A, _>(actor_id, request))
            .await
            .unwrap(),
    )
}

fn decode_ask<R: serde::de::DeserializeOwned, E: serde::de::DeserializeOwned>(
    response: SwarmResponse,
) -> Result<R, E> {
    match response {
        SwarmResponse::Ask(Ok(data)) => Ok(rmp_serde::from_slice(&data).unwrap()),
        SwarmResponse::Ask(Err(RemoteSendError::HandlerError(data))) => {
            Err(rmp_serde::from_slice(&data).unwrap())
        }
        other => panic!("unexpected route result: {other:?}"),
    }
}

fn code(error: RemoteProviderHostError) -> String {
    let LLMError::ProviderResponseError(failure) = LLMError::from_payload(error.to_payload())
    else {
        panic!("expected structured provider failure");
    };
    failure.code().unwrap().to_owned()
}

fn key(host: PeerId, peer: PeerId) -> PeerGrantKey {
    PeerGrantKey {
        host: NodeId::from_peer_id(host),
        peer: NodeId::from_peer_id(peer),
    }
}

fn allowed() -> PeerGrant {
    PeerGrant::Custom {
        sessions: false,
        filesystem: false,
        shell: false,
        providers: vec![ProviderGrant {
            provider_id: "fixture".into(),
            models: ModelSelection::Selected {
                model_ids: vec!["allowed".into()],
            },
        }],
    }
}

#[tokio::test]
async fn registered_provider_share_gates_catalog_independently_of_discovery() {
    use crate::provider_share::ProviderShare;
    use crate::{
        LanDiscovery, LanMeshConfig, MeshRuntimeConfig, bootstrap_mesh_runtime_with_policy,
    };

    let cache = tempfile::tempdir().unwrap();
    let identity = cache.path().join("identity");
    let config = MeshRuntimeConfig {
        enabled: true,
        lan: Some(LanMeshConfig {
            listen: Some("/ip4/127.0.0.1/tcp/0".into()),
            discovery: LanDiscovery::None,
            directory: Default::default(),
        }),
        identity_file: Some(identity.clone()),
        iroh_enabled: false,
        iroh_gso: false,
        iroh_dns: None,
        iroh_scopes: vec![],
        request_timeout: Duration::from_secs(3),
        stream_reconnect_grace: Duration::from_secs(3),
        node_name: Some("catalog-fixture".into()),
        peers: vec![],
        auto_fallback: false,
        access: Default::default(),
    };
    let watchless = Arc::new(Store {
        watchless: true,
        ..Store::default()
    });
    let Err(error) = bootstrap_mesh_runtime_with_policy(&config, watchless).await else {
        panic!("guarded mesh started without policy change tracking");
    };
    assert!(error.to_string().contains("GrantStore::subscribe_changes"));
    assert!(!identity.exists());

    let store = Arc::new(Store::default());
    let runtime = bootstrap_mesh_runtime_with_policy(&config, store.clone())
        .await
        .unwrap();
    let host = *runtime.peer_id();
    let peer = PeerId::random();
    let backend = Arc::new(Backend::default());
    let share = ProviderShare::new(
        backend,
        Arc::new(StaticCatalogBackend::provider_models(
            host.to_string(),
            None,
            "fixture",
            ["allowed".into(), "denied".into()],
        )),
    );
    let mesh = runtime.as_mesh_handle();
    share.register_on_mesh(&runtime).await;
    let router = mesh.inbound_router();
    let catalog = share.provider_catalog().id();
    let read = || ask_request::<ProviderCatalogActor, _>(catalog, &GetProviderCatalog);
    assert!(matches!(
        router.handle_v1(peer, read()).await,
        Err(crate::mesh_ingress::SharingRejection::Denied)
    ));

    let binding = key(host, peer);
    let grant = store
        .replace_grant(&binding, Uuid::nil(), allowed())
        .await
        .unwrap();
    // Publishing the same share again must preserve its guarded routes.
    share.register_on_mesh(&runtime).await;
    let response = router.handle_v1(peer, read()).await.unwrap();
    let result = decode_ask::<ProviderCatalogSnapshot, String>(response).unwrap();
    assert_eq!(
        result
            .providers
            .iter()
            .filter_map(|entry| entry.model.as_deref())
            .collect::<Vec<_>>(),
        ["allowed"]
    );

    let mut chat = MeteredChat {
        request_id: Uuid::now_v7(),
        request: ProviderChatRequest {
            provider: "fixture".into(),
            model: "denied".into(),
            messages: vec![],
            tools: None,
            params: None,
            item_aware_contract_version: None,
            options: None,
            pass: None,
        },
    };
    let provider = share.provider_host().id();
    let forbidden = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        router, peer, provider, &chat,
    )
    .await
    .unwrap_err();
    assert_eq!(code(forbidden), "mesh_access_denied");
    assert!(store.attempts.lock().is_empty());
    chat.request.model = "allowed".into();
    let served = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        router, peer, provider, &chat,
    )
    .await
    .unwrap();
    assert_eq!(served.output.usage.unwrap().input_tokens, 8);
    assert_eq!(store.attempts.lock().len(), 1);

    store
        .replace_grant(&binding, grant.revision, PeerGrant::None)
        .await
        .unwrap();
    for request in [read(), ask_request::<ProviderHostActor, _>(provider, &chat)] {
        assert!(matches!(
            router.handle_v1(peer, request).await,
            Err(crate::mesh_ingress::SharingRejection::Denied)
        ));
    }
    assert_eq!(store.attempts.lock().len(), 1);

    store
        .replace_grant(
            &binding,
            store.grant(&binding).await.unwrap().revision,
            PeerGrant::Full,
        )
        .await
        .unwrap();
    share.provider_host().stop_gracefully().await.unwrap();
    share.provider_host().wait_for_shutdown().await;
    let contract = GetProviderContractInfo {
        provider: "fixture".into(),
        model: "allowed".into(),
        params: None,
        pass: None,
    };
    // Withdraw explicitly so this assertion does not race the shutdown watcher.
    router.withdraw_actor(provider);
    for request in [
        ask_request::<ProviderHostActor, _>(provider, &contract),
        ask_request::<ProviderHostActor, _>(provider, &chat),
    ] {
        assert!(matches!(
            router.handle_v1(peer, request).await,
            Ok(SwarmResponse::Ask(Err(RemoteSendError::ActorNotRunning)))
        ));
    }
    assert_eq!(store.attempts.lock().len(), 1);
    mesh.shutdown().await;
}

#[tokio::test]
async fn guarded_catalog_and_chat_enforce_grants_host_binding_and_attempt_identity() {
    let host = PeerId::random();
    let peer = PeerId::random();
    let catalog_id = ActorId::new_with_peer_id(1, host);
    let provider_id = ActorId::new_with_peer_id(2, host);
    let store = Arc::new(Store::default());
    store
        .replace_grant(&key(host, peer), Uuid::nil(), allowed())
        .await
        .unwrap();
    let backend = Arc::new(Backend::default());
    let catalog = Arc::new(StaticCatalogBackend::provider_models(
        host.to_string(),
        None,
        "fixture",
        ["allowed".into(), "denied".into()],
    ));
    let router = Arc::new(InboundRouter::new(host, store.clone()));
    let host_actor = ProviderHostActor::spawn(ProviderHostActor::new(backend.clone()));
    Arc::new(GuardedProvider {
        backend: backend.clone(),
        catalog,
        store: store.clone(),
    })
    .install(&router, catalog_id, provider_id, &host_actor);
    let binding = key(host, peer);
    let narrowed = store
        .replace_grant(
            &binding,
            store.grant(&binding).await.unwrap().revision,
            PeerGrant::Full,
        )
        .await
        .unwrap();
    let (reading, resume) = store.pause_grant_after(2);
    let (stale, ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            router.handle_v1(
                peer,
                ask_request::<ProviderCatalogActor, _>(catalog_id, &GetProviderCatalog)
            ),
            async {
                reading.await.unwrap();
                store
                    .replace_grant(&binding, narrowed.revision, allowed())
                    .await
                    .unwrap();
                resume.send(()).unwrap();
            }
        )
    })
    .await
    .unwrap();
    assert!(matches!(stale, Err(SharingRejection::Changed)));

    let snapshot = ask::<ProviderCatalogActor, _, ProviderCatalogSnapshot, String>(
        &router,
        peer,
        catalog_id,
        &GetProviderCatalog,
    )
    .await
    .unwrap();
    assert_eq!(
        snapshot
            .providers
            .iter()
            .filter_map(|entry| entry.model.as_deref())
            .collect::<Vec<_>>(),
        ["allowed"]
    );
    let mut request = MeteredChat {
        request_id: Uuid::now_v7(),
        request: ProviderChatRequest {
            provider: "fixture".into(),
            model: "denied".into(),
            messages: vec![],
            tools: None,
            params: Some(
                serde_json::json!({"base_url": "https://example.test/ignored", "temperature": 0.5}),
            ),
            item_aware_contract_version: None,
            options: None,
            pass: None,
        },
    };
    let denied = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router,
        peer,
        provider_id,
        &request,
    )
    .await
    .unwrap_err();
    assert_eq!(code(denied), "mesh_access_denied");
    assert!(backend.builds.lock().is_empty());
    request.request.model = "allowed".into();
    ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router,
        peer,
        provider_id,
        &request,
    )
    .await
    .unwrap();
    let duplicate = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router,
        peer,
        provider_id,
        &request,
    )
    .await
    .unwrap_err();
    assert_eq!(code(duplicate), "mesh_quota_duplicate_attempt");
    assert_eq!(backend.calls.load(Ordering::Relaxed), 1);
    let id = store.attempts.lock()[&(key(host, peer), request.request_id)];
    assert_eq!(*store.settled.lock(), [(id, AttemptUsage::Observed(18))]);
    assert_eq!(
        backend.builds.lock()[0].params,
        Some(
            serde_json::json!({"base_url": "https://example.test/provider", "max_tokens": 20, "temperature": 0.5})
        )
    );
}

#[tokio::test]
async fn guarded_provider_streams_isolate_peer_controls_and_settle_revoked_work() {
    let keypair = libp2p::identity::Keypair::generate_ed25519();
    let host = keypair.public().to_peer_id();
    let peer = PeerId::random();
    let other = PeerId::random();
    let store = Arc::new(Store::default());
    let revision = store
        .replace_grant(&key(host, peer), Uuid::nil(), allowed())
        .await
        .unwrap()
        .revision;
    store
        .replace_grant(&key(host, other), Uuid::nil(), allowed())
        .await
        .unwrap();
    let backend = Arc::new(Backend::default());
    let ingress = InboundRouter::new(host, store.clone());
    let (command_tx, mut commands) = mpsc::unbounded_channel();
    let mesh = MeshHandle::new_for_test(
        host,
        broadcast::channel(8).0,
        Arc::new(crate::RouteTable::new(Duration::from_secs(60))),
        "test-host".into(),
        Default::default(),
        keypair,
        None,
        None,
        MeshTransportMode::Lan,
        command_tx,
        Duration::from_secs(10),
    );
    let provider_id = ActorId::new_with_peer_id(1, host);
    let host_actor = ProviderHostActor::spawn(ProviderHostActor::new(backend.clone()));
    let catalog = Arc::new(StaticCatalogBackend::provider_models(
        host.to_string(),
        None,
        "fixture",
        ["allowed".into()],
    ));
    streams::install(
        Arc::new(GuardedProvider {
            backend: backend.clone(),
            catalog,
            store: store.clone(),
        }),
        &mesh,
        &ingress,
        provider_id,
        &host_actor,
    );
    // Kameo deserializes the callback's actor reference against its process-global
    // swarm. Delivery itself goes through the normal sharing command path.
    init_callback_registry(host);
    let (relay_tx, mut relays) = mpsc::unbounded_channel();
    let driver = tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let SwarmCommand::Sharing { peer, request, tx } = command else {
                panic!("unexpected command")
            };
            let SharingRequest::Actor(request) = request else {
                panic!("expected callback")
            };
            let SwarmRequest::Ask {
                actor_id, payload, ..
            } = *request
            else {
                panic!("expected ask")
            };
            assert_eq!(actor_id.peer_id(), Some(&peer));
            let message: RoutedStreamRelayMessage = rmp_serde::from_slice(&payload).unwrap();
            relay_tx.send((peer, message)).unwrap();
            let _ = tx.send(Ok(SharingResponse::Actor(Ok(SwarmResponse::Ask(Ok(
                rmp_serde::to_vec(&()).unwrap(),
            ))))));
        }
    });
    timeout(Duration::from_secs(5), async {
        let request_id = Uuid::now_v7();
        let mut request = ProviderStreamRequest {
            provider: "fixture".into(), model: "allowed".into(), messages: vec![], tools: None,
            session_id: "shared".into(), request_id: request_id.to_string(),
            stream_router_ref: Callback { id: ActorId::new_with_peer_id(2, other) },
            reconnect_grace_secs: 5, heartbeat_interval_secs: 60, lease_ttl_secs: 60,
            params: None, item_aware_contract_version: None, options: None, pass: None,
        };
        let rejected = ask::<ProviderHostActor, _, (), RemoteProviderHostError>(&ingress, peer, provider_id, &request).await.unwrap_err();
        assert_eq!(code(rejected), "mesh_access_denied");
        assert!(store.attempts.lock().is_empty());
        request.stream_router_ref.id = ActorId::new_with_peer_id(2, peer);
        ask::<ProviderHostActor, _, (), RemoteProviderHostError>(&ingress, peer, provider_id, &request).await.unwrap();
        let status = GetProviderStreamStatus { session_id: request.session_id.clone(), request_id: Some(request.request_id.clone()) };
        assert!(ask::<ProviderHostActor, _, Option<ProviderStreamStatus>, RemoteProviderHostError>(&ingress, other, provider_id, &status).await.unwrap().is_none());
        let renew = RenewProviderStreamLease { session_id: request.session_id.clone(), request_id: request.request_id.clone(), lease_ttl_secs: 60 };
        assert!(!ask::<ProviderHostActor, _, bool, RemoteProviderHostError>(&ingress, other, provider_id, &renew).await.unwrap());
        let cancel = CancelProviderStreamRequest { session_id: request.session_id.clone(), request_id: None, reason: None };
        assert_eq!(ask::<ProviderHostActor, _, usize, RemoteProviderHostError>(&ingress, other, provider_id, &cancel).await.unwrap(), 0);
        assert_eq!(relays.recv().await.unwrap().0, peer);
        let revision = store.replace_grant(&key(host, peer), revision, allowed()).await.unwrap().revision;
        assert!(ask::<ProviderHostActor, _, bool, RemoteProviderHostError>(&ingress, peer, provider_id, &renew).await.unwrap());

        // Identical claimed session/request IDs are independent for different peers.
        request.stream_router_ref.id = ActorId::new_with_peer_id(2, other);
        ask::<ProviderHostActor, _, (), RemoteProviderHostError>(&ingress, other, provider_id, &request).await.unwrap();
        assert_eq!(relays.recv().await.unwrap().0, other);
        store.replace_grant(&key(host, peer), revision, PeerGrant::None).await.unwrap();
        let (recipient, rejected) = relays.recv().await.unwrap();
        assert_eq!(recipient, peer);
        let StreamRelayMessage::ProviderError { error } = rejected.message else {
            panic!("expected revocation error");
        };
        assert!(matches!(LLMError::from_payload(error), LLMError::ProviderResponseError(failure) if failure.code() == Some("mesh_access_denied")));
        assert!(rejected.seq.is_none());
        assert!(ask::<ProviderHostActor, _, Option<ProviderStreamStatus>, RemoteProviderHostError>(&ingress, other, provider_id, &status).await.unwrap().is_some());
        backend.finish_stream.notify_one();
        let (recipient, terminal) = relays.recv().await.unwrap();
        assert_eq!(recipient, other);
        assert!(crate::relay_message_is_terminal(&terminal.message));
        assert_eq!(backend.calls.load(Ordering::Relaxed), 2);
        let attempts = store.attempts.lock();
        assert_eq!(*store.settled.lock(), [
            (attempts[&(key(host, peer), request_id)], AttemptUsage::Unknown),
            (attempts[&(key(host, other), request_id)], AttemptUsage::Observed(18)),
        ]);
    }).await.expect("guarded stream test timed out");
    driver.abort();
    assert!(driver.await.unwrap_err().is_cancelled());
}

#[derive(Clone, Serialize)]
struct Callback {
    id: ActorId,
}

impl RemoteMessage<ProviderStreamRequest<Callback>> for ProviderHostActor {
    const REMOTE_ID: &'static str = <Self as RemoteMessage<
        ProviderStreamRequest<kameo::actor::RemoteActorRef<crate::ProviderStreamRouterActor>>,
    >>::REMOTE_ID;
}

struct StreamFixture {
    host: PeerId,
    peer: PeerId,
    actor: ActorId,
    host_actor: ActorRef<ProviderHostActor>,
    router: Arc<InboundRouter>,
    store: Arc<Store>,
    backend: Arc<Backend>,
    commands: mpsc::UnboundedReceiver<SwarmCommand>,
}

impl StreamFixture {
    async fn new(ending: StreamEnding) -> Self {
        let keypair = libp2p::identity::Keypair::generate_ed25519();
        let host = keypair.public().to_peer_id();
        let peer = PeerId::random();
        let store = Arc::new(Store::default());
        store
            .replace_grant(&key(host, peer), Uuid::nil(), PeerGrant::Full)
            .await
            .unwrap();
        let backend = Arc::new(Backend {
            stream_ending: ending,
            ..Backend::default()
        });
        let router = Arc::new(InboundRouter::new(host, store.clone()));
        let (command_tx, commands) = mpsc::unbounded_channel();
        let mesh = MeshHandle::new_for_test(
            host,
            broadcast::channel(8).0,
            Arc::new(crate::RouteTable::new(Duration::from_secs(60))),
            "test-host".into(),
            Default::default(),
            keypair,
            None,
            None,
            MeshTransportMode::Lan,
            command_tx,
            Duration::from_secs(10),
        );
        let actor = ActorId::new_with_peer_id(1, host);
        let host_actor = ProviderHostActor::spawn(ProviderHostActor::new(backend.clone()));
        streams::install(
            Arc::new(GuardedProvider {
                backend: backend.clone(),
                catalog: Arc::new({
                    let mut snapshot = StaticCatalogBackend::provider_model(
                        host.to_string(),
                        None,
                        "fixture",
                        "allowed",
                    )
                    .snapshot();
                    snapshot
                        .providers
                        .push(recipe_entry("fixture", "r", WEIGHTS));
                    StaticCatalogBackend::new(snapshot)
                }),
                store: store.clone(),
            }),
            &mesh,
            &router,
            actor,
            &host_actor,
        );
        init_callback_registry(host);
        Self {
            host,
            peer,
            actor,
            host_actor,
            router,
            store,
            backend,
            commands,
        }
    }

    fn request(&self) -> ProviderStreamRequest<Callback> {
        ProviderStreamRequest {
            provider: "fixture".into(),
            model: "allowed".into(),
            messages: vec![],
            tools: None,
            session_id: "fixture-session".into(),
            request_id: Uuid::now_v7().to_string(),
            stream_router_ref: Callback {
                id: ActorId::new_with_peer_id(2, self.peer),
            },
            reconnect_grace_secs: 1,
            heartbeat_interval_secs: 60,
            lease_ttl_secs: 60,
            params: None,
            item_aware_contract_version: None,
            options: None,
            pass: None,
        }
    }

    async fn call<M: Serialize, R: serde::de::DeserializeOwned>(
        &self,
        request: &M,
    ) -> Result<R, RemoteProviderHostError>
    where
        ProviderHostActor: RemoteMessage<M>,
    {
        ask::<ProviderHostActor, _, _, _>(&self.router, self.peer, self.actor, request).await
    }

    async fn relay(
        &mut self,
        request: &ProviderStreamRequest<Callback>,
    ) -> (RoutedStreamRelayMessage, ResponseSender) {
        let command = timeout(Duration::from_secs(4), self.commands.recv())
            .await
            .expect("timed out waiting for callback")
            .expect("egress closed");
        let SwarmCommand::Sharing {
            peer,
            request: SharingRequest::Actor(envelope),
            tx,
        } = command
        else {
            panic!("expected a sharing callback");
        };
        let SwarmRequest::Ask {
            actor_id, payload, ..
        } = *envelope
        else {
            panic!("expected callback ask");
        };
        assert_eq!(peer, self.peer);
        assert_eq!(actor_id, request.stream_router_ref.id);
        let relay: RoutedStreamRelayMessage = rmp_serde::from_slice(&payload).unwrap();
        assert_eq!(relay.request_id, request.request_id);
        (relay, tx)
    }

    fn assert_settled(&self, request: &ProviderStreamRequest<Callback>, usage: AttemptUsage) {
        assert_eq!(self.backend.calls.load(Ordering::Relaxed), 1);
        let id = self.store.attempts.lock()[&(
            key(self.host, self.peer),
            request.request_id.parse().unwrap(),
        )];
        assert_eq!(*self.store.settled.lock(), [(id, usage)]);
    }
}

fn init_callback_registry(host: PeerId) {
    // The callback envelope needs Kameo's process-wide registry, but V1 uses
    // mesh commands for egress. An already initialized registry works too.
    let _ = kameo::remote::Behaviour::new(
        host,
        crate::mesh_runtime::messaging_config(Duration::from_secs(3)),
    )
    .try_init_global();
}

fn ack(reply: ResponseSender) {
    reply
        .send(Ok(SharingResponse::Actor(Ok(SwarmResponse::Ask(Ok(
            rmp_serde::to_vec(&()).unwrap(),
        ))))))
        .unwrap();
}

fn disconnect(reply: ResponseSender) {
    reply.send(Err(SharingCallError::Unavailable)).unwrap();
}

fn time_out(reply: ResponseSender) {
    reply
        .send(Err(SharingCallError::Transport(
            libp2p::request_response::OutboundFailure::Timeout,
        )))
        .unwrap();
}

fn assert_transport(
    relay: RoutedStreamRelayMessage,
    expected_kind: TransportErrorKind,
    expected_message: &str,
) {
    assert_eq!(relay.seq, None);
    let StreamRelayMessage::ProviderError { error } = relay.message else {
        panic!("expected terminal provider error, got {:?}", relay.message);
    };
    let LLMError::Transport { kind, message } = LLMError::from_payload(error) else {
        panic!("expected transport failure");
    };
    assert_eq!(kind, expected_kind);
    assert!(message.contains(expected_message), "{message}");
}

fn stream_status(request: &ProviderStreamRequest<Callback>) -> GetProviderStreamStatus {
    GetProviderStreamStatus {
        session_id: request.session_id.clone(),
        request_id: Some(request.request_id.clone()),
    }
}

#[tokio::test]
async fn guarded_stream_lifecycle_operations_are_inert_except_for_the_owning_control() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let request = fixture.request();
    fixture.call::<_, ()>(&request).await.unwrap();
    let (initial, reply) = fixture.relay(&request).await;
    assert_eq!(initial.seq, Some(0));
    ack(reply);

    let link = || SwarmRequest::Link {
        actor_id: fixture.actor,
        actor_remote_id: <ProviderHostActor as RemoteActor>::REMOTE_ID.into(),
        sibling_id: request.stream_router_ref.id,
        sibling_remote_id: <crate::ProviderStreamRouterActor as RemoteActor>::REMOTE_ID.into(),
    };
    assert!(matches!(
        fixture.router.handle_v1(fixture.peer, link()).await,
        Err(SharingRejection::UnsupportedOperation)
    ));

    let status = stream_status(&request);
    let renew = RenewProviderStreamLease {
        session_id: request.session_id.clone(),
        request_id: request.request_id.clone(),
        lease_ttl_secs: 1,
    };
    let mut cancel = CancelProviderStreamRequest {
        session_id: request.session_id.clone(),
        request_id: Some(Uuid::now_v7().to_string()),
        reason: None,
    };
    assert_eq!(fixture.call::<_, usize>(&cancel).await.unwrap(), 0);
    cancel.request_id = Some(request.request_id.clone());
    // The local actor API also cannot see or mutate peer-owned streams.
    assert!(
        fixture
            .host_actor
            .ask(status.clone())
            .await
            .unwrap()
            .is_none()
    );
    assert!(!fixture.host_actor.ask(renew.clone()).await.unwrap());
    assert_eq!(fixture.host_actor.ask(cancel.clone()).await.unwrap(), 0);
    let live = fixture
        .call::<_, Option<ProviderStreamStatus>>(&status)
        .await
        .unwrap()
        .unwrap();
    assert!(live.receiver_connected);
    assert!(live.lease_expires_in_ms > 1_000);
    assert!(fixture.store.settled.lock().is_empty());
    let long_renew = RenewProviderStreamLease {
        lease_ttl_secs: 600,
        ..renew.clone()
    };
    assert!(fixture.call::<_, bool>(&long_renew).await.unwrap());
    let extended = fixture
        .call::<_, Option<ProviderStreamStatus>>(&status)
        .await
        .unwrap()
        .unwrap();
    assert!(extended.lease_expires_in_ms > 300_000);

    assert_eq!(fixture.call::<_, usize>(&cancel).await.unwrap(), 1);
    assert!(!fixture.call::<_, bool>(&renew).await.unwrap());
    let (terminal, reply) = fixture.relay(&request).await;
    assert_transport(
        terminal,
        TransportErrorKind::ConnectionClosed,
        "provider stream cancelled",
    );
    fixture.assert_settled(&request, AttemptUsage::Unknown);
    assert!(
        fixture
            .call::<_, Option<ProviderStreamStatus>>(&status)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(fixture.call::<_, usize>(&cancel).await.unwrap(), 0);
    ack(reply);
}

#[tokio::test]
async fn guarded_stream_reservation_keeps_ingress_authority_across_handoff() {
    let fixture = StreamFixture::new(StreamEnding::Done).await;
    let request = fixture.request();
    let binding = key(fixture.host, fixture.peer);
    let revision = fixture.store.grant(&binding).await.unwrap().revision;
    let (arrived, resume) = fixture.store.pause_grant_after(1);
    let mut call = Box::pin(fixture.router.handle_v1(
        fixture.peer,
        ask_request::<ProviderHostActor, _>(fixture.actor, &request),
    ));
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = &mut call => panic!("provider preparation was not suspended: {result:?}"),
            result = arrived => result.unwrap(),
        }
        let revoked = fixture
            .store
            .replace_grant(&binding, revision, PeerGrant::None)
            .await
            .unwrap();
        fixture
            .store
            .replace_grant(&binding, revoked.revision, allowed())
            .await
            .unwrap();
        resume.send(()).unwrap();
        assert!(!matches!(call.await, Ok(SwarmResponse::Ask(Ok(_)))));
    })
    .await
    .unwrap();
    assert_eq!(fixture.store.reserve_calls.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.backend.calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn dropping_guarded_admission_cancels_an_in_progress_prepare() {
    let fixture = StreamFixture::new(StreamEnding::Done).await;
    let request = fixture.request();
    let (started, prepare_started) = tokio::sync::oneshot::channel();
    let (dropped, prepare_dropped) = tokio::sync::oneshot::channel();
    *fixture.backend.block_preparation.lock() = Some(BlockPreparation { started, dropped });
    let mut call = Box::pin(fixture.call::<_, ()>(&request));
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = &mut call => panic!("preparation unexpectedly returned: {result:?}"),
            result = prepare_started => result.unwrap(),
        }
        drop(call);
        prepare_dropped.await.unwrap_err();
    })
    .await
    .expect("dropping ingress must cancel preparation");
    assert!(fixture.store.attempts.lock().is_empty());
    assert_eq!(fixture.backend.calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn session_cancellation_reports_policy_failure_and_cancels_other_streams() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let first = fixture.request();
    let second = fixture.request();
    for request in [&first, &second] {
        fixture.call::<_, ()>(request).await.unwrap();
        let (_, reply) = fixture.relay(request).await;
        ack(reply);
    }
    let cancel = CancelProviderStreamRequest {
        session_id: first.session_id.clone(),
        request_id: None,
        reason: None,
    };
    // The router's admission read succeeds; the first per-stream check fails.
    let (reading, resume) = fixture.store.pause_grant_after(1);
    let (cancelled, ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(fixture.call::<_, usize>(&cancel), async {
            reading.await.unwrap();
            fixture
                .store
                .fail_next_grant_read
                .store(true, Ordering::Relaxed);
            resume.send(()).unwrap();
        })
    })
    .await
    .unwrap();
    assert_eq!(code(cancelled.unwrap_err()), "mesh_access_unavailable");
    let command = timeout(Duration::from_secs(3), fixture.commands.recv())
        .await
        .unwrap()
        .unwrap();
    let SwarmCommand::Sharing {
        request: SharingRequest::Actor(envelope),
        tx,
        ..
    } = command
    else {
        panic!("expected the authorized stream's cancellation callback");
    };
    let SwarmRequest::Ask { payload, .. } = *envelope else {
        panic!("expected callback ask")
    };
    let relay: RoutedStreamRelayMessage = rmp_serde::from_slice(&payload).unwrap();
    assert_transport(relay, TransportErrorKind::ConnectionClosed, "cancelled");
    ack(tx);
}

#[tokio::test]
async fn dropping_admission_during_final_policy_read_releases_quota() {
    let fixture = StreamFixture::new(StreamEnding::Done).await;
    let request = fixture.request();
    let (committed, resume_reserve) = fixture.store.pause_reserve();
    let mut admission = Box::pin(fixture.call::<_, ()>(&request));
    timeout(Duration::from_secs(3), async {
        tokio::select! {
            _ = &mut admission => panic!("admission returned before reservation was released"),
            ready = committed => ready.unwrap(),
        }
        let (reading, _hold_read) = fixture.store.pause_grant_after(0);
        resume_reserve.send(()).unwrap();
        reading.await.unwrap();
        drop(admission);
        fixture.store.released.notified().await;
    })
    .await
    .unwrap();
    assert!(fixture.store.attempts.lock().is_empty());
    assert_eq!(fixture.backend.calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn stopping_host_cancels_and_settles_a_guarded_stream_with_egress_blocked() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let request = fixture.request();
    fixture.call::<_, ()>(&request).await.unwrap();
    let (initial, held_reply) = fixture.relay(&request).await;
    assert_eq!(initial.seq, Some(0));

    fixture.host_actor.stop_gracefully().await.unwrap();
    let (terminal, reply) = fixture.relay(&request).await;
    assert_transport(
        terminal,
        TransportErrorKind::ConnectionClosed,
        "provider stream cancelled",
    );
    fixture.assert_settled(&request, AttemptUsage::Unknown);
    ack(reply);
    drop(held_reply);

    fixture.host_actor.wait_for_shutdown().await;
    let result = fixture
        .call::<_, Option<ProviderStreamStatus>>(&stream_status(&request))
        .await;
    assert!(
        matches!(result, Err(RemoteProviderHostError::Internal(message)) if message == "provider host stopped")
    );
}

#[tokio::test]
async fn client_briefly_unreachable() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let request = fixture.request();
    fixture.call::<_, ()>(&request).await.unwrap();
    let (first, reply) = fixture.relay(&request).await;
    assert_eq!(first.seq, Some(0));
    // The relay message times out; the node answers a later attempt.
    time_out(reply);
    let (notice, reply) = fixture.relay(&request).await;
    assert!(matches!(
        notice.message,
        StreamRelayMessage::TransportReconnected { buffered_chunks: 1 }
    ));
    assert_eq!(notice.seq, None);
    let live = fixture
        .call::<_, Option<ProviderStreamStatus>>(&stream_status(&request))
        .await
        .unwrap()
        .unwrap();
    assert!(!live.receiver_connected);
    assert_eq!(live.chunk_count, 0);
    ack(reply);
    let (retry, reply) = fixture.relay(&request).await;
    assert_eq!(
        rmp_serde::to_vec_named(&retry).unwrap(),
        rmp_serde::to_vec_named(&first).unwrap()
    );
    ack(reply);

    fixture.backend.finish_stream.notify_one();
    let (terminal, reply) = fixture.relay(&request).await;
    assert_eq!(terminal.seq, Some(1));
    assert!(crate::relay_message_is_terminal(&terminal.message));
    fixture.assert_settled(&request, AttemptUsage::Observed(18));
    disconnect(reply);
    let (notice, reply) = fixture.relay(&request).await;
    assert!(matches!(
        notice.message,
        StreamRelayMessage::TransportReconnected { buffered_chunks: 1 }
    ));
    assert_eq!(notice.seq, None);
    assert!(
        fixture
            .call::<_, Option<ProviderStreamStatus>>(&stream_status(&request))
            .await
            .unwrap()
            .is_none()
    );
    ack(reply);
    let (retry, reply) = fixture.relay(&request).await;
    assert_eq!(
        rmp_serde::to_vec_named(&retry).unwrap(),
        rmp_serde::to_vec_named(&terminal).unwrap()
    );
    fixture.assert_settled(&request, AttemptUsage::Observed(18));
    ack(reply);
}

#[tokio::test]
async fn guarded_terminal_preserves_a_transient_final_policy_error() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let request = fixture.request();
    fixture.call::<_, ()>(&request).await.unwrap();
    let (_, reply) = fixture.relay(&request).await;
    ack(reply);
    let store = fixture.store.clone();
    // The metered stream checks once after settlement, before relay delivery.
    let (reading, resume) = store.pause_grant_after(1);
    fixture.backend.finish_stream.notify_one();
    let ((terminal, reply), ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(fixture.relay(&request), async {
            reading.await.unwrap();
            store.fail_next_grant_read.store(true, Ordering::Relaxed);
            resume.send(()).unwrap();
        })
    })
    .await
    .unwrap();
    assert_eq!(terminal.seq, None);
    let StreamRelayMessage::ProviderError { error } = terminal.message else {
        panic!("expected scoped error")
    };
    let LLMError::ProviderResponseError(failure) = LLMError::from_payload(error) else {
        panic!("expected typed policy failure")
    };
    assert_eq!(failure.code(), Some("mesh_access_unavailable"));
    disconnect(reply);
    let (notice, reply) = fixture.relay(&request).await;
    assert!(matches!(
        notice.message,
        StreamRelayMessage::TransportReconnected { buffered_chunks: 0 }
    ));
    ack(reply);
    let (retry, reply) = fixture.relay(&request).await;
    assert_eq!(retry.seq, None);
    let StreamRelayMessage::ProviderError { error } = retry.message else {
        panic!("retried a protected terminal")
    };
    let LLMError::ProviderResponseError(failure) = LLMError::from_payload(error) else {
        panic!("expected typed policy failure")
    };
    assert_eq!(failure.code(), Some("mesh_access_unavailable"));
    ack(reply);
}

#[tokio::test]
async fn guarded_stream_gets_full_reconnect_grace_after_an_unanswered_callback() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let request = fixture.request();
    fixture.call::<_, ()>(&request).await.unwrap();
    let (initial, unanswered) = fixture.relay(&request).await;
    // V1's first callback can consume more than the configured reconnect grace.
    let (notice, reply) = fixture.relay(&request).await;
    assert!(matches!(
        notice.message,
        StreamRelayMessage::TransportReconnected { buffered_chunks: 1 }
    ));
    assert!(fixture.store.settled.lock().is_empty());
    ack(reply);
    let (retried, reply) = fixture.relay(&request).await;
    assert_eq!(retried.seq, initial.seq);
    ack(reply);
    drop(unanswered);
}

#[tokio::test]
async fn revoked_disconnected_stream_sends_only_scoped_error_after_grace_expires_in_settlement() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let request = fixture.request();
    let (committed_tx, committed) = oneshot::channel();
    let (resume, resume_rx) = oneshot::channel();
    *fixture.store.pause_settle.lock() = Some(PauseReserve {
        committed: committed_tx,
        resume: resume_rx,
    });
    fixture.call::<_, ()>(&request).await.unwrap();
    let (_, reply) = fixture.relay(&request).await;
    disconnect(reply);
    let (notice, unanswered) = fixture.relay(&request).await;
    assert!(matches!(
        notice.message,
        StreamRelayMessage::TransportReconnected { buffered_chunks: 1 }
    ));

    let binding = key(fixture.host, fixture.peer);
    let revision = fixture.store.grant(&binding).await.unwrap().revision;
    fixture
        .store
        .replace_grant(&binding, revision, PeerGrant::None)
        .await
        .unwrap();
    timeout(Duration::from_secs(3), committed)
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_secs(request.reconnect_grace_secs)).await;
    resume.send(()).unwrap();
    let (terminal, reply) = fixture.relay(&request).await;
    drop(unanswered);
    assert_eq!(terminal.seq, None);
    let StreamRelayMessage::ProviderError { error } = terminal.message else {
        panic!("expected scoped error, not replay")
    };
    assert!(
        matches!(LLMError::from_payload(error), LLMError::ProviderResponseError(failure) if failure.code() == Some("mesh_access_denied"))
    );
    ack(reply);
}

/// The consuming node stopped the session: its stream receiver is released
/// and its ingress answers the relay with "actor not running". The host ends
/// the relay at once, sends nothing more, and cancels the provider request.
#[tokio::test]
async fn session_stops_mid_stream() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let request = fixture.request();
    fixture.call::<_, ()>(&request).await.unwrap();
    let (first, reply) = fixture.relay(&request).await;
    assert_eq!(first.seq, Some(0));
    reply
        .send(Ok(SharingResponse::Actor(Ok(SwarmResponse::Ask(Err(
            RemoteSendError::ActorNotRunning,
        ))))))
        .unwrap();

    // Well inside the reconnect grace (one second): the stream is gone and
    // its attempt is settled, which cancels the provider request.
    let started = std::time::Instant::now();
    timeout(Duration::from_millis(600), async {
        while fixture
            .call::<_, Option<ProviderStreamStatus>>(&stream_status(&request))
            .await
            .unwrap()
            .is_some()
            || fixture.store.settled.lock().is_empty()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the relay must end without waiting for the reconnect grace");
    assert!(started.elapsed() < Duration::from_secs(request.reconnect_grace_secs));
    fixture.assert_settled(&request, AttemptUsage::Unknown);
    // No retry, reconnect notice or terminal follows the refusal.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fixture.commands.try_recv().is_err());
}

#[tokio::test]
async fn client_unreachable_for_the_whole_grace() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let request = fixture.request();
    fixture.call::<_, ()>(&request).await.unwrap();
    let (initial, reply) = fixture.relay(&request).await;
    assert_eq!(initial.seq, Some(0));
    disconnect(reply);

    // Let the reconnect attempt expire without acknowledging it.
    let (notice, unanswered) = fixture.relay(&request).await;
    assert!(matches!(
        notice.message,
        StreamRelayMessage::TransportReconnected { buffered_chunks: 1 }
    ));
    let (terminal, reply) = fixture.relay(&request).await;
    drop(unanswered);
    assert_transport(
        terminal,
        TransportErrorKind::Timeout,
        "reconnect grace expired",
    );
    fixture.assert_settled(&request, AttemptUsage::Unknown);
    assert!(
        fixture
            .call::<_, Option<ProviderStreamStatus>>(&stream_status(&request))
            .await
            .unwrap()
            .is_none()
    );
    ack(reply);
}

#[tokio::test]
async fn renewal_keeps_the_guarded_stream_live_past_its_old_deadline() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let mut request = fixture.request();
    request.lease_ttl_secs = 1;
    fixture.call::<_, ()>(&request).await.unwrap();
    let (_, reply) = fixture.relay(&request).await;
    ack(reply);
    let renew = RenewProviderStreamLease {
        session_id: request.session_id.clone(),
        request_id: request.request_id.clone(),
        lease_ttl_secs: 60,
    };
    assert!(fixture.call::<_, bool>(&renew).await.unwrap());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        fixture
            .call::<_, Option<ProviderStreamStatus>>(&stream_status(&request))
            .await
            .unwrap()
            .is_some()
    );
    fixture.backend.finish_stream.notify_one();
    let (terminal, reply) = fixture.relay(&request).await;
    assert!(terminal.seq.is_some() && crate::relay_message_is_terminal(&terminal.message));
    ack(reply);
}

#[tokio::test]
async fn guarded_stream_heartbeat_does_not_renew_the_lease() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let mut request = fixture.request();
    request.heartbeat_interval_secs = 1;
    request.lease_ttl_secs = 2;
    fixture.call::<_, ()>(&request).await.unwrap();
    let (initial, reply) = fixture.relay(&request).await;
    assert_eq!(initial.seq, Some(0));
    ack(reply);
    let (heartbeat, reply) = fixture.relay(&request).await;
    assert_eq!(heartbeat.seq, None);
    assert!(matches!(
        heartbeat.message,
        StreamRelayMessage::Heartbeat {
            phase: ProviderStreamPhase::Streaming,
            chunk_count: 2,
            ..
        }
    ));
    ack(reply);
    timeout(Duration::from_secs(5), async {
        loop {
            let (terminal, reply) = fixture.relay(&request).await;
            if matches!(terminal.message, StreamRelayMessage::Heartbeat { .. }) {
                ack(reply);
                continue;
            }
            assert_transport(
                terminal,
                TransportErrorKind::Timeout,
                "lease or deadline expired",
            );
            ack(reply);
            fixture.store.settlement_recorded.notified().await;
            fixture.assert_settled(&request, AttemptUsage::Unknown);
            break;
        }
    })
    .await
    .expect("stream lease did not expire");
}

#[tokio::test]
async fn guarded_stream_stops_waiting_for_settlement_at_lease_expiry() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let mut request = fixture.request();
    request.lease_ttl_secs = 2;
    fixture.store.fail_settlement.store(true, Ordering::Relaxed);
    fixture.call::<_, ()>(&request).await.unwrap();
    let (initial, reply) = fixture.relay(&request).await;
    assert_eq!(initial.seq, Some(0));
    ack(reply);
    fixture.backend.finish_stream.notify_one();
    timeout(
        Duration::from_secs(3),
        fixture.store.settlement_failed.notified(),
    )
    .await
    .unwrap();
    // The final usage batch already entered the relay before settlement failed.
    let (usage, reply) = fixture.relay(&request).await;
    assert_eq!(usage.seq, Some(1));
    ack(reply);

    let (terminal, reply) = fixture.relay(&request).await;
    assert_eq!(terminal.seq, None);
    let StreamRelayMessage::ProviderError { error } = terminal.message else {
        panic!("expected a terminal provider error");
    };
    let LLMError::ProviderResponseError(failure) = LLMError::from_payload(error) else {
        panic!("expected a structured provider error");
    };
    assert_eq!(failure.code(), Some("mesh_access_unavailable"));
    ack(reply);
    assert!(fixture.store.settled.lock().is_empty());
    assert!(
        fixture
            .call::<_, Option<ProviderStreamStatus>>(&stream_status(&request))
            .await
            .unwrap()
            .is_none()
    );

    fixture
        .store
        .fail_settlement
        .store(false, Ordering::Relaxed);
    timeout(
        Duration::from_secs(3),
        fixture.store.settlement_recorded.notified(),
    )
    .await
    .unwrap();
    fixture.assert_settled(&request, AttemptUsage::Observed(18));
}

#[tokio::test]
async fn guarded_stream_reports_upstream_error_and_missing_terminal() {
    for (ending, message) in [
        (StreamEnding::Eof, "provider ended without a terminal chunk"),
        (StreamEnding::Error, "fixture upstream error"),
    ] {
        let mut fixture = StreamFixture::new(ending).await;
        let request = fixture.request();
        fixture.call::<_, ()>(&request).await.unwrap();
        let (initial, reply) = fixture.relay(&request).await;
        assert_eq!(initial.seq, Some(0));
        assert!(!crate::relay_message_is_terminal(&initial.message));
        ack(reply);
        fixture.backend.finish_stream.notify_one();
        let (terminal, reply) = fixture.relay(&request).await;
        assert_transport(terminal, TransportErrorKind::ConnectionClosed, message);
        fixture.assert_settled(&request, AttemptUsage::Unknown);
        ack(reply);
    }
}

#[tokio::test]
async fn guarded_stream_rejects_invalid_id_and_unlisted_model_before_reserving() {
    let fixture = StreamFixture::new(StreamEnding::Done).await;
    let mut request = fixture.request();
    let valid_id = std::mem::replace(&mut request.request_id, "not-a-uuid".into());
    assert_eq!(
        code(fixture.call::<_, ()>(&request).await.unwrap_err()),
        "mesh_stream_id"
    );
    request.request_id = valid_id;
    request.model = "unlisted".into();
    assert_eq!(
        code(fixture.call::<_, ()>(&request).await.unwrap_err()),
        "mesh_access_denied"
    );
    assert!(fixture.backend.builds.lock().is_empty());
    assert!(fixture.store.attempts.lock().is_empty());
    assert_eq!(fixture.backend.calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn guarded_provider_contract_requires_eligibility_and_valid_inference_options() {
    let host = PeerId::random();
    let custom = PeerId::random();
    let full = PeerId::random();
    let catalog_id = ActorId::new_with_peer_id(1, host);
    let actor = ActorId::new_with_peer_id(2, host);
    let store = Arc::new(Store::default());
    for (peer, grant) in [(custom, allowed()), (full, PeerGrant::Full)] {
        store
            .replace_grant(&key(host, peer), Uuid::nil(), grant)
            .await
            .unwrap();
    }
    let backend = Arc::new(Backend::default());
    let router = Arc::new(InboundRouter::new(host, store.clone()));
    let host_actor = ProviderHostActor::spawn(ProviderHostActor::new(backend.clone()));
    Arc::new(GuardedProvider {
        backend: backend.clone(),
        catalog: Arc::new(StaticCatalogBackend::provider(
            host.to_string(),
            None,
            "fixture",
        )),
        store: store.clone(),
    })
    .install(&router, catalog_id, actor, &host_actor);

    let browse_catalog = |peer| {
        ask::<ProviderCatalogActor, _, ProviderCatalogSnapshot, String>(
            &router,
            peer,
            catalog_id,
            &GetProviderCatalog,
        )
    };
    assert!(browse_catalog(custom).await.unwrap().providers.is_empty());
    let snapshot = browse_catalog(full).await.unwrap();
    assert!(snapshot.node.capabilities.is_empty());
    assert_eq!(snapshot.providers.len(), 1);
    assert_eq!(snapshot.providers[0].provider, "fixture");
    assert_eq!(snapshot.providers[0].model, None);

    let mut request = GetProviderContractInfo {
        provider: "fixture".into(),
        model: "allowed".into(),
        params: None,
        pass: None,
    };
    assert_eq!(
        code(
            ask::<ProviderHostActor, _, ProviderContractInfo, RemoteProviderHostError>(
                &router, custom, actor, &request,
            )
            .await
            .unwrap_err()
        ),
        "mesh_access_denied"
    );
    request.params = Some(serde_json::json!({"temperature": "not a number"}));
    assert_eq!(
        code(
            ask::<ProviderHostActor, _, ProviderContractInfo, RemoteProviderHostError>(
                &router, full, actor, &request,
            )
            .await
            .unwrap_err()
        ),
        "mesh_access_invalid_params"
    );
    assert!(backend.builds.lock().is_empty());

    request.params = Some(serde_json::json!({"temperature": 0.25}));
    let contract = ask::<ProviderHostActor, _, ProviderContractInfo, RemoteProviderHostError>(
        &router, full, actor, &request,
    )
    .await
    .unwrap();
    assert_eq!(
        contract.protocol_version,
        Some(crate::provider_protocol::MESH_PROTOCOL_VERSION)
    );
    assert_eq!(
        contract.item_aware_chat_version,
        Some(crate::ITEM_AWARE_CHAT_CONTRACT_VERSION)
    );
    assert_eq!(
        backend.builds.lock()[0].params,
        Some(
            serde_json::json!({"base_url": "https://example.test/provider", "max_tokens": 20, "temperature": 0.25})
        )
    );
    assert_eq!(backend.calls.load(Ordering::Relaxed), 0);
    assert!(store.attempts.lock().is_empty());

    let chat = ProviderChatRequest {
        provider: request.provider,
        model: request.model,
        messages: vec![],
        tools: None,
        params: None,
        item_aware_contract_version: None,
        options: None,
        pass: None,
    };
    let response = router
        .handle_v1(
            full,
            ask_request::<ProviderHostActor, _>(
                actor,
                &MeteredChat {
                    request_id: Uuid::now_v7(),
                    request: chat,
                },
            ),
        )
        .await
        .unwrap();
    let response = decode_ask::<ProviderChatResponse, RemoteProviderHostError>(response).unwrap();
    assert_eq!(response.output.usage.unwrap().input_tokens, 8);
    assert_eq!(backend.calls.load(Ordering::Relaxed), 1);
    let attempts = store.attempts.lock();
    assert_eq!(attempts.len(), 1);
    let ((peer, request_id), reservation) = attempts.iter().next().unwrap();
    assert_eq!(*peer, key(host, full));
    assert!(!request_id.is_nil());
    assert_eq!(
        *store.settled.lock(),
        [(*reservation, AttemptUsage::Observed(18))]
    );
}

#[tokio::test]
async fn guarded_stream_releases_a_reservation_if_policy_becomes_unreadable() {
    let fixture = StreamFixture::new(StreamEnding::Done).await;
    let request = fixture.request();
    let (committed, resume) = fixture.store.pause_reserve();

    let (result, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(fixture.call::<_, ()>(&request), async {
            committed.await.unwrap();
            // Fail only the post-reservation check, not the router's response check.
            fixture
                .store
                .fail_next_grant_read
                .store(true, Ordering::Relaxed);
            resume.send(()).unwrap();
        })
    })
    .await
    .unwrap();
    assert_eq!(code(result.unwrap_err()), "mesh_access_unavailable");
    assert!(
        fixture.store.attempts.lock().is_empty(),
        "admission replied before releasing quota"
    );
    assert!(fixture.store.settled.lock().is_empty());
    assert_eq!(fixture.backend.calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn dropping_reservation_future_releases_a_late_commit_without_charging() {
    let store = Arc::new(Store::default());
    let peer = key(PeerId::random(), PeerId::random());
    store
        .replace_grant(&peer, Uuid::nil(), PeerGrant::Full)
        .await
        .unwrap();
    let (committed, resume) = store.pause_reserve();
    let mut pending = Box::pin(ReservedAttempt::reserve(
        store.clone(),
        QuotaAttempt {
            peer,
            provider_id: "fixture".into(),
            model_id: "allowed".into(),
            request_id: Uuid::now_v7(),
            estimate: estimate(),
            now: 0,
        },
    ));

    timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = committed => result.unwrap(),
            _ = &mut pending => panic!("reservation returned before the store responded"),
        }
        drop(pending);
        resume.send(()).unwrap();
        store.released.notified().await;
    })
    .await
    .expect("cancelled reservation was not released");
    assert!(store.attempts.lock().is_empty());
    assert!(store.settled.lock().is_empty());
}

#[tokio::test]
async fn guarded_stream_settles_an_open_failure_before_delivering_it() {
    let mut fixture = StreamFixture::new(StreamEnding::OpenError).await;
    let request = fixture.request();
    fixture.call::<_, ()>(&request).await.unwrap();
    let (terminal, reply) = fixture.relay(&request).await;
    assert_transport(
        terminal,
        TransportErrorKind::ConnectionClosed,
        "fixture stream failed to open",
    );
    fixture.assert_settled(&request, AttemptUsage::Unknown);
    ack(reply);
}

#[tokio::test]
async fn hosted_provider_requires_session_access_and_never_passes_unmetered_methods_through() {
    let store = Arc::new(Store::default());
    let peer = key(PeerId::random(), PeerId::random());
    store
        .replace_grant(&peer, Uuid::nil(), allowed())
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let provider = MeteredProvider::hosted(
        Arc::new(Provider {
            calls: calls.clone(),
            finish_stream: Default::default(),
            stream_ending: StreamEnding::Done,
        }),
        store.clone(),
        peer,
        ("fixture".into(), "allowed".into()),
        |_| estimate(),
    );
    assert!(provider.capabilities().streaming);
    let error = provider.chat(&ChatCall::new(&[])).await.unwrap_err();
    assert_eq!(code(policy_error(error)), "mesh_access_denied");
    assert!(matches!(
        provider
            .complete(&CompletionRequest::builder("test").build())
            .await,
        Err(LLMError::NotImplemented(_))
    ));
    assert!(matches!(
        provider.embed(vec!["test".into()]).await,
        Err(LLMError::NotImplemented(_))
    ));
    assert!(store.attempts.lock().is_empty());
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn hosted_stream_reports_success_and_actual_usage_above_the_estimate() {
    use futures_util::StreamExt;

    let store = Arc::new(Store::default());
    let peer = key(PeerId::random(), PeerId::random());
    store
        .replace_grant(&peer, Uuid::nil(), PeerGrant::Full)
        .await
        .unwrap();
    let finish_stream = Arc::new(tokio::sync::Notify::new());
    let provider = MeteredProvider::hosted(
        Arc::new(Provider {
            calls: Default::default(),
            finish_stream: finish_stream.clone(),
            stream_ending: StreamEnding::OverBound,
        }),
        store.clone(),
        peer,
        ("fixture".into(), "allowed".into()),
        |_| estimate(),
    );
    let stream = provider.chat_stream(&ChatCall::new(&[])).await.unwrap();
    finish_stream.notify_one();
    let mut chunks = timeout(Duration::from_secs(5), stream.collect::<Vec<_>>())
        .await
        .unwrap();
    let terminal = chunks.pop().expect("missing terminal chunk").unwrap();
    assert!(querymt::chat::chunk_is_terminal(&terminal));
    assert!(
        chunks
            .into_iter()
            .all(|chunk| !querymt::chat::chunk_is_terminal(&chunk.unwrap()))
    );
    let attempts = store.attempts.lock();
    assert_eq!(attempts.len(), 1);
    assert_eq!(
        *store.settled.lock(),
        [(
            *attempts.values().next().unwrap(),
            AttemptUsage::Observed(35)
        )]
    );
}

// Model passes: the host is the sender and holds no grant on this node.

fn pass_claim<'a>(
    fixture: &StreamFixture,
    audience: &'a str,
    node: &'a str,
    provider: &'a str,
    model: &'a str,
) -> crate::model_pass::ModelPassClaim<'a> {
    let _ = fixture;
    crate::model_pass::ModelPassClaim {
        audience,
        model_node: node,
        provider,
        model,
        session_id: "fixture-session",
    }
}

fn issue_pass(fixture: &StreamFixture, issuer: &libp2p::identity::Keypair) -> ModelPass {
    let (audience, node) = (fixture.peer.to_string(), fixture.host.to_string());
    ModelPass::issue_now(
        issuer,
        pass_claim(fixture, &audience, &node, "fixture", "allowed"),
    )
    .unwrap()
}

/// The issuer holds `allowed()` on this node and the sender holds nothing.
async fn lend_access(
    fixture: &StreamFixture,
    issuer: &libp2p::identity::Keypair,
    grant: PeerGrant,
) -> Uuid {
    fixture
        .store
        .grants
        .lock()
        .remove(&key(fixture.host, fixture.peer));
    fixture
        .store
        .replace_grant(
            &key(fixture.host, issuer.public().to_peer_id()),
            Uuid::nil(),
            grant,
        )
        .await
        .unwrap()
        .revision
}

fn install_contract(fixture: &StreamFixture) {
    Arc::new(GuardedProvider {
        backend: fixture.backend.clone(),
        catalog: Arc::new(StaticCatalogBackend::provider_model(
            fixture.host.to_string(),
            None,
            "fixture",
            "allowed",
        )),
        store: fixture.store.clone(),
    })
    .install(
        &fixture.router,
        ActorId::new_with_peer_id(3, fixture.host),
        fixture.actor,
        &fixture.host_actor,
    );
}

async fn stream_refusal(fixture: &StreamFixture, request: &ProviderStreamRequest<Callback>) {
    let response = fixture
        .router
        .handle_v1(
            fixture.peer,
            ask_request::<ProviderHostActor, _>(fixture.actor, request),
        )
        .await;
    assert!(
        matches!(response, Err(SharingRejection::Denied)),
        "expected an access denial"
    );
}

#[tokio::test]
async fn model_pass_admits_only_what_it_names() {
    // The sender has Full access, so a refused pass that fell back to the
    // sender's own grant would be admitted.
    let fixture = StreamFixture::new(StreamEnding::Done).await;
    let issuer = libp2p::identity::Keypair::generate_ed25519();
    let stranger = libp2p::identity::Keypair::generate_ed25519();
    fixture
        .store
        .replace_grant(
            &key(fixture.host, issuer.public().to_peer_id()),
            Uuid::nil(),
            allowed(),
        )
        .await
        .unwrap();
    let (audience, node) = (fixture.peer.to_string(), fixture.host.to_string());
    let other = PeerId::random().to_string();
    let issue = |signer: &libp2p::identity::Keypair, claim, issued_at: Option<u64>| match issued_at
    {
        Some(at) => ModelPass::issue(signer, claim, at, 3600).unwrap(),
        None => ModelPass::issue_now(signer, claim).unwrap(),
    };
    let mut altered = issue_pass(&fixture, &issuer);
    altered.expires_at += 1;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let cases = [
        (
            "another host",
            issue(
                &issuer,
                pass_claim(&fixture, &other, &node, "fixture", "allowed"),
                None,
            ),
        ),
        (
            "another model node",
            issue(
                &issuer,
                pass_claim(&fixture, &audience, &other, "fixture", "allowed"),
                None,
            ),
        ),
        (
            "another provider",
            issue(
                &issuer,
                pass_claim(&fixture, &audience, &node, "other", "allowed"),
                None,
            ),
        ),
        (
            "another model",
            issue(
                &issuer,
                pass_claim(&fixture, &audience, &node, "fixture", "other"),
                None,
            ),
        ),
        (
            "expired",
            issue(
                &issuer,
                pass_claim(&fixture, &audience, &node, "fixture", "allowed"),
                Some(now - 7200),
            ),
        ),
        ("altered", altered),
        ("issuer without access", issue_pass(&fixture, &stranger)),
    ];
    for (name, pass) in cases {
        let mut request = fixture.request();
        request.pass = Some(pass);
        let response = fixture
            .router
            .handle_v1(
                fixture.peer,
                ask_request::<ProviderHostActor, _>(fixture.actor, &request),
            )
            .await;
        assert!(
            matches!(response, Err(SharingRejection::Denied)),
            "{name} must be refused"
        );
    }
    assert_eq!(fixture.store.reserve_calls.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.backend.calls.load(Ordering::Relaxed), 0);
    assert!(fixture.store.attempts.lock().is_empty());

    // The same fixture admits a pass that names exactly this request.
    let mut request = fixture.request();
    request.pass = Some(issue_pass(&fixture, &issuer));
    fixture.call::<_, ()>(&request).await.unwrap();
}

#[tokio::test]
async fn a_pass_spends_the_issuers_allowance() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let issuer = libp2p::identity::Keypair::generate_ed25519();
    let issuer_id = issuer.public().to_peer_id();
    lend_access(&fixture, &issuer, allowed()).await;

    // The contract reply names the peer that is charged.
    install_contract(&fixture);
    let contract = |pass| GetProviderContractInfo {
        provider: "fixture".into(),
        model: "allowed".into(),
        params: None,
        pass,
    };
    let reply: ProviderContractInfo = fixture
        .call(&contract(Some(issue_pass(&fixture, &issuer))))
        .await
        .unwrap();
    assert_eq!(reply.charged_peer, Some(issuer_id.to_string()));
    let response = fixture
        .router
        .handle_v1(
            fixture.peer,
            ask_request::<ProviderHostActor, _>(fixture.actor, &contract(None)),
        )
        .await;
    assert!(matches!(response, Err(SharingRejection::Denied)));

    // Without a pass the sender is its own authority and has no access.
    let mut request = fixture.request();
    stream_refusal(&fixture, &request).await;
    assert_eq!(fixture.store.reserve_calls.load(Ordering::Relaxed), 0);

    request.pass = Some(issue_pass(&fixture, &issuer));
    fixture.call::<_, ()>(&request).await.unwrap();
    // Callbacks go to the sender, and the sender alone controls the stream.
    let (initial, reply) = fixture.relay(&request).await;
    assert_eq!(initial.seq, Some(0));
    ack(reply);
    let status = fixture
        .call::<_, Option<ProviderStreamStatus>>(&stream_status(&request))
        .await
        .unwrap();
    assert!(status.is_some());

    fixture.backend.finish_stream.notify_one();
    let (terminal, reply) = fixture.relay(&request).await;
    assert!(crate::relay_message_is_terminal(&terminal.message));
    let request_id: Uuid = request.request_id.parse().unwrap();
    {
        let attempts = fixture.store.attempts.lock();
        assert_eq!(attempts.len(), 1);
        let id = attempts[&(key(fixture.host, issuer_id), request_id)];
        assert!(!attempts.contains_key(&(key(fixture.host, fixture.peer), request_id)));
        assert_eq!(
            *fixture.store.settled.lock(),
            [(id, AttemptUsage::Observed(18))]
        );
    }
    ack(reply);
}

#[tokio::test]
async fn revoking_the_issuer_stops_the_host() {
    let mut fixture = StreamFixture::new(StreamEnding::Done).await;
    let issuer = libp2p::identity::Keypair::generate_ed25519();
    let issuer_id = issuer.public().to_peer_id();
    let revision = lend_access(&fixture, &issuer, allowed()).await;

    let mut request = fixture.request();
    request.pass = Some(issue_pass(&fixture, &issuer));
    fixture.call::<_, ()>(&request).await.unwrap();
    let (initial, reply) = fixture.relay(&request).await;
    assert_eq!(initial.seq, Some(0));
    ack(reply);

    fixture
        .store
        .replace_grant(&key(fixture.host, issuer_id), revision, PeerGrant::None)
        .await
        .unwrap();
    let (stopped, reply) = fixture.relay(&request).await;
    let StreamRelayMessage::ProviderError { error } = stopped.message else {
        panic!("expected the stream to stop with an access error");
    };
    assert!(matches!(
        LLMError::from_payload(error),
        LLMError::ProviderResponseError(failure) if failure.code() == Some("mesh_access_denied")
    ));
    ack(reply);

    // Later attempts under the same pass are refused without upstream work.
    let mut again = fixture.request();
    again.pass = request.pass.clone();
    stream_refusal(&fixture, &again).await;
    assert_eq!(fixture.backend.calls.load(Ordering::Relaxed), 1);
}

fn library_config(identity: std::path::PathBuf) -> crate::MeshRuntimeConfig {
    use crate::{LanDiscovery, LanMeshConfig, MeshRuntimeConfig};
    MeshRuntimeConfig {
        enabled: true,
        lan: Some(LanMeshConfig {
            listen: Some("/ip4/127.0.0.1/tcp/0".into()),
            discovery: LanDiscovery::None,
            directory: Default::default(),
        }),
        identity_file: Some(identity),
        iroh_enabled: false,
        iroh_gso: false,
        iroh_dns: None,
        iroh_scopes: vec![],
        request_timeout: Duration::from_secs(3),
        stream_reconnect_grace: Duration::from_secs(3),
        node_name: Some("library-fixture".into()),
        peers: vec![],
        auto_fallback: false,
        access: Default::default(),
    }
}

fn fixture_chat(model: &str) -> MeteredChat {
    MeteredChat {
        request_id: Uuid::now_v7(),
        request: ProviderChatRequest {
            provider: "fixture".into(),
            model: model.into(),
            messages: vec![],
            tools: None,
            params: None,
            item_aware_contract_version: None,
            options: None,
            pass: None,
        },
    }
}

fn fixture_share(backend: Arc<Backend>, host: PeerId) -> crate::provider_share::ProviderShare {
    crate::provider_share::ProviderShare::new(
        backend,
        Arc::new(StaticCatalogBackend::provider_models(
            host.to_string(),
            None,
            "fixture",
            ["allowed".into(), "denied".into()],
        )),
    )
}

#[tokio::test]
async fn provider_shared_from_a_library_node_without_grants() {
    let cache = tempfile::tempdir().unwrap();
    let in_memory = Arc::new(crate::MeshAccessStore::new(
        crate::MeshStateStore::in_memory(),
    ));
    let runtime = crate::bootstrap_mesh_runtime_with_policy(
        &library_config(cache.path().join("identity")),
        in_memory,
    )
    .await
    .unwrap();
    let backend = Arc::new(Backend::default());
    let share = fixture_share(backend.clone(), *runtime.peer_id());
    share.register_on_mesh(&runtime).await;
    let router = runtime.as_mesh_handle().inbound_router();
    let provider = share.provider_host().id();
    // A peer without a grant or a host default is refused, whatever it asks for.
    let peer = PeerId::random();
    for model in ["allowed", "denied"] {
        assert!(matches!(
            router
                .handle_v1(
                    peer,
                    ask_request::<ProviderHostActor, _>(provider, &fixture_chat(model))
                )
                .await,
            Err(crate::mesh_ingress::SharingRejection::Denied)
        ));
    }
    assert!(backend.builds.lock().is_empty(), "no provider was built");
    assert_eq!(backend.calls.load(Ordering::SeqCst), 0, "no upstream call");
}

#[tokio::test]
async fn node_with_a_policy_file() {
    let cache = tempfile::tempdir().unwrap();
    let identity = cache.path().join("identity");
    let host = crate::load_or_generate_keypair(Some(&identity))
        .unwrap()
        .public()
        .to_peer_id();
    let peer = PeerId::random();
    // The grant is already in the node's policy file when it starts.
    {
        let file =
            crate::MeshStateStore::shared(&cache.path().join("identity.mesh_state.json")).unwrap();
        let store = crate::MeshAccessStore::new(file);
        store
            .replace_grant(&key(host, peer), Uuid::nil(), allowed())
            .await
            .unwrap();
    }
    let runtime = crate::bootstrap_mesh_runtime(&library_config(identity))
        .await
        .unwrap();
    assert_eq!(*runtime.peer_id(), host);
    let backend = Arc::new(Backend::default());
    let share = fixture_share(backend.clone(), host);
    share.register_on_mesh(&runtime).await;
    let router = runtime.as_mesh_handle().inbound_router();
    let provider = share.provider_host().id();
    let outside = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        router,
        peer,
        provider,
        &fixture_chat("denied"),
    )
    .await
    .unwrap_err();
    assert_eq!(code(outside), "mesh_access_denied");
    let served = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        router,
        peer,
        provider,
        &fixture_chat("allowed"),
    )
    .await
    .unwrap();
    assert_eq!(served.output.usage.unwrap().input_tokens, 8);
    // A peer the file does not mention has no access.
    assert!(matches!(
        router
            .handle_v1(
                PeerId::random(),
                ask_request::<ProviderHostActor, _>(provider, &fixture_chat("allowed"))
            )
            .await,
        Err(crate::mesh_ingress::SharingRejection::Denied)
    ));
}

/// A host whose Custom grant for `client` lists model `allowed` of `fixture`.
async fn host_with_custom_grant(
    client: PeerId,
) -> (
    Arc<InboundRouter>,
    ActorId,
    Arc<Backend>,
    ActorRef<ProviderHostActor>,
    Arc<Store>,
) {
    let host = PeerId::random();
    let store = Arc::new(Store::default());
    store
        .replace_grant(&key(host, client), Uuid::nil(), allowed())
        .await
        .unwrap();
    let backend = Arc::new(Backend::default());
    let catalog = Arc::new(StaticCatalogBackend::provider_models(
        host.to_string(),
        None,
        "fixture",
        ["allowed".into(), "denied".into()],
    ));
    let router = Arc::new(InboundRouter::new(host, store.clone()));
    let host_actor = ProviderHostActor::spawn(ProviderHostActor::new(backend.clone()));
    let provider_id = ActorId::new_with_peer_id(2, host);
    Arc::new(GuardedProvider {
        backend: backend.clone(),
        catalog,
        store: store.clone(),
    })
    .install(
        &router,
        ActorId::new_with_peer_id(1, host),
        provider_id,
        &host_actor,
    );
    (router, provider_id, backend, host_actor, store)
}

/// A client runtime that keeps its grants in memory and has no policy file.
async fn in_memory_client() -> (crate::MeshRuntimeHandle, tempfile::TempDir) {
    let cache = tempfile::tempdir().unwrap();
    let runtime = crate::bootstrap_mesh_runtime_with_policy(
        &library_config(cache.path().join("identity")),
        Arc::new(crate::MeshAccessStore::new(
            crate::MeshStateStore::in_memory(),
        )),
    )
    .await
    .unwrap();
    (runtime, cache)
}

#[tokio::test]
async fn custom_grant_for_a_provider_only_client() {
    let (client, _cache) = in_memory_client().await;
    let client_peer = *client.peer_id();
    let (router, provider, backend, _host, store) = host_with_custom_grant(client_peer).await;
    let served = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router,
        client_peer,
        provider,
        &fixture_chat("allowed"),
    )
    .await
    .unwrap();
    assert_eq!(served.output.usage.unwrap().input_tokens, 8);
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    // The request was reserved and settled against the grant's quotas.
    assert_eq!(store.reserve_calls.load(Ordering::Relaxed), 1);
    assert_eq!(store.settled.lock().len(), 1);
}

#[tokio::test]
async fn model_outside_a_custom_grant() {
    let (client, _cache) = in_memory_client().await;
    let client_peer = *client.peer_id();
    let (router, provider, backend, _host, _store) = host_with_custom_grant(client_peer).await;
    let refused = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router,
        client_peer,
        provider,
        &fixture_chat("denied"),
    )
    .await
    .unwrap_err();
    assert_eq!(code(refused), "mesh_access_denied");
    assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
}

// Recipes: a name the host resolves before the grant and the quota are asked.

const WEIGHTS: &str = "hf:o/r:m.gguf";

fn custom(provider: &str, models: &[&str]) -> PeerGrant {
    PeerGrant::Custom {
        sessions: false,
        filesystem: false,
        shell: false,
        providers: vec![ProviderGrant {
            provider_id: provider.into(),
            models: ModelSelection::Selected {
                model_ids: models.iter().map(|model| (*model).to_owned()).collect(),
            },
        }],
    }
}

fn recipe_entry(provider: &str, id: &str, resolves_to: &str) -> crate::ProviderCatalogEntry {
    crate::ProviderCatalogEntry {
        provider: provider.into(),
        model: Some(format!("recipe:{id}")),
        label: None,
        family: None,
        quant: None,
        recipe: Some(crate::PeerRecipe {
            title: id.into(),
            status: "production".into(),
            provider_type: provider.into(),
            ready: true,
            fit: "yes".into(),
            support: "supported".into(),
            resolves_to: resolves_to.into(),
            ..Default::default()
        }),
    }
}

/// A recipe host: `fixture/recipe:r` runs [`WEIGHTS`], `fixture/recipe:q` runs
/// other weights, and `other/recipe:r` runs [`WEIGHTS`] on a provider.
async fn recipe_host(
    grant: PeerGrant,
) -> (
    Arc<InboundRouter>,
    PeerId,
    PeerId,
    ActorId,
    ActorId,
    Arc<Backend>,
    Arc<Store>,
    ActorRef<ProviderHostActor>,
) {
    recipe_host_with(
        grant,
        vec![
            recipe_entry("fixture", "r", WEIGHTS),
            recipe_entry("fixture", "q", "hf:o/q:m.gguf"),
            recipe_entry("other", "r", WEIGHTS),
        ],
    )
    .await
}

/// A recipe host whose catalog lists `providers`.
async fn recipe_host_with(
    grant: PeerGrant,
    providers: Vec<crate::ProviderCatalogEntry>,
) -> (
    Arc<InboundRouter>,
    PeerId,
    PeerId,
    ActorId,
    ActorId,
    Arc<Backend>,
    Arc<Store>,
    ActorRef<ProviderHostActor>,
) {
    let host = PeerId::random();
    let peer = PeerId::random();
    let store = Arc::new(Store::default());
    store
        .replace_grant(&key(host, peer), Uuid::nil(), grant)
        .await
        .unwrap();
    let backend = Arc::new(Backend::default());
    let catalog = Arc::new(StaticCatalogBackend::new(ProviderCatalogSnapshot {
        node: crate::ProviderCatalogNodeInfo {
            node_id: host.to_string(),
            node_label: None,
            capabilities: vec![],
        },
        providers,
    }));
    let router = Arc::new(InboundRouter::new(host, store.clone()));
    let host_actor = ProviderHostActor::spawn(ProviderHostActor::new(backend.clone()));
    let (catalog_id, provider_id) = (
        ActorId::new_with_peer_id(1, host),
        ActorId::new_with_peer_id(2, host),
    );
    Arc::new(GuardedProvider {
        backend: backend.clone(),
        catalog,
        store: store.clone(),
    })
    .install(&router, catalog_id, provider_id, &host_actor);
    (
        router,
        host,
        peer,
        catalog_id,
        provider_id,
        backend,
        store,
        host_actor,
    )
}

async fn offered_recipes(grant: PeerGrant) -> Vec<String> {
    let (router, _host, peer, catalog, _provider, _backend, _store, _actor) =
        recipe_host(grant).await;
    let snapshot = ask::<ProviderCatalogActor, _, ProviderCatalogSnapshot, String>(
        &router,
        peer,
        catalog,
        &GetProviderCatalog,
    )
    .await
    .unwrap();
    snapshot
        .providers
        .iter()
        .map(|entry| format!("{}/{}", entry.provider, entry.model.as_deref().unwrap()))
        .collect()
}

#[tokio::test]
async fn recipe_entries_are_offered_by_the_model_they_resolve_to() {
    // Full access sees every recipe.
    assert_eq!(
        offered_recipes(PeerGrant::Full).await,
        ["fixture/recipe:r", "fixture/recipe:q", "other/recipe:r"]
    );
    // A Custom grant that lists the weights covers the recipe that runs them, on that provider.
    assert_eq!(
        offered_recipes(custom("fixture", &[WEIGHTS])).await,
        ["fixture/recipe:r"]
    );
    // Listing only the recipe's id grants nothing.
    assert!(
        offered_recipes(custom("fixture", &["recipe:r", "recipe:q"]))
            .await
            .is_empty()
    );
    // A grant that does not list the provider sees none of its recipes.
    assert!(
        offered_recipes(custom("elsewhere", &[WEIGHTS]))
            .await
            .is_empty()
    );
}

#[test]
fn a_catalog_reply_with_a_recipe_the_grant_does_not_cover_is_not_sent() {
    let reply = |entries: Vec<crate::ProviderCatalogEntry>| {
        rmp_serde::to_vec_named(&ProviderCatalogSnapshot {
            node: crate::ProviderCatalogNodeInfo {
                node_id: "n".into(),
                node_label: None,
                capabilities: vec![],
            },
            providers: entries,
        })
        .unwrap()
    };
    let one = reply(vec![recipe_entry("fixture", "r", WEIGHTS)]);
    assert!(catalog_reply_allowed(&one, &custom("fixture", &[WEIGHTS])));
    assert!(!catalog_reply_allowed(
        &one,
        &custom("fixture", &["recipe:r"])
    ));
    assert!(!catalog_reply_allowed(&one, &custom("other", &[WEIGHTS])));
    assert!(catalog_reply_allowed(&one, &PeerGrant::Full));
}

fn recipe_chat(model: &str, params: Option<Value>) -> MeteredChat {
    let mut chat = fixture_chat(model);
    chat.request.params = params;
    chat
}

#[tokio::test]
async fn a_recipe_chat_is_judged_and_counted_by_the_model_it_resolves_to() {
    let (router, _host, peer, _catalog, provider, backend, store, _actor) =
        recipe_host(custom("fixture", &[WEIGHTS])).await;
    let chat = recipe_chat("recipe:r", Some(serde_json::json!({"temperature": 0.5})));
    ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router, peer, provider, &chat,
    )
    .await
    .unwrap();
    // The quota and the build both saw the resolved model, never the recipe id.
    assert_eq!(
        *store.reserved.lock(),
        [("fixture".to_owned(), WEIGHTS.to_owned())]
    );
    let builds = backend.builds.lock();
    assert_eq!(builds[0].model, WEIGHTS);
    // The recipe's options with the request's own over them, and no host defaults.
    assert_eq!(
        builds[0].params,
        Some(serde_json::json!({
            "n_ctx": 65536,
            "temperature": 0.5,
        }))
    );
}

#[tokio::test]
async fn a_recipe_chat_is_refused_when_the_grant_lists_only_its_id_or_not_its_provider() {
    for (grant, model) in [
        (custom("fixture", &["recipe:r"]), "recipe:r"),
        (custom("fixture", &["hf:o/q:m.gguf"]), "recipe:r"),
        // Nor is it told which variants the recipe has.
        (custom("fixture", &["hf:o/q:m.gguf"]), "recipe:r@nope"),
        (custom("other", &[WEIGHTS]), "recipe:r"),
    ] {
        let (router, _host, peer, _catalog, provider, backend, store, _actor) =
            recipe_host(grant).await;
        let refused = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
            &router,
            peer,
            provider,
            &recipe_chat(model, None),
        )
        .await
        .unwrap_err();
        assert_eq!(code(refused), "mesh_access_denied");
        assert!(backend.builds.lock().is_empty(), "nothing was built");
        assert!(store.attempts.lock().is_empty());
    }
}

#[tokio::test]
async fn a_recipe_that_does_not_resolve_tells_only_a_sender_that_reaches_the_provider() {
    let (router, _host, peer, _catalog, provider, backend, _store, _actor) =
        recipe_host(custom("fixture", &[WEIGHTS])).await;
    let error = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router,
        peer,
        provider,
        &recipe_chat("recipe:gone", None),
    )
    .await
    .unwrap_err();
    assert_eq!(code(error), "recipe_unknown");

    let (router, _host, peer, _catalog, provider, outsider_backend, _store, _actor) =
        recipe_host(custom("elsewhere", &[WEIGHTS])).await;
    let error = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router,
        peer,
        provider,
        &recipe_chat("recipe:gone", None),
    )
    .await
    .unwrap_err();
    assert_eq!(code(error), "mesh_access_denied");
    assert!(backend.builds.lock().is_empty());
    // For a sender outside the provider nothing is resolved, so nothing is looked up or loaded.
    assert!(outsider_backend.resolved.lock().is_empty());
    assert!(outsider_backend.builds.lock().is_empty());
}

/// The grant is judged by what the recipe runs now, not by a catalog that describes an earlier
/// model or, while it is rebuilt, nothing.
#[tokio::test]
async fn why_a_recipe_does_not_resolve_is_told_by_the_model_it_runs_now() {
    let stale = vec![recipe_entry("fixture", "moved", WEIGHTS)];
    for (catalog, grant, expected) in [
        (stale.clone(), WEIGHTS, "mesh_access_denied"),
        (vec![], WEIGHTS, "mesh_access_denied"),
        (stale, "hf:o/new:m.gguf", "recipe_not_downloaded"),
    ] {
        let (router, _host, peer, _catalog, provider, _backend, _store, _actor) =
            recipe_host_with(custom("fixture", &[grant]), catalog).await;
        let error = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
            &router,
            peer,
            provider,
            &recipe_chat("recipe:moved", None),
        )
        .await
        .unwrap_err();
        assert_eq!(code(error), expected, "grant for {grant}");
    }
}

/// A catalog that lists its models once and is empty from then on.
struct EmptiedCatalog(Mutex<Option<ProviderCatalogSnapshot>>);

impl ProviderCatalogBackend for EmptiedCatalog {
    fn snapshot(&self) -> ProviderCatalogSnapshot {
        self.0.lock().take().unwrap_or(ProviderCatalogSnapshot {
            node: crate::ProviderCatalogNodeInfo {
                node_id: String::new(),
                node_label: None,
                capabilities: vec![],
            },
            providers: vec![],
        })
    }
}

/// The catalog admits a request; a model that is no longer listed does not end it.
#[tokio::test]
async fn a_running_request_survives_its_model_leaving_the_catalog() {
    let (host, peer) = (PeerId::random(), PeerId::random());
    let store = Arc::new(Store::default());
    store
        .replace_grant(&key(host, peer), Uuid::nil(), custom("fixture", &[WEIGHTS]))
        .await
        .unwrap();
    let mut listed = EmptiedCatalog(Mutex::new(None)).snapshot();
    listed.providers = vec![recipe_entry("fixture", "r", WEIGHTS)];
    let router = Arc::new(InboundRouter::new(host, store.clone()));
    let backend = Arc::new(Backend::default());
    let actor = ProviderHostActor::spawn(ProviderHostActor::new(backend.clone()));
    let provider = ActorId::new_with_peer_id(2, host);
    Arc::new(GuardedProvider {
        backend,
        catalog: Arc::new(EmptiedCatalog(Mutex::new(Some(listed)))),
        store: store.clone(),
    })
    .install(
        &router,
        ActorId::new_with_peer_id(1, host),
        provider,
        &actor,
    );
    let chat = || recipe_chat("recipe:r", None);
    ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router,
        peer,
        provider,
        &chat(),
    )
    .await
    .expect("the reply is delivered");
    assert_eq!(store.settled.lock().len(), 1);
    // A new request is not admitted.
    let refused = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router,
        peer,
        provider,
        &chat(),
    )
    .await
    .unwrap_err();
    assert_eq!(code(refused), "mesh_access_denied");
}

#[tokio::test]
async fn a_recipe_contract_request_resolves_before_it_is_checked() {
    let (router, _host, peer, _catalog, provider, backend, _store, _actor) =
        recipe_host(custom("fixture", &[WEIGHTS])).await;
    let contract = |model: &str| GetProviderContractInfo {
        provider: "fixture".into(),
        model: model.into(),
        params: None,
        pass: None,
    };
    ask::<ProviderHostActor, _, ProviderContractInfo, RemoteProviderHostError>(
        &router,
        peer,
        provider,
        &contract("recipe:r"),
    )
    .await
    .unwrap();
    assert_eq!(backend.builds.lock()[0].model, WEIGHTS);
    // A name that is nobody's is refused.
    let refused = ask::<ProviderHostActor, _, ProviderContractInfo, RemoteProviderHostError>(
        &router,
        peer,
        provider,
        &contract("recipe:q"),
    )
    .await
    .unwrap_err();
    assert_eq!(code(refused), "mesh_access_denied");
}

#[tokio::test]
async fn a_model_pass_is_verified_for_the_name_the_sender_gave() {
    let (router, host, peer, _catalog, provider, backend, store, _actor) =
        recipe_host(PeerGrant::None).await;
    let issuer = libp2p::identity::Keypair::generate_ed25519();
    store
        .replace_grant(
            &key(host, issuer.public().to_peer_id()),
            Uuid::nil(),
            custom("fixture", &[WEIGHTS]),
        )
        .await
        .unwrap();
    let pass = |model: &str| {
        ModelPass::issue_now(
            &issuer,
            crate::model_pass::ModelPassClaim {
                audience: &peer.to_string(),
                model_node: &host.to_string(),
                provider: "fixture",
                model,
                session_id: "fixture-session",
            },
        )
        .unwrap()
    };
    // A pass for the weights does not admit the recipe that runs them.
    let mut chat = recipe_chat("recipe:r", None);
    chat.request.pass = Some(pass(WEIGHTS));
    assert!(matches!(
        router
            .handle_v1(peer, ask_request::<ProviderHostActor, _>(provider, &chat))
            .await,
        Err(SharingRejection::Denied)
    ));
    assert!(backend.builds.lock().is_empty());
    // A pass that names the recipe is charged to the issuer for the weights.
    chat.request.pass = Some(pass("recipe:r"));
    ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router, peer, provider, &chat,
    )
    .await
    .unwrap();
    assert_eq!(
        *store.reserved.lock(),
        [("fixture".to_owned(), WEIGHTS.to_owned())]
    );
    assert_eq!(backend.builds.lock()[0].model, WEIGHTS);
}

#[tokio::test]
async fn the_weights_of_a_recipe_are_not_shared_by_name() {
    // A recipe whose files are missing still lists the model it resolves to; that does not
    // make the weights a shared model, since building them would download them.
    // Nor does a ready one: its offer may be stale, and only a request for the recipe has
    // its files checked.
    let ready = recipe_entry("fixture", "r", WEIGHTS);
    let mut missing = ready.clone();
    missing.recipe.as_mut().unwrap().ready = false;
    for (grant, entry) in [
        (PeerGrant::Full, &missing),
        (custom("fixture", &[WEIGHTS]), &missing),
        (PeerGrant::Full, &ready),
        (custom("fixture", &[WEIGHTS]), &ready),
    ] {
        let (router, _host, peer, _catalog, provider, backend, store, _actor) =
            recipe_host_with(grant, vec![entry.clone()]).await;
        let refused = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
            &router,
            peer,
            provider,
            &recipe_chat(WEIGHTS, None),
        )
        .await
        .unwrap_err();
        assert_eq!(code(refused), "mesh_access_denied");
        assert!(backend.builds.lock().is_empty(), "nothing was built");
        assert!(store.reserved.lock().is_empty());
    }
    // Ready, the recipe itself runs them under a grant that covers them.
    let (router, _host, peer, _catalog, provider, backend, _store, _actor) =
        recipe_host(custom("fixture", &[WEIGHTS])).await;
    ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router,
        peer,
        provider,
        &recipe_chat("recipe:r", None),
    )
    .await
    .unwrap();
    assert_eq!(backend.builds.lock()[0].model, WEIGHTS);
}

#[tokio::test]
async fn a_recipe_id_is_not_a_model_a_full_grant_reaches_by_name() {
    // A backend that does not resolve `recipe:q` would run it by name; the catalog's recipe
    // entry does not make that id a shared model.
    let (router, _host, peer, _catalog, provider, backend, _store, _actor) =
        recipe_host(PeerGrant::Full).await;
    let refused = ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
        &router,
        peer,
        provider,
        &recipe_chat("recipe:q", None),
    )
    .await
    .unwrap_err();
    assert_eq!(code(refused), "mesh_access_denied");
    assert!(backend.builds.lock().is_empty());
}

#[tokio::test]
async fn a_recipe_stream_is_judged_and_counted_by_the_model_it_resolves_to() {
    let fixture = StreamFixture::new(StreamEnding::Done).await;
    let mut request = fixture.request();
    request.model = "recipe:r".into();
    fixture.call::<_, ()>(&request).await.unwrap();
    assert_eq!(
        *fixture.store.reserved.lock(),
        [("fixture".to_owned(), WEIGHTS.to_owned())]
    );
    assert_eq!(fixture.backend.builds.lock()[0].model, WEIGHTS);

    // Narrowed to the recipe's id alone, the sender is refused before anything is built.
    let binding = key(fixture.host, fixture.peer);
    let revision = fixture.store.grant(&binding).await.unwrap().revision;
    fixture
        .store
        .replace_grant(&binding, revision, custom("fixture", &["recipe:r"]))
        .await
        .unwrap();
    let mut again = fixture.request();
    again.model = "recipe:r".into();
    assert_eq!(
        code(fixture.call::<_, ()>(&again).await.unwrap_err()),
        "mesh_access_denied"
    );
    assert_eq!(fixture.backend.builds.lock().len(), 1);
}

/// A pass names the recipe, so it covers what the recipe runs when the request arrives, within
/// the issuer's grant and quotas.
#[tokio::test]
async fn a_pass_for_a_recipe_follows_an_edit_of_the_recipe_within_the_issuers_grant() {
    const EDITED: &str = "hf:o/q:m.gguf";
    let (router, host, peer, _catalog, provider, backend, store, _actor) =
        recipe_host(PeerGrant::None).await;
    let issuer = libp2p::identity::Keypair::generate_ed25519();
    let issuer_key = key(host, issuer.public().to_peer_id());
    let granted = store
        .replace_grant(&issuer_key, Uuid::nil(), custom("fixture", &[WEIGHTS]))
        .await
        .unwrap();
    let pass = ModelPass::issue_now(
        &issuer,
        crate::model_pass::ModelPassClaim {
            audience: &peer.to_string(),
            model_node: &host.to_string(),
            provider: "fixture",
            model: "recipe:r",
            session_id: "fixture-session",
        },
    )
    .unwrap();
    let send = || async {
        let mut chat = recipe_chat("recipe:r", None);
        chat.request.pass = Some(pass.clone());
        ask::<ProviderHostActor, _, ProviderChatResponse, RemoteProviderHostError>(
            &router, peer, provider, &chat,
        )
        .await
    };
    send().await.expect("the recipe the pass was signed for");

    *backend.retargeted.lock() = Some(EDITED.into());
    assert_eq!(
        code(send().await.unwrap_err()),
        "mesh_access_denied",
        "the issuer's grant does not cover the new weights"
    );
    assert_eq!(backend.builds.lock().len(), 1);

    store
        .replace_grant(
            &issuer_key,
            granted.revision,
            custom("fixture", &[WEIGHTS, EDITED]),
        )
        .await
        .unwrap();
    send().await.expect("the same pass, within the new grant");
    assert_eq!(
        *store.reserved.lock(),
        [WEIGHTS, EDITED].map(|model| ("fixture".to_owned(), model.to_owned())),
        "each request is counted against the weights it ran"
    );
}
