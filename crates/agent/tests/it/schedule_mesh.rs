//! Schedules behind a mesh node manager (tasks 3.10, 3.11): each test needs the
//! scheduler extension, the node manager and a mesh together, so it lives in
//! the composition root's integration tests. They were in the kernel's
//! `agent/remote/tests.rs` and `agent/remote/node_manager.rs`.
//!
//! Kameo permits one swarm per process: run them with nextest.

use kameo::actor::{ActorRef, Spawn};
use querymt::chat::ChatRole;
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_core::model::{AgentMessage, MessagePart};
use querymt_agent_runtime::agent::agent_config::AgentConfig;
use querymt_agent_runtime::agent::core::SessionRuntime;
use querymt_agent_runtime::agent::remote::node_manager::{
    CreateRemoteSchedule, CreateRemoteSession, DeleteRemoteSchedule, ForkRemoteSession,
    GetNodeInfo, ListRemoteSchedules, ListRemoteSchedulesResponse, ListRemoteSessions,
    PauseRemoteSchedule, RemoteNodeManager, ResumeRemoteSchedule, ResumeRemoteSession, TestPeer,
};
use querymt_agent_runtime::agent::remote::test_helpers::fixtures::{self, get_test_mesh};
use querymt_agent_runtime::agent::remote::tests::test_agent_config;
use querymt_agent_runtime::agent::session_actor::SessionActor;
use querymt_agent_runtime::agent::session_registry::SessionRegistry;
use querymt_agent_runtime::extension::ExtensionEnv;
use querymt_agent_runtime::session::domain_schedule::ScheduleTrigger;
use querymt_agent_scheduler::Schedules;
use querymt_remote::NodeId;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Mutex;
use uuid::Uuid;

/// A session request in the sharing-protocol format, for `session_id`.
fn session_ask_for<M>(
    actor_id: kameo::actor::ActorId,
    session_id: &str,
    message: &M,
) -> kameo::remote::messaging::SwarmRequest
where
    M: querymt_agent_runtime::agent::remote::wire::ToWire,
    M::Wire: serde::Serialize,
    querymt_agent_runtime::agent::remote::session_gateway::SessionGateway:
        kameo::remote::RemoteMessage<M::Wire>,
{
    kameo::remote::messaging::SwarmRequest::Ask {
        actor_id,
        actor_remote_id: <querymt_agent_runtime::agent::remote::session_gateway::SessionGateway as kameo::remote::RemoteActor>::REMOTE_ID.into(),
        message_remote_id: <querymt_agent_runtime::agent::remote::session_gateway::SessionGateway as kameo::remote::RemoteMessage<M::Wire>>::REMOTE_ID.into(),
        payload: rmp_serde::to_vec_named(&message.to_wire(session_id))
        .unwrap(),
        mailbox_timeout: None,
        reply_timeout: None,
        immediate: false,
    }
}

fn node_ask<A, M>(
    actor_id: kameo::actor::ActorId,
    message: &M,
) -> kameo::remote::messaging::SwarmRequest
where
    A: kameo::remote::RemoteActor + kameo::remote::RemoteMessage<M>,
    M: serde::Serialize,
{
    kameo::remote::messaging::SwarmRequest::Ask {
        actor_id,
        actor_remote_id: <A as kameo::remote::RemoteActor>::REMOTE_ID.into(),
        message_remote_id: <A as kameo::remote::RemoteMessage<M>>::REMOTE_ID.into(),
        payload: rmp_serde::to_vec_named(message).unwrap(),
        mailbox_timeout: None,
        reply_timeout: None,
        immediate: false,
    }
}

