//! Mesh behaviour of the agent handle (task 6.6): confined delegation
//! sessions under a peer's authority, a remote member added at runtime and
//! undo on a session another node owns.

use std::sync::Arc;

use anyhow::Result;
use querymt_agent_core::protocol::{Error, ExtRequest};
use querymt_agent_runtime::agent::LocalAgentHandle;
use querymt_agent_runtime::delegation::root_fixtures::root_over_with_extensions;
use querymt_agent_runtime::send_agent::SendAgent as _;
use querymt_agent_runtime::test_utils::{MockLlmProvider, UndoTestFixture};
use serde_json::{Value, json};

use crate::handle::remote_mesh::RemoteMeshExt as _;

fn raw(value: &Value) -> Arc<serde_json::value::RawValue> {
    Arc::from(serde_json::value::RawValue::from_string(value.to_string()).unwrap())
}

async fn call(root: &LocalAgentHandle, method: &str, params: Value) -> Result<Value, Error> {
    let response = root
        .ext_method(ExtRequest::new(method, raw(&params)))
        .await?;
    Ok(serde_json::from_str(response.0.get()).expect("valid JSON"))
}

mod confined_delegation {
    use super::*;
    use querymt_agent_runtime::agent::LocalAgentHandle;

    use crate::peer_turn::PeerTurn;
    use querymt_agent_runtime::agent::session_actor::TurnAuthority;
    use querymt_agent_runtime::test_utils::{MockLlmProvider, SharedLlmProvider, TestAgent};
    use querymt_remote::{
        NodeId,
        peer_access::{GrantStore, PeerGrant, PeerGrantKey},
    };

    #[tokio::test]
    async fn confined_child_finalization_failure_rolls_back_before_export() {
        let (plugins, _plugins_dir) =
            querymt_agent_runtime::test_utils::empty_plugin_registry().unwrap();
        let storage_dir = tempfile::tempdir().unwrap();
        let path = storage_dir.path().join("test.sqlite");
        let storage = Arc::new(
            querymt_agent_runtime::session::sqlite_storage::SqliteStorage::connect(path.clone())
                .await
                .unwrap(),
        );
        let config = Arc::new(
            querymt_agent_runtime::agent::agent_config_builder::AgentConfigBuilder::new(
                Arc::new(plugins),
                storage,
                querymt::LLMParams::new().provider("mock").model("mock"),
            )
            .build(),
        );
        let parent = config
            .provider
            .history_store()
            .create_session(None, None, None, None)
            .await
            .unwrap();
        let handle = LocalAgentHandle::from_config(config);
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch("CREATE TRIGGER fail_child_setup BEFORE INSERT ON event_journal BEGIN SELECT RAISE(ABORT, 'fixture journal failure'); END;").unwrap();
        let result = handle
            .create_confined_delegation_session(parent.public_id, &TurnAuthority::Local)
            .await;
        assert!(result.is_err());
        assert!(format!("{:?}", result.err().unwrap()).contains("fixture journal failure"));
        assert!(handle.registry.lock().await.is_empty());
        let rows: i64 = db
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn confined_child_creates_no_workspace_and_refuses_stale_origin() {
        let fixture =
            TestAgent::with_mock_provider(SharedLlmProvider::new(MockLlmProvider::new(), vec![]))
                .await;
        let store = Arc::new(querymt_remote::MeshAccessStore::new(
            querymt_remote::MeshStateStore::shared(
                &fixture._tempdir.path().join("mesh_state.json"),
            )
            .unwrap(),
        ));
        let key = PeerGrantKey {
            host: NodeId::from_peer_id(libp2p::PeerId::random()),
            peer: NodeId::from_peer_id(libp2p::PeerId::random()),
        };
        let initial = store
            .replace_grant(
                &key,
                uuid::Uuid::nil(),
                PeerGrant::Custom {
                    sessions: true,
                    filesystem: false,
                    shell: false,
                    providers: vec![],
                },
            )
            .await
            .unwrap();
        let authority = TurnAuthority::External(PeerTurn::test_peer(
            key.clone(),
            initial.grant,
            store.clone(),
        ));
        let parent = fixture.new_turn_session_id().await;
        let (child, session_ref) = fixture
            .handle
            .create_confined_delegation_session(parent.clone(), &authority)
            .await
            .unwrap();
        let row = fixture
            .config
            .provider
            .history_store()
            .get_session(&child)
            .await
            .unwrap()
            .unwrap();
        assert!(row.cwd.is_none());
        let Some(actor) = session_ref.local().map(|local| local.actor().clone()) else {
            panic!("expected local child");
        };
        actor.kill();
        actor.wait_for_shutdown().await;
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if fixture.handle.registry.lock().await.get(&child).is_none() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("confined child evicted on shutdown");
        store
            .replace_grant(&key, initial.revision, PeerGrant::None)
            .await
            .unwrap();
        assert!(
            fixture
                .handle
                .create_confined_delegation_session(parent, &authority)
                .await
                .is_err()
        );
    }
}

/// What a restricted peer turn may not do where the owner runs hooks: the
/// hooks can implement admission rules the peer's grant does not know.
mod restricted_turns_and_owner_hooks {
    use super::*;
    use crate::peer_turn::PeerTurn;
    use kameo::actor::Spawn;
    use querymt_agent_core::protocol::PromptRequest;
    use querymt_agent_runtime::agent::agent_config::AgentConfig;
    use querymt_agent_runtime::agent::agent_config_builder::AgentConfigBuilder;
    use querymt_agent_runtime::agent::core::{McpToolState, SessionRuntime};
    use querymt_agent_runtime::agent::messages::Prompt;
    use querymt_agent_runtime::agent::session_actor::{SessionActor, TurnAuthority};
    use querymt_agent_runtime::error::AgentError;
    use querymt_agent_runtime::extension::scripted_stage_tests::{
        Stages, state_owner_rules_and_workspace_changes,
    };
    use querymt_remote::{
        NodeId,
        peer_access::{GrantStore, GrantStoreError, PeerGrant, PeerGrantKey, PeerGrantState},
    };
    use std::collections::HashMap;

