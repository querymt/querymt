//! `build_root`: when a runtime's root may delegate.

use super::root_fixtures::*;
use super::root_middleware_tests::real_middleware;
use crate::DelegationHandle as _;
use crate::RosterHandle as _;
use querymt_agent_runtime::agent::AgentRuntime;
use querymt_agent_runtime::config::ToolRef;
use querymt_agent_runtime::test_utils::MockLlmProvider;
use std::sync::Arc;

#[tokio::test]
async fn every_member_shares_the_runtime_event_stream() {
    let (root, _dir) = root_with_member_and_plans(&[], Some(protocol_plans("writer"))).await;
    let root_fanout = root.config.event_sink.fanout().clone();
    let roster = crate::members::roster_of(&root).expect("root has a roster");

    for id in ["helper", "writer"] {
        let member = roster
            .snapshot()
            .get(id)
            .cloned()
            .unwrap_or_else(|| panic!("member `{id}` is listed"));
        let member = roster
            .resolve(&member)
            .unwrap_or_else(|e| panic!("member `{id}` resolves: {e}"));
        let member = member.as_local().expect("local member").clone();
        assert!(
            Arc::ptr_eq(member.event_fanout(), &root_fanout),
            "member `{id}` did not use the runtime event stream"
        );
    }
    root.shutdown().await;
}

#[tokio::test]
async fn protocol_target_activity_reaches_the_parents_client() {
    use querymt_agent_core::events::{AgentEventKind, EventEnvelope};
    use querymt_agent_runtime::acp::shared::{SessionOwnerMap, is_event_owned};
    use querymt_agent_runtime::session::domain::ForkOrigin;

    let (root, _dir) = root_with_member_and_plans(&[], Some(protocol_plans("writer"))).await;

    // Subscribe the way every ACP transport does: the root's fanout only.
    let mut events = root.config.event_sink.fanout().subscribe();

    // The protocol target is built after the client subscribed.
    let roster = crate::members::roster_of(&root).expect("root has a roster");
    let member = roster.snapshot().get("writer").cloned().expect("listed");
    let member = roster.resolve(&member).expect("writer builds");
    let member = member.as_local().expect("local member").clone();

    let store = root.config.provider.history_store();
    let parent = store
        .create_session(None, None, None, None)
        .await
        .unwrap()
        .public_id;
    let child = store
        .create_session(
            None,
            None,
            Some(parent.clone()),
            Some(ForkOrigin::Delegation),
        )
        .await
        .unwrap()
        .public_id;

    // The client owns the parent session only.
    let owners = SessionOwnerMap::default();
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
                target_agent_id: "writer".into(),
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
    // The child's activity goes through the member's own sink.
    member
        .config
        .event_sink
        .emit_durable(
            &child,
            AgentEventKind::ToolCallStart {
                tool_call_id: "call-1".into(),
                tool_name: "read_tool".into(),
                arguments: "{}".into(),
            },
        )
        .await
        .unwrap();
    member
        .config
        .event_sink
        .emit_durable(
            &child,
            AgentEventKind::AssistantMessageStored {
                content: "done".into(),
                thinking: None,
                reasoning_parts: vec![],
                message_id: None,
            },
        )
        .await
        .unwrap();

    let mut delivered = Vec::new();
    while delivered.len() < 3 {
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv())
            .await
            .expect("event arrives on the root's fanout")
            .expect("fanout open");
        if is_event_owned(&owners, "conn-1", &event).await {
            delivered.push(std::sync::Arc::unwrap_or_clone(event));
        }
    }
    let child_kinds: Vec<&AgentEventKind> = delivered
        .iter()
        .filter(|e| e.session_id() == child)
        .map(EventEnvelope::kind)
        .collect();
    assert!(
        child_kinds
            .iter()
            .any(|k| matches!(k, AgentEventKind::ToolCallStart { tool_name, .. } if tool_name == "read_tool")),
        "tool event of the child reached the parent's client"
    );
    assert!(
        child_kinds
            .iter()
            .any(|k| matches!(k, AgentEventKind::AssistantMessageStored { content, .. } if content == "done")),
        "message event of the child reached the parent's client"
    );
    // A connection that does not own the parent gets nothing.
    assert!(!is_event_owned(&owners, "conn-2", &delivered[1]).await);
    root.shutdown().await;
}

#[tokio::test]
async fn member_agents_are_not_offered_the_delegate_tool() {
    // `helper` has no `tools` restriction, so it gets every built-in that a
    // member may have; `delegate` is not one of them.
    let (root, _dir) = root_with_member(&[]).await;
    assert!(
        root.config.tool_registry.find("delegate").is_some(),
        "the root itself is offered `delegate`"
    );
    let roster = crate::members::roster_of(&root).expect("root has a roster");
    let member = roster
        .snapshot()
        .get("helper")
        .cloned()
        .expect("member `helper` is listed");
    let member = roster.resolve(&member).expect("helper resolves");
    let member = member.as_local().expect("local member").clone();
    assert!(
        member.config.tool_registry.find("delegate").is_none(),
        "a member's tool list must not contain `delegate`"
    );
    assert!(
        crate::members::roster_of(&member).is_none(),
        "a member has no roster of its own"
    );
    assert!(member.delegation_orchestrator().is_none());
    root.shutdown().await;
}