async fn bootstrap_guarded_lan(dir: &TempDir) -> querymt_remote::MeshHandle {
    use querymt_remote::{LanDiscovery, LanMeshConfig, MeshRuntimeConfig};

    let store = Arc::new(querymt_remote::MeshAccessStore::new(
        querymt_remote::MeshStateStore::shared(
            &dir.path().join("guarded-host.key.mesh_state.json"),
        )
        .unwrap(),
    ));
    let config = MeshRuntimeConfig {
        enabled: true,
        lan: Some(LanMeshConfig {
            listen: Some("/ip4/127.0.0.1/tcp/0".into()),
            discovery: LanDiscovery::None,
            directory: Default::default(),
        }),
        iroh_enabled: false,
        iroh_gso: true,
        iroh_dns: None,
        iroh_scopes: Vec::new(),
        identity_file: Some(dir.path().join("guarded-host.key")),
        request_timeout: Duration::from_secs(3),
        stream_reconnect_grace: Duration::from_secs(3),
        node_name: None,
        peers: Vec::new(),
        auto_fallback: false,
        access: Default::default(),
    };
    querymt_agent_runtime::agent::remote::mesh::bootstrap_mesh_runtime(&config, store)
        .await
        .unwrap()
        .as_mesh_handle()
        .clone()
}

/// Spawn a `RemoteNodeManager` actor with mesh enabled and return its `ActorRef`.
async fn spawn_test_node_manager_with_mesh()
-> (ActorRef<RemoteNodeManager>, Arc<AgentConfig>, TempDir) {
    let mesh = get_test_mesh().await;
    let (config, td) = test_agent_config().await;
    let mut registry = SessionRegistry::new(config.clone());
    // As the agent handle does: sessions the node manager materializes are
    // exported on the mesh when registered, before their handoff is sent.
    querymt_agent_runtime::agent::remote::test_helpers::set_registry_mesh(
        &mut registry,
        Some(mesh.clone()),
    );
    let registry = Arc::new(Mutex::new(registry));
    // The node manager reaches schedules through the scheduler extension's port.
    let schedules = Arc::new(Schedules::from_env(&ExtensionEnv {
        config: config.clone(),
        registry: registry.clone(),
        endpoints: None,
    }));
    let nm = RemoteNodeManager::new(
        config.clone(),
        registry.clone(),
        std::sync::Arc::new(querymt_agent_runtime::agent::SessionMaterializer::new(
            config.clone(),
        )),
        Some(mesh.clone()),
        Some(schedules),
    );
    let actor_ref = RemoteNodeManager::spawn(nm);
    fixtures::route_node_manager(mesh, &actor_ref);
    (actor_ref, config, td)
}

#[tokio::test]
async fn due_peer_schedule_waits_for_mesh_after_scheduler_restart() {
    verify_schedule_after_scheduler_restart(true).await;
}

#[tokio::test]
async fn local_schedule_fires_after_scheduler_restart_without_mesh() {
    verify_schedule_after_scheduler_restart(false).await;
}

