//! Mesh members of the delegation roster (task 6.6): remote members listed,
//! opened, merged with other sources and reporting to the parent's client.

use std::sync::Arc;

use querymt_agent_runtime::agent::LocalAgentHandle;
use querymt_agent_runtime::delegation::root_fixtures::{protocol_plans, root_over_with_extensions};
use querymt_agent_runtime::test_utils::MockLlmProvider;

async fn root_with_members(
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::dotagents::DotagentsSubAgentPlans>,
    preregistered: Vec<querymt_agent_runtime::delegation::roster::Member>,
) -> (Arc<LocalAgentHandle>, tempfile::TempDir) {
    let (root, dir, _storage) =
        root_with_members_and_storage(tools, protocol_plans, preregistered).await;
    (root, dir)
}

async fn root_with_members_and_storage(
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::dotagents::DotagentsSubAgentPlans>,
    preregistered: Vec<querymt_agent_runtime::delegation::roster::Member>,
) -> (
    Arc<LocalAgentHandle>,
    tempfile::TempDir,
    Arc<querymt_agent_runtime::session::sqlite_storage::SqliteStorage>,
) {
    root_over_with_extensions(
        crate::extension::factories(),
        Some(Arc::new(crate::extension::factories)),
        MockLlmProvider::new(),
        tools,
        protocol_plans,
        preregistered,
        true,
    )
    .await
}

use crate::handle::remote_mesh::RemoteMeshExt as _;
use crate::scope::{MeshScopeId, scoped_node_manager_for_peer};
use crate::test_helpers::fixtures::remote_members_from_config;
use crate::test_helpers::fixtures::{NodeManagerFixture, get_test_mesh};
use crate::{MeshRuntimeHandle, NodeId};
use querymt_agent_core::delegation::roster::{MemberLocation, MemberOrigin};
use querymt_agent_runtime::config::{MeshPeerConfig, RemoteAgentConfig};

fn random_peer_id() -> libp2p::PeerId {
    libp2p::identity::Keypair::generate_ed25519()
        .public()
        .to_peer_id()
}

/// `[[remote_agents]]` for `gpu` on peer `gpu-node`, whose configured
/// address names `peer_id` as the owner.
fn gpu_config(peer_id: libp2p::PeerId) -> (Vec<RemoteAgentConfig>, Vec<MeshPeerConfig>, String) {
    let node_id = NodeId::from_peer_id(peer_id).to_string();
    (
        vec![RemoteAgentConfig {
            id: "gpu".into(),
            name: "GPU".into(),
            description: "Remote GPU agent".into(),
            peer: "gpu-node".into(),
            capabilities: vec![],
        }],
        vec![MeshPeerConfig {
            name: "gpu-node".into(),
            addr: format!("/ip4/127.0.0.1/tcp/41999/p2p/{node_id}"),
        }],
        node_id,
    )
}

/// A root on the shared test mesh with the configured remote members.
async fn root_with_remote(
    remotes: &[RemoteAgentConfig],
    peers: &[MeshPeerConfig],
) -> (Arc<LocalAgentHandle>, tempfile::TempDir) {
    let members = remote_members_from_config(remotes, peers).expect("remote members");
    let (root, dir) = root_with_members(&[], None, members).await;
    root.set_mesh(get_test_mesh().await.clone());
    (root, dir)
}

async fn open_session(
    root: &LocalAgentHandle,
    id: &str,
) -> Result<
    (
        String,
        std::sync::Arc<dyn querymt_agent_runtime::extension::SessionEndpoint>,
    ),
    querymt_agent_core::protocol::Error,
> {
    let roster = querymt_agent_runtime::delegation::members::roster_of(root).expect("roster");
    let member = roster
        .snapshot()
        .get(id)
        .cloned()
        .expect("member is listed");
    let agent = roster.resolve(&member).expect("remote member resolves");
    agent
        .create_delegation_session(root, None, "parent-session".into())
        .await
}