    /// A store that answers every key with a restricted grant.
    struct Restricted;

    fn grant() -> PeerGrant {
        PeerGrant::Custom {
            sessions: true,
            filesystem: false,
            shell: false,
            providers: vec![querymt_remote::peer_access::ProviderGrant {
                provider_id: "mock".into(),
                models: querymt_remote::peer_access::ModelSelection::All,
            }],
        }
    }

    #[async_trait::async_trait]
    impl GrantStore for Restricted {
        async fn grant(&self, _: &PeerGrantKey) -> Result<PeerGrantState, GrantStoreError> {
            Ok(PeerGrantState {
                grant: grant(),
                ..Default::default()
            })
        }

        async fn replace_grant(
            &self,
            _: &PeerGrantKey,
            _: uuid::Uuid,
            _: PeerGrant,
        ) -> Result<PeerGrantState, GrantStoreError> {
            unreachable!("the grant is fixed")
        }

        async fn managed_peers(&self, _: &NodeId) -> Result<Vec<NodeId>, GrantStoreError> {
            unreachable!("not listing peers")
        }
    }

    /// The two predicates, as the hooks extension registers them when it is
    /// enabled.
    fn owner_rules() -> Stages {
        Stages::new(state_owner_rules_and_workspace_changes)
    }

    async fn config() -> (AgentConfig, tempfile::TempDir) {
        let (plugins, dir) = querymt_agent_runtime::test_utils::empty_plugin_registry().unwrap();
        let storage = Arc::new(
            querymt_agent_runtime::session::sqlite_storage::SqliteStorage::connect(
                ":memory:".into(),
            )
            .await
            .unwrap(),
        );
        let builder = AgentConfigBuilder::new(
            Arc::new(plugins),
            storage,
            querymt::LLMParams::new().provider("mock").model("mock"),
        );
        (builder.build(), dir)
    }

    fn authority() -> TurnAuthority {
        PeerTurn::test_authority(grant(), Arc::new(Restricted))
    }

    async fn prompt_error_code(stages: Option<Stages>) -> Option<AgentError> {
        let (mut config, _dir) = config().await;
        if let Some(stages) = stages {
            stages.apply(&mut config);
        }
        let config = Arc::new(config);
        let session = config
            .provider
            .create_session(None, None, &Default::default())
            .await
            .unwrap();
        let session_id = session.session().public_id.clone();
        let actor = SessionActor::spawn(SessionActor::new(
            config,
            session_id.clone(),
            SessionRuntime::new(None, HashMap::new(), McpToolState::empty()),
        ));
        actor.wait_for_startup().await;
        let mut prompt = Prompt::new(PromptRequest::new(
            session_id,
            vec![querymt_agent_core::protocol::ContentBlock::from("hello")],
        ));
        prompt.authority = authority();
        let result = tokio::time::timeout(std::time::Duration::from_secs(30), actor.ask(prompt))
            .await
            .expect("the prompt answers");
        match result {
            Err(kameo::error::SendError::HandlerError(error)) => Some(error),
            _ => None,
        }
    }

