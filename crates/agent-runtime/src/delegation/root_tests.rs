//! `build_root`: when a runtime's root may delegate.

use super::member::{DelegateBuildParams, MemberBuildSpec};
use super::root::{RootParts, build_root};
use crate::agent::LocalAgentHandle;
use crate::agent::agent_config_builder::AgentConfigBuilder;
use crate::agent::core::SnapshotPolicy;
use crate::config::{ToolRef, ToolSpec};
use crate::session::sqlite_storage::SqliteStorage;
use crate::test_utils::{
    MockLlmProvider, SharedLlmProvider, TestProviderFactory, mock_plugin_registry,
};
use querymt::LLMParams;
use std::sync::Arc;

/// A root with one member `helper`, whose `tools` selection is `tools`.
async fn root_with_member(tools: &[&str]) -> (Arc<LocalAgentHandle>, tempfile::TempDir) {
    root_with_member_and_plans(tools, None).await
}

async fn root_with_member_and_plans(
    tools: &[&str],
    protocol_plans: Option<crate::dotagents::DotagentsSubAgentPlans>,
) -> (Arc<LocalAgentHandle>, tempfile::TempDir) {
    root_with_members(tools, protocol_plans, vec![]).await
}

/// Like [`root_with_member_and_plans`], with members that already exist
/// (remote agents) registered first.
async fn root_with_members(
    tools: &[&str],
    protocol_plans: Option<crate::dotagents::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
) -> (Arc<LocalAgentHandle>, tempfile::TempDir) {
    let (root, dir, _storage) =
        root_with_members_and_storage(tools, protocol_plans, preregistered).await;
    (root, dir)
}

/// Like [`root_with_members`], also returning the root's storage.
async fn root_with_members_and_storage(
    tools: &[&str],
    protocol_plans: Option<crate::dotagents::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
) -> (Arc<LocalAgentHandle>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over(
        MockLlmProvider::new(),
        tools,
        protocol_plans,
        preregistered,
        true,
    )
    .await
}

/// A root whose members and root share `mock`; `helper` adds the configured
/// member `helper`.
pub(crate) async fn root_over(
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<crate::dotagents::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
) -> (Arc<LocalAgentHandle>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over_parts(
        mock,
        tools,
        protocol_plans,
        preregistered,
        helper,
        crate::template::TemplateVars::default(),
        None,
    )
    .await
}

/// [`root_over`] for a root that declares template `vars` (`[agent.vars]`).
pub(crate) async fn root_over_with_vars(
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<crate::dotagents::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
    template_vars: crate::template::TemplateVars,
) -> (Arc<LocalAgentHandle>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over_parts(
        mock,
        tools,
        protocol_plans,
        preregistered,
        helper,
        template_vars,
        None,
    )
    .await
}

/// [`root_over`] for a runtime whose repository knowledge is `knowledge`.
pub(crate) async fn root_over_knowledge(
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<crate::dotagents::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
    knowledge: Option<Arc<crate::knowledge::repository::RepositoryKnowledgeRegistry>>,
) -> (Arc<LocalAgentHandle>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over_parts(
        mock,
        tools,
        protocol_plans,
        preregistered,
        helper,
        crate::template::TemplateVars::default(),
        knowledge,
    )
    .await
}

/// [`root_over`] with the root's template `vars` and repository `knowledge`.
async fn root_over_parts(
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<crate::dotagents::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
    template_vars: crate::template::TemplateVars,
    knowledge: Option<Arc<crate::knowledge::repository::RepositoryKnowledgeRegistry>>,
) -> (Arc<LocalAgentHandle>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over_parts_with(
        mock,
        tools,
        protocol_plans,
        preregistered,
        helper,
        template_vars,
        knowledge,
        vec![],
        None,
    )
    .await
}