async fn verify_schedule_after_scheduler_restart(peer_origin: bool) {
    use querymt_agent_runtime::session::domain_schedule::{ScheduleOrigin, ScheduleState};
    use querymt_agent_scheduler::scheduler::{SchedulerActor, SchedulerConfig};
    use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};

    let (config, dir) = test_agent_config().await;
    let mesh = bootstrap_guarded_lan(&dir).await;
    let (handle, schedules) = querymt_agent::local_handle_with_schedules(config.clone());
    let refs =
        querymt_agent_runtime::agent::remote::remote_setup::spawn_and_register_local_mesh_actors(
            &handle, &mesh,
        )
        .await;
    let session_id = refs
        .node_manager
        .ask(CreateRemoteSession { cwd: None })
        .await
        .unwrap()
        .session_id;
    let id = schedules
        .create_scheduled_task(
            &session_id,
            "scheduled restart fixture",
            querymt_agent_runtime::session::domain_schedule::ScheduleTrigger::Interval {
                seconds: 3600,
            },
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let original_scheduler = schedules.slot().lock().take().unwrap();
    original_scheduler.shutdown().await;

    let store = mesh.quota_store();
    let key = PeerGrantKey {
        host: querymt_remote::NodeId::from_peer_id(*mesh.peer_id()),
        peer: querymt_remote::NodeId::from_peer_id(libp2p::PeerId::random()),
    };
    let grant = store
        .replace_grant(
            &key,
            store.grant(&key).await.unwrap().revision,
            PeerGrant::Full,
        )
        .await
        .unwrap();
    let repo = config.storage.schedule_repository().unwrap();
    let mut schedule = repo.get_schedule(&id).await.unwrap().unwrap();
    assert_eq!(schedule.config.origin, ScheduleOrigin::Local);
    if peer_origin {
        schedule.config.origin = ScheduleOrigin::Peer {
            host: key.host.to_string(),
            peer: key.peer.to_string(),
        };
        repo.update_schedule(schedule).await.unwrap();
        use querymt_remote::peer_access::quota::{QuotaEdit, QuotaLimit, QuotaScope, QuotaWindow};
        let scope = QuotaScope {
            provider_id: "mock".into(),
            model_id: None,
        };
        let revision = store
            .edit_quota(
                &key,
                grant.revision,
                &scope,
                QuotaEdit::Reconfigure(QuotaLimit::Finite {
                    tokens: 100,
                    window: QuotaWindow::Manual,
                }),
                time::OffsetDateTime::now_utc().unix_timestamp(),
            )
            .await
            .unwrap();
        assert_ne!(revision, grant.revision);
    }
    config.provider.set_mesh(None);

    let scheduler = SchedulerActor::spawn(
        repo.clone(),
        config.provider.history_store(),
        handle.registry.clone(),
        config.clone(),
        SchedulerConfig::default(),
        schedules.endpoints(),
    )
    .await
    .unwrap();
    let mut events = config.subscribe_events();
    scheduler.trigger_now(&id).await.unwrap();
    if peer_origin {
        assert_eq!(scheduler.metrics().await.fires_total, 0);
        assert_eq!(
            repo.get_schedule(&id).await.unwrap().unwrap().state,
            ScheduleState::Armed
        );
        config.provider.set_mesh(Some(mesh.clone()));
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await.unwrap().kind() {
                AgentEventKind::ScheduledExecutionCompleted {
                    schedule_public_id, ..
                } if schedule_public_id == &id => break,
                AgentEventKind::ScheduledExecutionFailed {
                    schedule_public_id,
                    error,
                    ..
                } if schedule_public_id == &id => panic!("{error}"),
                _ => {}
            }
        }
    })
    .await
    .expect("deferred schedule should fire without a second trigger");
    scheduler.shutdown().await;
    mesh.shutdown().await;
}

