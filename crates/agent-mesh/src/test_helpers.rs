//! Shared test fixtures for remote feature tests.
//!
//! All fixtures follow the project convention:
//!
//! ```rust,ignore
//! let f = SomeFixture::new().await;
//! // use f.field, f.method(), ...
//! ```
//!
//! Mesh-dependent fixtures share a single `OnceCell<MeshHandle>` — kameo
//! allows only one global `ActorSwarm` per process, but one mesh is sufficient
//! because actors registered under distinct DHT names simulate separate nodes.

#[cfg(test)]
use crate::mesh_provider::SessionProviderMeshExt as _;
/// Test seam: puts a mesh on a session actor's provider, as the handle does
/// with its mesh. (An extension trait: the actor is a kernel type.)
#[cfg(test)]
pub(crate) trait SessionActorMeshExt: Sized {
    fn with_mesh(self, mesh: Option<crate::MeshHandle>) -> Self;
}

#[cfg(test)]
impl SessionActorMeshExt for querymt_agent_kernel::agent::session_actor::SessionActor {
    fn with_mesh(self, mesh: Option<crate::MeshHandle>) -> Self {
        if mesh.is_some() {
            self.config.provider.set_mesh(mesh);
        }
        self
    }
}

/// Test seam: `session` is running a turn started by `peer`, as after its
/// prompt arrived over the mesh.
#[cfg(any(test, feature = "test-support"))]
pub(crate) async fn seed_peer_run(
    session: &querymt_agent_kernel::agent::local_session::LocalSession,
    run_id: querymt_agent_core::model::TurnId,
    peer: std::sync::Arc<crate::peer_turn::PeerTurn>,
) {
    session
        .seed_run(
            run_id,
            querymt_agent_kernel::agent::session_actor::TurnAuthority::External(peer),
        )
        .await;
}

