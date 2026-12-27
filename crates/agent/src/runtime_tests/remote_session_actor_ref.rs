//! Module E — `RemoteSession` (the remote `SessionEndpoint`) tests.
//!
//! Exercises every method on `RemoteSession` by:
//! 1. Bootstrapping the shared test mesh.
//! 2. Spawning a `SessionActor` locally.
//! 3. Registering it in the DHT under `"session::test-{uuid}"`.
//! 4. Resolving it back via `RemoteActorRef::lookup`.
//! 5. Wrapping in `RemoteSession { actor_ref, peer_label, .. }`.
//! 6. Asserting behaviour.

#[cfg(all(test, feature = "remote"))]
#[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
#[allow(clippy::module_inception, reason = "test mod named after its file")]
mod session_actor_ref_remote_tests {
    #[cfg(feature = "remote")]
    use querymt_agent_mesh::RemoteMeshExt as _;
    #[cfg(feature = "remote")]
    use querymt_agent_mesh::SessionProviderMeshExt as _;
    use std::collections::HashMap;

    use kameo::actor::Spawn;
    use querymt::LLMParams;

    use crate::agent::core::{AgentMode, SessionRuntime};
    use crate::agent::remote::test_helpers::fixtures::{AgentConfigFixture, get_test_mesh};
    use crate::agent::session_actor::SessionActor;
    use querymt_agent_kernel::extension::SessionEndpoint;

    /// Set up a remote `std::sync::Arc<crate::agent::remote::RemoteSession>` for one test.
    ///
    /// Returns `(RemoteSession, local actor ref)`.  Keeps the local
    /// `SessionActor` alive via the returned `ActorRef`.
    async fn remote_session_ref(
        label: &str,
    ) -> (
        std::sync::Arc<crate::agent::remote::RemoteSession>,
        kameo::actor::ActorRef<SessionActor>,
    ) {
        let (session_ref, local_ref, _config, _session_id) =
            remote_session_ref_with_host(label).await;
        (session_ref, local_ref)
    }

    /// Like [`remote_session_ref`], also returning the host's config (owner of
    /// the pending-interaction map) and the session id.
    async fn remote_session_ref_with_host(
        label: &str,
    ) -> (
        std::sync::Arc<crate::agent::remote::RemoteSession>,
        kameo::actor::ActorRef<SessionActor>,
        std::sync::Arc<crate::agent::agent_config::KernelContext>,
        String,
    ) {
        let f = AgentConfigFixture::new().await;
        remote_session_ref_for_config(label, f.config.clone(), "mock").await
    }

    /// Like [`remote_session_ref_with_host`], also returning the host's SQLite
    /// store so a test can write rows directly.
    async fn remote_session_ref_with_storage(
        label: &str,
    ) -> (
        std::sync::Arc<crate::agent::remote::RemoteSession>,
        kameo::actor::ActorRef<SessionActor>,
        std::sync::Arc<crate::session::sqlite_storage::SqliteStorage>,
        String,
    ) {
        let f = AgentConfigFixture::new().await;
        let (session_ref, local_ref, _config, session_id) =
            remote_session_ref_for_config(label, f.config.clone(), "mock").await;
        (session_ref, local_ref, f.storage.clone(), session_id)
    }

    /// Host a session on `config` (model `model` of provider `mock`) and
    /// return a remote ref to it.
    async fn remote_session_ref_for_config(
        label: &str,
        config: std::sync::Arc<crate::agent::agent_config::KernelContext>,
        model: &str,
    ) -> (
        std::sync::Arc<crate::agent::remote::RemoteSession>,
        kameo::actor::ActorRef<SessionActor>,
        std::sync::Arc<crate::agent::agent_config::KernelContext>,
        String,
    ) {
        let mesh = get_test_mesh().await;
        // The host authorizes and meters turns of a peer through its mesh.
        config.provider.set_mesh(Some(mesh.clone()));
        let store = config.provider.history_store();
        let session = store
            .create_session(Some(format!("remote-e-{label}")), None, None, None)
            .await
            .expect("create test session");
        let session_id = session.public_id;
        let llm_config = store
            .create_or_get_llm_config(&LLMParams::new().provider("mock").model(model))
            .await
            .expect("create test LLM config");
        store
            .set_session_llm_config(&session_id, llm_config.id)
            .await
            .expect("bind test LLM config");

        let runtime = SessionRuntime::new(
            None,
            HashMap::new(),
            crate::agent::core::McpToolState::empty(),
        );
        // A host-side session actor carries the mesh: SubscribeEvents resolves
        // the event relay through it (mirrors production hosts).
        let host_config = config.clone();
        let actor = SessionActor::new(config, session_id.clone(), runtime);
        host_config.provider.set_mesh(Some(mesh.clone()));
        let local_ref = SessionActor::spawn(actor);
        local_ref.wait_for_startup().await;

        let dht_name = crate::agent::remote::scope::scoped_session(
            &crate::agent::remote::scope::MeshScopeId::lan_default(),
            &session_id,
        );
        let gateway = crate::agent::remote::test_helpers::fixtures::serve_session_with_events(
            mesh,
            &local_ref,
            &host_config,
            &session_id,
            Some(host_config.event_sink.fanout().clone()),
        );
        mesh.register_actor(gateway, dht_name.clone()).await;

        // Give DHT a moment to propagate (same-process, should be instant).
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let remote_ref = kameo::actor::RemoteActorRef::<
            crate::agent::remote::session_gateway::SessionGateway,
        >::lookup(&*dht_name)
        .await
        .expect("DHT lookup succeeded")
        .unwrap_or_else(|| panic!("session '{}' not found in DHT", dht_name));

        let session_ref: std::sync::Arc<crate::agent::remote::RemoteSession> =
            std::sync::Arc::new(crate::agent::remote::RemoteSession {
                actor_ref: remote_ref,
                peer_label: label.to_string(),
                remote_node_id: Some(mesh.peer_id().to_string()),
                mesh: Some(std::sync::Arc::new(mesh.clone())),
                session_id: session_id.clone(),
            });

        (session_ref, local_ref, host_config, session_id)
    }

    /// The host session runs a turn of the loopback peer: a peer reaches the
    /// pending interactions of a session only while its own turn runs. The
    /// fixture registers interactions under the returned run id.
    async fn seed_peer_run(
        local: &kameo::actor::ActorRef<SessionActor>,
        context: &std::sync::Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
    ) -> String {
        crate::agent::remote::test_helpers::seed_loopback_peer_run(
            local,
            context,
            get_test_mesh().await,
        )
        .await
    }