    #[tokio::test]
    async fn restricted_prompt_turn_is_refused_while_owner_hooks_are_enabled() {
        assert!(matches!(
            prompt_error_code(Some(owner_rules())).await,
            Some(AgentError::MeshAccessDenied)
        ));
        // The refusal is the hooks': the same turn without them is admitted.
        assert!(!matches!(
            prompt_error_code(None).await,
            Some(AgentError::MeshAccessDenied)
        ));
    }

    #[tokio::test]
    async fn confined_delegation_session_is_refused_while_owner_hooks_are_enabled() {
        for (stages, refused) in [(Some(owner_rules()), true), (None, false)] {
            let (config, _dir) = config().await;
            let parent = config
                .provider
                .history_store()
                .create_session(None, None, None, None)
                .await
                .unwrap();
            let handle = LocalAgentHandle::from_config_with(
                Arc::new(config),
                stages.map(Stages::factories).unwrap_or_default(),
            );
            let result = handle
                .create_confined_delegation_session(parent.public_id, &authority())
                .await;
            assert_eq!(result.is_err(), refused);
        }
    }
}

#[tokio::test]
async fn added_remote_member_is_listed() {
    let (root, _dir, _) = root_over_with_extensions(
        crate::extension::factories(),
        Some(Arc::new(crate::extension::factories)),
        MockLlmProvider::new(),
        &[],
        None,
        vec![],
        false,
    )
    .await;
    root.set_mesh(crate::test_helpers::fixtures::get_test_mesh().await.clone());
    let response = call(
        &root,
        "querymt/agents/add",
        json!({"agent": {"kind": "remote", "id": "gpu", "name": "GPU", "peer": "gpu-node"}}),
    )
    .await
    .unwrap();
    assert_eq!(response["generation"], 1);

    let list = call(&root, "querymt/agents/list", json!({})).await.unwrap();
    assert_eq!(list["agents"][0]["id"], "gpu");
    assert_eq!(list["agents"][0]["origin"], "runtime");
    assert_eq!(list["agents"][0]["location"], "remote");
    root.shutdown().await;
}

/// An attaching agent with full access undoes and then redoes a turn of a
/// session that another node owns, through the session wire: the owner
/// restores the same files as for a local undo and redo.
#[tokio::test]
async fn undo_on_a_session_owned_by_another_node() -> Result<()> {
    use crate::test_helpers::fixtures::remote_session_over_test_mesh;
    use querymt_agent_runtime::extension::SessionEndpoint;

    // The owner: a session with a recorded turn, one file changed by it.
    let owner = UndoTestFixture::new().await?;
    owner.write_file("test.txt", "original")?;
    owner.write_file("kept.txt", "untouched")?;
    let session_id = owner.create_session().await?;
    let user_msg_id = owner
        .add_user_message(&session_id, "Change the file")
        .await?;
    let (turn_id, pre_snapshot) = owner.take_pre_snapshot(&session_id).await?;
    owner.write_file("test.txt", "modified")?;
    owner
        .take_post_snapshot(&session_id, &turn_id, &pre_snapshot)
        .await?;
    assert_eq!(owner.read_file("test.txt")?, "modified");

    // The attaching agent reaches the session through the owner's gateway.
    let Some(actor) = owner
        .handle
        .registry
        .lock()
        .await
        .get(&session_id)
        .expect("the session is registered")
        .local()
        .map(|local| local.actor().clone())
    else {
        panic!("the owner's session is local");
    };
    let remote = remote_session_over_test_mesh(
        &actor,
        &session_id,
        owner.handle.config.event_sink.fanout().clone(),
    )
    .await;
    assert!(remote.is_remote());

    let undone = remote
        .undo(user_msg_id.clone())
        .await
        .expect("undo through the session wire");
    assert_eq!(owner.read_file("test.txt")?, "original");
    assert_eq!(owner.read_file("kept.txt")?, "untouched");
    assert_eq!(undone.reverted_files, vec!["test.txt".to_string()]);
    assert_eq!(undone.message_id, user_msg_id);

    let redone = remote.redo().await.expect("redo through the session wire");
    assert!(redone.restored);
    assert_eq!(owner.read_file("test.txt")?, "modified");
    assert_eq!(owner.read_file("kept.txt")?, "untouched");
    Ok(())
}
