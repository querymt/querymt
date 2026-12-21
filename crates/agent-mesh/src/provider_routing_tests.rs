//! Modules H + I — Provider routing integration + mesh setup config tests.
//!
//! Module H: The primary broken path — using Alpha's LLM model to run prompts
//! on Beta's session. Tests `ProviderHostActor`, `MeshChatProvider`, and
//! `SessionProvider::build_provider` with `provider_node_id`.
//!
//! Module I: `setup_mesh_from_config` TOML-config translation layer.
//!
//! Bugs documented:
//! - **#1** — `provider_node_id` never written to DB during `CreateRemoteSession`
//! - **#7** — `finish_reason` Debug string mismatch (H.11)

// ═════════════════════════════════════════════════════════════════════════════
//  Module H — Provider routing integration tests
// ═════════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod provider_routing_integration_tests {
    use crate::NodeId;
    use crate::RemoteNodeManager;
    use crate::mesh_provider::SessionProviderMeshExt as _;
    use crate::node_manager::CreateRemoteSession;
    use crate::test_helpers::fixtures::{
        AgentConfigFixture, ProviderRoutingFixture, get_test_mesh,
    };
    use querymt::chat::ChatProvider;
    use querymt::error::LLMError;
    use querymt_agent_kernel::session::provider::ProviderRequest;
    use querymt_remote::MeshChatProvider;
    use uuid::Uuid;

    fn random_node_id() -> String {
        NodeId::from_peer_id(
            libp2p::identity::Keypair::generate_ed25519()
                .public()
                .to_peer_id(),
        )
        .to_string()
    }

    // ── H.1 — Session without provider_node_id uses local provider ───────────────

    #[tokio::test]
    async fn test_session_with_no_provider_node_id_uses_local_provider() {
        let f = AgentConfigFixture::new().await;

        let result = f
            .config
            .provider
            .build_provider(ProviderRequest::new("nonexistent", "model"))
            .await;

        assert!(
            result.is_err(),
            "local provider not found → should fail with error"
        );
        let err_str = result.err().expect("should be err").to_string();
        assert!(
            !err_str.contains("MeshChatProvider"),
            "error should come from local plugin path, not mesh path: {}",
            err_str
        );
    }

    #[tokio::test]
    async fn test_set_session_model_with_provider_node_id_persists() {
        let test_id = Uuid::now_v7().to_string();
        let f = ProviderRoutingFixture::new(&test_id).await;

        let beta_mesh_ref = f
            .mesh
            .lookup_actor::<RemoteNodeManager>(&f.beta.dht_name)
            .await
            .expect("lookup beta")
            .expect("beta not found");

        let resp = crate::test_helpers::fixtures::ask_through_router(
            f.mesh,
            &beta_mesh_ref,
            &CreateRemoteSession { cwd: None },
            std::time::Duration::from_secs(10),
        )
        .await
        .expect("create session on beta");

        let session_id = resp.session_id.clone();
        let provider_node_id_name = format!("alpha-{}", test_id);
        f.beta
            .config
            .provider
            .history_store()
            .set_session_provider_node_id(&session_id, Some(&provider_node_id_name))
            .await
            .expect("set_session_provider_node_id");

        let stored = f
            .beta
            .config
            .provider
            .history_store()
            .get_session_provider_node_id(&session_id)
            .await
            .expect("get_session_provider_node_id");

        assert_eq!(
            stored.as_deref(),
            Some(provider_node_id_name.as_str()),
            "provider_node_id should persist in DB"
        );
    }

    #[tokio::test]
    async fn test_build_provider_for_session_uses_mesh_chat_provider() {
        let f = AgentConfigFixture::new().await;
        let mesh = get_test_mesh().await;

        let provider_node_id = random_node_id();
        f.config.provider.set_mesh(Some(mesh.clone()));

        let error = f
            .config
            .provider
            .build_provider(
                ProviderRequest::new("anthropic", "claude-3")
                    .with_provider_node_id(Some(&provider_node_id)),
            )
            .await
            .err()
            .expect("unavailable remote host must fail negotiation before chat");
        assert!(
            error.to_string().contains("provider_host::"),
            "error should name the DHT key (mesh routing confirmed): {error}"
        );
    }

    #[tokio::test]
    async fn test_mesh_chat_provider_chat_with_tools_via_provider_host() {
        let test_id = Uuid::now_v7().to_string();
        let f = ProviderRoutingFixture::new(&test_id).await;

        let node_id = f.mesh.peer_id().to_string();
        let provider = MeshChatProvider::new(f.mesh, &node_id, "nonexistent", "no-model");

        let result = provider.chat(&querymt::chat::ChatCall::new(&[])).await;
        assert!(
            matches!(result, Err(LLMError::ProviderError(_))),
            "should return ProviderError (from ProviderHostActor handler), got {:?}",
            result
        );
    }

    // ── H.5 — A peer's recipe, end to end (add-peer-side-recipes 3.3, 3.4) ──────

    use crate::mesh_provider::ProviderSnapshotMeshInternalExt as _;
    use crate::test_helpers::fixtures::ProviderHostFixture;
    use querymt::chat::ChatMessage;
    use querymt_agent_kernel::session::provider::ProviderSnapshot;
    use querymt_remote::peer_access::{
        ModelSelection, PeerGrant, PeerGrantKey, ProviderGrant,
        quota::{QuotaEdit, QuotaLimit, QuotaScope, QuotaWindow},
    };

    /// Node A asks node B (the test mesh's provider host, which holds the recipe `r`) for a
    /// chat on `recipe:r` with its own `temperature`. B runs the recipe's model with the
    /// recipe's options and A's temperature, counts the resolved model against the grant's
    /// quota, and the window A's session would report is the recipe's.
    #[tokio::test]
    async fn a_peers_recipe_runs_with_its_options_under_the_resolved_models_quota() {
        let mesh = get_test_mesh().await;
        let host = ProviderHostFixture::registered(mesh).await;
        let node = mesh.peer_id().to_string();

        let me = NodeId::from_peer_id(*mesh.peer_id());
        let key = PeerGrantKey {
            host: me.clone(),
            peer: me,
        };
        let store = mesh.quota_store();
        let scope = QuotaScope {
            provider_id: "llama_cpp".into(),
            model_id: Some("hf:o/r:m.gguf".into()),
        };
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        // The mesh grants itself Full access, which no quota limits: for this test the grant
        // is a Custom one that lists only the recipe's weights, as a peer's would be.
        // (Restored below; the runner of this repository runs each test in its own process.)
        let revision = store.grant(&key).await.unwrap().revision;
        let revision = store
            .replace_grant(
                &key,
                revision,
                PeerGrant::Custom {
                    sessions: true,
                    filesystem: false,
                    shell: false,
                    providers: vec![ProviderGrant {
                        provider_id: "llama_cpp".into(),
                        models: ModelSelection::Selected {
                            model_ids: vec!["hf:o/r:m.gguf".into()],
                        },
                    }],
                },
            )
            .await
            .unwrap()
            .revision;
        store
            .edit_quota(
                &key,
                revision,
                &scope,
                QuotaEdit::Reconfigure(QuotaLimit::Finite {
                    tokens: 1_000_000,
                    window: QuotaWindow::Manual,
                }),
                now,
            )
            .await
            .unwrap();

        let provider = MeshChatProvider::new(mesh, &node, "llama_cpp", "recipe:r")
            .with_params(Some(serde_json::json!({"temperature": 0.2})));
        let snapshot = ProviderSnapshot::remote(provider)
            .await
            .expect("B resolves its recipe for the contract");
        assert_eq!(
            snapshot.provider.capabilities().context_window,
            std::num::NonZeroU64::new(65_536),
            "the window A's session reports is the recipe's, through B's provider contract"
        );
        let messages = [ChatMessage::user().text("hello").build()];
        snapshot
            .provider
            .chat(&querymt::chat::ChatCall::new(&messages))
            .await
            .expect("B runs the recipe for A");

        let built = host.built.lock().unwrap().clone();
        assert!(!built.is_empty(), "B built a provider");
        for config in &built {
            assert_eq!(config["model"], "hf:o/r:m.gguf", "{config}");
            assert_eq!(config["n_ctx"], 65_536, "the recipe's option: {config}");
            // The temperature is an f32 in the params: 0.2 and not the recipe's 0.5.
            let temperature = config["temperature"].as_f64().unwrap();
            assert!(
                (temperature - 0.2).abs() < 1e-6,
                "A's option wins: {config}"
            );
        }

        // Usage is settled when the reply has been sent: wait for it.
        let mut statuses = Vec::new();
        for _ in 0..50 {
            statuses = store.access_snapshot(&key, now).await.unwrap().1;
            if statuses
                .iter()
                .any(|s| s.scope == scope && s.known_tokens + s.estimated_tokens > 0)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let revision = store.grant(&key).await.unwrap().revision;
        store
            .replace_grant(&key, revision, PeerGrant::Full)
            .await
            .unwrap();
        let counted = statuses
            .iter()
            .find(|status| status.scope == scope)
            .unwrap_or_else(|| panic!("the quota of the resolved model: {statuses:?}"));
        assert!(
            counted.known_tokens + counted.estimated_tokens > 0,
            "the request was counted against the resolved model: {statuses:?}"
        );
        assert!(
            statuses
                .iter()
                .all(|status| status.scope.model_id.as_deref() != Some("recipe:r")),
            "nothing is counted against the recipe's id"
        );
    }

    /// A recipe removed on B after A listed it fails on the prompt with B's `recipe_unknown`
    /// (the requesting node adds the node, see `session_actor`'s mapping).
    #[tokio::test]
    async fn a_recipe_removed_on_the_peer_fails_with_the_peers_code() {
        let mesh = get_test_mesh().await;
        let _host = ProviderHostFixture::registered(mesh).await;
        let node = mesh.peer_id().to_string();

        let provider = MeshChatProvider::new(mesh, &node, "llama_cpp", "recipe:gone");
        let error = match ProviderSnapshot::remote(provider).await {
            Ok(_) => panic!("a recipe B does not have must not be built"),
            Err(error) => LLMError::from(error),
        };
        let failure = querymt_remote::peer_recipe_failure(&error)
            .unwrap_or_else(|| panic!("a recipe failure, got {error:?}"));
        assert_eq!(failure.code, "recipe_unknown");
        assert_eq!(failure.detail["recipe"], "gone");
    }
}