/// `root_over` for a composition: the root and the members built by
/// delegation are composed with `extensions` and `member_extensions`.
pub async fn root_over_with_extensions(
    extensions: Vec<crate::extension::ExtensionFactory>,
    member_extensions: Option<crate::extension::MemberExtensions>,
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<crate::dotagents::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
) -> (Arc<LocalAgentHandle>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over_parts_with(
        mock,
        tools,
        protocol_plans,
        preregistered,
        helper,
        crate::template::TemplateVars::default(),
        None,
        extensions,
        member_extensions,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn root_over_parts_with(
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<crate::dotagents::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
    template_vars: crate::template::TemplateVars,
    knowledge: Option<Arc<crate::knowledge::repository::RepositoryKnowledgeRegistry>>,
    extensions: Vec<crate::extension::ExtensionFactory>,
    member_extensions: Option<crate::extension::MemberExtensions>,
) -> (Arc<LocalAgentHandle>, tempfile::TempDir, Arc<SqliteStorage>) {
    let factory = Arc::new(TestProviderFactory::new(SharedLlmProvider::new(
        mock,
        vec![],
    )));
    let (registry, dir) = mock_plugin_registry(factory).expect("plugin registry");
    let registry = Arc::new(registry);
    let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());

    let llm = LLMParams::new().provider("mock").model("mock-model");
    let retrieval_usable = Arc::<std::sync::atomic::AtomicUsize>::default();
    let mut builder = AgentConfigBuilder::new(registry.clone(), storage.clone(), llm.clone())
        .with_template_vars(template_vars)
        .with_repository_knowledge(knowledge.clone())
        .with_repository_retrieval_marker(retrieval_usable.clone());
    if !tools.is_empty() {
        let specs: Vec<ToolSpec> = tools.iter().map(|t| t.parse().unwrap()).collect();
        builder = builder.with_allowed_tools(specs);
    }

    let members = if helper {
        let mut spec = MemberBuildSpec::new(super::roster::AgentId::try_from("helper").unwrap());
        spec.llm_config = Some(llm);
        vec![spec]
    } else {
        vec![]
    };
    let root = build_root(
        builder,
        RootParts {
            enabled: true,
            settings: Default::default(),
            profile_id: None,
            cwd: None,
            members,
            member_params: DelegateBuildParams {
                plugin_registry: registry,
                snapshot_policy: SnapshotPolicy::None,
                skills_project_root: ".".into(),
                workspace_service: None,
                repository_knowledge: knowledge,
                repository_retrieval_usable: retrieval_usable,
            },
            preregistered,
            protocol_plans,
            skills: None,
            middleware_factories: vec![],
            middleware_entries: vec![],
            extensions,
            member_mesh: None,
            member_extensions,
            peer_routing: None,
        },
    )
    .await
    .expect("root builds");
    (root, dir, storage)
}

pub fn protocol_plans(id: &str) -> crate::dotagents::DotagentsSubAgentPlans {
    protocol_plans_with_body(id, &format!("{id} body"))
}

/// Plans for a `.agents/agents/<id>/agent.md` whose body is `body`.
pub(crate) fn protocol_plans_with_body(
    id: &str,
    body: &str,
) -> crate::dotagents::DotagentsSubAgentPlans {
    use crate::dotagents::{
        DotagentsAgent, DotagentsAgentConfig, DotagentsAgentConnection, DotagentsAgentRole,
        DotagentsLayer, DotagentsManifest, DotagentsSource,
    };
    let mut manifest = DotagentsManifest::default();
    manifest.agents.insert(
        id.to_string(),
        DotagentsAgent {
            id: id.to_string(),
            name: id.to_string(),
            description: format!("{id} description"),
            enabled: true,
            role: DotagentsAgentRole::DelegationTarget,
            connection: DotagentsAgentConnection::default(),
            capabilities: vec![],
            config: DotagentsAgentConfig::default(),
            body: body.to_string(),
            extensions: Default::default(),
            source: DotagentsSource::entry(
                DotagentsLayer::Workspace,
                format!(".agents/agents/{id}/agent.md"),
                id,
            ),
            fingerprint: format!("fp-{id}"),
        },
    );
    crate::dotagents::DotagentsSubAgentPlans::from_manifest(&manifest)
}

#[tokio::test]
async fn every_member_shares_the_runtime_event_stream() {
    let (root, _dir) = root_with_member_and_plans(&[], Some(protocol_plans("writer"))).await;
    let root_fanout = root.config.event_sink.fanout().clone();
    let roster = root.config.roster().expect("root has a roster").clone();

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
    use crate::acp::shared::{SessionOwnerMap, is_event_owned};
    use crate::session::domain::ForkOrigin;
    use querymt_agent_core::events::{AgentEventKind, EventEnvelope};

    let (root, _dir) = root_with_member_and_plans(&[], Some(protocol_plans("writer"))).await;

    // Subscribe the way every ACP transport does: the root's fanout only.
    let mut events = root.config.event_sink.fanout().subscribe();

    // The protocol target is built after the client subscribed.
    let roster = root.config.roster().expect("root has a roster").clone();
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
                fork_point_type: crate::session::domain::ForkPointType::ProgressEntry,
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
    let roster = root.config.roster().expect("root has a roster").clone();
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
        member.config.roster().is_none(),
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
    let snapshot = root.config.roster().expect("roster").snapshot();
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
    use crate::send_agent::SendAgent;
    let (root, dir) = root_with_member(&[]).await;
    let helper = root
        .config
        .roster()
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
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/session/tools",
            Arc::from(serde_json::value::RawValue::from_string(params.to_string()).unwrap()),
        ))
        .await
        .expect("the inventory of the member's session");
    let inventory: crate::control::tool_inventory::ToolInventoryResponse =
        serde_json::from_str(response.0.get()).unwrap();
    assert_eq!(inventory.session_id, session_id);
    assert!(!inventory.tools.is_empty());
    root.shutdown().await;
}