#[tokio::test]
async fn delegation_is_disabled() {
    // The root's tools exclude `delegate`: protocol targets stay out of the
    // roster, no service runs, and configured members are still listed.
    let (root, _dir) =
        root_with_member_and_plans(&["read_tool"], Some(protocol_plans("writer"))).await;
    assert!(root.delegation_orchestrator().is_none());
    assert!(root.config.tool_registry.find("delegate").is_none());
    let snapshot = crate::members::roster_of(&root).expect("roster").snapshot();
    let ids: Vec<String> = snapshot.iter().map(|m| m.id().to_string()).collect();
    assert_eq!(ids, ["helper"]);
    root.shutdown().await;
}

#[tokio::test]
async fn unrestricted_agent_can_delegate() {
    let (root, _dir) = root_with_member(&[]).await;
    assert!(
        root.config.tool_registry.find("delegate").is_some(),
        "root tool list must contain `delegate`"
    );
    assert!(root.config.tool_config.allows(ToolRef::builtin("delegate")));
    assert!(
        root.delegation_orchestrator().is_some(),
        "an unrestricted root must run a delegation service"
    );
    root.shutdown().await;
}

#[tokio::test]
async fn agent_whose_tools_exclude_delegate_cannot_delegate() {
    let (root, _dir) = root_with_member(&["read_tool"]).await;
    assert!(
        root.config.tool_registry.find("delegate").is_none(),
        "root tool list must not contain `delegate`"
    );
    assert!(!root.config.tool_config.allows(ToolRef::builtin("delegate")));
    assert!(
        root.delegation_orchestrator().is_none(),
        "a root that cannot call `delegate` must not run a service"
    );
    root.shutdown().await;
}

/// Covers session-tool-inventory / The inventory covers every session running
/// on the agent, for a session run by a member: its actor is in the member's
/// registry, not the root's.
#[tokio::test]
async fn tool_inventory_of_a_member_hosted_session() {
    use querymt_agent_runtime::send_agent::SendAgent;
    let (root, dir) = root_with_member(&[]).await;
    let helper = crate::members::roster_of(&root)
        .expect("roster")
        .local_member("helper")
        .expect("helper builds");
    let (session_id, _) = helper
        .create_delegation_session(
            Some(dir.path().display().to_string()),
            "parent-session".into(),
        )
        .await
        .expect("member session");
    assert!(root.registry.lock().await.get(&session_id).is_none());

    let params = serde_json::json!({ "sessionId": session_id });
    let response = root
        .ext_method(querymt_agent_runtime::acp::protocol::ExtRequest::new(
            "querymt/session/tools",
            Arc::from(serde_json::value::RawValue::from_string(params.to_string()).unwrap()),
        ))
        .await
        .expect("the inventory of the member's session");
    let inventory: querymt_agent_runtime::control::tool_inventory::ToolInventoryResponse =
        serde_json::from_str(response.0.get()).unwrap();
    assert_eq!(inventory.session_id, session_id);
    assert!(!inventory.tools.is_empty());
    root.shutdown().await;
}

/// The root finds the member that hosts a session through the `SessionHost`
/// list (`member_hosting_session`): an idle session of a member is unloaded
/// there, and one a running delegation holds is busy and stays loaded.
#[tokio::test]
async fn member_hosted_session_is_unloaded_idle_and_kept_while_held() {
    let (root, dir) = root_with_member(&[]).await;
    let helper = crate::members::roster_of(&root)
        .expect("roster")
        .local_member("helper")
        .expect("helper builds");
    let (session_id, _) = helper
        .create_delegation_session(
            Some(dir.path().display().to_string()),
            "parent-session".into(),
        )
        .await
        .expect("member session");
    assert!(root.registry.lock().await.get(&session_id).is_none());
    assert!(helper.registry.lock().await.get(&session_id).is_some());
    // `owned_session_ref` asks the profile hosts only: the members' host
    // answers without a profile and is skipped (the ACP load paths).
    assert!(
        root.owned_session_ref(&session_id).await.is_none(),
        "a member's session is not owned by the root"
    );

    let hold = helper.hold_session(&session_id, None);
    assert!(
        root.session_is_busy(&session_id).await.unwrap(),
        "a held member session is busy when asked of the root"
    );
    assert!(
        root.unload_session_if_idle(&session_id).await.unwrap(),
        "a held member session is reported busy and left alone"
    );
    assert!(
        helper.registry.lock().await.get(&session_id).is_some(),
        "the held session was not unloaded"
    );

    drop(hold);
    assert!(!root.session_is_busy(&session_id).await.unwrap());
    assert!(!root.unload_session_if_idle(&session_id).await.unwrap());
    assert!(
        helper.registry.lock().await.get(&session_id).is_none(),
        "the idle member session was unloaded in its member"
    );
    root.shutdown().await;
}

/// Changing the roster of a running root (design D9).
mod roster_changes {
    use super::*;
    use crate::member::MemberSpec;
    use crate::roster::{MemberOrigin, RosterError};
    use async_trait::async_trait;
    use querymt::chat::Tool;
    use querymt_agent_core::events::AgentEventKind;
    use querymt_agent_runtime::acp::protocol::{
        ContentBlock, NewSessionRequest, PromptRequest, TextContent,
    };
    use querymt_agent_runtime::send_agent::SendAgent as _;
    use querymt_agent_runtime::session::domain::{Delegation, DelegationStatus};
    use querymt_agent_runtime::test_utils::MockChatResponse;
    use querymt_agent_runtime::tools::{ToolContext, ToolError};
    use std::sync::Mutex;

    type Seen = Arc<Mutex<Vec<Vec<Tool>>>>;

    struct NoContext;