/// Test seam for fixtures that simulate several nodes on one mesh: the session
/// is running a turn that this node itself started as a peer (the loopback
/// peer, with the mesh's grant). A peer reaches a session's pending
/// interactions only while its own turn runs, so a fixture seeds this run and
/// registers its interactions under the returned run id.
#[cfg(any(test, feature = "test-support"))]
pub async fn seed_loopback_peer_run(
    actor: &kameo::actor::ActorRef<querymt_agent_kernel::agent::session_actor::SessionActor>,
    context: &std::sync::Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
    mesh: &querymt_remote::MeshHandle,
) -> String {
    use crate::peer_turn::PeerTurn;
    use querymt_remote::{NodeId, peer_access::PeerGrantKey};
    let me = NodeId::from_peer_id(*mesh.peer_id());
    let store: std::sync::Arc<dyn querymt_remote::peer_access::GrantStore> =
        mesh.quota_store().clone();
    let peer = PeerTurn::test_peer(
        PeerGrantKey {
            host: me.clone(),
            peer: me,
        },
        querymt_remote::peer_access::PeerGrant::Full,
        store,
    );
    let run_id = querymt_agent_core::model::TurnId::new();
    let id = run_id.to_string();
    // The seed does not read the session id; the actor alone names the session.
    let session = querymt_agent_kernel::agent::local_session::LocalSession::new(
        String::new(),
        actor.clone(),
        context.clone(),
    );
    seed_peer_run(&session, run_id, peer).await;
    id
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
/// For a registry that no runtime handle owns (a node manager fixture): serves
/// the local sessions of `registry`, now and later, on `mesh`, as the mesh
/// extension of a handle does. A handle sets its mesh through its extension.
pub fn set_registry_mesh(
    registry: &mut querymt_agent_kernel::agent::session_registry::SessionRegistry,
    mesh: Option<crate::MeshHandle>,
) {
    use querymt_agent_kernel::extension::SessionObserver;
    let exports = std::sync::Arc::new(crate::session_exports::ExportedSessions::default());
    exports.lock().set_mesh(mesh);
    for session in registry.local_sessions() {
        exports.session_registered(session);
    }
    registry.observers().extend(&[exports]);
}

pub mod fixtures {
    use crate::NodeId;
    use crate::mesh::MeshHandle;
    use crate::node_manager::RemoteNodeManager;
    use kameo::actor::{ActorRef, Spawn};
    use querymt::LLMParams;
    use querymt::LLMProvider;
    use querymt::chat::{ChatOutput, FinishReason, StreamChunk};
    use querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
    use querymt::embedding::EmbeddingProvider;
    use querymt::error::LLMError;
    use querymt::plugin::host::PluginRegistry;
    use querymt_agent_kernel::agent::agent_config::KernelContext;
    use querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder;
    use querymt_agent_kernel::agent::session_registry::SessionRegistry;
    use querymt_agent_kernel::session::sqlite_storage::SqliteStorage;
    use querymt_remote::ProviderHostActor;
    use std::path::PathBuf;
    use std::sync::{Arc, OnceLock};
    use tempfile::TempDir;
    use tokio::sync::{Mutex, OnceCell};

    // ── Persistent runtime that owns the swarm event loop ────────────────────
    //
    // `#[tokio::test]` creates a *per-test* runtime.  `bootstrap_mesh` spawns
    // the libp2p swarm event-loop task with `tokio::spawn`, binding it to
    // whichever runtime calls it first.  When that test finishes its runtime
    // is shut down, killing the swarm task.  Every subsequent test that touches
    // `ActorSwarm::get()` then finds a dead `mpsc::Sender` and panics:
    //
    //   "the swarm should never stop running: SendError { .. }"
    //
    // Fix: bootstrap the mesh on a dedicated `tokio::Runtime` that lives for
    // the entire process lifetime.  All swarm I/O (the event-loop task and the
    // libp2p TCP listener) runs on this runtime; the `MeshHandle` returned is
    // just a cheaply-cloneable capability object whose channel sender is
    // `Send + 'static` and works from any runtime context.

    static MESH_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

    fn mesh_runtime() -> &'static tokio::runtime::Runtime {
        MESH_RUNTIME.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("test-mesh-rt")
                .build()
                .expect("create persistent mesh runtime")
        })
    }

    // ── Single shared mesh ────────────────────────────────────────────────────

    static TEST_MESH: OnceCell<querymt_remote::MeshRuntimeHandle> = OnceCell::const_new();
    static TEST_CONFIG_DIR: OnceLock<PathBuf> = OnceLock::new();

    pub(super) fn ensure_remote_test_config_dir() -> &'static PathBuf {
        TEST_CONFIG_DIR.get_or_init(|| {
            let config_dir = tempfile::tempdir()
                .expect("failed to create temp dir for remote test config")
                .keep();
            // Route remote test state away from ~/.qmt.
            unsafe {
                std::env::set_var("QMT_CONFIG_DIR", &config_dir);
            }
            config_dir
        })
    }

    /// Build a minimal `KernelContext` suitable for unit tests that don't need LLM calls.
    ///
    /// Returns `(Arc<KernelContext>, TempDir)` — the `TempDir` must be kept alive for
    /// the duration of the test.
    pub async fn test_agent_config() -> (Arc<KernelContext>, TempDir) {
        use querymt_agent_kernel::test_utils::{
            MockLlmProvider, SharedLlmProvider, TestProviderFactory, mock_plugin_registry,
        };
        let mut provider = MockLlmProvider::new();
        provider.expect_chat_with_tools().returning(|_, _| {
            Ok(
                querymt_agent_kernel::test_utils::MockChatResponse::text_only(
                    "scheduled fixture reply",
                )
                .into(),
            )
        });
        let provider = Arc::new(Mutex::new(provider));
        let factory = Arc::new(TestProviderFactory::new(SharedLlmProvider {
            inner: provider,
            tools: vec![].into_boxed_slice(),
        }));
        let (registry, temp_dir) = mock_plugin_registry(factory).expect("create plugin registry");
        let plugin_registry = Arc::new(registry);

        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("create sqlite storage"),
        );
        let llm = LLMParams::new().provider("mock").model("mock");

        let builder = AgentConfigBuilder::new(plugin_registry, storage.clone(), llm);
        let config = Arc::new(builder.build());
        (config, temp_dir)
    }

    pub fn random_node_id() -> String {
        NodeId::from_peer_id(
            libp2p::identity::Keypair::generate_ed25519()
                .public()
                .to_peer_id(),
        )
        .to_string()
    }

    /// The test mesh if a test already started it.
    pub fn existing_test_mesh() -> Option<&'static MeshHandle> {
        TEST_MESH.get().map(|runtime| runtime.as_mesh_handle())
    }

    /// Return the process-wide test mesh, bootstrapping it on first call.
    ///
    /// All tests share the same `MeshHandle`. Use unique DHT names per test
    /// (e.g. via `uuid::Uuid::now_v7()`) to prevent cross-test interference.
    ///
    /// The mesh swarm event loop is pinned to a dedicated long-lived runtime
    /// (`MESH_RUNTIME`) so it survives the teardown of individual per-test
    /// runtimes created by `#[tokio::test]`.
    pub async fn get_test_mesh() -> &'static MeshHandle {
        TEST_MESH
            .get_or_init(|| async {
                // Run bootstrap_mesh on the persistent runtime so the swarm
                // event-loop task is owned by a runtime that never shuts down.
                mesh_runtime()
                    .spawn(async {
                        // Ensure remote tests write config-backed state to an
                        // isolated location instead of ~/.qmt.
                        let _ = ensure_remote_test_config_dir();

                        // Use a temp directory for the identity file so tests
                        // don't pollute ~/.qmt/mesh_identity.key and each test
                        // suite run gets a fresh PeerId (no stale Kademlia state).
                        let identity_dir = tempfile::tempdir()
                            .expect("failed to create temp dir for test identity");
                        let identity_path = identity_dir.path().join("test_identity.key");

                        let cfg = querymt_remote::MeshRuntimeConfig {
                            enabled: true,
                            lan: Some(querymt_remote::LanMeshConfig {
                                listen: Some("/ip4/127.0.0.1/tcp/0".to_string()),
                                discovery: querymt_remote::LanDiscovery::None,
                                directory:
                                    querymt_remote::mesh_runtime_config::DirectoryMode::default(),
                            }),
                            // Admission tests need identity-scoped invite and membership stores.
                            iroh_enabled: true,
                            iroh_gso: false,
                            iroh_dns: None,
                            iroh_scopes: Vec::new(),
                            identity_file: Some(identity_path),
                            request_timeout: std::time::Duration::from_secs(300),
                            stream_reconnect_grace: std::time::Duration::from_secs(120),
                            node_name: None,
                            peers: vec![],
                            auto_fallback: false,
                            access: querymt_remote::peer_access::MeshAccessConfig {
                                lan: querymt_remote::peer_access::PeerGrant::Full,
                                ..Default::default()
                            },
                        };
                        // Leak the tempdir so it lives for the entire process
                        // (the test mesh is a process-global singleton).
                        std::mem::forget(identity_dir);
                        let runtime = querymt_remote::bootstrap_mesh_runtime_with_policy(
                            &cfg,
                            std::sync::Arc::new(querymt_remote::MeshAccessStore::new(
                                querymt_remote::MeshStateStore::in_memory(),
                            )),
                        )
                        .await
                        .expect("test mesh bootstrap failed");
                        // The fixtures deliver in-process requests through the
                        // inbound router as this node's own peer, with Full access.
                        let mesh = runtime.as_mesh_handle();
                        let node = NodeId::from_peer_id(*mesh.peer_id());
                        mesh.quota_store()
                            .replace_grant(
                                &querymt_remote::peer_access::PeerGrantKey {
                                    host: node.clone(),
                                    peer: node,
                                },
                                uuid::Uuid::nil(),
                                querymt_remote::peer_access::PeerGrant::Full,
                            )
                            .await
                            .expect("grant the test mesh to itself");
                        runtime
                    })
                    .await
                    .expect("mesh bootstrap task panicked")
            })
            .await
            .as_mesh_handle()
    }

    /// Ask an actor of this process the way a peer would: as the sharing
    /// protocol delivers it, through the mesh's inbound router, as this node's
    /// own peer (which `get_test_mesh` grants Full access). The actor's routes
    /// must be registered on the router.
    pub async fn ask_through_router<A, M>(
        mesh: &MeshHandle,
        actor_ref: &kameo::actor::RemoteActorRef<A>,
        msg: &M,
        timeout: std::time::Duration,
    ) -> Result<
        <A::Reply as kameo::reply::Reply>::Ok,
        querymt_remote::request_timeout::SharingAskError<<A::Reply as kameo::reply::Reply>::Error>,
    >
    where
        A: kameo::Actor
            + kameo::message::Message<M>
            + kameo::remote::RemoteActor
            + kameo::remote::RemoteMessage<M>,
        M: serde::Serialize + Send + Sync + 'static,
        <A::Reply as kameo::reply::Reply>::Ok: serde::de::DeserializeOwned,
        <A::Reply as kameo::reply::Reply>::Error:
            serde::de::DeserializeOwned + std::fmt::Debug + std::fmt::Display,
    {
        use kameo::error::RemoteSendError;
        use kameo::remote::messaging::{SwarmRequest, SwarmResponse};
        use querymt_remote::mesh_ingress::{MeshIngress, SharingCallError};
        use querymt_remote::request_timeout::SharingAskError;

        let actor_id = actor_ref.id();
        let request = SwarmRequest::Ask {
            actor_id,
            actor_remote_id: <A as kameo::remote::RemoteActor>::REMOTE_ID.into(),
            message_remote_id: <A as kameo::remote::RemoteMessage<M>>::REMOTE_ID.into(),
            payload: rmp_serde::to_vec_named(msg).expect("serialize test request"),
            mailbox_timeout: Some(timeout),
            reply_timeout: Some(timeout),
            immediate: false,
        };
        let response = mesh
            .inbound_router()
            .handle_v1(*mesh.peer_id(), request)
            .await
            .map_err(|rejection| SharingAskError::from(SharingCallError::Rejected(rejection)))?;
        match response {
            SwarmResponse::Ask(Ok(bytes)) => {
                rmp_serde::from_slice(&bytes).map_err(|_| SharingCallError::UnexpectedReply.into())
            }
            SwarmResponse::Ask(Err(RemoteSendError::HandlerError(bytes))) => {
                let error = rmp_serde::from_slice(&bytes)
                    .map_err(|error| RemoteSendError::DeserializeHandlerError(error.to_string()))?;
                Err(RemoteSendError::HandlerError(error).into())
            }
            SwarmResponse::Ask(Err(error)) => Err(error
                .map_err(|_| unreachable!("handler error handled above"))
                .into()),
            _ => Err(SharingCallError::UnexpectedReply.into()),
        }
    }

    /// Give a remote session reference the test mesh to send on.
    pub async fn with_test_mesh(
        reference: std::sync::Arc<crate::RemoteSession>,
    ) -> std::sync::Arc<crate::RemoteSession> {
        let mut remote = std::sync::Arc::unwrap_or_clone(reference);
        remote.mesh = Some(Arc::new(get_test_mesh().await.clone()));
        std::sync::Arc::new(remote)
    }

    /// Serve a node manager of this process through the mesh's inbound router,
    /// as an exported one is, so that requests over the sharing protocol reach it.
    pub fn route_node_manager(mesh: &MeshHandle, actor: &ActorRef<RemoteNodeManager>) {
        RemoteNodeManager::register_guarded_discovery(
            mesh.inbound_router(),
            mesh.quota_store().clone(),
            actor,
        );
    }

    /// Serves `manager` through `router` with the guarded discovery routes, as
    /// an exported node manager is.
    pub fn register_guarded_discovery(
        router: &querymt_remote::mesh_ingress::InboundRouter,
        store: Arc<dyn querymt_remote::peer_access::GrantStore>,
        manager: &ActorRef<RemoteNodeManager>,
    ) {
        RemoteNodeManager::register_guarded_discovery(router, store, manager);
    }

    /// The gateways the fixtures made, by session actor: a fixture gateway
    /// lives as long as the process, as the mesh's registrations of a test do.
    static GATEWAYS: std::sync::Mutex<
        Vec<(
            kameo::actor::ActorId,
            ActorRef<crate::session_gateway::SessionGateway>,
            querymt_agent_kernel::agent::local_session::WeakLocalSession,
        )>,
    > = std::sync::Mutex::new(Vec::new());

    /// The gateway of the session `session_id` served by `actor`, made on first
    /// use and reused after. It has no routes until a fixture registers some.
    fn fixture_gateway(
        actor: &ActorRef<querymt_agent_kernel::agent::session_actor::SessionActor>,
        context: &Arc<KernelContext>,
        session_id: &str,
        events: Option<std::sync::Arc<querymt_agent_services::event_fanout::EventFanout>>,
    ) -> (
        ActorRef<crate::session_gateway::SessionGateway>,
        querymt_agent_kernel::agent::local_session::WeakLocalSession,
    ) {
        let mut gateways = GATEWAYS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, gateway, session)) = gateways
            .iter()
            .find(|(id, gateway, _)| *id == actor.id() && gateway.is_alive())
        {
            // The fanout is fixed when the gateway is made: a fixture that asks
            // for events after the session was served without them would get a
            // gateway that refuses every subscription.
            assert!(
                events.is_none()
                    || session
                        .upgrade()
                        .is_some_and(|session| session.events().is_some()),
                "session {session_id} was first served without an event fanout; \
                 serve it with its events first"
            );
            return (gateway.clone(), session.clone());
        }
        let session = match events {
            Some(events) => querymt_agent_kernel::agent::local_session::LocalSession::with_events(
                session_id,
                actor.clone(),
                context.clone(),
                events,
            ),
            None => querymt_agent_kernel::agent::local_session::LocalSession::new(
                session_id,
                actor.clone(),
                context.clone(),
            ),
        };
        let weak = session.downgrade();
        let gateway = crate::session_gateway::SessionGateway::spawn_unrouted(&weak);
        gateways.push((actor.id(), gateway.clone(), weak.clone()));
        (gateway, weak)
    }

    /// Serves the session `session_id` of `actor` on `mesh` the way the mesh
    /// extension does: through a gateway with every session route registered.
    /// Returns the gateway, whose id a peer addresses. Serving the same actor
    /// again returns the same gateway.
    pub fn serve_session(
        mesh: &MeshHandle,
        actor: &ActorRef<querymt_agent_kernel::agent::session_actor::SessionActor>,
        context: &Arc<KernelContext>,
        session_id: &str,
    ) -> ActorRef<crate::session_gateway::SessionGateway> {
        serve_session_with_events(mesh, actor, context, session_id, None)
    }

    /// [`serve_session`] for a session whose events a peer can subscribe to:
    /// `events` is the fanout the session's actor publishes on (its config's
    /// event sink). It takes effect when the gateway is made.
    pub fn serve_session_with_events(
        mesh: &MeshHandle,
        actor: &ActorRef<querymt_agent_kernel::agent::session_actor::SessionActor>,
        context: &Arc<KernelContext>,
        session_id: &str,
        events: Option<std::sync::Arc<querymt_agent_services::event_fanout::EventFanout>>,
    ) -> ActorRef<crate::session_gateway::SessionGateway> {
        let (gateway, session) = fixture_gateway(actor, context, session_id, events);
        // A fixture may have registered only some routes (the history or the
        // file proxy): the full set is known by a route only it registers.
        let mode = <crate::session_gateway::SessionGateway as kameo::remote::RemoteMessage<
            crate::wire::GetMode,
        >>::REMOTE_ID;
        if !mesh
            .inbound_router()
            .registered_messages(gateway.id())
            .iter()
            .any(|(message, _)| *message == mode)
        {
            crate::session_gateway::register_session_routes(
                mesh,
                crate::session_gateway::SessionScope {
                    gateway: &gateway,
                    session: &session,
                },
            );
        }
        gateway
    }

    /// A reference to the session of `actor` as a peer holds it: served through
    /// a gateway on the test mesh, whose events are published on `events`.
    pub async fn remote_session_over_test_mesh(
        actor: &ActorRef<querymt_agent_kernel::agent::session_actor::SessionActor>,
        session_id: &str,
        context: &Arc<KernelContext>,
        events: std::sync::Arc<querymt_agent_services::event_fanout::EventFanout>,
    ) -> std::sync::Arc<crate::RemoteSession> {
        let mesh = get_test_mesh().await;
        let actor_ref = serve_session_with_events(mesh, actor, context, session_id, Some(events))
            .into_remote_ref()
            .await;
        std::sync::Arc::new(crate::actor_ref::RemoteSession {
            actor_ref,
            peer_label: "test".to_string(),
            remote_node_id: None,
            mesh: Some(std::sync::Arc::new(mesh.clone())),
            session_id: session_id.to_string(),
        })
    }

    /// The id of the gateway that serves `actor`, which a request addresses.
    ///
    /// # Panics
    ///
    /// When no fixture served `actor`.
    pub fn gateway_id(
        actor: &ActorRef<querymt_agent_kernel::agent::session_actor::SessionActor>,
    ) -> kameo::actor::ActorId {
        gateway_of(actor).id()
    }

    /// The gateway that a fixture made for `actor`.
    ///
    /// # Panics
    ///
    /// When no fixture served `actor`.
    pub fn gateway_of(
        actor: &ActorRef<querymt_agent_kernel::agent::session_actor::SessionActor>,
    ) -> ActorRef<crate::session_gateway::SessionGateway> {
        GATEWAYS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(id, gateway, _)| *id == actor.id() && gateway.is_alive())
            .map(|(_, gateway, _)| gateway.clone())
            .expect("a fixture serves this session actor through a gateway")
    }

    /// A remote reference to the gateway that serves `actor` (a fixture served it).
    pub async fn gateway_ref(
        actor: &ActorRef<querymt_agent_kernel::agent::session_actor::SessionActor>,
    ) -> kameo::actor::RemoteActorRef<crate::session_gateway::SessionGateway> {
        gateway_of(actor).into_remote_ref().await
    }

    /// A remote reference to the gateway that serves `actor` on the test mesh.
    pub async fn served_ref(
        actor: &ActorRef<querymt_agent_kernel::agent::session_actor::SessionActor>,
        context: &Arc<KernelContext>,
        session_id: &str,
    ) -> kameo::actor::RemoteActorRef<crate::session_gateway::SessionGateway> {
        let mesh = get_test_mesh().await;
        serve_session(mesh, actor, context, session_id)
            .into_remote_ref()
            .await
    }

    /// Serves the history reads of one session through `router`. Returns the
    /// session's gateway.
    pub fn register_session_history(
        router: &querymt_remote::mesh_ingress::InboundRouter,
        actor: &ActorRef<querymt_agent_kernel::agent::session_actor::SessionActor>,
        context: &Arc<KernelContext>,
        session_id: &str,
    ) -> ActorRef<crate::session_gateway::SessionGateway> {
        let (gateway, session) = fixture_gateway(actor, context, session_id, None);
        crate::session_gateway::register_session_history(
            router,
            crate::session_gateway::SessionScope {
                gateway: &gateway,
                session: &session,
            },
        );
        gateway
    }

    /// Serves the turn routes of one session through `router`. Returns the
    /// session's gateway.
    pub fn register_session_turns(
        router: &querymt_remote::mesh_ingress::InboundRouter,
        store: Arc<dyn querymt_remote::peer_access::GrantStore>,
        actor: &ActorRef<querymt_agent_kernel::agent::session_actor::SessionActor>,
        context: &Arc<KernelContext>,
        session_id: &str,
    ) -> ActorRef<crate::session_gateway::SessionGateway> {
        let (gateway, session) = fixture_gateway(actor, context, session_id, None);
        crate::session_gateway::register_session_turns(
            router,
            store,
            crate::session_gateway::SessionScope {
                gateway: &gateway,
                session: &session,
            },
        );
        gateway
    }

    /// Serves the file proxy routes of one session through `router`. Returns
    /// the session's gateway.
    pub fn register_file_proxy(
        router: &querymt_remote::mesh_ingress::InboundRouter,
        actor: &ActorRef<querymt_agent_kernel::agent::session_actor::SessionActor>,
        context: &Arc<KernelContext>,
        session_id: &str,
    ) -> ActorRef<crate::session_gateway::SessionGateway> {
        let (gateway, session) = fixture_gateway(actor, context, session_id, None);
        crate::session_gateway::register_file_proxy(
            router,
            crate::session_gateway::SessionScope {
                gateway: &gateway,
                session: &session,
            },
        );
        gateway
    }

    // ── Minimal KernelContext ───────────────────────────────────────────────────

    /// Fixture for a minimal `KernelContext` backed by an in-memory SQLite store.
    ///
    /// Suitable for any test that does not need real LLM calls.
    ///
    /// ```rust,ignore
    /// let f = AgentConfigFixture::new().await;
    /// // f.config   — Arc<KernelContext>
    /// // f._tempdir — kept alive for the duration of the test
    /// ```
    pub struct AgentConfigFixture {
        pub config: Arc<KernelContext>,
        /// The SQLite store behind `config`, for tests that write rows directly.
        pub storage: Arc<SqliteStorage>,
        /// Keep the `TempDir` alive for the duration of the test.
        pub _tempdir: TempDir,
    }

    impl AgentConfigFixture {
        pub async fn new() -> Self {
            let temp_dir = TempDir::new().expect("create temp dir");
            let config_path = temp_dir.path().join("providers.toml");
            std::fs::write(&config_path, "providers = []\n").expect("write providers.toml");
            let registry = PluginRegistry::from_path(&config_path).expect("create plugin registry");
            let plugin_registry = Arc::new(registry);

            let storage = Arc::new(
                SqliteStorage::connect(":memory:".into())
                    .await
                    .expect("create sqlite storage"),
            );
            let llm = LLMParams::new().provider("mock").model("mock");

            let builder = AgentConfigBuilder::new(plugin_registry, storage.clone(), llm);
            let config = Arc::new(builder.build());

            Self {
                config,
                storage,
                _tempdir: temp_dir,
            }
        }
    }

    // ── MockLLMProvider ───────────────────────────────────────────────────────

    /// A minimal `LLMProvider` that returns a fixed text response.
    ///
    /// Use `MockLLMProvider::new("hello")` to get a provider that always
    /// responds with `"hello"`. Optionally track call counts via the shared
    /// `call_count` mutex.
    pub struct MockLLMProvider {
        pub response_text: String,
        /// Incremented on each `chat_with_tools` call.
        pub call_count: Arc<Mutex<usize>>,
    }

    impl MockLLMProvider {
        pub fn new(response: impl Into<String>) -> Self {
            Self {
                response_text: response.into(),
                call_count: Arc::new(Mutex::new(0)),
            }
        }

        pub fn call_counter(&self) -> Arc<Mutex<usize>> {
            Arc::clone(&self.call_count)
        }
    }

    /// Concrete projection source returned by `MockLLMProvider`.
    #[derive(Debug)]
    pub struct MockChatResp {
        pub text: String,
        pub finish: FinishReason,
    }

    impl std::fmt::Display for MockChatResp {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.text)
        }
    }

    impl From<MockChatResp> for ChatOutput {
        fn from(response: MockChatResp) -> Self {
            ChatOutput::from_projections(
                None,
                Some(response.text.clone()),
                None,
                None,
                Some(response.finish),
            )
        }
    }

    #[async_trait::async_trait]
    impl querymt::chat::ChatProvider for MockLLMProvider {
        async fn chat(&self, _call: &querymt::chat::ChatCall<'_>) -> Result<ChatOutput, LLMError> {
            let mut count = self.call_count.lock().await;
            *count += 1;
            Ok(MockChatResp {
                text: self.response_text.clone(),
                finish: FinishReason::Stop,
            }
            .into())
        }

        async fn chat_stream(
            &self,
            _call: &querymt::chat::ChatCall<'_>,
        ) -> Result<querymt::chat::ChatStream, LLMError> {
            use futures_util::stream;
            let text = self.response_text.clone();
            let chunks = vec![
                Ok(StreamChunk::Text(text)),
                Ok(StreamChunk::Done {
                    finish_reason: querymt::chat::FinishReason::Stop,
                }),
            ];
            Ok(Box::pin(stream::iter(chunks)))
        }
    }

    #[async_trait::async_trait]
    impl CompletionProvider for MockLLMProvider {
        async fn complete(&self, _req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
            Err(LLMError::NotImplemented("mock".into()))
        }
    }

    #[async_trait::async_trait]
    impl EmbeddingProvider for MockLLMProvider {
        async fn embed(&self, _input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
            Err(LLMError::NotImplemented("mock".into()))
        }
    }

    impl LLMProvider for MockLLMProvider {}

    // ── ProviderHostFixture ───────────────────────────────────────────────────

    /// Fixture for `ProviderHostActor` tests that do **not** require a mesh.
    ///
    /// ```rust,ignore
    /// let f = ProviderHostFixture::new().await;
    /// // f.actor_ref  — ActorRef<ProviderHostActor>
    /// // f.config     — Arc<KernelContext>
    /// ```
    pub struct ProviderHostFixture {
        pub actor_ref: ActorRef<ProviderHostActor>,
        pub _config: Arc<KernelContext>,
        pub _tempdir: TempDir,
        /// The provider configs the node built for `llama_cpp` (see [`RecordingFactory`]).
        pub built: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    }

    /// The recipes of a node for a peer: `recipe:r` resolves to `hf:o/r:m.gguf` with the
    /// options `temperature = 0.5` and `n_ctx = 65536`; `recipe:gone` is a recipe the node no
    /// longer has. Any other model is not a recipe.
    struct FixtureRecipes;

    #[async_trait::async_trait]
    impl querymt_agent_kernel::extension::LocalModels for FixtureRecipes {
        fn local_snapshot_entries_blocking(
            &self,
        ) -> Vec<querymt_agent_protocol_types::models::ModelEntry> {
            Vec::new()
        }
        async fn ensure_local_refresh(&self) {}
        fn subscribe_updates(&self) -> tokio::sync::broadcast::Receiver<u64> {
            tokio::sync::broadcast::channel(1).1
        }
        async fn invalidate_remote(&self) {}
        async fn provider_accounts(
            &self,
            _: Option<&str>,
            _: bool,
        ) -> Result<Vec<querymt_agent_protocol_types::models::ProviderAccountStatus>, String>
        {
            Ok(Vec::new())
        }
        async fn resolve_peer_recipe(
            &self,
            provider: &str,
            model: &str,
        ) -> Option<querymt_agent_kernel::extension::ResolvedPeerRecipe> {
            let (runs, params) = match model.strip_prefix("recipe:")? {
                "r" => (
                    Some("hf:o/r:m.gguf".to_string()),
                    Ok(LLMParams::new()
                        .provider(provider)
                        .model("hf:o/r:m.gguf")
                        .temperature(0.5)
                        .parameter("n_ctx", 65536)),
                ),
                id => (
                    None,
                    Err(
                        querymt_agent_kernel::error::AgentError::ModelSelectionRejected {
                            message: format!("no recipe with the id `{id}`"),
                            data: serde_json::json!({"error": "recipe_unknown", "recipe": id}),
                        },
                    ),
                ),
            };
            Some(querymt_agent_kernel::extension::ResolvedPeerRecipe {
                model: runs,
                params,
            })
        }
    }

    /// A `llama_cpp` provider that records the config it is built with and reports `n_ctx` as
    /// its context window.
    struct RecordingFactory {
        built: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    }

    impl querymt::plugin::LLMProviderFactory for RecordingFactory {
        fn name(&self) -> &str {
            "llama_cpp"
        }

        fn config_schema(&self) -> String {
            r#"{"type":"object"}"#.into()
        }

        fn from_config(&self, config: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
            let config: serde_json::Value = serde_json::from_str(config)?;
            self.built.lock().unwrap().push(config.clone());
            Ok(Box::new(RecordingProvider {
                context_window: config["n_ctx"].as_u64().and_then(std::num::NonZeroU64::new),
            }))
        }

        fn list_models<'a>(
            &'a self,
            _: &str,
        ) -> querymt::plugin::Fut<'a, Result<Vec<String>, LLMError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    struct RecordingProvider {
        context_window: Option<std::num::NonZeroU64>,
    }

    #[async_trait::async_trait]
    impl querymt::chat::ChatProvider for RecordingProvider {
        fn capabilities(&self) -> querymt::chat::ChatCapabilities {
            let mut caps = querymt::chat::ChatCapabilities::default();
            caps.context_window = self.context_window;
            caps
        }

        async fn chat(&self, _: &querymt::chat::ChatCall<'_>) -> Result<ChatOutput, LLMError> {
            Ok(ChatOutput::from_projections(
                None,
                Some("recorded".into()),
                None,
                Some(querymt::Usage {
                    input_tokens: 12,
                    output_tokens: 7,
                    ..Default::default()
                }),
                Some(FinishReason::Stop),
            ))
        }
    }

    #[async_trait::async_trait]
    impl CompletionProvider for RecordingProvider {
        async fn complete(&self, _: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
            Err(LLMError::NotImplemented("recording".into()))
        }
    }

    #[async_trait::async_trait]
    impl EmbeddingProvider for RecordingProvider {
        async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
            Err(LLMError::NotImplemented("recording".into()))
        }
    }

    impl LLMProvider for RecordingProvider {}

    impl ProviderHostFixture {
        /// The test mesh and its peer-derived provider locator are process-wide.
        ///
        /// The host serves the recipes of [`FixtureRecipes`] and a recording `llama_cpp`.
        pub async fn registered(mesh: &'static MeshHandle) -> &'static Self {
            static HOST: OnceCell<ProviderHostFixture> = OnceCell::const_new();
            HOST.get_or_init(|| async {
                mesh_runtime()
                    .spawn(async move {
                        let f = AgentConfigFixture::new().await;
                        let built = Arc::new(std::sync::Mutex::new(Vec::new()));
                        f.config
                            .provider
                            .plugin_registry()
                            .register_static(Arc::new(RecordingFactory {
                                built: built.clone(),
                            }));
                        let backend = crate::provider_host_backend::provider_backend_with_models(
                            f.config.clone(),
                            Arc::new(FixtureRecipes),
                        );
                        // What the node offers: a model no provider has, and its ready recipe
                        // `r` (which admits the model it resolves to, as a catalog entry does).
                        let entry =
                            |provider: &str, model: &str| querymt_remote::ProviderCatalogEntry {
                                provider: provider.into(),
                                model: Some(model.into()),
                                label: None,
                                family: None,
                                quant: None,
                                recipe: None,
                            };
                        let mut recipe = entry("llama_cpp", "recipe:r");
                        recipe.recipe = Some(querymt_remote::PeerRecipe {
                            title: "R".into(),
                            status: "production".into(),
                            provider_type: "llama_cpp".into(),
                            ready: true,
                            fit: "yes".into(),
                            support: "supported".into(),
                            resolves_to: "hf:o/r:m.gguf".into(),
                            context_tokens: Some(65_536),
                            ..Default::default()
                        });
                        let catalog = querymt_remote::StaticCatalogBackend::new(
                            querymt_remote::ProviderCatalogSnapshot {
                                node: querymt_remote::ProviderCatalogNodeInfo {
                                    node_id: mesh.peer_id().to_string(),
                                    node_label: None,
                                    capabilities: vec![],
                                },
                                providers: vec![entry("nonexistent", "no-model"), recipe],
                            },
                        );
                        // Shared like an agent shares its providers: served through
                        // the mesh's router as well as published under its name.
                        let share = querymt_remote::ProviderShare::new(backend, Arc::new(catalog));
                        let runtime = TEST_MESH.get().expect("the test mesh is started");
                        share
                            .register_scope(runtime, &crate::scope::MeshScopeId::lan_default())
                            .await;
                        Self {
                            actor_ref: share.provider_host().clone(),
                            _config: f.config,
                            _tempdir: f._tempdir,
                            built,
                        }
                    })
                    .await
                    .expect("provider host registration task panicked")
            })
            .await
        }

        pub async fn new() -> Self {
            let f = AgentConfigFixture::new().await;
            let actor = crate::provider_host_backend::provider_host_from_config(f.config.clone());
            let actor_ref = ProviderHostActor::spawn(actor);
            Self {
                actor_ref,
                _config: f.config,
                _tempdir: f._tempdir,
                built: Default::default(),
            }
        }
    }

    // ── NodeManagerFixture ────────────────────────────────────────────────────

    /// Fixture for `RemoteNodeManager` tests that do not require mesh registration.
    ///
    /// ```rust,ignore
    /// let f = NodeManagerFixture::new().await;
    /// // f.actor_ref  — ActorRef<RemoteNodeManager>
    /// // f.config     — Arc<KernelContext>
    /// ```
    pub struct NodeManagerFixture {
        pub actor_ref: ActorRef<RemoteNodeManager>,
        pub registry: Arc<Mutex<SessionRegistry>>,
        pub config: Arc<KernelContext>,
        pub _tempdir: TempDir,
    }

    impl NodeManagerFixture {
        /// Create a node manager fixture without mesh bootstrap.
        pub async fn new() -> Self {
            let f = AgentConfigFixture::new().await;
            let registry = Arc::new(Mutex::new(SessionRegistry::new(f.config.clone())));
            let nm = RemoteNodeManager::new(
                f.config.clone(),
                registry.clone(),
                std::sync::Arc::new(querymt_agent_kernel::agent::SessionMaterializer::new(
                    f.config.clone(),
                )),
                None,
                None,
            );
            let actor_ref = RemoteNodeManager::spawn(nm);
            Self {
                actor_ref,
                registry,
                config: f.config,
                _tempdir: f._tempdir,
            }
        }

        /// Create a node manager fixture with mesh enabled.
        pub async fn new_with_mesh() -> Self {
            let mesh = get_test_mesh().await;
            let f = AgentConfigFixture::new().await;
            let registry = Arc::new(Mutex::new(SessionRegistry::new(f.config.clone())));
            super::set_registry_mesh(&mut *registry.lock().await, Some(mesh.clone()));
            let nm = RemoteNodeManager::new(
                f.config.clone(),
                registry.clone(),
                std::sync::Arc::new(querymt_agent_kernel::agent::SessionMaterializer::new(
                    f.config.clone(),
                )),
                Some(mesh.clone()),
                None,
            );
            let actor_ref = RemoteNodeManager::spawn(nm);
            route_node_manager(mesh, &actor_ref);
            Self {
                actor_ref,
                registry,
                config: f.config,
                _tempdir: f._tempdir,
            }
        }
    }

    // ── MeshNodeManagerFixture ────────────────────────────────────────────────

    /// Fixture for a `RemoteNodeManager` registered in the shared test mesh.
    ///
    /// Use `test_id` (e.g. `uuid::Uuid::now_v7().to_string()`) to produce a
    /// unique DHT name and prevent cross-test interference.
    ///
    /// ```rust,ignore
    /// let f = MeshNodeManagerFixture::new("alpha", &test_id).await;
    /// // f.actor_ref  — ActorRef<RemoteNodeManager>
    /// // f.dht_name   — "scope::lan::default::node_manager::alpha-{test_id}"
    /// // f.mesh       — &'static MeshHandle
    /// ```
    pub struct MeshNodeManagerFixture {
        pub actor_ref: ActorRef<RemoteNodeManager>,
        pub config: Arc<KernelContext>,
        pub dht_name: String,
        pub _mesh: &'static MeshHandle,
        pub _tempdir: TempDir,
    }

    impl MeshNodeManagerFixture {
        pub async fn new(label: &str, test_id: &str) -> Self {
            let mesh = get_test_mesh().await;
            let f = AgentConfigFixture::new().await;
            let registry = Arc::new(Mutex::new(SessionRegistry::new(f.config.clone())));
            super::set_registry_mesh(&mut *registry.lock().await, Some(mesh.clone()));
            let nm = RemoteNodeManager::new(
                f.config.clone(),
                registry.clone(),
                std::sync::Arc::new(querymt_agent_kernel::agent::SessionMaterializer::new(
                    f.config.clone(),
                )),
                Some(mesh.clone()),
                None,
            );
            let actor_ref = RemoteNodeManager::spawn(nm);
            RemoteNodeManager::register_guarded_discovery(
                mesh.inbound_router(),
                mesh.quota_store().clone(),
                &actor_ref,
            );

            let dht_name = format!("scope::lan::default::node_manager::{}-{}", label, test_id);
            let registration_name = dht_name.clone();
            let mesh_for_registration = mesh.clone();
            let actor_ref_for_registration = actor_ref.clone();
            mesh_runtime()
                .spawn(async move {
                    mesh_for_registration
                        .register_actor(
                            actor_ref_for_registration.clone(),
                            registration_name.clone(),
                        )
                        .await;

                    let looked_up = mesh_for_registration
                        .lookup_actor::<RemoteNodeManager>(registration_name.clone())
                        .await
                        .expect("node manager self-lookup failed after registration")
                        .expect("node manager self-lookup returned none after registration");
                    assert_eq!(
                        looked_up.id(),
                        actor_ref_for_registration.id(),
                        "registered node manager lookup should resolve to the same actor id"
                    );
                })
                .await
                .expect("node manager registration task panicked");

            Self {
                actor_ref,
                config: f.config,
                dht_name,
                _mesh: mesh,
                _tempdir: f._tempdir,
            }
        }

        /// Best-effort teardown for tests sharing the process-wide mesh.
        ///
        /// Only deregisters the DHT name — does NOT stop the actor, because
        /// `stop_gracefully()` poisons the process-global `ActorSwarm` and
        /// causes all subsequent `register_actor` calls to time out.
        pub async fn cleanup(&self) {
            self._mesh.deregister_actor(&self.dht_name);
        }
    }

    // ── TwoNodeFixture ────────────────────────────────────────────────────────

    /// Fixture that simulates two logical nodes ("alpha" and "beta") sharing
    /// the same in-process mesh.
    ///
    /// Alpha acts as the caller, beta as the session host.
    ///
    /// ```rust,ignore
    /// let f = TwoNodeFixture::new(&test_id).await;
    /// // f.alpha / f.beta  — MeshNodeManagerFixture
    /// // f.mesh            — &'static MeshHandle
    /// ```
    pub struct TwoNodeFixture {
        pub alpha: MeshNodeManagerFixture,
        pub beta: MeshNodeManagerFixture,
        pub mesh: &'static MeshHandle,
    }

    impl TwoNodeFixture {
        pub async fn new(test_id: &str) -> Self {
            let mesh = get_test_mesh().await;
            let alpha = MeshNodeManagerFixture::new("alpha", test_id).await;
            let beta = MeshNodeManagerFixture::new("beta", test_id).await;
            Self { alpha, beta, mesh }
        }

        /// Best-effort teardown for both logical nodes.
        pub async fn cleanup(&self) {
            self.beta.cleanup().await;
            self.alpha.cleanup().await;
        }
    }

    // ── ProviderRoutingFixture ────────────────────────────────────────────────

    /// Fixture for provider-routing integration tests.
    ///
    /// Sets up:
    ///  - The shared provider host registered in DHT.
    ///  - Beta's `RemoteNodeManager` registered in DHT.
    ///  - The shared mesh handle.
    pub struct ProviderRoutingFixture {
        pub beta: MeshNodeManagerFixture,
        pub mesh: &'static MeshHandle,
    }

    impl ProviderRoutingFixture {
        pub async fn new(test_id: &str) -> Self {
            let mesh = get_test_mesh().await;

            ProviderHostFixture::registered(mesh).await;
            let beta = MeshNodeManagerFixture::new("beta", test_id).await;
            Self { beta, mesh }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::ensure_remote_test_config_dir;

    #[test]
    fn remote_test_config_dir_overrides_mesh_state_path() {
        let config_dir = ensure_remote_test_config_dir();
        let mesh_state_path =
            crate::mesh_state::default_mesh_state_path().expect("mesh state path should resolve");
        assert_eq!(mesh_state_path, config_dir.join("mesh_state.json"));
    }
}