/// Changing the roster of a running root (design D9).
mod roster_changes {
    use super::*;
    use crate::acp::protocol::{ContentBlock, NewSessionRequest, PromptRequest, TextContent};
    use crate::delegation::member::MemberSpec;
    use crate::delegation::roster::{MemberOrigin, RosterError};
    use crate::send_agent::SendAgent as _;
    use crate::session::domain::{Delegation, DelegationStatus};
    use crate::test_utils::MockChatResponse;
    use crate::tools::{ToolContext, ToolError};
    use async_trait::async_trait;
    use querymt::chat::Tool;
    use querymt_agent_core::events::AgentEventKind;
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
        fn as_any(&self) -> &dyn std::any::Any {
            self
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

    async fn plain_root() -> (Arc<LocalAgentHandle>, tempfile::TempDir, Seen) {
        let seen = Seen::default();
        let (root, dir, _) = root_over(scripted(&seen, None), &[], None, vec![], false).await;
        (root, dir, seen)
    }

    async fn new_session(root: &LocalAgentHandle) -> String {
        root.new_session(NewSessionRequest::new(std::env::temp_dir()))
            .await
            .expect("session")
            .session_id
            .to_string()
    }

    async fn run_turn(root: &LocalAgentHandle, session: &str) {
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
    async fn request_delegation(root: &LocalAgentHandle, target: &str) -> String {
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

    async fn status_of(root: &LocalAgentHandle, delegation_id: &str) -> DelegationStatus {
        root.config
            .provider
            .history_store()
            .get_delegation(delegation_id)
            .await
            .unwrap()
            .expect("delegation row")
            .status
    }

    async fn wait_terminal(root: &LocalAgentHandle, delegation_id: &str) -> DelegationStatus {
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
        assert!(root.config.roster().unwrap().snapshot().is_empty());

        let generation = root.add_roster_member(spec("reviewer")).await.unwrap();
        assert_eq!(generation.get(), 1);
        let snapshot = root.config.roster().unwrap().snapshot();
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
        let (root, _dir, _) = root_over(mock, &[], None, vec![], false).await;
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
        use crate::acp::shared::{SessionOwnerMap, is_event_owned};
        use crate::session::domain::{ForkOrigin, ForkPointType};

        let (root, _dir, _seen) = plain_root().await;
        // The client subscribes first, the way every ACP transport does.
        let mut events = root.config.event_sink.fanout().subscribe();

        root.add_roster_member(spec("reviewer")).await.unwrap();
        let roster = root.config.roster().unwrap().clone();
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
            root.config.roster().unwrap().snapshot().generation().get(),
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
            root.config.roster().unwrap().snapshot().generation().get(),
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
        use crate::config::RepositoryKnowledgeSettings;
        use crate::knowledge::repository::RepositoryKnowledgeRegistry;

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

        let roster = root.config.roster().unwrap().snapshot();
        let scout = roster.get("scout").expect("scout is listed");
        let Some(crate::delegation::roster::MemberAgent::Local(scout)) = scout.agent() else {
            panic!("scout is local")
        };
        assert!(scout.config.repository_delivery().unwrap().orientation);
        assert!(!root.config.repository_delivery().unwrap().orientation);

        let orient = |config: Arc<crate::agent::agent_config::AgentConfig>| {
            let cwd = repo.path().to_path_buf();
            async move {
                let store = config.storage.session_store();
                let session = store.create_session(None, None, None, None).await.unwrap();
                let state =
                    crate::session::runtime::RuntimeContext::new(store, session.public_id.clone())
                        .await
                        .unwrap();
                let mut turn = crate::agent::execution::turn::Turn::new(state);
                crate::agent::repository_delivery::orientation_contexts(
                    &config,
                    &session.public_id,
                    Some(&cwd),
                    &config.tool_config,
                    &mut turn,
                    "the scheduler dispatches queued tasks to workers",
                    &[],
                )
                .await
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
        assert!(root.config.roster().unwrap().snapshot().is_empty());
        assert!(
            notifications.try_recv().is_err(),
            "a failed add sends nothing"
        );
        root.shutdown().await;
    }
}