    #[async_trait]
    impl ToolContext for NoContext {
        fn session_id(&self) -> &str {
            "sess-test"
        }
        fn cwd(&self) -> Option<&std::path::Path> {
            None
        }
        async fn record_progress(
            &self,
            _kind: &str,
            _content: String,
            _metadata: Option<serde_json::Value>,
        ) -> Result<String, ToolError> {
            Ok(String::new())
        }
    }

    fn spec(id: &str) -> MemberSpec {
        serde_json::from_value(serde_json::json!({
            "kind": "local", "id": id, "provider": "mock", "model": "mock-model",
            "description": format!("{id} description")
        }))
        .expect("member spec")
    }

    /// A mock that answers every call with plain text and records the tools of
    /// every request. `gate` makes each answer wait for a release.
    fn scripted(
        seen: &Seen,
        gate: Option<(Arc<tokio::sync::Notify>, std::sync::mpsc::Receiver<()>)>,
    ) -> MockLlmProvider {
        let mut mock = MockLlmProvider::new();
        let gate = gate.map(|(entered, release)| (entered, Mutex::new(release)));
        let gate = Arc::new(gate);
        let wait = move || {
            if let Some((entered, release)) = gate.as_ref() {
                entered.notify_one();
                let _ = release
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(10));
            }
        };
        let wait = Arc::new(wait);
        let on_chat = wait.clone();
        mock.expect_chat().returning(move |_| {
            on_chat();
            Ok(MockChatResponse::text_only("Task complete").into())
        });
        let record = seen.clone();
        mock.expect_chat_with_tools().returning(move |_, tools| {
            record
                .lock()
                .unwrap()
                .push(tools.map(<[Tool]>::to_vec).unwrap_or_default());
            wait();
            Ok(MockChatResponse::text_only("Task complete").into())
        });
        mock.expect_tools().return_const(None).times(0..);
        mock
    }

    async fn plain_root() -> (Arc<AgentRuntime>, tempfile::TempDir, Seen) {
        let seen = Seen::default();
        let (root, dir, _) = root_over(
            scripted(&seen, None),
            &[],
            None,
            vec![],
            false,
            real_middleware(),
        )
        .await;
        (root, dir, seen)
    }

    async fn new_session(root: &AgentRuntime) -> String {
        root.new_session(NewSessionRequest::new(std::env::temp_dir()))
            .await
            .expect("session")
            .session_id
            .to_string()
    }

    async fn run_turn(root: &AgentRuntime, session: &str) {
        let request = PromptRequest::new(
            session.to_string(),
            vec![ContentBlock::Text(TextContent::new("hello"))],
        );
        tokio::time::timeout(std::time::Duration::from_secs(10), root.prompt(request))
            .await
            .expect("turn finishes")
            .expect("turn succeeds");
    }

    /// The enum of the `delegate` tool in the last request the model saw.
    fn offered_targets(seen: &Seen) -> Vec<String> {
        let seen = seen.lock().unwrap();
        let tools = seen.last().expect("the model was called");
        let delegate = tools
            .iter()
            .find(|tool| tool.function.name == "delegate")
            .expect("delegate tool is offered");
        delegate.function.parameters["properties"]["target_agent_id"]["enum"]
            .as_array()
            .map(|ids| {
                ids.iter()
                    .map(|id| id.as_str().unwrap().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Records a delegation request from a new root session, as the `delegate`
    /// tool does, and returns its public ID.
    async fn request_delegation(root: &AgentRuntime, target: &str) -> String {
        let parent = new_session(root).await;
        let store = root.config.provider.history_store();
        let parent_row = store.get_session(&parent).await.unwrap().unwrap();
        let delegation = store
            .create_delegation(Delegation {
                id: 0,
                public_id: String::new(),
                session_id: parent_row.id,
                task_id: None,
                target_agent_id: target.into(),
                objective: format!("fixture task for {target}"),
                objective_hash: Default::default(),
                context: None,
                constraints: None,
                expected_output: None,
                verification_spec: None,
                planning_summary: None,
                status: DelegationStatus::Requested,
                retry_count: 0,
                created_at: time::OffsetDateTime::now_utc(),
                completed_at: None,
                isolation: Default::default(),
            })
            .await
            .unwrap();
        let public_id = delegation.public_id.clone();
        root.config
            .emit_event_persisted(
                &parent,
                AgentEventKind::DelegationRequested {
                    delegation,
                    tool_call_id: Some("call-1".into()),
                    batch_id: None,
                    cycle_id: None,
                    handoff_from: None,
                },
            )
            .await
            .unwrap();
        public_id
    }

    async fn status_of(root: &AgentRuntime, delegation_id: &str) -> DelegationStatus {
        root.config
            .provider
            .history_store()
            .get_delegation(delegation_id)
            .await
            .unwrap()
            .expect("delegation row")
            .status
    }

    async fn wait_terminal(root: &AgentRuntime, delegation_id: &str) -> DelegationStatus {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let status = status_of(root, delegation_id).await;
            if !matches!(
                status,
                DelegationStatus::Requested | DelegationStatus::Running
            ) || std::time::Instant::now() > deadline
            {
                return status;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn member_added_to_a_plain_agent_can_be_delegated_to() {
        let (root, _dir, _seen) = plain_root().await;
        assert!(
            crate::members::roster_of(&root)
                .unwrap()
                .snapshot()
                .is_empty()
        );

        let generation = root.add_roster_member(spec("reviewer")).await.unwrap();
        assert_eq!(generation.get(), 1);
        let snapshot = crate::members::roster_of(&root).unwrap().snapshot();
        assert_eq!(
            snapshot.get("reviewer").unwrap().origin(),
            MemberOrigin::Runtime
        );

        let delegation = request_delegation(&root, "reviewer").await;
        assert_eq!(
            wait_terminal(&root, &delegation).await,
            DelegationStatus::Complete
        );
        root.shutdown().await;
    }

    #[tokio::test]
    async fn removed_member_is_no_longer_a_delegation_target() {
        let (root, _dir, _seen) = plain_root().await;
        root.add_roster_member(spec("coder")).await.unwrap();
        let generation = root.remove_roster_member("coder").await.unwrap();
        assert_eq!(generation.get(), 2);

        let tool = root
            .tool_registry()
            .find("delegate")
            .expect("delegate tool");
        let error = tool
            .call(
                serde_json::json!({"target_agent_id": "coder", "objective": "work"}),
                &NoContext,
            )
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("Unknown agent: 'coder'"),
            "{error}"
        );
        root.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn running_delegation_survives_removal_of_its_member() {
        let seen = Seen::default();
        let entered = Arc::new(tokio::sync::Notify::new());
        let (release, gate) = std::sync::mpsc::channel();
        let mock = scripted(&seen, Some((entered.clone(), gate)));
        let (root, _dir, _) = root_over(mock, &[], None, vec![], false, real_middleware()).await;
        root.add_roster_member(spec("coder")).await.unwrap();

        let delegation = request_delegation(&root, "coder").await;
        tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
            .await
            .expect("the delegation reached the member's model call");

        root.remove_roster_member("coder")
            .await
            .expect("removal succeeds while the delegation runs");
        release.send(()).unwrap();

        assert_eq!(
            wait_terminal(&root, &delegation).await,
            DelegationStatus::Complete
        );
        root.shutdown().await;
    }

    #[tokio::test]
    async fn root_agent_is_told_about_a_member_added_between_turns() {
        let (root, _dir, seen) = plain_root().await;
        root.add_roster_member(spec("coder")).await.unwrap();
        let session = new_session(&root).await;
        run_turn(&root, &session).await;
        assert_eq!(offered_targets(&seen), ["coder"]);

        let mut events = root.config.subscribe_events();
        root.add_roster_member(spec("reviewer")).await.unwrap();
        run_turn(&root, &session).await;

        assert_eq!(offered_targets(&seen), ["coder", "reviewer"]);
        let mut announced = false;
        while let Ok(event) = events.try_recv() {
            announced |= event.session_id() == session
                && matches!(event.kind(), AgentEventKind::ToolsAvailable { .. });
        }
        assert!(
            announced,
            "a tools_available event was recorded for the turn"
        );
        root.shutdown().await;
    }

    #[tokio::test]
    async fn root_agent_is_told_when_a_member_was_removed() {
        let (root, _dir, seen) = plain_root().await;
        root.add_roster_member(spec("coder")).await.unwrap();
        root.add_roster_member(spec("writer")).await.unwrap();
        let session = new_session(&root).await;
        run_turn(&root, &session).await;
        assert_eq!(offered_targets(&seen), ["coder", "writer"]);

        root.remove_roster_member("coder").await.unwrap();
        run_turn(&root, &session).await;

        assert_eq!(offered_targets(&seen), ["writer"]);
        root.shutdown().await;
    }

    #[tokio::test]
    async fn activity_of_a_member_added_after_connect_reaches_the_client() {
        use querymt_agent_runtime::acp::shared::{SessionOwnerMap, is_event_owned};
        use querymt_agent_runtime::session::domain::{ForkOrigin, ForkPointType};

        let (root, _dir, _seen) = plain_root().await;
        // The client subscribes first, the way every ACP transport does.
        let mut events = root.config.event_sink.fanout().subscribe();

        root.add_roster_member(spec("reviewer")).await.unwrap();
        let roster = crate::members::roster_of(&root).unwrap().clone();
        let member = roster.snapshot().get("reviewer").cloned().unwrap();
        let member = roster.resolve(&member).unwrap().as_local().unwrap().clone();

        let store = root.config.provider.history_store();
        let parent = store
            .create_session(None, None, None, None)
            .await
            .unwrap()
            .public_id;
        let child = store
            .create_session(
                None,
                None,
                Some(parent.clone()),
                Some(ForkOrigin::Delegation),
            )
            .await
            .unwrap()
            .public_id;
        let owners = SessionOwnerMap::default();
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
                    target_agent_id: "reviewer".into(),
                    origin: ForkOrigin::Delegation,
                    fork_point_type: ForkPointType::ProgressEntry,
                    fork_point_ref: "1".into(),
                    instructions: None,
                    selected_model_id: None,
                    selected_provider_node_id: None,
                },
            )
            .await
            .unwrap();
        member
            .config
            .event_sink
            .emit_durable(
                &child,
                AgentEventKind::ToolCallStart {
                    tool_call_id: "call-1".into(),
                    tool_name: "read_tool".into(),
                    arguments: "{}".into(),
                },
            )
            .await
            .unwrap();

        let mut reached = false;
        while !reached {
            let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv())
                .await
                .expect("event arrives on the root's fanout")
                .expect("fanout open");
            // Every event goes through the ownership check, as in a
            // transport: the fork event is what gives the client the child.
            let owned = is_event_owned(&owners, "conn-1", &event).await;
            reached = owned
                && event.session_id() == child
                && matches!(event.kind(), AgentEventKind::ToolCallStart { .. });
        }
        root.shutdown().await;
    }

    #[tokio::test]
    async fn isolated_member_without_a_workspace_service_is_rejected() {
        let (root, _dir, _seen) = plain_root().await;
        let mut notifications = root.subscribe_ext_notifications();
        let member: MemberSpec = serde_json::from_value(serde_json::json!({
            "kind": "local", "id": "worker", "provider": "mock", "model": "mock-model",
            "isolation": "isolated"
        }))
        .unwrap();

        let error = root.add_roster_member(member).await.unwrap_err();

        assert!(
            matches!(error, RosterError::IsolationWithoutWorkspace { .. }),
            "{error}"
        );
        assert!(error.to_string().contains("workspace service"), "{error}");
        assert_eq!(
            crate::members::roster_of(&root)
                .unwrap()
                .snapshot()
                .generation()
                .get(),
            0
        );
        assert!(
            notifications.try_recv().is_err(),
            "a failed add sends nothing"
        );
        root.shutdown().await;
    }

    #[tokio::test]
    async fn runtime_added_member_lists_a_repository_tool_while_the_feature_is_disabled() {
        let (root, _dir, _seen) = plain_root().await;
        let mut notifications = root.subscribe_ext_notifications();
        let member: MemberSpec = serde_json::from_value(serde_json::json!({
            "kind": "local", "id": "scout", "provider": "mock", "model": "mock-model",
            "tools": ["read_tool", "repo_knowledge_get"]
        }))
        .unwrap();

        let error = root.add_roster_member(member).await.unwrap_err();

        assert!(
            matches!(error, RosterError::RepositoryKnowledgeDisabled { .. }),
            "{error}"
        );
        let text = error.to_string();
        assert!(
            text.contains("scout")
                && text.contains("repo_knowledge_get")
                && text.contains("[agent.repository_knowledge] enabled"),
            "{text}"
        );
        assert_eq!(
            crate::members::roster_of(&root)
                .unwrap()
                .snapshot()
                .generation()
                .get(),
            0
        );
        assert!(
            notifications.try_recv().is_err(),
            "a failed add sends nothing"
        );
        root.shutdown().await;
    }

    #[tokio::test]
    async fn runtime_added_member_with_a_delivery_override() {
        use querymt_agent_runtime::config::RepositoryKnowledgeSettings;
        use querymt_agent_runtime::knowledge::repository::RepositoryKnowledgeRegistry;

        let repo = tempfile::tempdir().unwrap();
        for (path, body) in [
            (".git/HEAD", "ref: refs/heads/main\n"),
            (
                ".qmt/knowledge.toml",
                "version = 1\n[documents]\ninclude = [\"docs/**/*.md\"]\n",
            ),
            (
                "docs/arch.md",
                "# Architecture\n## Scheduling\nThe scheduler dispatches queued tasks to workers using a priority queue.\n",
            ),
        ] {
            let target = repo.path().join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, body).unwrap();
        }
        let cache = tempfile::tempdir().unwrap();
        // Both profile delivery stages are off.
        let knowledge = RepositoryKnowledgeRegistry::from_settings_in(
            &RepositoryKnowledgeSettings::enabled(),
            cache.path().join("config"),
        );
        let (root, _dir, _) = root_over_knowledge(
            scripted(&Seen::default(), None),
            &[],
            None,
            vec![],
            false,
            knowledge,
            real_middleware(),
        )
        .await;
        let member: MemberSpec = serde_json::from_value(serde_json::json!({
            "kind": "local", "id": "scout", "provider": "mock", "model": "mock-model",
            "repository_knowledge": {"delivery": {"orientation": true}}
        }))
        .unwrap();
        root.add_roster_member(member)
            .await
            .expect("member is added");

        let roster = crate::members::roster_of(&root).unwrap().snapshot();
        let scout = roster.get("scout").expect("scout is listed");
        let Some(crate::roster::MemberAgent::Local(scout)) = scout.agent() else {
            panic!("scout is local")
        };
        assert!(scout.config.repository_delivery().unwrap().orientation);
        assert!(!root.config.repository_delivery().unwrap().orientation);

        let orient = |config: Arc<querymt_agent_runtime::agent::agent_config::KernelContext>| {
            let cwd = repo.path().to_path_buf();
            async move {
                let store = config.storage.session_store();
                let session = store.create_session(None, None, None, None).await.unwrap();
                let state = querymt_agent_runtime::session::runtime::RuntimeContext::new(
                    store,
                    session.public_id.clone(),
                )
                .await
                .unwrap();
                let mut turn = querymt_agent_runtime::agent::execution::turn::Turn::new(state);
                let runtime = querymt_agent_runtime::agent::core::SessionRuntime::new(
                    Some(cwd.clone()),
                    std::collections::HashMap::new(),
                    querymt_agent_runtime::agent::core::McpToolState::empty(),
                );
                querymt_agent_runtime::agent::repository_delivery::raise_prompt_submit(
                    &config,
                    &runtime,
                    &config.tool_config,
                    &mut turn,
                    querymt_agent_runtime::extension::hook_stages::UserPromptSubmitRequest {
                        session_id: session.public_id.clone(),
                        turn_id: "turn-1".to_string(),
                        cwd: Some(cwd),
                        model: "mock-model".to_string(),
                        permission_mode: "default".to_string(),
                        prompt: "the scheduler dispatches queued tasks to workers".to_string(),
                    },
                )
                .await
                .expect("the prompt stage is raised")
                .context_contributions
            }
        };
        let cards = orient(scout.config.clone()).await;
        assert_eq!(cards.len(), 1, "{cards:?}");
        assert!(cards[0].content.contains("docs/arch.md"));
        assert!(orient(root.config.clone()).await.is_empty());
        root.shutdown().await;
    }

    #[tokio::test]
    async fn member_with_a_file_prompt_part_is_rejected() {
        let (root, _dir, _seen) = plain_root().await;
        let mut notifications = root.subscribe_ext_notifications();
        let member: MemberSpec = serde_json::from_value(serde_json::json!({
            "kind": "local", "id": "worker", "provider": "mock", "model": "mock-model",
            "system": [{"file": "/etc/passwd"}]
        }))
        .unwrap();

        let error = root.add_roster_member(member).await.unwrap_err();

        assert!(
            matches!(error, RosterError::FilePromptPart { .. }),
            "{error}"
        );
        assert!(
            crate::members::roster_of(&root)
                .unwrap()
                .snapshot()
                .is_empty()
        );
        assert!(
            notifications.try_recv().is_err(),
            "a failed add sends nothing"
        );
        root.shutdown().await;
    }
}

/// The table a runtime raises through is the one in its config, which is the
/// one the turn raises through (task 7.1: `KernelContext::stages`).
mod stage_table {
    use super::*;
    use async_trait::async_trait;
    use querymt_agent_core::stage::{Stage, StageError, StageOutcome};
    use querymt_agent_runtime::acp::protocol::{
        ContentBlock, NewSessionRequest, PromptRequest, TextContent,
    };
    use querymt_agent_runtime::extension::{
        AgentRuntimeBuilder, Extension, ExtensionId, Handles, InstallError, StageCx,
    };
    use querymt_agent_runtime::send_agent::SendAgent as _;
    use querymt_agent_runtime::test_utils::MockChatResponse;

    struct Ping;

    #[derive(Default)]
    struct Pong;

    impl StageOutcome for Pong {}

    impl Stage for Ping {
        type Outcome = Pong;
        const NAME: &'static str = "ping";
    }

    struct PingHandler;

    #[async_trait]
    impl Handles<Ping> for PingHandler {
        async fn handle(
            &self,
            _cx: &StageCx<'_>,
            _stage: &Ping,
            _out: &mut Pong,
        ) -> Result<(), StageError> {
            Ok(())
        }
    }

    struct PingExtension;

    impl Extension for PingExtension {
        fn id(&self) -> ExtensionId {
            ExtensionId::new("ping")
        }

        fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
            b.handler::<Ping>(Arc::new(PingHandler));
            Ok(())
        }
    }

    fn same_table(handle: &AgentRuntime) -> bool {
        // The stage table and the ports a turn asks (`SessionTools`,
        // `PromptExpansion`, `CommandCatalog`) are carried the same way
        // (task 7.4, deviations.md DEV-78 item 4, DEV-80 item 1).
        Arc::ptr_eq(&handle.config.stages.load(), &handle.extension_stages())
            && Arc::ptr_eq(
                &handle.config.turn_ports.load(),
                &handle.extension_turn_ports(),
            )
    }

    fn quiet_mock() -> MockLlmProvider {
        let mut mock = MockLlmProvider::new();
        mock.expect_chat()
            .returning(|_| Ok(MockChatResponse::text_only("Task complete").into()));
        mock.expect_chat_with_tools()
            .returning(|_, _| Ok(MockChatResponse::text_only("Task complete").into()));
        mock.expect_tools().return_const(None).times(0..);
        mock
    }

    #[tokio::test]
    async fn root_member_and_lazy_handles_raise_through_the_table_of_their_config() {
        let factory: querymt_agent_runtime::extension::ExtensionFactory =
            Box::new(|_env| Arc::new(PingExtension) as Arc<dyn Extension>);
        let (root, _dir, _storage) = root_over_with_extensions(
            vec![factory],
            quiet_mock(),
            &[],
            None,
            vec![],
            true,
            real_middleware(),
        )
        .await;

        // The root: the table of the extensions it passed, the one its config
        // holds (the temporary handle of `build_root` did not leave its own).
        assert!(same_table(&root));
        assert!(root.extension_stages().handles::<Ping>());

        // A member built by `build_local_member`.
        let roster = crate::members::roster_of(&root).expect("root has a roster");
        let member = roster.snapshot().get("helper").cloned().expect("listed");
        let member = roster.resolve(&member).expect("helper builds");
        assert!(same_table(member.as_local().expect("local member")));

        // A handle that installs lazily, on first use, over a copy of the
        // root's config (a handle on the root's own `Arc` would replace the
        // root's table: the slot belongs to the config, not the handle).
        let config = Arc::new((*root.config).clone());
        let lazy = AgentRuntime::from_config_uninstalled(config);
        let _ = lazy.ports();
        assert!(same_table(&lazy));
        assert!(same_table(&root));
        root.shutdown().await;
    }

    /// A composition the runtime refuses (it has one) leaves the turns the
    /// handlers of the one it has.
    #[tokio::test]
    async fn a_refused_composition_leaves_the_table_of_the_config() {
        let (root, _dir, _storage) = root_over_with_extensions(
            vec![],
            quiet_mock(),
            &[],
            None,
            vec![],
            false,
            real_middleware(),
        )
        .await;
        let handle = AgentRuntime::from_config_uninstalled(Arc::new((*root.config).clone()));
        let mut ping = AgentRuntimeBuilder::new();
        ping.extension(Arc::new(PingExtension)).unwrap();
        handle.install_extensions(ping.build().unwrap()).unwrap();

        let refused = handle.install_extensions(AgentRuntimeBuilder::new().build().unwrap());

        assert!(matches!(refused, Err(InstallError::AlreadyInstalled)));
        assert!(same_table(&handle));
        assert!(handle.config.handles::<Ping>());
        root.shutdown().await;
    }

    /// With no `Context` handler the turn sends the durable messages as they
    /// are (the stage's default outcome has none).
    #[tokio::test]
    async fn a_turn_without_a_context_handler_keeps_its_messages() {
        let sent = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let mut mock = MockLlmProvider::new();
        let record = sent.clone();
        mock.expect_chat_with_tools().returning(move |messages, _| {
            record.lock().unwrap().push(format!("{messages:?}"));
            Ok(MockChatResponse::text_only("Task complete").into())
        });
        let record = sent.clone();
        mock.expect_chat().returning(move |messages| {
            record.lock().unwrap().push(format!("{messages:?}"));
            Ok(MockChatResponse::text_only("Task complete").into())
        });
        mock.expect_tools().return_const(None).times(0..);
        let (root, _dir, _storage) =
            root_over_with_extensions(vec![], mock, &[], None, vec![], false, real_middleware())
                .await;
        let bare = AgentRuntime::from_config_uninstalled(Arc::new((*root.config).clone()));
        bare.install_extensions(AgentRuntimeBuilder::new().build().unwrap())
            .unwrap();
        assert!(
            !bare
                .config
                .handles::<querymt_agent_runtime::extension::hook_stages::ContextHookRequest>()
        );
        let session = bare
            .new_session(NewSessionRequest::new(std::env::temp_dir()))
            .await
            .expect("session")
            .session_id
            .to_string();

        let request = PromptRequest::new(
            session,
            vec![ContentBlock::Text(TextContent::new("hello unhandled"))],
        );
        bare.prompt(request).await.expect("the turn runs");

        let sent = sent.lock().unwrap().clone();
        assert!(
            sent.iter()
                .any(|messages| messages.contains("hello unhandled")),
            "{sent:?}"
        );
        root.shutdown().await;
    }

    /// Covers the block of a prompt by a handler through a root built by
    /// `build_root`: the turn raises through the table its config holds.
    #[tokio::test]
    async fn a_blocking_hook_blocks_the_prompt_of_a_root_built_by_build_root() {
        use querymt_agent_runtime::extension::hook_stages::{
            UserPromptSubmitRequest, UserPromptSubmitResult,
        };
        use querymt_agent_runtime::extension::scripted_stage_tests::{Scripted, Stages};
        let hooks = Stages::new(|b| {
            querymt_agent_runtime::extension::scripted_stage_tests::state_owner_rules_and_workspace_changes(b);
            b.handler::<UserPromptSubmitRequest>(Scripted::<UserPromptSubmitRequest>::with(|| {
                UserPromptSubmitResult {
                    should_block: true,
                    block_reason: Some("no prompts today".into()),
                    ..Default::default()
                }
            }));
        });
        let (root, _dir, _storage) = root_over_parts_with_stages(
            quiet_mock(),
            &[],
            None,
            vec![],
            false,
            querymt_agent_runtime::template::TemplateVars::default(),
            None,
            vec![],
            hooks,
            real_middleware(),
        )
        .await;
        let session = root
            .new_session(NewSessionRequest::new(std::env::temp_dir()))
            .await
            .expect("session")
            .session_id
            .to_string();

        let request =
            PromptRequest::new(session, vec![ContentBlock::Text(TextContent::new("hello"))]);
        let error = root.prompt(request).await.expect_err("the hook blocks");

        assert!(
            format!("{error:?}").contains("no prompts today"),
            "{error:?}"
        );
        root.shutdown().await;
    }
}