    // ── E.1 ──────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn status_consistency_attached_remote_owner_matches_direct_and_listing() {
        use crate::send_agent::SendAgent;
        use crate::session::backend::StorageBackend;
        use crate::test_utils::{MockChatResponse, MockLlmProvider, SharedLlmProvider, TestAgent};
        use crate::tools::{Tool, ToolRegistry, builtins::ShellTool};
        use std::sync::Arc;
        let tool_dir = tempfile::tempdir().unwrap();
        let release_file = tool_dir.path().join("remote-tool-release");
        let release_for_tool = release_file.clone();
        let mut mock = MockLlmProvider::new();
        let respond = move |messages: &[querymt::chat::ChatMessage]| {
            if messages.last().is_some_and(|message| {
                message
                    .portable_input_parts()
                    .iter()
                    .any(|part| part.is_tool_result())
            }) {
                MockChatResponse::text_only("remote tool complete")
            } else {
                MockChatResponse::with_tools("remote tool running", vec![querymt::ToolCall {
                    id: "remote-status-tool".into(), call_type: "function".into(),
                    function: querymt::FunctionCall { name: "shell".into(), arguments: serde_json::json!({"command":"sh", "args":["-c", "i=0; while test ! -f \"$1\" && test $i -lt 1000; do i=$((i+1)); sleep 0.01; done; test -f \"$1\"", "qmt-remote-tool", release_for_tool], "workdir":std::env::temp_dir()}).to_string() },
                }])
            }
        };
        let respond = Arc::new(respond);
        let tool_response = respond.clone();
        mock.expect_chat_with_tools()
            .returning(move |messages, _| Ok(tool_response(messages).into()));
        mock.expect_chat()
            .returning(move |messages| Ok(respond(messages).into()));
        let host = TestAgent::with_mock_provider(SharedLlmProvider::new(
            mock,
            vec![ShellTool::new().definition()],
        ))
        .await;
        let mut tools = ToolRegistry::new();
        tools.add(Arc::new(ShellTool::new()));
        let config = Arc::new(
            crate::agent::agent_config_builder::AgentConfigBuilder::from_provider(
                host.storage.clone(),
                host.config.provider.clone(),
                host.storage.event_journal(),
            )
            .with_tool_registry(tools)
            .build(),
        );
        let fixture = TestAgent::new()
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        let local_control = fixture
            .storage
            .session_store()
            .create_session(None, None, None, None)
            .await
            .unwrap();
        let (remote, local, owner_config, sid) =
            remote_session_ref_for_config("status-owner", config, "mock-model").await;
        let mesh = get_test_mesh().await;
        fixture.handle.set_mesh(mesh.clone());
        let owner_handle = crate::local_handle(owner_config.clone());
        owner_handle.registry.lock().await.insert(
            sid.clone(),
            crate::agent::local_endpoint::test_endpoint(local.clone(), &owner_config),
        );
        let manager = crate::agent::remote::RemoteNodeManager::spawn(
            crate::agent::remote::RemoteNodeManager::new(
                owner_config.clone(),
                owner_handle.registry.clone(),
                std::sync::Arc::new(crate::agent::SessionMaterializer::new(owner_config.clone())),
                Some(mesh.clone()),
                owner_handle.ports().schedule_control().cloned(),
            )
            .with_node_name("status-owner".to_string()),
        );
        crate::agent::remote::test_helpers::fixtures::route_node_manager(mesh, &manager);
        mesh.register_actor(
            manager.clone(),
            crate::agent::remote::scope::scoped_node_manager_for_peer(
                &crate::agent::remote::scope::MeshScopeId::lan_default(),
                mesh.peer_id(),
            ),
        )
        .await;
        let node = mesh.peer_id().to_string();
        fixture
            .storage
            .session_store()
            .save_remote_session_bookmark(&crate::session::store::RemoteSessionBookmark {
                session_id: sid.clone(),
                node_id: node.clone(),
                peer_label: "status-owner".into(),
                cwd: None,
                created_at: 0,
                title: None,
                fork_origin: None,
            })
            .await
            .unwrap();
        fixture
            .handle
            .registry
            .lock()
            .await
            .insert(sid.clone(), remote.clone());
        let executing = remote.clone();
        let run_sid = sid.clone();
        let prompt = tokio::spawn(async move {
            executing
                .prompt(crate::acp::protocol::PromptRequest::new(
                    run_sid,
                    vec![crate::acp::protocol::ContentBlock::Text(
                        crate::acp::protocol::TextContent::new("run bounded remote tool"),
                    )],
                ))
                .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if remote.get_runtime_status().await.unwrap().phase
                    == crate::agent::messages::SessionRuntimePhase::Tools
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let mut list_request = crate::acp::protocol::ListSessionsRequest::new();
        list_request.meta = Some(
            serde_json::json!({"remoteNodeIds": [node]})
                .as_object()
                .unwrap()
                .clone(),
        );
        let owner = local
            .ask(crate::agent::messages::GetRuntimeStatus)
            .await
            .unwrap();
        let direct = remote.get_runtime_status().await.unwrap();
        assert_eq!(direct, owner);
        let observed = fixture
            .handle
            .observe_session_runtimes(std::slice::from_ref(&sid))
            .await
            .remove(&sid)
            .unwrap();
        assert_eq!(observed, owner);
        let listed = fixture
            .handle
            .list_sessions(list_request.clone())
            .await
            .unwrap();
        let local_meta = listed
            .sessions
            .iter()
            .find(|row| row.session_id.to_string() == local_control.public_id)
            .unwrap()
            .meta
            .as_ref()
            .unwrap();
        assert_eq!(local_meta["messageCount"], 0);
        assert_eq!(local_meta["userMessageCount"], 0);
        assert_eq!(local_meta["hasErrors"], false);
        let cursor_listed = fixture
            .handle
            .list_sessions(list_request.clone().cursor("remote:0:0:bookmarks"))
            .await
            .unwrap();
        for page in [&listed, &cursor_listed] {
            let row = page
                .sessions
                .iter()
                .find(|row| row.session_id.to_string() == sid)
                .unwrap();
            let meta = row.meta.as_ref().unwrap();
            assert_eq!(meta["runtimeStatus"], serde_json::to_value(&owner).unwrap());
            assert_eq!(meta["location"], "remote");
            assert_eq!(meta["nodeId"], node);
            assert_eq!(meta["nodeLabel"], "status-owner");
            for field in ["messageCount", "userMessageCount", "hasErrors"] {
                assert!(!meta.contains_key(field), "remote row fabricated {field}");
            }
        }
        let loaded = fixture
            .handle
            .load_session(crate::acp::protocol::LoadSessionRequest::new(
                sid.clone(),
                std::path::PathBuf::new(),
            ))
            .await
            .unwrap();
        let load_snapshot = &loaded.meta.as_ref().unwrap()["querymt/sessionLoadSnapshot.v1"];
        let attached = fixture
            .handle
            .ext_method(crate::acp::protocol::ExtRequest::new(
                "querymt/remote/attachSession",
                Arc::from(
                    serde_json::value::to_raw_value(
                        &serde_json::json!({"node_id": node, "session_id": sid}),
                    )
                    .unwrap(),
                ),
            ))
            .await
            .unwrap();
        let attached: serde_json::Value = serde_json::from_str(attached.0.get()).unwrap();
        for snapshot in [load_snapshot, &attached["snapshot"]] {
            assert_eq!(
                snapshot["runtimeStatus"],
                serde_json::to_value(&owner).unwrap(),
                "actual remote route must include owner runtime"
            );
            assert!(
                snapshot["audit"]["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|event| event["kind"]["type"] == "prompt_received"),
                "owner history must remain present"
            );
            // Built from the local journal, the owner's events are
            // remote-origin: the cursor reports them per source node.
            assert!(
                snapshot["cursor"]["remote_seq_by_source"]
                    .as_object()
                    .unwrap()
                    .values()
                    .any(|seq| seq.as_i64().unwrap_or(0) > 0)
            );
            let events: Vec<crate::events::AgentEvent> =
                serde_json::from_value(snapshot["audit"]["events"].clone()).unwrap();
            assert!(
                events.iter().any(|event| matches!(
                    event.kind,
                    crate::events::AgentEventKind::LlmAttemptStarted { .. }
                )),
                "owner history must contain actual recorded accounting"
            );
            assert!(
                events.iter().any(|event| matches!(
                    event.kind,
                    crate::events::AgentEventKind::LlmAttemptSettled { .. }
                )),
                "owner snapshot must include the actual attempt settlement"
            );
            assert_eq!(
                snapshot["cursor"],
                serde_json::to_value(crate::session::cursor_from_events(&events)).unwrap()
            );
            assert_eq!(
                snapshot["accounting"],
                serde_json::to_value(crate::accounting::snapshot_from_events(
                    &sid,
                    events.iter().map(|event| &event.kind),
                ))
                .unwrap(),
                "actual remote load/attach accounting must use the owner's exact audit cursor"
            );
        }
        let snapshot = crate::session::load_snapshot::load_session_snapshot(
            &fixture.handle,
            fixture.storage.view_store().unwrap(),
            &sid,
        )
        .await
        .unwrap();
        assert_eq!(snapshot.runtime_status, owner);
        tokio::fs::write(&release_file, "release").await.unwrap();
        let completed = tokio::time::timeout(std::time::Duration::from_secs(5), prompt)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            completed.stop_reason,
            crate::acp::protocol::StopReason::EndTurn
        );
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if remote.get_runtime_status().await.unwrap().phase
                    == crate::agent::messages::SessionRuntimePhase::Idle
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        local.kill();
        local.wait_for_shutdown().await;
        let stopped_owner = fixture
            .handle
            .observe_session_runtimes(std::slice::from_ref(&sid))
            .await
            .remove(&sid)
            .unwrap();
        assert_eq!(
            stopped_owner.phase,
            crate::agent::messages::SessionRuntimePhase::Unknown
        );
        assert_eq!(
            stopped_owner.observation.availability,
            crate::agent::messages::RuntimeAvailability::Unavailable
        );
        assert!(
            fixture.handle.registry.lock().await.get(&sid).is_some(),
            "an unavailable attachment must not become idle or be implicitly reattached"
        );
        fixture.handle.registry.lock().await.remove(&sid);
        let unavailable = fixture
            .handle
            .observe_session_runtimes(std::slice::from_ref(&sid))
            .await
            .remove(&sid)
            .unwrap();
        assert_eq!(
            unavailable.phase,
            crate::agent::messages::SessionRuntimePhase::Unknown
        );
        let listed = fixture
            .handle
            .list_sessions(list_request.clone())
            .await
            .unwrap();
        assert_eq!(
            listed
                .sessions
                .iter()
                .find(|row| row.session_id.to_string() == sid)
                .unwrap()
                .meta
                .as_ref()
                .unwrap()["runtimeStatus"],
            serde_json::to_value(unavailable).unwrap()
        );
        assert!(
            fixture.handle.registry.lock().await.get(&sid).is_none(),
            "observation must not attach an unavailable owner"
        );
        manager.kill();
        manager.wait_for_shutdown().await;
    }

    #[tokio::test]
    async fn test_remote_ref_is_remote_and_has_peer_label() {
        let (session_ref, _local) = remote_session_ref("e1").await;
        assert!(
            session_ref.is_remote(),
            "Remote variant should report is_remote() = true"
        );
        assert_eq!(session_ref.node_label(), "e1");
    }

    // ── E.2 ──────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_remote_ref_get_mode_default_is_build() {
        let (session_ref, _local) = remote_session_ref("e2").await;
        let mode = session_ref
            .get_mode()
            .await
            .expect("get_mode should succeed via remote ref");
        assert_eq!(
            mode,
            AgentMode::Build,
            "default mode should be Build, got {:?}",
            mode
        );
    }