#[tokio::test]
async fn sessions_grant_creates_schedule_and_peer_actions_recover_stopped_scheduler() {
    use kameo::actor::Spawn;
    use querymt_agent_runtime::session::domain_schedule::ScheduleState;
    use querymt_agent_scheduler::scheduler::{SchedulerActor, SchedulerHandle};
    use querymt_remote::{
        MeshAccessStore, MeshStateStore,
        peer_access::{GrantStore, PeerGrant, PeerGrantKey},
    };

    let (config, _plugins) = querymt_agent_runtime::agent::remote::tests::test_agent_config().await;
    let session = config
        .provider
        .history_store()
        .create_session(None, None, None, None)
        .await
        .unwrap();
    let registry = Arc::new(Mutex::new(SessionRegistry::new(config.clone())));
    let schedules = Arc::new(Schedules::from_env(&ExtensionEnv {
        config: config.clone(),
        registry: registry.clone(),
        endpoints: None,
    }));
    let slot = schedules.slot().clone();
    let manager = RemoteNodeManager::spawn(RemoteNodeManager::new(
        config.clone(),
        registry.clone(),
        std::sync::Arc::new(querymt_agent_runtime::agent::SessionMaterializer::new(
            config.clone(),
        )),
        None,
        Some(schedules.clone()),
    ));
    let dir = tempfile::tempdir().unwrap();
    let grants = Arc::new(MeshAccessStore::new(
        MeshStateStore::shared(&dir.path().join("mesh_state.json")).unwrap(),
    ));
    let key = PeerGrantKey {
        host: NodeId::from_peer_id(libp2p::PeerId::random()),
        peer: NodeId::from_peer_id(libp2p::PeerId::random()),
    };
    let admitted = PeerGrant::Custom {
        sessions: true,
        filesystem: true,
        shell: true,
        providers: vec![],
    };
    let live = PeerGrant::Custom {
        sessions: true,
        filesystem: false,
        shell: false,
        providers: vec![],
    };
    let initial = grants
        .replace_grant(&key, uuid::Uuid::nil(), admitted.clone())
        .await
        .unwrap();
    let authority = TestPeer::new(key.clone(), admitted, grants.clone());
    grants
        .replace_grant(&key, initial.revision, live)
        .await
        .unwrap();

    let created = authority
        .create_schedule(
            &manager,
            CreateRemoteSchedule {
                session_id: session.public_id,
                prompt: "schedule fixture".into(),
                trigger: ScheduleTrigger::Interval { seconds: 3600 },
                max_steps: None,
                max_cost_usd: None,
                max_runs: None,
            },
        )
        .await
        .unwrap();
    let id = created.schedule_public_id;
    let repo = config.storage.schedule_repository().unwrap();
    assert_eq!(
        repo.get_schedule(&id).await.unwrap().unwrap().config.origin,
        authority.schedule_origin()
    );

    let running = slot.lock().take().unwrap();
    running.shutdown().await;
    let stopped = SchedulerActor::prepare();
    let stale = SchedulerHandle::new(stopped.actor_ref().clone());
    drop(stopped);
    *slot.lock() = Some(stale.clone());

    authority
        .pause_schedule(
            &manager,
            PauseRemoteSchedule {
                schedule_public_id: id.clone(),
            },
        )
        .await
        .unwrap();
    let replacement = slot.lock().take().unwrap();
    assert!(!replacement.is_same_actor(&stale));
    assert_eq!(
        repo.get_schedule(&id).await.unwrap().unwrap().state,
        ScheduleState::Paused
    );
    replacement.shutdown().await;
}