/// An installer that a test extension registers on the runtime's
/// `MemberInstaller` port is run for a configured member (built inside
/// `build_root`) and for a member built on first use, after the installers
/// of the in-place extensions (design D3, task 7.8, deviations.md DEV-92).
mod installer_registered_on_the_port {
    use super::*;
    use querymt_agent_runtime::config::MemberBuildSpec;
    use querymt_agent_runtime::extension::{
        AgentRuntimeBuilder, Extension, ExtensionId, InstallError, MemberBuilder, MemberInstaller,
    };

    struct Recording(Arc<parking_lot::Mutex<Vec<String>>>);

    impl MemberInstaller for Recording {
        fn install_member(
            &self,
            member: &MemberBuildSpec,
            builder: &mut MemberBuilder,
        ) -> Result<(), InstallError> {
            self.0.lock().push(member.id.to_string());
            // What the installer writes reaches the member's configuration.
            builder.configure(|config| config.with_agent_id("recorded".to_string()));
            Ok(())
        }
    }

    struct Registers(Arc<parking_lot::Mutex<Vec<String>>>);

    impl Extension for Registers {
        fn id(&self) -> ExtensionId {
            ExtensionId::new("recording members")
        }

        fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
            b.ports()
                .member_installer(Arc::new(Recording(self.0.clone())));
            Ok(())
        }
    }

    #[tokio::test]
    async fn is_run_for_a_configured_member_and_for_one_built_on_first_use() {
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let factory: querymt_agent_runtime::extension::ExtensionFactory = {
            let seen = seen.clone();
            Box::new(move |_env| Arc::new(Registers(seen)) as Arc<dyn Extension>)
        };
        let mut mock = MockLlmProvider::new();
        mock.expect_tools().return_const(None).times(0..);
        let (root, _dir, _storage) = root_over_with_extensions(
            vec![factory],
            mock,
            &[],
            Some(protocol_plans("writer")),
            vec![],
            true,
            real_middleware(),
        )
        .await;

        // The configured member was built inside `build_root`.
        assert_eq!(*seen.lock(), ["helper"]);
        let roster = crate::members::roster_of(&root).expect("root has a roster");
        let helper = roster.local_member("helper").expect("helper is built");
        assert_eq!(helper.config.provider.agent_id.as_deref(), Some("recorded"));

        // The protocol target is built on first use.
        let writer = roster.local_member("writer").expect("writer builds");
        assert_eq!(*seen.lock(), ["helper", "writer"]);
        assert_eq!(writer.config.provider.agent_id.as_deref(), Some("recorded"));
        root.shutdown().await;
    }
}