    // ── E.3 ──────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_remote_ref_set_mode_roundtrip() {
        let (session_ref, _local) = remote_session_ref("e3").await;

        session_ref
            .set_mode(AgentMode::Plan)
            .await
            .expect("set_mode(Plan)");

        // Brief pause — tell() is fire-and-forget; wait for delivery.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let mode = session_ref.get_mode().await.expect("get_mode");
        assert_eq!(mode, AgentMode::Plan, "mode should be Plan after set");
    }

    // ── E.4 ──────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_remote_ref_cancel_idle_session_is_noop() {
        let (session_ref, _local) = remote_session_ref("e4").await;
        let result = session_ref.cancel().await;
        assert!(
            result.is_ok(),
            "cancel on idle remote session should return Ok"
        );
    }

    // ── E.5 ──────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_remote_ref_get_session_limits_none() {
        let (session_ref, _local) = remote_session_ref("e5").await;
        let limits = session_ref
            .get_session_limits()
            .await
            .expect("get_session_limits");
        assert!(
            limits.is_none(),
            "no limits configured → should be None, got {:?}",
            limits
        );
    }

    // ── E.6 ──────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_remote_ref_get_history_empty_session() {
        let (session_ref, _local) = remote_session_ref("e6").await;
        let history = session_ref.get_history().await.expect("get history");
        assert!(history.is_empty());
    }

    // ── E.7 ──────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_remote_ref_get_llm_config() {
        let (session_ref, _local) = remote_session_ref("e7").await;
        let config = session_ref
            .get_llm_config()
            .await
            .expect("get LLM config")
            .expect("test session should have an LLM config");
        assert_eq!(config.provider, "mock");
        assert_eq!(config.model, "mock");
    }

    // ── E.8 ──────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_remote_ref_subscribe_unsubscribe_roundtrip() {
        use crate::agent::remote::dht_name;
        use crate::agent::remote::event_relay::EventRelayActor;
        use crate::event_fanout::EventFanout;
        use crate::event_sink::EventSink;
        use crate::session::backend::StorageBackend as _;
        use crate::session::sqlite_storage::SqliteStorage;
        use std::sync::Arc;

        let (session_ref, _local, _config, session_id) = remote_session_ref_with_host("e8").await;
        let mesh = get_test_mesh().await;

        // Publish a real relay under the name and roundtrip subscribe/unsubscribe
        // with a direct reference to it (a subscription without one is refused:
        // task 4.5).
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("in-memory store"),
        );
        let event_sink = Arc::new(EventSink::new(
            storage.event_journal(),
            Arc::new(EventFanout::new()),
        ));
        let relay = EventRelayActor::new(
            event_sink,
            session_id.clone(),
            "event_relay::test::peer-e8".to_string(),
            None,
            None,
        );
        let relay_ref = EventRelayActor::spawn(relay);
        let relay_dht_name = dht_name::event_relay(&session_id, mesh.peer_id());
        mesh.register_actor(relay_ref.clone(), relay_dht_name.clone())
            .await;
        // Give DHT a moment to propagate (same-process, should be instant).
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        // The host binds the subscription to the relay it resolves: the id must
        // be the relay's own.
        let relay_id = relay_ref.id().sequence_id();
        let result = session_ref
            .subscribe_events_direct(
                relay_id,
                relay_ref.clone().into_remote_ref().await,
                relay_dht_name.clone(),
            )
            .await;
        assert!(
            result.is_ok(),
            "subscribe_events should return Ok: {result:?}"
        );

        let result = session_ref
            .unsubscribe_events(relay_id, relay_dht_name)
            .await;
        assert!(result.is_ok(), "unsubscribe_events should return Ok");
    }

    // ── E.9 ──────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_remote_ref_shutdown_returns_ok() {
        let (session_ref, _local) = remote_session_ref("e9").await;
        // Remote shutdown is currently a no-op that returns Ok.
        let result = session_ref.shutdown().await;
        assert!(result.is_ok(), "shutdown on remote ref should return Ok");
    }

    // ── E.11 ─────────────────────────────────────────────────────────────────

    /// Prompting a remote-hosted session needs no client bridge: the prompt
    /// runs on the host, streams its events through the host fanout, and the
    /// response reports the stop reason.
    #[tokio::test]
    async fn remote_prompt_over_dispatch_succeeds_and_streams_updates() {
        use crate::test_utils::{MockChatResponse, MockLlmProvider, SharedLlmProvider, TestAgent};

        let mut mock = MockLlmProvider::new();
        mock.expect_chat_with_tools()
            .returning(|_, _| Ok(MockChatResponse::text_only("remote hello").into()));
        mock.expect_chat()
            .returning(|_| Ok(MockChatResponse::text_only("remote hello").into()));
        let host = TestAgent::with_mock_provider(SharedLlmProvider::new(mock, vec![]))
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        let (session_ref, _local, host_config, session_id) =
            remote_session_ref_for_config("e11", host.config.clone(), "mock-model").await;
        let mut events = host_config.event_sink.fanout().subscribe();

        let req = crate::acp::protocol::PromptRequest::new(
            session_id.clone(),
            vec![crate::acp::protocol::ContentBlock::from("hello")],
        );
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            session_ref.prompt_agent(req),
        )
        .await
        .expect("remote prompt completes")
        .expect("remote prompt succeeds without a client bridge");
        assert_eq!(
            response.stop_reason,
            crate::acp::protocol::StopReason::EndTurn
        );
        // The reply carries the last session_seq of the run across the mesh,
        // and it is exactly the host stream's tip once the run is over.
        let mut response = response;
        // So does how it ended, which `chat()` reads for a remote session too.
        assert_eq!(
            querymt_agent_core::meta::run_outcome(&response),
            Some((
                crate::events::RunOutcome::Completed,
                "remote hello".to_string()
            ))
        );
        let tip = crate::acp::delivery::take_event_tip(&mut response)
            .expect("remote prompt reply carries event_tip");
        assert!(tip > 0);
        // The run may emit lifecycle events after it replied, so the host's
        // stream can be ahead of the tip but never behind it.
        assert!(
            tip <= host_config.event_sink.session_stream(&session_id).tip(),
            "event_tip never exceeds the host's last session_seq"
        );

        let mut saw_assistant_text = false;
        while let Ok(Ok(event)) =
            tokio::time::timeout(std::time::Duration::from_millis(500), events.recv()).await
        {
            if event.session_id() == session_id
                && matches!(
                    event.kind(),
                    crate::events::AgentEventKind::AssistantMessageStored { .. }
                )
            {
                saw_assistant_text = true;
                break;
            }
        }
        assert!(saw_assistant_text, "prompt updates stream from the host");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn owner_finishes_and_persists_prompt_after_observer_dies() {
        use crate::agent::remote::event_relay::EventRelayActor;
        use crate::test_utils::{MockChatResponse, MockLlmProvider, SharedLlmProvider, TestAgent};
        use std::sync::{Arc, Mutex};
        let started = Arc::new(tokio::sync::Notify::new());
        let (release, wait) = std::sync::mpsc::sync_channel(1);
        let wait = Mutex::new(wait);
        let ready = started.clone();
        let response = Arc::new(move || {
            ready.notify_one();
            wait.lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            Ok(MockChatResponse::text_only("owner completed").into())
        });
        let mut mock = MockLlmProvider::new();
        let reply = response.clone();
        mock.expect_chat().returning(move |_| reply());
        mock.expect_chat_with_tools()
            .returning(move |_, _| response());
        let owner = TestAgent::with_mock_provider(SharedLlmProvider::new(mock, vec![]))
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        let (session, actor, _, id) =
            remote_session_ref_for_config("autonomy", owner.config.clone(), "mock-model").await;
        let mesh = get_test_mesh().await;
        owner.config.provider.set_mesh(Some(mesh.clone()));
        session
            .set_session_model(crate::agent::session_control::SessionModelSelection {
                model_id: "mock/mock-model".into(),
                provider_node_id: Some(mesh.peer_id().to_string()),
            })
            .await
            .unwrap();
        let viewer = TestAgent::new()
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        let relay = EventRelayActor::spawn(EventRelayActor::new(
            viewer.config.event_sink.clone(),
            id.clone(),
            "owner".into(),
            None,
            None,
        ));
        session
            .subscribe_events_direct(
                relay.id().sequence_id(),
                relay.clone().into_remote_ref().await,
                "autonomy".into(),
            )
            .await
            .unwrap();
        let prompt_session = session.clone();
        let request =
            crate::acp::protocol::PromptRequest::new(id.clone(), vec!["finish on owner".into()]);
        let prompt = tokio::spawn(async move { prompt_session.prompt_agent(request).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        relay.kill();
        relay.wait_for_shutdown().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        session
            .get_mode()
            .await
            .expect("owner remains responsive after observer failure");
        release.send(()).unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), prompt)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            result.stop_reason,
            crate::acp::protocol::StopReason::EndTurn
        );
        let history = owner
            .config
            .provider
            .history_store()
            .get_history(&id)
            .await
            .unwrap();
        assert!(
            history
                .iter()
                .any(|message| message.role == querymt::chat::ChatRole::Assistant)
        );
        session
            .get_session_control()
            .await
            .expect("completed owner can be reattached without replay");
        actor.kill();
    }

    /// The same prompt-ordering guarantee holds for a remote-hosted session:
    /// updates relayed from the host reach the attached client before the
    /// prompt response, with no client bridge involved.
    #[tokio::test]
    async fn remote_prompt_updates_are_sent_before_prompt_response() {
        use crate::session::backend::StorageBackend as _;
        use crate::test_utils::{MockChatResponse, MockLlmProvider, SharedLlmProvider, TestAgent};

        let mut mock = MockLlmProvider::new();
        mock.expect_chat_with_tools()
            .returning(|_, _| Ok(MockChatResponse::text_only("ordered reply").into()));
        mock.expect_chat()
            .returning(|_| Ok(MockChatResponse::text_only("ordered reply").into()));
        let host = TestAgent::with_mock_provider(SharedLlmProvider::new(mock, vec![]))
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        let (_session_ref, _local, _host_config, session_id) =
            remote_session_ref_for_config("e11b", host.config.clone(), "mock-model").await;

        // Alpha (the node the client is attached to) knows the session only
        // through a durable remote bookmark; the prompt path attaches to the
        // host (session ref + event relay) exactly as in production.
        let mesh = get_test_mesh().await;
        let alpha = TestAgent::new()
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        alpha.handle.set_mesh(mesh.clone());
        alpha
            .storage
            .session_store()
            .save_remote_session_bookmark(&crate::session::store::RemoteSessionBookmark {
                session_id: session_id.clone(),
                node_id: mesh.peer_id().to_string(),
                peer_label: "e11b".to_string(),
                cwd: None,
                created_at: 0,
                title: None,
                fork_origin: None,
            })
            .await
            .expect("save remote bookmark");

        crate::acp::websocket_tests::assert_prompt_updates_precede_response(
            alpha.handle.clone(),
            &session_id,
        )
        .await;
    }

    /// A client loads a remote-hosted session while the host runs a prompt:
    /// every user message ends up on the client exactly once, either in what
    /// the load answered with or as a live update after the response, with
    /// no gap and no duplicate at the cut.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_session_load_has_no_gap() {
        use crate::acp::websocket::{ConnectionEventState, WsServerState, spawn_event_forwarders};
        use crate::session::backend::StorageBackend as _;
        use crate::test_utils::{MockChatResponse, MockLlmProvider, SharedLlmProvider, TestAgent};
        use std::sync::{Arc, Mutex};

        let mut mock = MockLlmProvider::new();
        mock.expect_chat_with_tools()
            .returning(|_, _| Ok(MockChatResponse::text_only("host reply").into()));
        mock.expect_chat()
            .returning(|_| Ok(MockChatResponse::text_only("host reply").into()));
        let host = TestAgent::with_mock_provider(SharedLlmProvider::new(mock, vec![]))
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        let (session_ref, _local, _host_config, session_id) =
            remote_session_ref_for_config("e11c", host.config.clone(), "mock-model").await;

        // Alpha is the node the client talks to; it knows the session only as
        // a remote bookmark.
        let mesh = get_test_mesh().await;
        let alpha = TestAgent::new()
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        alpha.handle.set_mesh(mesh.clone());
        alpha
            .storage
            .session_store()
            .save_remote_session_bookmark(&crate::session::store::RemoteSessionBookmark {
                session_id: session_id.clone(),
                node_id: mesh.peer_id().to_string(),
                peer_label: "e11c".to_string(),
                cwd: None,
                created_at: 0,
                title: None,
                fork_origin: None,
            })
            .await
            .expect("save remote bookmark");

        let prompt = |text: &str| {
            crate::acp::protocol::PromptRequest::new(
                session_id.clone(),
                vec![crate::acp::protocol::ContentBlock::from(text)],
            )
        };
        session_ref
            .prompt_agent(prompt("first"))
            .await
            .expect("first prompt");

        // The second prompt runs on the host while the client loads.
        let second = tokio::spawn({
            let session_ref = session_ref.clone();
            let request = prompt("second");
            async move { session_ref.prompt_agent(request).await }
        });

        let state = WsServerState::new(alpha.handle.clone());
        let (wire_tx, mut wire_rx) = tokio::sync::mpsc::channel::<String>(1024);
        let cancel = tokio_util::sync::CancellationToken::new();
        let delivery = crate::acp::delivery::ConnectionDelivery::new(
            Some(alpha.handle.config.event_sink.journal().clone()),
            cancel.clone(),
        );
        let translator = Arc::new(Mutex::new(crate::acp::shared::AcpLiveEventTranslator::new()));
        spawn_event_forwarders(
            state.clone(),
            ConnectionEventState {
                conn_id: "conn".to_string(),
                tx: wire_tx.clone().into(),
                pending_requests: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
                forwarded_elicitations: Arc::new(tokio::sync::Mutex::new(
                    std::collections::HashSet::new(),
                )),
                request_counter: Arc::new(std::sync::atomic::AtomicU64::new(1)),
                connection_cancel: cancel.clone(),
                delivery: delivery.clone(),
            },
            translator.clone(),
        );

        crate::acp::shared::dispatch_rpc_message_with_context(
            crate::acp::shared::RpcDispatchState {
                agent: alpha.handle.clone(),
                session_owners: state.session_owners.clone(),
                pending_elicitations: state.pending_elicitations.clone(),
                conn_id: "conn".to_string(),
                tx: wire_tx,
            },
            crate::acp::shared::RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: "session/load".to_string(),
                params: serde_json::json!({
                    "sessionId": session_id,
                    "cwd": "/",
                    "mcpServers": [],
                }),
                id: Some(serde_json::json!(9)),
            },
            crate::acp::shared::RpcDispatchContext {
                delivery: Some(delivery),
                translator: Some(translator),
                ..Default::default()
            },
        )
        .await;
        second
            .await
            .expect("second prompt task")
            .expect("second prompt");

        // Collect what the client receives until the wire has been quiet.
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut load_answered = false;
        while let Ok(Some(raw)) =
            tokio::time::timeout(std::time::Duration::from_millis(1500), wire_rx.recv()).await
        {
            let message: serde_json::Value = serde_json::from_str(&raw).expect("json-rpc");
            if message["id"] == serde_json::json!(9) {
                assert!(message["error"].is_null(), "the load failed: {message}");
                load_answered = true;
                continue;
            }
            let update = &message["params"]["update"];
            if message["method"] == "session/update"
                && update["sessionUpdate"] == "user_message_chunk"
                && let Some(text) = update["content"]["text"].as_str()
            {
                *counts.entry(text.to_string()).or_default() += 1;
            }
        }
        cancel.cancel();
        assert!(load_answered, "the load response arrived");
        assert_eq!(counts.get("first"), Some(&1), "{counts:?}");
        assert_eq!(counts.get("second"), Some(&1), "{counts:?}");
    }

    /// A delegated child hosted on another mesh node is announced to the
    /// parent's client before any of its events reach that client, even when
    /// the child's events are relayed to the root node before the fork event.
    ///
    /// Node B hosts the child session, node A (the root, where the client is
    /// connected) is attached to it through the event relay. B's events for
    /// the child reach A's fanout before A emits the fork event; the client
    /// must see the `subagent_update` before any traffic of the child.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_member_child_is_announced() {
        use crate::acp::websocket::{ConnectionEventState, WsServerState, spawn_event_forwarders};
        use crate::session::backend::StorageBackend as _;
        use crate::session::domain::{Delegation, DelegationStatus, ForkOrigin, ForkPointType};
        use crate::test_utils::{MockChatResponse, MockLlmProvider, SharedLlmProvider, TestAgent};
        use querymt_agent_core::events::AgentEventKind;
        use std::sync::{Arc, Mutex};

        let mut mock = MockLlmProvider::new();
        mock.expect_chat_with_tools()
            .returning(|_, _| Ok(MockChatResponse::text_only("child reply").into()));
        mock.expect_chat()
            .returning(|_| Ok(MockChatResponse::text_only("child reply").into()));
        let host = TestAgent::with_mock_provider(SharedLlmProvider::new(mock, vec![]))
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        let (session_ref, _local, _host_config, child_id) =
            remote_session_ref_for_config("e11d", host.config.clone(), "mock-model").await;

        // The root node knows the child only as a remote session; attaching
        // subscribes it to the host's event relay.
        let mesh = get_test_mesh().await;
        let root = TestAgent::new()
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        root.handle.set_mesh(mesh.clone());
        let node_id = mesh.peer_id().to_string();
        root.storage
            .session_store()
            .save_remote_session_bookmark(&crate::session::store::RemoteSessionBookmark {
                session_id: child_id.clone(),
                node_id: node_id.clone(),
                peer_label: "e11d".to_string(),
                cwd: None,
                created_at: 0,
                title: None,
                fork_origin: None,
            })
            .await
            .expect("save remote bookmark");
        let attach_params = serde_json::json!({"node_id": node_id, "session_id": child_id});
        {
            use crate::send_agent::SendAgent as _;
            root.handle
                .ext_method(crate::acp::protocol::ExtRequest::new(
                    "querymt/remote/attachSession",
                    Arc::from(serde_json::value::to_raw_value(&attach_params).unwrap()),
                ))
                .await
                .expect("the root attaches to the remote child");
        }

        // The client's connection on the root: it owns the parent only.
        let parent_id = "parent-remote".to_string();
        let state = WsServerState::new(root.handle.clone());
        state.session_owners.lock().await.insert(
            parent_id.clone(),
            std::collections::HashSet::from(["conn".to_string()]),
        );
        let (wire_tx, mut wire_rx) = tokio::sync::mpsc::channel::<String>(1024);
        let cancel = tokio_util::sync::CancellationToken::new();
        let delivery = crate::acp::delivery::ConnectionDelivery::new(
            Some(root.handle.config.event_sink.journal().clone()),
            cancel.clone(),
        );
        let mut translator = crate::acp::shared::AcpLiveEventTranslator::new();
        translator.set_capabilities(crate::acp::shared::AcpSessionUpdateCapabilities {
            subagents: true,
            ..Default::default()
        });
        spawn_event_forwarders(
            state.clone(),
            ConnectionEventState {
                conn_id: "conn".to_string(),
                tx: wire_tx.into(),
                pending_requests: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
                forwarded_elicitations: Arc::new(tokio::sync::Mutex::new(
                    std::collections::HashSet::new(),
                )),
                request_counter: Arc::new(std::sync::atomic::AtomicU64::new(1)),
                connection_cancel: cancel.clone(),
                delivery,
            },
            Arc::new(Mutex::new(translator)),
        );

        let prompt = |text: &str| {
            crate::acp::protocol::PromptRequest::new(
                child_id.clone(),
                vec![crate::acp::protocol::ContentBlock::from(text)],
            )
        };
        let mut root_events = root.handle.config.subscribe_events();

        // 1. The child runs on its host and its events reach the root before
        //    the root has emitted the fork event.
        session_ref
            .prompt_agent(prompt("before the fork"))
            .await
            .expect("first child prompt");
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let event = root_events.recv().await.expect("root fanout stays open");
                if event.session_id() == child_id {
                    return;
                }
            }
        })
        .await
        .expect("the child's events are relayed to the root node");

        // 2. The delegation is requested and forks the child.
        let delegation = Delegation {
            isolation: Default::default(),
            id: 0,
            public_id: "delegation-remote".into(),
            session_id: 0,
            task_id: None,
            target_agent_id: "coder".into(),
            objective: "fix the build".into(),
            objective_hash: querymt_agent_core::hash::RapidHash::default(),
            context: None,
            constraints: None,
            expected_output: None,
            verification_spec: None,
            planning_summary: None,
            status: DelegationStatus::Requested,
            retry_count: 0,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            completed_at: None,
        };
        let sink = &root.handle.config.event_sink;
        sink.emit_durable(
            &parent_id,
            AgentEventKind::DelegationRequested {
                delegation,
                tool_call_id: Some("call-remote".into()),
                batch_id: None,
                cycle_id: None,
                handoff_from: None,
            },
        )
        .await
        .unwrap();
        sink.emit_durable(
            &parent_id,
            AgentEventKind::SessionForked {
                parent_session_id: parent_id.clone(),
                child_session_id: child_id.clone(),
                target_agent_id: "coder".into(),
                origin: ForkOrigin::Delegation,
                fork_point_type: ForkPointType::ProgressEntry,
                fork_point_ref: "delegation-remote".into(),
                instructions: None,
                selected_model_id: Some("mock-model".into()),
                selected_provider_node_id: Some(node_id.clone()),
            },
        )
        .await
        .unwrap();

        // 3. The child keeps working after it was announced.
        session_ref
            .prompt_agent(prompt("after the fork"))
            .await
            .expect("second child prompt");

        let mut wire: Vec<serde_json::Value> = Vec::new();
        while let Ok(Some(raw)) =
            tokio::time::timeout(std::time::Duration::from_millis(1500), wire_rx.recv()).await
        {
            wire.push(serde_json::from_str(&raw).expect("json-rpc"));
        }
        cancel.cancel();

        let announced = wire
            .iter()
            .position(|message| {
                message["method"] == "session/update"
                    && message["params"]["sessionId"] == parent_id
                    && message["params"]["update"]["sessionUpdate"] == "subagent_update"
                    && message["params"]["update"]["sessionId"] == child_id
            })
            .unwrap_or_else(|| panic!("the child is announced on the parent session: {wire:#?}"));
        let first_child_traffic = wire
            .iter()
            .position(|message| {
                message["method"] == "session/update" && message["params"]["sessionId"] == child_id
            })
            .unwrap_or_else(|| panic!("the child's events reach the client: {wire:#?}"));
        assert!(
            announced < first_child_traffic,
            "announced at {announced}, first child event at {first_child_traffic}: {wire:#?}"
        );
        let announcement = &wire[announced]["params"]["update"];
        assert_eq!(announcement["title"], "coder");
        assert_eq!(announcement["description"], "fix the build");
        assert_eq!(announcement["_meta"]["querymt"]["providerNodeId"], node_id);
    }

    // ── E.13 ─────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_remote_ref_resolves_pending_elicitation() {
        use crate::elicitation::{
            ElicitationAction, ElicitationResolution, ElicitationResponse, PendingElicitationForm,
            PendingElicitationRegistration,
        };

        let (session_ref, local, host_config, session_id) =
            remote_session_ref_with_host("e13").await;
        let run_id = seed_peer_run(&local, &host_config).await;
        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::elicitation::register_pending_elicitation(
            &host_config.pending_elicitations,
            "remote-q".to_string(),
            PendingElicitationRegistration {
                session_id: session_id.clone(),
                form: PendingElicitationForm::default(),
                owner_authority: None,
                run_id: Some(run_id),
                tool_call_id: None,
            },
            tx,
        )
        .await;

        let listed = session_ref
            .list_pending_interactions(None)
            .await
            .expect("list over the mesh");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].elicitation_id, "remote-q");

        let claims = session_ref
            .claim_interaction_delivery(Some("remote-q".to_string()), "conn".to_string(), None)
            .await
            .expect("claim over the mesh");
        assert_eq!(claims.len(), 1);

        let answer = ElicitationResponse {
            action: ElicitationAction::Accept,
            content: Some(serde_json::json!({})),
        };
        let resolution = session_ref
            .resolve_interaction(
                "remote-q".to_string(),
                "conn".to_string(),
                Some(claims[0].delivery_generation),
                answer.clone(),
            )
            .await
            .expect("resolve over the mesh");
        assert_eq!(resolution, ElicitationResolution::Resolved);
        assert_eq!(
            rx.await.expect("remote waiter resumed").action,
            answer.action
        );

        // Exactly once: a repeated answer finds nothing pending.
        let again = session_ref
            .resolve_interaction(
                "remote-q".to_string(),
                "conn".to_string(),
                Some(claims[0].delivery_generation),
                answer,
            )
            .await
            .expect("repeat resolve");
        assert_eq!(again, ElicitationResolution::NotFound);
    }

    // ── E.14: two-node elicitation delivery ──────────────────────────────────

    /// Beta hosts the session and owns the pending question; alpha only holds
    /// the remote ref in its registry and serves the WebSocket client.
    async fn alpha_with_remote_question(
        label: &str,
        question_id: &str,
    ) -> (
        crate::test_utils::TestAgent,
        kameo::actor::ActorRef<SessionActor>,
        String,
        tokio::sync::oneshot::Receiver<crate::elicitation::ElicitationResponse>,
    ) {
        use crate::elicitation::{PendingElicitationForm, PendingElicitationRegistration};

        let (session_ref, local, host_config, session_id) =
            remote_session_ref_with_host(label).await;
        let run_id = seed_peer_run(&local, &host_config).await;
        let alpha = crate::test_utils::TestAgent::new()
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        alpha
            .handle
            .registry
            .lock()
            .await
            .insert(session_id.clone(), session_ref);

        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::elicitation::register_pending_elicitation(
            &host_config.pending_elicitations,
            question_id.to_string(),
            PendingElicitationRegistration {
                session_id: session_id.clone(),
                form: PendingElicitationForm {
                    message: "Choose".to_string(),
                    requested_schema: serde_json::json!({
                        "type": "object",
                        "properties": {"choice": {"type": "string"}},
                        "required": ["choice"]
                    }),
                    source: "test".to_string(),
                },
                owner_authority: None,
                run_id: Some(run_id),
                tool_call_id: None,
            },
            tx,
        )
        .await;
        (alpha, local, session_id, rx)
    }

    fn ws_connection(
        id: &str,
    ) -> (
        crate::acp::websocket::ConnectionEventState,
        crate::acp::websocket::PendingWsRequestMap,
        tokio::sync::mpsc::Receiver<String>,
    ) {
        let pending: crate::acp::websocket::PendingWsRequestMap =
            std::sync::Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let (tx, rx) = tokio::sync::mpsc::channel::<String>(16);
        let state = crate::acp::websocket::ConnectionEventState {
            conn_id: id.to_string(),
            tx: tx.into(),
            pending_requests: pending.clone(),
            forwarded_elicitations: std::sync::Arc::new(tokio::sync::Mutex::new(
                std::collections::HashSet::new(),
            )),
            request_counter: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1)),
            connection_cancel: tokio_util::sync::CancellationToken::new(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(
                None,
                tokio_util::sync::CancellationToken::new(),
            ),
        };
        (state, pending, rx)
    }

    async fn next_wire(rx: &mut tokio::sync::mpsc::Receiver<String>) -> serde_json::Value {
        let raw = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("wire message in time")
            .expect("wire channel open");
        serde_json::from_str(&raw).expect("json-rpc message")
    }

    #[tokio::test]
    async fn remote_elicitation_is_delivered_validated_and_resolved_once() {
        use crate::acp::websocket::{
            deliver_claimed_websocket_elicitation, route_websocket_response,
        };
        use crate::control::elicitation_recovery::ElicitationRecoveryRegistry;

        let (alpha, _local, session_id, mut waiter) =
            alpha_with_remote_question("e14", "remote-q-ws").await;
        let recovery = ElicitationRecoveryRegistry::default();
        recovery.register_connection("c1".to_string(), true).await;
        recovery.record_client_capabilities("c1", true).await;
        assert!(
            recovery
                .issue_for_session("c1", &session_id, alpha.handle.as_ref())
                .await
                .is_some(),
            "authority is issued through the remote session"
        );
        let claim = recovery
            .claim_live_delivery("c1", &session_id, "remote-q-ws", alpha.handle.as_ref())
            .await
            .expect("live claim reaches the remote session");

        let (conn, pending, mut wire) = ws_connection("c1");
        deliver_claimed_websocket_elicitation(alpha.handle.clone(), recovery.clone(), claim, conn)
            .await
            .expect("deliver");

        let request = next_wire(&mut wire).await;
        assert_eq!(request["method"], "elicitation/create");
        assert_eq!(
            request["params"]["_meta"]["querymt"]["elicitation_id"],
            "remote-q-ws"
        );

        // Invalid answer: validation failure, the remote tool keeps waiting,
        // and the question is re-delivered for correction.
        assert!(
            route_websocket_response(
                &pending,
                request["id"].clone(),
                Some(serde_json::json!({"action": "accept", "content": {"choice": 42}})),
                None,
            )
            .await
        );
        let failure = next_wire(&mut wire).await;
        assert_eq!(
            failure["method"],
            crate::control::elicitation_recovery::ELICITATION_RECOVERY_VALIDATION_FAILED_NOTIFICATION
        );
        assert!(matches!(
            waiter.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        let retry = next_wire(&mut wire).await;
        assert_eq!(retry["method"], "elicitation/create");
        assert_ne!(retry["id"], request["id"]);

        // Valid answer resumes the remote tool exactly once.
        assert!(
            route_websocket_response(
                &pending,
                retry["id"].clone(),
                Some(serde_json::json!({"action": "accept", "content": {"choice": "ok"}})),
                None,
            )
            .await
        );
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), &mut waiter)
            .await
            .expect("remote waiter resumed")
            .expect("answer");
        assert_eq!(answer.content, Some(serde_json::json!({"choice": "ok"})));

        let again = alpha
            .handle
            .registry
            .lock()
            .await
            .get(&session_id)
            .cloned()
            .expect("remote ref")
            .list_pending_interactions(None)
            .await
            .expect("list");
        assert!(again.is_empty(), "question is no longer pending");
    }

    #[tokio::test]
    async fn reconnect_redelivers_still_pending_remote_question() {
        use crate::acp::websocket::deliver_claimed_websocket_elicitation;
        use crate::control::elicitation_recovery::{
            AttachPendingElicitationSessionRequest, ELICITATION_RECOVERY_VERSION,
            ElicitationRecoveryRegistry,
        };

        let (alpha, _local, session_id, mut waiter) =
            alpha_with_remote_question("e14b", "remote-q-recover").await;
        let recovery = ElicitationRecoveryRegistry::default();
        for connection in ["original", "replacement"] {
            recovery
                .register_connection(connection.to_string(), true)
                .await;
            recovery.record_client_capabilities(connection, true).await;
        }
        let secret = recovery
            .issue_for_session("original", &session_id, alpha.handle.as_ref())
            .await
            .expect("authority");
        // The original connection received the question and then dropped.
        let first = recovery
            .claim_live_delivery(
                "original",
                &session_id,
                "remote-q-recover",
                alpha.handle.as_ref(),
            )
            .await
            .expect("first claim");
        assert_eq!(first.delivery_generation, 1);

        let attach = recovery
            .authorize_attach(
                "replacement",
                &AttachPendingElicitationSessionRequest {
                    version: ELICITATION_RECOVERY_VERSION,
                    session_id: session_id.clone(),
                    resume_authority: secret,
                },
                alpha.handle.as_ref(),
            )
            .await
            .expect("attach reaches the remote question");
        assert_eq!(attach.elicitation_ids, vec!["remote-q-recover"]);

        let claim = crate::elicitation::claimed_elicitation_deliveries(
            alpha.handle.as_ref(),
            &session_id,
            "replacement",
        )
        .await
        .pop()
        .expect("replacement owns the delivery");
        assert_eq!(claim.delivery_generation, 2, "stale delivery superseded");

        let (conn, pending, mut wire) = ws_connection("replacement");
        deliver_claimed_websocket_elicitation(alpha.handle.clone(), recovery, claim, conn)
            .await
            .expect("deliver");
        let request = next_wire(&mut wire).await;
        assert_eq!(request["method"], "elicitation/create");
        assert!(matches!(
            waiter.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert!(
            crate::acp::websocket::route_websocket_response(
                &pending,
                request["id"].clone(),
                Some(serde_json::json!({"action": "accept", "content": {"choice": "back"}})),
                None,
            )
            .await
        );
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
            .await
            .expect("waiter resumed")
            .expect("answer");
        assert_eq!(answer.content, Some(serde_json::json!({"choice": "back"})));
    }

    // ── E.15: two-node permission delivery ───────────────────────────────────

    /// Beta hosts the session and the permission-required tool call (the
    /// waiter below is the tool); alpha only holds the remote ref and serves
    /// the WebSocket client.
    #[tokio::test]
    async fn remote_permission_prompts_attached_client_and_option_decides_call() {
        use crate::acp::protocol::{
            PermissionOption, PermissionOptionId, PermissionOptionKind, RequestPermissionRequest,
            ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
        };
        use crate::acp::websocket::{
            deliver_claimed_websocket_permission, route_websocket_response,
        };

        let (session_ref, local, host_config, session_id) =
            remote_session_ref_with_host("e15").await;
        let run_id = seed_peer_run(&local, &host_config).await;
        let alpha = crate::test_utils::TestAgent::new()
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        alpha
            .handle
            .registry
            .lock()
            .await
            .insert(session_id.clone(), session_ref);

        let request = RequestPermissionRequest::new(
            session_id.clone(),
            ToolCallUpdate::new(
                ToolCallId::from("remote-call".to_string()),
                ToolCallUpdateFields::new().title("Run shell"),
            ),
            vec![
                PermissionOption::new(
                    PermissionOptionId::from("allow_once"),
                    "Allow once",
                    PermissionOptionKind::AllowOnce,
                ),
                PermissionOption::new(
                    PermissionOptionId::from("reject"),
                    "Reject once",
                    PermissionOptionKind::RejectOnce,
                ),
            ],
        );
        let (tx, mut waiter) = tokio::sync::oneshot::channel();
        crate::elicitation::register_pending_permission(
            &host_config.pending_elicitations,
            "remote-call".to_string(),
            session_id.clone(),
            request,
            Some(run_id.clone()),
            Some("remote-call".to_string()),
            tx,
        )
        .await;

        // Alpha discovers the host's pending permission through the remote ref.
        assert_eq!(
            crate::elicitation::undelivered_permission_ids_for_session(
                alpha.handle.as_ref(),
                &session_id,
                "c1",
            )
            .await,
            vec!["remote-call".to_string()]
        );
        let claim = crate::elicitation::claim_live_elicitation_delivery(
            alpha.handle.as_ref(),
            &session_id,
            "remote-call",
            "c1",
        )
        .await
        .expect("claim reaches the remote session");

        let (conn, pending, mut wire) = ws_connection("c1");
        deliver_claimed_websocket_permission(alpha.handle.clone(), claim, conn)
            .await
            .expect("deliver");
        let prompt = next_wire(&mut wire).await;
        assert_eq!(prompt["method"], "session/request_permission");
        assert_eq!(prompt["params"]["toolCall"]["toolCallId"], "remote-call");
        assert!(matches!(
            waiter.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));

        // The selected option decides the remote call, exactly once.
        assert!(
            route_websocket_response(
                &pending,
                prompt["id"].clone(),
                Some(serde_json::json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}})),
                None,
            )
            .await
        );
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
            .await
            .expect("remote tool resumed")
            .expect("answer");
        assert_eq!(answer.selected_permission_option(), Some("allow_once"));
        assert!(host_config.pending_elicitations.lock().await.is_empty());
    }

    /// A permission-only remote session is recoverable by a client without
    /// form-question support, and the recovery attach delivers the claimed
    /// permission as `session/request_permission` (not through the question
    /// sender, which would drop it).
    #[tokio::test]
    async fn reconnect_redelivers_pending_remote_permission_without_form_support() {
        use crate::acp::protocol::{
            PermissionOption, PermissionOptionId, PermissionOptionKind, RequestPermissionRequest,
            ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
        };
        use crate::acp::websocket::{deliver_attached_interactions, route_websocket_response};
        use crate::control::elicitation_recovery::{
            AttachPendingElicitationSessionRequest, ELICITATION_RECOVERY_VERSION,
            ElicitationRecoveryRegistry,
        };

        let (session_ref, local, host_config, session_id) =
            remote_session_ref_with_host("e15b").await;
        let run_id = seed_peer_run(&local, &host_config).await;
        let alpha = crate::test_utils::TestAgent::new()
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        alpha
            .handle
            .registry
            .lock()
            .await
            .insert(session_id.clone(), session_ref);

        let request = RequestPermissionRequest::new(
            session_id.clone(),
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
        let (tx, mut waiter) = tokio::sync::oneshot::channel();
        crate::elicitation::register_pending_permission(
            &host_config.pending_elicitations,
            "remote-perm".to_string(),
            session_id.clone(),
            request,
            Some(run_id.clone()),
            Some("remote-call".to_string()),
            tx,
        )
        .await;

        // Neither connection advertised form-question support.
        let recovery = ElicitationRecoveryRegistry::default();
        for connection in ["original", "replacement"] {
            recovery
                .register_connection(connection.to_string(), true)
                .await;
        }
        let secret = recovery
            .issue_for_session("original", &session_id, alpha.handle.as_ref())
            .await
            .expect("a permission-only remote session gets an authority");
        // The original connection received the request and then dropped.
        crate::elicitation::claim_live_elicitation_delivery(
            alpha.handle.as_ref(),
            &session_id,
            "remote-perm",
            "original",
        )
        .await
        .expect("first claim reaches the remote session");

        let attach = recovery
            .authorize_attach(
                "replacement",
                &AttachPendingElicitationSessionRequest {
                    version: ELICITATION_RECOVERY_VERSION,
                    session_id: session_id.clone(),
                    resume_authority: secret,
                },
                alpha.handle.as_ref(),
            )
            .await
            .expect("attach reaches the remote permission");
        assert_eq!(attach.elicitation_ids, vec!["remote-perm"]);

        let (conn, pending, mut wire) = ws_connection("replacement");
        deliver_attached_interactions(&alpha.handle, &recovery, &session_id, &conn).await;
        let prompt = next_wire(&mut wire).await;
        assert_eq!(prompt["method"], "session/request_permission");
        assert_eq!(prompt["params"]["toolCall"]["toolCallId"], "remote-call");
        assert!(matches!(
            waiter.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));

        assert!(
            route_websocket_response(
                &pending,
                prompt["id"].clone(),
                Some(serde_json::json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}})),
                None,
            )
            .await
        );
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
            .await
            .expect("remote tool resumed")
            .expect("answer");
        assert_eq!(answer.selected_permission_option(), Some("allow_once"));
        assert!(host_config.pending_elicitations.lock().await.is_empty());
    }

    // ── E.13 ─────────────────────────────────────────────────────────────────

    /// A session hosted on a mesh peer advertises only `/compact`: the peer's
    /// user commands are not visible here, and `/worktree` cannot run there.
    #[tokio::test]
    async fn remote_session_catalog_lists_only_compact() {
        let (session_ref, _local, _host_config, session_id) =
            remote_session_ref_with_host("e13").await;
        let alpha = crate::test_utils::TestAgent::new()
            .await
            .with_extensions(querymt_agent_mesh::extension::factories());
        // This node's own provider of commands holds `deploy`.
        querymt_agent_kernel::extension::scripted_commands_tests::ScriptedCommands::new(&[(
            "deploy", "Deploy",
        )])
        .install_on(&alpha.config);
        let names = |n: &crate::acp::protocol::SessionNotification| -> Vec<String> {
            serde_json::to_value(n).unwrap()["update"]["availableCommands"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["name"].as_str().unwrap().to_string())
                .collect()
        };

        let local_names = names(&alpha.handle.slash_command_catalog(&session_id).await);
        assert!(
            local_names.contains(&"deploy".to_string()),
            "{local_names:?}"
        );

        alpha
            .handle
            .registry
            .lock()
            .await
            .insert(session_id.clone(), session_ref);
        let remote_names = names(&alpha.handle.slash_command_catalog(&session_id).await);
        assert_eq!(remote_names, vec!["compact".to_string()]);
    }

    fn prompt_record_message(
        session_id: &str,
        id: &str,
        role: querymt::chat::ChatRole,
        part: querymt_agent_core::model::MessagePart,
        created_at: i64,
    ) -> querymt_agent_core::model::AgentMessage {
        querymt_agent_core::model::AgentMessage {
            id: id.to_string(),
            session_id: session_id.to_string(),
            role,
            parts: vec![part],
            created_at,
            parent_message_id: None,
            source_provider: None,
            source_model: None,
        }
    }

    fn prompt_part(text: &str) -> querymt_agent_core::model::MessagePart {
        querymt_agent_core::model::MessagePart::Prompt {
            blocks: vec![crate::acp::protocol::ContentBlock::Text(
                crate::acp::protocol::TextContent::new(text),
            )],
        }
    }

    fn tool_result_part() -> querymt_agent_core::model::MessagePart {
        querymt_agent_core::model::MessagePart::ToolResult {
            call_id: "call-1".to_string(),
            content: vec![querymt::chat::ToolResultPart::text("output")],
            is_error: false,
            tool_name: Some("read".to_string()),
            tool_arguments: None,
            compacted_at: None,
        }
    }

    #[tokio::test]
    async fn peer_prompt_request_selects_requested_ids() {
        use querymt::chat::ChatRole;
        use querymt_agent_core::session::store::SessionStore;

        let (session_ref, _local, storage, session_id) =
            remote_session_ref_with_storage("prompts-select").await;
        for message in [
            prompt_record_message(&session_id, "p1", ChatRole::User, prompt_part("one"), 1),
            prompt_record_message(
                &session_id,
                "a1",
                ChatRole::Assistant,
                querymt_agent_core::model::MessagePart::Text {
                    content: "reply".to_string(),
                },
                2,
            ),
            prompt_record_message(&session_id, "p2", ChatRole::User, prompt_part("two"), 3),
            prompt_record_message(&session_id, "p3", ChatRole::User, prompt_part("three"), 4),
        ] {
            storage
                .add_message(&session_id, message)
                .await
                .expect("store message");
        }

        let ids = vec![
            "p2".to_string(),
            "a1".to_string(),
            "unknown".to_string(),
            "p1".to_string(),
        ];
        let records = session_ref
            .get_user_prompts(Some(ids))
            .await
            .expect("peer prompt request");
        let got: Vec<(&str, u64)> = records
            .iter()
            .map(|r| (r.message_id.as_str(), r.message_order))
            .collect();
        assert_eq!(got, [("p1", 0), ("p2", 2)]);
    }

    #[tokio::test]
    async fn corrupt_tool_result_does_not_fail_a_peer_prompt_request() {
        use querymt::chat::ChatRole;
        use querymt_agent_core::session::store::SessionStore;

        let (session_ref, _local, storage, session_id) =
            remote_session_ref_with_storage("prompts-corrupt").await;
        for message in [
            prompt_record_message(&session_id, "p1", ChatRole::User, prompt_part("one"), 1),
            prompt_record_message(&session_id, "t1", ChatRole::User, tool_result_part(), 2),
            prompt_record_message(&session_id, "p2", ChatRole::User, prompt_part("two"), 3),
        ] {
            storage
                .add_message(&session_id, message)
                .await
                .expect("store message");
        }
        let changed = storage
            .conn_for_test()
            .lock()
            .execute(
                "UPDATE message_parts SET content_json = '{not json' WHERE part_type = 'tool_result'",
                [],
            )
            .expect("corrupt tool result");
        assert_eq!(changed, 1);
        assert!(
            storage.get_history(&session_id).await.is_err(),
            "full history must be undecodable for this test to mean anything"
        );

        let ids = vec!["p1".to_string(), "p2".to_string()];
        let records = session_ref
            .get_user_prompts(Some(ids))
            .await
            .expect("peer prompt request survives the corrupt row");
        let got: Vec<(&str, u64)> = records
            .iter()
            .map(|r| (r.message_id.as_str(), r.message_order))
            .collect();
        assert_eq!(got, [("p1", 0), ("p2", 2)]);
    }

    /// A peer reads the original of a tool image from the owner's stored
    /// history, over the mesh.
    #[tokio::test]
    async fn peer_reads_a_tool_image_from_the_owner() {
        use querymt::chat::{ChatRole, MediaKind, MediaPart, MediaSource, ToolResultPart};
        use querymt_agent_core::session::store::SessionStore;

        let (session_ref, _local, storage, session_id) =
            remote_session_ref_with_storage("tool-image").await;
        let bytes = vec![0x89, b'P', b'N', b'G', 1, 2, 3];
        let media = MediaPart::new(
            MediaKind::Image,
            "image/png".parse().ok(),
            MediaSource::Inline {
                data: bytes.clone(),
            },
        )
        .unwrap();
        let part = querymt_agent_core::model::MessagePart::ToolResult {
            call_id: "call-img".to_string(),
            content: vec![ToolResultPart::attachment(media)],
            is_error: false,
            tool_name: Some("read_tool".to_string()),
            tool_arguments: None,
            compacted_at: None,
        };
        storage
            .add_message(
                &session_id,
                prompt_record_message(&session_id, "t1", ChatRole::User, part, 1),
            )
            .await
            .expect("store message");

        let image = session_ref
            .get_tool_image("call-img".to_string())
            .await
            .expect("peer tool image request")
            .expect("the stored image");
        assert_eq!((image.mime_type.as_str(), image.data), ("image/png", bytes));
        assert!(
            session_ref
                .get_tool_image("call-1".to_string())
                .await
                .expect("peer tool image request")
                .is_none()
        );
    }

    // ── E.12 ─────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_remote_ref_clone_both_work() {
        let (session_ref, _local) = remote_session_ref("e12").await;
        let cloned = session_ref.clone();

        let m1 = session_ref.get_mode().await.expect("original get_mode");
        let m2 = cloned.get_mode().await.expect("clone get_mode");
        assert_eq!(m1, m2, "original and clone should return the same mode");
    }
}