#[tokio::test]
async fn sessions_off_blocks_an_existing_reference() {
    use kameo::remote::messaging::SwarmResponse;
    use querymt_remote::mesh_ingress::{InboundRouter, MeshIngress, SharingRejection};
    use querymt_remote::peer_access::{
        GrantStore, GrantStoreError, PeerGrant, PeerGrantKey, PeerGrantState,
    };

    struct Store(PeerGrantKey, parking_lot::Mutex<PeerGrantState>);
    #[async_trait::async_trait]
    impl GrantStore for Store {
        async fn grant(&self, key: &PeerGrantKey) -> Result<PeerGrantState, GrantStoreError> {
            Ok(if *key == self.0 {
                self.1.lock().clone()
            } else {
                PeerGrantState::default()
            })
        }
        async fn replace_grant(
            &self,
            _: &PeerGrantKey,
            _: Uuid,
            _: PeerGrant,
        ) -> Result<PeerGrantState, GrantStoreError> {
            unreachable!("test changes its fixture state directly")
        }
        async fn managed_peers(
            &self,
            _: &querymt_remote::NodeId,
        ) -> Result<Vec<querymt_remote::NodeId>, GrantStoreError> {
            unreachable!("not used by reads")
        }
    }

    let mesh = get_test_mesh().await;
    let (manager, config, _dir) = spawn_test_node_manager_with_mesh().await;
    let workspace = tempfile::tempdir().unwrap();
    let runtime = SessionRuntime::new(
        Some(workspace.path().canonicalize().unwrap()),
        HashMap::new(),
        querymt_agent_runtime::agent::core::McpToolState::empty(),
    );
    let stored = config
        .provider
        .history_store()
        .create_session(
            Some("retained-reference".into()),
            Some(workspace.path().canonicalize().unwrap()),
            None,
            None,
        )
        .await
        .expect("persist fixture session");
    let session_id = stored.public_id;
    let history_store = config.provider.history_store();
    for kind in [
        AgentEventKind::RunStarted {
            run_id: "preview-run".into(),
            origin: "interactive".into(),
        },
        AgentEventKind::PromptReceived {
            content: "owner preview".into(),
            message_id: None,
            slash_command: None,
        },
        AgentEventKind::RunCompleted {
            run_id: "preview-run".into(),
            outcome: "completed".into(),
            stop_type: None,
            reason: None,
        },
    ] {
        config
            .event_sink
            .emit_durable(&session_id, kind)
            .await
            .unwrap();
    }
    let fork_point = Uuid::new_v4().to_string();
    history_store
        .add_message(
            &session_id,
            AgentMessage {
                id: fork_point.clone(),
                session_id: session_id.clone(),
                role: ChatRole::User,
                parts: vec![MessagePart::Text {
                    content: "saved conversation".into(),
                }],
                created_at: time::OffsetDateTime::now_utc().unix_timestamp(),
                parent_message_id: None,
                source_provider: None,
                source_model: None,
            },
        )
        .await
        .unwrap();
    let session = SessionActor::spawn(SessionActor::new(
        config.clone(),
        session_id.clone(),
        runtime,
    ));
    let host = *mesh.peer_id();
    let peer = libp2p::PeerId::random();
    let store = Arc::new(Store(
        PeerGrantKey {
            host: querymt_remote::NodeId::from_peer_id(host),
            peer: querymt_remote::NodeId::from_peer_id(peer),
        },
        parking_lot::Mutex::new(PeerGrantState {
            revision: Uuid::now_v7(),
            grant: PeerGrant::Custom {
                sessions: true,
                filesystem: false,
                shell: false,
                providers: vec![],
            },
        }),
    ));
    let ingress = InboundRouter::new(host, store.clone());
    fixtures::register_guarded_discovery(&ingress, store.clone(), &manager);
    fixtures::register_session_history(&ingress, &session, &session_id);
    let gateway = fixtures::register_file_proxy(&ingress, &session, &session_id);
    let actor = gateway.id();
    let history = || {
        session_ask_for(
            actor,
            &session_id,
            &querymt_agent_runtime::agent::messages::GetHistory,
        )
    };
    let preview = || {
        node_ask::<RemoteNodeManager, _>(
            manager.id(),
            &querymt_agent_runtime::agent::remote::node_manager::GetSessionGlance {
                session_id: session_id.clone(),
            },
        )
    };
    let listing = || {
        node_ask::<RemoteNodeManager, _>(
            manager.id(),
            &ListRemoteSessions {
                offset: None,
                limit: None,
            },
        )
    };
    assert!(matches!(
        ingress.handle_v1(peer, history()).await,
        Ok(SwarmResponse::Ask(Ok(_)))
    ));
    assert!(matches!(
        ingress.handle_v1(peer, listing()).await,
        Ok(SwarmResponse::Ask(Ok(_)))
    ));
    let Ok(SwarmResponse::Ask(Ok(bytes))) = ingress.handle_v1(peer, preview()).await else {
        panic!("the session history grant should allow the preview");
    };
    let excerpt: Option<querymt_agent_protocol_types::session::reference::SessionGlance> =
        rmp_serde::from_slice(&bytes).unwrap();
    assert_eq!(
        excerpt
            .unwrap()
            .last_turn
            .unwrap()
            .prompt_excerpt
            .as_deref(),
        Some("owner preview")
    );
    let read = |path: &str| {
        session_ask_for(
            actor,
            &session_id,
            &querymt_agent_runtime::agent::messages::ReadRemoteFile {
                path: path.to_owned(),
                offset: 0,
                limit: 10,
            },
        )
    };
    assert!(matches!(
        ingress.handle_v1(peer, read("example.txt")).await,
        Err(SharingRejection::Denied)
    ));
    assert!(matches!(
        ingress
            .handle_v1(
                peer,
                session_ask_for(
                    actor,
                    &session_id,
                    &querymt_agent_runtime::agent::messages::GetFileIndex
                )
            )
            .await,
        Err(SharingRejection::Denied)
    ));
    #[cfg(target_os = "linux")]
    {
        use querymt_agent_runtime::agent::file_proxy::ReadRemoteFileResponse;
        std::fs::write(workspace.path().join("example.txt"), "from workspace\n").unwrap();
        let external = tempfile::NamedTempFile::new().unwrap();
        std::os::unix::fs::symlink(external.path(), workspace.path().join("external.txt")).unwrap();
        *store.1.lock() = PeerGrantState {
            revision: Uuid::now_v7(),
            grant: PeerGrant::Custom {
                sessions: true,
                filesystem: true,
                shell: false,
                providers: vec![],
            },
        };
        let Ok(SwarmResponse::Ask(Ok(reply))) = ingress.handle_v1(peer, read("example.txt")).await
        else {
            panic!("granted workspace file must be readable")
        };
        assert!(
            matches!(rmp_serde::from_slice::<ReadRemoteFileResponse>(&reply).unwrap(), ReadRemoteFileResponse::Text(text) if text.contains("from workspace"))
        );
        for path in ["external.txt", external.path().to_str().unwrap()] {
            assert!(matches!(
                ingress.handle_v1(peer, read(path)).await,
                Ok(SwarmResponse::Ask(Err(
                    kameo::error::RemoteSendError::HandlerError(_)
                )))
            ));
        }
    }
    let resume = || {
        node_ask::<RemoteNodeManager, _>(
            manager.id(),
            &ResumeRemoteSession {
                session_id: session_id.clone(),
            },
        )
    };
    assert!(matches!(
        ingress.handle_v1(peer, resume()).await,
        Ok(SwarmResponse::Ask(Ok(_)))
    ));
    let discover_owner = || async {
        let Ok(SwarmResponse::Ask(Ok(bytes))) = ingress
            .handle_v1(
                peer,
                node_ask::<RemoteNodeManager, _>(manager.id(), &GetNodeInfo),
            )
            .await
        else {
            panic!("node discovery must be available independently of session sharing");
        };
        rmp_serde::from_slice::<querymt_agent_runtime::agent::remote::NodeInfo>(&bytes).unwrap()
    };
    let shared = discover_owner().await;
    assert_eq!(shared.node_id.as_peer_id(), &host);
    assert_eq!(shared.active_sessions, Some(1));
    assert!(
        !shared
            .capabilities
            .iter()
            .any(|capability| capability == "shell")
    );
    *store.1.lock() = PeerGrantState {
        revision: Uuid::now_v7(),
        grant: PeerGrant::Custom {
            sessions: true,
            filesystem: true,
            shell: true,
            providers: vec![],
        },
    };
    assert!(
        discover_owner()
            .await
            .capabilities
            .iter()
            .any(|name| name == "shell")
    );
    *store.1.lock() = PeerGrantState {
        revision: Uuid::now_v7(),
        grant: PeerGrant::Custom {
            sessions: true,
            filesystem: false,
            shell: false,
            providers: vec![],
        },
    };
    let create =
        || node_ask::<RemoteNodeManager, _>(manager.id(), &CreateRemoteSession { cwd: None });
    let fork = || {
        node_ask::<RemoteNodeManager, _>(
            manager.id(),
            &ForkRemoteSession {
                source_session_id: session_id.clone(),
                message_id: Some(fork_point.clone()),
                cursor_id: None,
            },
        )
    };
    let SwarmResponse::Ask(Ok(created)) = ingress.handle_v1(peer, create()).await.unwrap() else {
        panic!("Custom Sessions On must permit workspace-less creation");
    };
    let created: querymt_agent_runtime::agent::remote::CreateRemoteSessionResponse =
        rmp_serde::from_slice(&created).unwrap();
    let SwarmResponse::Ask(Ok(forked)) = ingress.handle_v1(peer, fork()).await.unwrap() else {
        panic!("Custom Sessions On must permit workspace-less forks");
    };
    let forked: querymt_agent_runtime::agent::remote::ForkRemoteSessionResponse =
        rmp_serde::from_slice(&forked).unwrap();
    assert_eq!(
        history_store
            .get_history(&forked.session_id)
            .await
            .unwrap()
            .len(),
        1
    );
    use querymt_agent_runtime::session::domain_schedule::ScheduleOrigin;
    for id in [&created.session_id, &forked.session_id] {
        assert_eq!(
            history_store.get_session(id).await.unwrap().unwrap().cwd,
            None
        );
        assert_eq!(
            history_store.peer_session_origin(id).await.unwrap(),
            Some(ScheduleOrigin::Peer {
                host: host.to_string(),
                peer: peer.to_string(),
            })
        );
    }
    let create_schedule = || {
        node_ask::<RemoteNodeManager, _>(
            manager.id(),
            &CreateRemoteSchedule {
                session_id: session_id.clone(),
                prompt: "inert scheduled work".into(),
                trigger:
                    querymt_agent_runtime::session::domain_schedule::ScheduleTrigger::Interval {
                        seconds: 3600,
                    },
                max_steps: None,
                max_cost_usd: None,
                max_runs: None,
            },
        )
    };
    let list_schedules = || {
        node_ask::<RemoteNodeManager, _>(
            manager.id(),
            &ListRemoteSchedules {
                session_id: Some(session_id.clone()),
            },
        )
    };

    assert!(matches!(
        ingress.handle_v1(peer, create_schedule()).await,
        Ok(SwarmResponse::Ask(Ok(_)))
    ));
    let Ok(SwarmResponse::Ask(Ok(bytes))) = ingress.handle_v1(peer, list_schedules()).await else {
        panic!("peer should see the schedule it created");
    };
    let schedules = rmp_serde::from_slice::<ListRemoteSchedulesResponse>(&bytes)
        .unwrap()
        .schedules;
    assert_eq!(schedules.len(), 1);
    assert_eq!(
        schedules[0].config.origin,
        ScheduleOrigin::Peer {
            host: host.to_string(),
            peer: peer.to_string(),
        }
    );
    let pause = || {
        node_ask::<RemoteNodeManager, _>(
            manager.id(),
            &PauseRemoteSchedule {
                schedule_public_id: schedules[0].public_id.clone(),
            },
        )
    };
    assert!(matches!(
        ingress.handle_v1(peer, pause()).await,
        Ok(SwarmResponse::Ask(Ok(_)))
    ));
    // The CAS revision is not the schedule owner's identity.
    *store.1.lock() = PeerGrantState {
        revision: Uuid::now_v7(),
        grant: PeerGrant::Full,
    };
    let Ok(SwarmResponse::Ask(Ok(bytes))) = ingress.handle_v1(peer, list_schedules()).await else {
        panic!("the same peer must see its schedule after the grant revision changed");
    };
    assert_eq!(
        rmp_serde::from_slice::<ListRemoteSchedulesResponse>(&bytes)
            .unwrap()
            .schedules[0]
            .public_id,
        schedules[0].public_id
    );
    let deletion = node_ask::<RemoteNodeManager, _>(
        manager.id(),
        &DeleteRemoteSchedule {
            schedule_public_id: schedules[0].public_id.clone(),
        },
    );
    assert!(matches!(
        ingress.handle_v1(peer, deletion).await,
        Ok(SwarmResponse::Ask(Ok(_)))
    ));

    *store.1.lock() = PeerGrantState {
        revision: Uuid::now_v7(),
        grant: PeerGrant::None,
    };
    assert!(matches!(
        ingress.handle_v1(peer, history()).await,
        Err(SharingRejection::Denied)
    ));
    assert!(matches!(
        ingress.handle_v1(peer, preview()).await,
        Err(SharingRejection::Denied)
    ));
    assert!(matches!(
        ingress.handle_v1(peer, listing()).await,
        Err(SharingRejection::Denied)
    ));
    assert!(matches!(
        ingress.handle_v1(peer, resume()).await,
        Err(SharingRejection::Denied)
    ));
    for request in [create(), fork(), create_schedule()] {
        assert!(matches!(
            ingress.handle_v1(peer, request).await,
            Err(SharingRejection::Denied)
        ));
    }
    let denied = discover_owner().await;
    assert_eq!(denied.node_id, shared.node_id);
    assert_eq!(denied.active_sessions, None);
    assert!(denied.capabilities.is_empty());
    assert!(
        session
            .ask(querymt_agent_runtime::agent::messages::GetHistory)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn test_remote_schedule_lifecycle() {
    use kameo::remote::messaging::SwarmResponse;
    use querymt_remote::mesh_ingress::MeshIngress;
    use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};

    let (config, dir) = test_agent_config().await;
    let mesh = bootstrap_guarded_lan(&dir).await;
    let handle = querymt_agent::local_handle(config);
    handle.set_mesh(mesh.clone());
    let nm_ref =
        querymt_agent_runtime::agent::remote::remote_setup::spawn_and_register_local_mesh_actors(
            &handle, &mesh,
        )
        .await
        .node_manager;
    let peer = libp2p::PeerId::random();
    let key = PeerGrantKey {
        host: querymt_remote::NodeId::from_peer_id(*mesh.peer_id()),
        peer: querymt_remote::NodeId::from_peer_id(peer),
    };
    let store = mesh.quota_store();
    store
        .replace_grant(
            &key,
            store.grant(&key).await.unwrap().revision,
            PeerGrant::Full,
        )
        .await
        .unwrap();

    let session = nm_ref
        .ask(CreateRemoteSession { cwd: None })
        .await
        .expect("create session");

    let request = CreateRemoteSchedule {
        session_id: session.session_id.clone(),
        prompt: "run every minute".into(),
        trigger: querymt_agent_runtime::session::domain_schedule::ScheduleTrigger::Interval {
            seconds: 60,
        },
        max_steps: Some(5),
        max_cost_usd: Some(1.5),
        max_runs: Some(3),
    };
    let SwarmResponse::Ask(Ok(bytes)) = mesh
        .inbound_router()
        .handle_v1(
            peer,
            node_ask::<RemoteNodeManager, _>(nm_ref.id(), &request),
        )
        .await
        .unwrap()
    else {
        panic!("authenticated remote schedule creation must succeed");
    };
    let created: querymt_agent_runtime::agent::remote::CreateRemoteScheduleResponse =
        rmp_serde::from_slice(&bytes).unwrap();

    let list = nm_ref
        .ask(ListRemoteSchedules {
            session_id: Some(session.session_id.clone()),
        })
        .await
        .expect("list schedules");
    assert_eq!(list.schedules.len(), 1);
    assert_eq!(list.schedules[0].public_id, created.schedule_public_id);
    assert_eq!(list.schedules[0].config.max_runs, Some(3));
    assert_eq!(
        list.schedules[0]
            .config
            .execution_limits
            .as_ref()
            .and_then(|limits| limits.max_steps),
        Some(5)
    );

    nm_ref
        .ask(PauseRemoteSchedule {
            schedule_public_id: created.schedule_public_id.clone(),
        })
        .await
        .expect("pause schedule");
    let paused = nm_ref
        .ask(ListRemoteSchedules {
            session_id: Some(session.session_id.clone()),
        })
        .await
        .expect("list paused schedules");
    assert_eq!(paused.schedules[0].state.to_string(), "paused");

    nm_ref
        .ask(ResumeRemoteSchedule {
            schedule_public_id: created.schedule_public_id.clone(),
        })
        .await
        .expect("resume schedule");
    nm_ref
        .ask(DeleteRemoteSchedule {
            schedule_public_id: created.schedule_public_id.clone(),
        })
        .await
        .expect("delete schedule");
    let after_delete = nm_ref
        .ask(ListRemoteSchedules {
            session_id: Some(session.session_id),
        })
        .await
        .expect("list after delete");
    assert!(after_delete.schedules.is_empty());
    mesh.shutdown().await;
}