/// The lifecycle of the delegation service (deviations.md DEV-97): the
/// delegation extension starts it, `build_root` does not.
mod service_lifecycle {
    use super::*;
    use async_trait::async_trait;
    use querymt_agent_runtime::tools::{ToolContext, ToolError};

    struct NoContext;

    #[async_trait]
    impl ToolContext for NoContext {
        fn session_id(&self) -> &str {
            "sess-test"
        }
        fn cwd(&self) -> Option<&std::path::Path> {
            Some(std::path::Path::new("."))
        }
        async fn record_progress(
            &self,
            _kind: &str,
            _content: String,
            _metadata: Option<serde_json::Value>,
        ) -> Result<String, ToolError> {
            Ok(String::new())
        }
    }

    async fn unstarted_root_with_helper() -> (Arc<AgentRuntime>, tempfile::TempDir) {
        let mut mock = MockLlmProvider::new();
        mock.expect_tools().return_const(None).times(0..);
        let (root, dir, _storage) = unstarted_root_over_parts_with_stages(
            mock,
            &[],
            None,
            vec![],
            true,
            querymt_agent_runtime::template::TemplateVars::default(),
            None,
            vec![],
            querymt_agent_runtime::extension::scripted_stage_tests::Stages::none(),
            real_middleware(),
        )
        .await;
        (root, dir)
    }