#[tokio::test]
async fn remote_member_is_listed_while_its_peer_is_unreachable() {
    let (remotes, peers, _node_id) = gpu_config(random_peer_id());
    let (root, _dir) = root_with_remote(&remotes, &peers).await;

    // Listed although no node manager of that peer exists.
    let snapshot = querymt_agent_runtime::delegation::members::roster_of(&root)
        .expect("roster")
        .snapshot();
    let member = snapshot.get("gpu").expect("gpu is listed");
    assert_eq!(member.location(), MemberLocation::Remote);
    assert_eq!(member.origin(), MemberOrigin::Config);

    // Delegating fails with an error that names the peer.
    let error = match open_session(&root, "gpu").await {
        Ok(_) => panic!("the peer is not reachable"),
        Err(error) => error,
    };
    assert!(
        error.message.contains("gpu-node"),
        "error must name the peer: {}",
        error.message
    );
    root.shutdown().await;
}

#[tokio::test]
async fn delegation_succeeds_once_the_peer_appears() {
    // The in-process peer is hosted by the test mesh, so its owner id is
    // the mesh's own peer id.
    let (remotes, peers, node_id) = gpu_config(*get_test_mesh().await.peer_id());
    let (root, _dir) = root_with_remote(&remotes, &peers).await;
    assert!(open_session(&root, "gpu").await.is_err(), "not there yet");

    // The peer's node manager is published after the runtime started.
    let peer = NodeManagerFixture::new_with_mesh().await;
    MeshRuntimeHandle::from(get_test_mesh().await.clone())
        .register_actor(
            peer.actor_ref.clone(),
            scoped_node_manager_for_peer(&MeshScopeId::lan_default(), &node_id),
        )
        .await;

    let (session_id, _) = open_session(&root, "gpu")
        .await
        .expect("the next delegation reaches the peer without a restart");
    let hosted = peer
        .actor_ref
        .ask(crate::ListRemoteSessions {
            offset: None,
            limit: None,
        })
        .await
        .expect("list peer sessions");
    assert!(
        hosted.sessions.iter().any(|s| s.session_id == session_id),
        "the session was created on the peer"
    );
    root.shutdown().await;
}

/// Covers agent-roster / members from every source are listed together.
#[tokio::test]
async fn members_from_every_source_are_listed_together() {
    let (remotes, peers, _node_id) = gpu_config(random_peer_id());
    let members = remote_members_from_config(&remotes, &peers).expect("remote members");
    let (root, _dir) = root_with_members(&[], Some(protocol_plans("writer")), members).await;

    let snapshot = querymt_agent_runtime::delegation::members::roster_of(&root)
        .expect("roster")
        .snapshot();
    let listed: Vec<(String, MemberOrigin, MemberLocation)> = snapshot
        .iter()
        .map(|m| (m.id().to_string(), m.origin(), m.location()))
        .collect();
    assert_eq!(
        listed,
        [
            ("gpu".into(), MemberOrigin::Config, MemberLocation::Remote),
            ("helper".into(), MemberOrigin::Config, MemberLocation::Local),
            (
                "writer".into(),
                MemberOrigin::Protocol,
                MemberLocation::Local
            ),
        ]
    );
    root.shutdown().await;
}

/// A delegated session on a remote member: the peer hosts the session,
/// the root is attached to it, and a client owns the parent session only.
struct RemoteDelegation {
    root: Arc<LocalAgentHandle>,
    peer: NodeManagerFixture,
    parent: String,
    child: String,
    owners: querymt_agent_runtime::acp::shared::SessionOwnerMap,
    events:
        tokio::sync::broadcast::Receiver<std::sync::Arc<querymt_agent_core::events::EventEnvelope>>,
    _dir: tempfile::TempDir,
}