    fn delegate_args() -> serde_json::Value {
        serde_json::json!({"target_agent_id": "helper", "objective": "do it"})
    }

    /// A `delegate` call on a root whose extensions were never started would
    /// wait for an outcome nothing can produce: it fails and names the cause.
    /// Once the extensions are started the same call is accepted.
    #[tokio::test]
    async fn delegate_call_on_a_root_that_was_never_started_names_the_cause() {
        let (root, _dir) = unstarted_root_with_helper().await;
        assert!(root.delegation_orchestrator().is_none());
        let tool = root
            .config
            .tool_registry
            .find("delegate")
            .expect("the root offers `delegate`");

        let error = tool
            .call(delegate_args(), &NoContext)
            .await
            .expect_err("no service runs");
        let message = error.to_string();
        assert!(
            message.contains("delegation service") && message.contains("never started"),
            "the error names the cause: {message}"
        );
        // A bad call is still answered as before.
        let unknown = tool
            .call(
                serde_json::json!({"target_agent_id": "nobody", "objective": "x"}),
                &NoContext,
            )
            .await
            .expect_err("unknown agent");
        assert!(unknown.to_string().contains("Unknown agent"));

        root.start_extensions().await.expect("extensions start");
        assert!(root.delegation_orchestrator().is_some());
        tool.call(delegate_args(), &NoContext)
            .await
            .expect("a started root accepts the call");
        root.shutdown().await;
    }