impl RemoteDelegation {
    async fn start() -> Self {
        use querymt_agent_core::events::AgentEventKind;
        use querymt_agent_runtime::session::domain::ForkOrigin;

        let (remotes, peers, node_id) = gpu_config(*get_test_mesh().await.peer_id());
        let (root, dir) = root_with_remote(&remotes, &peers).await;
        let peer = NodeManagerFixture::new_with_mesh().await;
        MeshRuntimeHandle::from(get_test_mesh().await.clone())
            .register_actor(
                peer.actor_ref.clone(),
                scoped_node_manager_for_peer(&MeshScopeId::lan_default(), &node_id),
            )
            .await;

        // Subscribe the way every ACP transport does: the root's fanout only.
        let events = root.config.event_sink.fanout().subscribe();

        let parent = root
            .config
            .provider
            .history_store()
            .create_session(None, None, None, None)
            .await
            .unwrap()
            .public_id;
        let roster = querymt_agent_runtime::delegation::members::roster_of(&root).expect("roster");
        let member = roster.snapshot().get("gpu").cloned().expect("listed");
        let (child, _session_ref) = roster
            .resolve(&member)
            .expect("remote member resolves")
            .create_delegation_session(&root, None, parent.clone())
            .await
            .expect("the peer is reachable");

        // The client owns the parent session; the fork propagates ownership.
        let owners = querymt_agent_runtime::acp::shared::SessionOwnerMap::default();
        owners
            .lock()
            .await
            .entry(parent.clone())
            .or_default()
            .insert("conn-1".to_string());
        root.config
            .event_sink
            .emit_durable(
                &parent,
                AgentEventKind::SessionForked {
                    parent_session_id: parent.clone(),
                    child_session_id: child.clone(),
                    target_agent_id: "gpu".into(),
                    origin: ForkOrigin::Delegation,
                    fork_point_type:
                        querymt_agent_runtime::session::domain::ForkPointType::ProgressEntry,
                    fork_point_ref: "1".into(),
                    instructions: None,
                    selected_model_id: None,
                    selected_provider_node_id: None,
                },
            )
            .await
            .unwrap();
        Self {
            root,
            peer,
            parent,
            child,
            owners,
            events,
            _dir: dir,
        }
    }

    /// Waits for an event of the child session on the root's fanout that
    /// `conn-1` owns and `wanted` accepts.
    async fn next_child_event(
        &mut self,
        wanted: impl Fn(&querymt_agent_core::events::AgentEventKind) -> bool,
    ) -> querymt_agent_core::events::EventEnvelope {
        loop {
            let event =
                tokio::time::timeout(std::time::Duration::from_secs(10), self.events.recv())
                    .await
                    .expect("the child's event arrives on the root's fanout")
                    .expect("fanout open");
            // Every event goes through the ownership check: the parent's
            // `SessionForked` is what extends ownership to the child.
            let owned =
                querymt_agent_runtime::acp::shared::is_event_owned(&self.owners, "conn-1", &event)
                    .await;
            if owned && event.session_id() == self.child && wanted(event.kind()) {
                return std::sync::Arc::unwrap_or_clone(event);
            }
        }
    }
}