    /// Members of a root whose extensions were never started are shut down
    /// by `shutdown`, through the member-runtimes port.
    #[tokio::test]
    async fn shutdown_of_a_never_started_root_shuts_its_members_down() {
        let (root, _dir) = unstarted_root_with_helper().await;
        let members = root.local_members();
        assert_eq!(members.len(), 1, "the configured member was built");
        root.shutdown().await;
        assert!(members[0].is_shutdown());
        assert!(root.delegation_orchestrator().is_none());
    }

    /// For a started root the service runs, `shutdown` stops it (the
    /// listener ends: nothing but the test holds the orchestrator) and shuts
    /// the members down.
    #[tokio::test]
    async fn shutdown_of_a_started_root_stops_the_service_and_the_members() {
        let (root, _dir) = root_with_member(&[]).await;
        let orchestrator = root
            .delegation_orchestrator()
            .expect("the started root runs the service");
        let members = root.local_members();
        assert_eq!(members.len(), 1);

        root.shutdown().await;

        assert!(orchestrator.is_shutting_down());
        assert!(root.delegation_orchestrator().is_none());
        assert!(members[0].is_shutdown());
        for _ in 0..50 {
            if Arc::strong_count(&orchestrator) == 1 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("the listener still holds the orchestrator");
    }

    /// Stop order (deviations.md DEV-97, point 6): the delegation service
    /// stops before the members are shut down.
    #[tokio::test]
    async fn shutdown_stops_the_service_before_the_members() {
        let (root, _dir) = root_with_member(&[]).await;
        let orchestrator = root
            .delegation_orchestrator()
            .expect("the started root runs the service");
        let member = root.local_members().pop().expect("the configured member");

        // The first moment at which the service is stopping, the member must
        // still be running. (A member without sessions shuts down without
        // yielding, so the other way round cannot be observed.)
        let observer = tokio::spawn({
            let orchestrator = orchestrator.clone();
            async move {
                while !orchestrator.is_shutting_down() {
                    tokio::task::yield_now().await;
                }
                !member.is_shutdown()
            }
        });
        root.shutdown().await;

        assert!(
            observer.await.unwrap(),
            "a member was shut down before the delegation service stopped"
        );
    }
}