/// A delegated session is an attached, bookmarked remote session, yet it
/// belongs to its parent: neither the bookmark listing nor the owner's
/// session listing may offer it as a user session.
#[tokio::test]
async fn delegated_remote_session_is_not_listed_as_a_user_session() {
    use querymt_agent_runtime::api::{AgentSessions, ListSessionsOptions, RemoteSessionMode};

    let (remotes, peers, node_id) = gpu_config(*get_test_mesh().await.peer_id());
    let members = remote_members_from_config(&remotes, &peers).expect("remote members");
    let (root, _dir, storage) = root_with_members_and_storage(&[], None, members).await;
    root.set_mesh(get_test_mesh().await.clone());
    let peer = NodeManagerFixture::new_with_mesh().await;
    MeshRuntimeHandle::from(get_test_mesh().await.clone())
        .register_actor(
            peer.actor_ref.clone(),
            scoped_node_manager_for_peer(&MeshScopeId::lan_default(), &node_id),
        )
        .await;
    let (child, _) = open_session(&root, "gpu")
        .await
        .expect("the peer is reachable");

    // The session is attached and bookmarked, like any remote session.
    assert!(
        root.registry
            .lock()
            .await
            .remote_sessions()
            .iter()
            .any(|(id, _, _)| *id == child)
    );
    use querymt_agent_runtime::session::backend::StorageBackend;
    let sessions = AgentSessions::new(
        root.clone(),
        storage.view_store().expect("view store"),
        storage.session_store(),
        None,
    );

    // Bookmark and attached-session listing.
    let page = sessions
        .list(ListSessionsOptions {
            remote: RemoteSessionMode::Bookmarks,
            ..Default::default()
        })
        .await
        .expect("list with remote bookmarks");
    let listed: Vec<&str> = page
        .groups
        .iter()
        .flat_map(|group| group.sessions.iter())
        .map(|session| session.session_id.as_str())
        .collect();
    assert!(
        !listed.contains(&child.as_str()),
        "delegated session listed from bookmarks: {listed:?}"
    );

    // Owner listing, as `session/list` with `remoteNodeIds` does.
    let request: querymt_agent_core::protocol::ListSessionsRequest = serde_json::from_value(
        serde_json::json!({"_meta": {"remoteNodeIds": [node_id], "session_scope": "root"}}),
    )
    .unwrap();
    let page = sessions
        .list_for_acp(request)
        .await
        .expect("list owner sessions");
    assert!(
        page.sessions
            .iter()
            .all(|session| session.session_id.to_string() != child),
        "delegated session listed from the owner"
    );

    // The owner knows it is a delegated session: any viewer of that peer
    // sees the origin, and the owner's own root listing leaves it out.
    let hosted = peer
        .actor_ref
        .ask(crate::ListRemoteSessions {
            offset: None,
            limit: None,
        })
        .await
        .expect("list peer sessions");
    let on_peer = hosted
        .sessions
        .iter()
        .find(|session| session.session_id == child)
        .expect("the peer hosts the session");
    assert_eq!(on_peer.fork_origin.as_deref(), Some("delegation"));
    let roots = peer
        .actor_ref
        .ask(crate::ListRemoteSessionsWithLifecycle {
            offset: None,
            limit: None,
            cwd: None,
            scope: querymt_agent_runtime::session::projection::SessionScope::Root,
            lifecycle: Default::default(),
        })
        .await
        .expect("list peer root sessions");
    assert!(
        roots
            .sessions
            .iter()
            .all(|row| row.session.session_id != child),
        "the owner lists a delegated session as a root session"
    );

    // Startup reattachment skips it.
    let bookmark = storage
        .session_store()
        .get_remote_session_bookmark(&child)
        .await
        .unwrap()
        .expect("the delegated session is bookmarked");
    assert_eq!(
        bookmark.fork_origin,
        Some(querymt_agent_runtime::session::domain::ForkOrigin::Delegation)
    );
    let resolver = root
        .ports()
        .endpoint_resolver()
        .expect("the mesh resolves endpoints");
    let error = match resolver.reattach_from_bookmark(&root, &bookmark).await {
        Ok(_) => panic!("a delegated session must not be reattached at startup"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("delegated remote session"),
        "{error}"
    );
    root.shutdown().await;
}

#[tokio::test]
async fn remote_member_activity_reaches_the_parents_client() {
    use querymt_agent_core::events::AgentEventKind;

    let mut delegation = RemoteDelegation::start().await;

    // The peer's session runs and emits on the peer's own event stream.
    let peer_sink = delegation.peer.config.event_sink.clone();
    peer_sink
        .emit_durable(
            &delegation.child,
            AgentEventKind::ToolCallStart {
                tool_call_id: "call-1".into(),
                tool_name: "read_tool".into(),
                arguments: "{}".into(),
            },
        )
        .await
        .unwrap();
    peer_sink
        .emit_durable(
            &delegation.child,
            AgentEventKind::AssistantMessageStored {
                content: "done".into(),
                thinking: None,
                reasoning_parts: vec![],
                message_id: None,
            },
        )
        .await
        .unwrap();

    let envelope = delegation
        .next_child_event(|kind| {
            matches!(kind, AgentEventKind::ToolCallStart { tool_name, .. } if tool_name == "read_tool")
        })
        .await;
    delegation
        .next_child_event(|kind| {
            matches!(kind, AgentEventKind::AssistantMessageStored { content, .. } if content == "done")
        })
        .await;

    // A connection that does not own the parent gets nothing.
    assert!(
        !querymt_agent_runtime::acp::shared::is_event_owned(
            &delegation.owners,
            "conn-2",
            &envelope
        )
        .await
    );
    delegation.root.shutdown().await;
}

#[tokio::test]
async fn remote_member_interaction_reaches_the_user() {
    use querymt_agent_core::events::AgentEventKind;
    use querymt_agent_core::protocol::{
        PermissionOption, PermissionOptionId, PermissionOptionKind, RequestPermissionRequest,
        ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
    };
    use querymt_agent_runtime::elicitation::{
        ElicitationResolution, ElicitationResponse, claim_live_elicitation_delivery,
        register_pending_permission, resolve_claimed_elicitation,
    };

    let mut delegation = RemoteDelegation::start().await;
    let child = delegation.child.clone();

    // The remote turn asks for a permission and waits for the answer.
    let request = RequestPermissionRequest::new(
        child.clone(),
        ToolCallUpdate::new(
            ToolCallId::from("remote-call".to_string()),
            ToolCallUpdateFields::new().title("Run shell"),
        ),
        vec![PermissionOption::new(
            PermissionOptionId::from("allow_once"),
            "Allow once",
            PermissionOptionKind::AllowOnce,
        )],
    );
    // The root started the child's turn over the mesh (here: this node is
    // both), and only the peer that started a turn may answer its requests.
    let run_id = querymt_agent_core::model::TurnId::new();
    {
        use querymt_remote::peer_access::{GrantStore, PeerGrant, PeerGrantKey};
        let mesh = get_test_mesh().await;
        let node = querymt_remote::NodeId::from_peer_id(*mesh.peer_id());
        let store: std::sync::Arc<dyn GrantStore> = mesh.quota_store().clone();
        let root_peer = crate::peer_turn::PeerTurn::test_peer(
            PeerGrantKey {
                host: node.clone(),
                peer: node,
            },
            PeerGrant::Full,
            store,
        );
        let child_actor = delegation
            .peer
            .registry
            .lock()
            .await
            .local_actor_ref(&child)
            .expect("the peer hosts the child session")
            .clone();
        let child_session = querymt_agent_runtime::agent::local_session::LocalSession::new(
            child.clone(),
            child_actor,
        );
        crate::test_helpers::seed_peer_run(&child_session, run_id, root_peer).await;
    }
    let (tx, waiter) = tokio::sync::oneshot::channel();
    register_pending_permission(
        &delegation.peer.config.pending_elicitations,
        "remote-perm".to_string(),
        child.clone(),
        request.clone(),
        Some(run_id.to_string()),
        Some("remote-call".to_string()),
        tx,
    )
    .await;
    delegation
        .peer
        .config
        .event_sink
        .emit_durable(
            &child,
            AgentEventKind::PermissionRequested {
                permission_id: "remote-perm".into(),
                task_id: None,
                tool_name: "shell".into(),
                reason: "needs permission".into(),
                tool_call_id: "remote-call".into(),
                request: Some(request),
            },
        )
        .await
        .unwrap();

    // The request reaches the client that owns the parent session ...
    delegation
        .next_child_event(|kind| {
            matches!(kind, AgentEventKind::PermissionRequested { permission_id, .. } if permission_id == "remote-perm")
        })
        .await;
    assert_ne!(child, delegation.parent);

    // ... which claims it through the root and answers it.
    let claim = claim_live_elicitation_delivery(&delegation.root, &child, "remote-perm", "conn-1")
        .await
        .expect("the root reaches the pending request on the peer");
    let resolution = resolve_claimed_elicitation(
        &delegation.root,
        &child,
        "remote-perm",
        "conn-1",
        claim.delivery_generation,
        ElicitationResponse::permission_selected("allow_once"),
    )
    .await
    .expect("answer routed to the peer");
    assert_eq!(resolution, ElicitationResolution::Resolved);

    // The answer resumes the remote turn.
    let answer = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
        .await
        .expect("remote turn resumed")
        .expect("answer");
    assert_eq!(answer.selected_permission_option(), Some("allow_once"));
    delegation.root.shutdown().await;
}

/// Covers agent-extensions / Delegate created after the mesh was joined: a
/// member added to the roster after the root joined the mesh is derived with
/// the mesh's installer, so it joins the mesh as it is built.
#[tokio::test]
async fn member_created_after_the_mesh_was_joined_joins_it() {
    use querymt_agent_runtime::config::MemberBuildSpec;
    use querymt_agent_runtime::delegation::roster::AgentId;

    let (root, _dir) = root_with_members(&["delegate"], None, vec![]).await;
    root.set_mesh(get_test_mesh().await.clone());

    let mut spec = MemberBuildSpec::new(AgentId::try_from("late").unwrap());
    spec.llm_config = Some(
        querymt::LLMParams::new()
            .provider("mock")
            .model("mock-model"),
    );
    root.add_roster_spec(spec).await.expect("member is added");

    let member = querymt_agent_runtime::delegation::members::roster_of(&root)
        .expect("roster")
        .local_member("late")
        .expect("the member is built");
    assert!(member.mesh().is_some(), "the new member joined the mesh");
    root.shutdown().await;
}
