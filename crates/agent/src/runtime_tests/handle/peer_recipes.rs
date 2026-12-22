//! A recipe of one node run by a session of another, over a real mesh (add-peer-side-recipes
//! 3.4). Kameo allows one mesh per process, so the node that holds the recipe is a child process.

use super::*;
use crate::acp::protocol::{ContentBlock, TextContent};
use querymt::chat::{ChatCall, ChatOutput, ChatProvider, FinishReason};
use querymt::error::LLMError;
use querymt_remote::peer_access::{
    ModelSelection, PeerGrant, PeerGrantKey, ProviderGrant,
    quota::{QuotaEdit, QuotaLimit, QuotaScope, QuotaWindow},
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;

const WEIGHTS: &str = "hf:o/r:m.gguf";
const RECIPE: &str = r#"
format = 1
id = "r"
title = "R"
[provider]
factory = "llama_cpp"
[model]
ref = "hf:o/r:m.gguf"
[config]
n_ctx = 65536
[[variant]]
id = "flash"
name = "Flash"
[variant.config]
flash_attention = "enabled"
"#;

/// A `llama_cpp` that writes each configuration it is opened with to `log`, one per line.
struct Recorder {
    log: PathBuf,
    context_window: Option<std::num::NonZeroU64>,
}

impl querymt::plugin::LLMProviderFactory for Recorder {
    fn name(&self) -> &str {
        "llama_cpp"
    }

    fn config_schema(&self) -> String {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "model": {}, "n_ctx": {}, "system": {},
                "shards": {}, "mmproj_path": {}, "mmproj_use_gpu": {},
            },
        })
        .to_string()
    }

    fn from_config(&self, config: &str) -> Result<Box<dyn querymt::LLMProvider>, LLMError> {
        use std::io::Write;
        let config: Value = serde_json::from_str(config)?;
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .unwrap();
        writeln!(log, "{config}").unwrap();
        Ok(Box::new(Self {
            log: self.log.clone(),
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

#[async_trait]
impl ChatProvider for Recorder {
    fn capabilities(&self) -> querymt::chat::ChatCapabilities {
        let mut caps = querymt::chat::ChatCapabilities::default();
        caps.context_window = self.context_window;
        caps
    }

    async fn chat(&self, _: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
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

#[async_trait]
impl querymt::completion::CompletionProvider for Recorder {
    async fn complete(
        &self,
        _: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, LLMError> {
        Err(LLMError::NotImplemented("chat only".into()))
    }
}

#[async_trait]
impl querymt::embedding::EmbeddingProvider for Recorder {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented("chat only".into()))
    }
}

impl querymt::LLMProvider for Recorder {}

/// Node B: holds the ready recipe `r`, and runs a profile whose options belong to another model.
#[tokio::test]
#[ignore = "subprocess of a_session_runs_a_recipe_of_another_node"]
async fn peer_recipe_host_helper() {
    use tokio::io::AsyncReadExt;

    let dir = PathBuf::from(std::env::var_os("QMT_TEST_RECIPE_HOST_DIR").expect("directory"));
    let recipes = dir.join("host-config/recipes");
    std::fs::create_dir_all(&recipes).unwrap();
    std::fs::write(recipes.join("r.toml"), RECIPE).unwrap();
    let weights = dir.join(".cache/huggingface/hub/models--o--r/snapshots/abc");
    std::fs::create_dir_all(&weights).unwrap();
    std::fs::write(weights.join("m.gguf"), b"gguf").unwrap();

    let shared = SharedLlmProvider {
        inner: Arc::new(Mutex::new(MockLlmProvider::new())),
        tools: vec![].into_boxed_slice(),
    };
    let (plugins, _plugins_dir) =
        mock_plugin_registry(Arc::new(TestProviderFactory::new(shared))).unwrap();
    plugins.register_static(Arc::new(Recorder {
        log: dir.join("built"),
        context_window: None,
    }));
    let plugins = Arc::new(plugins);
    let storage = Arc::new(
        crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .unwrap()
            .with_run_lease_root(dir.join("host-leases")),
    );
    let profile = LLMParams::new()
        .provider("llama_cpp")
        .model("hf:o/other:other.gguf")
        .parameter("shards", json!(["hf:o/other:engram.gguf_file"]))
        .parameter("mmproj_path", "hf:o/other:mmproj.gguf")
        .parameter("mmproj_use_gpu", false);
    let config = AgentConfigBuilder::new(plugins.clone(), storage.clone(), profile).build();
    let (handle, _schedules) = handle_with_roster(Arc::new(config), plugins, storage);

    let runtime = crate::mesh_access::bootstrap_mesh_runtime(&schedule_mesh_config(
        dir.join("host.key"),
        std::env::var("QMT_TEST_RECIPE_LISTEN").expect("listen address"),
    ))
    .await
    .unwrap();
    let mesh = runtime.as_mesh_handle();
    handle.set_mesh(mesh.clone());
    let store = mesh.quota_store();
    let key = PeerGrantKey {
        host: querymt_remote::NodeId::from_peer_id(*mesh.peer_id()),
        peer: querymt_remote::NodeId::from_peer_id(schedule_mesh_peer_id(&dir.join("client.key"))),
    };
    let grant = PeerGrant::Custom {
        sessions: false,
        filesystem: false,
        shell: false,
        providers: vec![ProviderGrant {
            provider_id: "llama_cpp".into(),
            models: ModelSelection::Selected {
                model_ids: vec![WEIGHTS.into()],
            },
        }],
    };
    let revision = store.grant(&key).await.unwrap().revision;
    let revision = store
        .replace_grant(&key, revision, grant)
        .await
        .unwrap()
        .revision;
    let scope = QuotaScope {
        provider_id: "llama_cpp".into(),
        model_id: Some(WEIGHTS.into()),
    };
    let limit = QuotaLimit::Finite {
        tokens: 1_000_000,
        window: QuotaWindow::Manual,
    };
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    store
        .edit_quota(&key, revision, &scope, QuotaEdit::Reconfigure(limit), now)
        .await
        .unwrap();
    let actors =
        crate::agent::remote::remote_setup::spawn_and_register_local_mesh_actors_with_name(
            &handle,
            mesh,
            Some("workstation".into()),
        )
        .await;

    std::fs::write(dir.join("ready"), "").unwrap();
    // The parent holds stdin open for as long as it needs this node.
    assert_eq!(tokio::io::stdin().read(&mut [0]).await.unwrap(), 0);
    let used = async {
        loop {
            let statuses = store.access_snapshot(&key, now).await.unwrap().1;
            if let Some(status) = statuses.iter().find(|status| status.scope == scope)
                && status.known_tokens + status.estimated_tokens > 0
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), used)
        .await
        .expect("the turn is counted against the quota of the resolved model");
    actors.node_manager.stop_gracefully().await.unwrap();
    runtime.shutdown().await;
}

fn free_listen_address() -> String {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    format!("/ip4/127.0.0.1/tcp/{port}")
}

/// Starts the node that the ignored test `helper` runs, and waits until it wrote `ready`.
async fn start_node(
    dir: &Path,
    helper: &str,
    ready: &str,
    configure: impl FnOnce(&mut tokio::process::Command),
) -> tokio::process::Child {
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            &format!("runtime_tests::handle::peer_recipes::{helper}"),
            "--ignored",
        ])
        .env("HOME", dir)
        .env_remove("HF_HUB_CACHE")
        .env_remove("HUGGINGFACE_HUB_CACHE")
        .env_remove("HF_HOME")
        .env_remove("XDG_CACHE_HOME")
        .env("QMT_CONFIG_DIR", dir.join("host-config"))
        .env("QMT_TEST_RECIPE_HOST_DIR", dir)
        .stdin(std::process::Stdio::piped())
        .kill_on_drop(true);
    configure(&mut command);
    let mut node = command.spawn().unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !dir.join(ready).exists() {
            assert!(
                node.try_wait().unwrap().is_none(),
                "{helper} exited before it was ready"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the node is ready");
    node
}

async fn stop_node(mut node: tokio::process::Child) {
    drop(node.stdin.take());
    let status = tokio::time::timeout(Duration::from_secs(10), node.wait())
        .await
        .expect("the node stops")
        .unwrap();
    assert!(status.success(), "the node failed: {status}");
}

async fn wait_for_catalog(mesh: &querymt_remote::MeshHandle, peer: &libp2p::PeerId) {
    let catalog =
        querymt_remote::scoped_provider_catalog(&querymt_remote::MeshScopeId::lan_default(), peer);
    tokio::time::timeout(Duration::from_secs(20), async {
        while !mesh.is_peer_alive(peer)
            || !matches!(
                mesh.lookup_actor::<querymt_remote::ProviderCatalogActor>(&catalog)
                    .await,
                Ok(Some(_))
            )
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the node's catalog is found");
}

/// Node A lists node B's recipe from B's live catalog, is refused a variant B cannot run with
/// its model unchanged, selects the recipe and prompts: B runs the recipe's model with the
/// recipe's options and none of B's profile, and A's session reports the recipe's window.
#[tokio::test]
async fn a_session_runs_a_recipe_of_another_node() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: nextest runs each test in its own process, and nothing else runs yet.
    unsafe {
        std::env::set_var("QMT_CONFIG_DIR", dir.path().join("client-config"));
    }
    let listen = free_listen_address();
    let mut config =
        schedule_mesh_config(dir.path().join("client.key"), "/ip4/127.0.0.1/tcp/0".into());
    schedule_mesh_peer_id(config.identity_file.as_deref().unwrap());
    let host_peer = schedule_mesh_peer_id(&dir.path().join("host.key"));
    let node = host_peer.to_string();
    let host = start_node(dir.path(), "peer_recipe_host_helper", "ready", |command| {
        command.env("QMT_TEST_RECIPE_LISTEN", &listen);
    })
    .await;

    config.peers.push(format!("{listen}/p2p/{node}"));
    let runtime = crate::mesh_access::bootstrap_mesh_runtime(&config)
        .await
        .unwrap();
    let mesh = runtime.as_mesh_handle();
    wait_for_catalog(mesh, &host_peer).await;
    let client = RealStorageHandleFixture::new().await;
    client.handle.set_mesh(mesh.clone());
    // The model list reads the mesh once the runtime's extensions have started.
    client.handle.start_extensions().await.unwrap();

    // The peer's records arrive after the connection, so the first refresh may miss them.
    let rows = tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            let reply = ext_method_json(
                &client.handle,
                "querymt/refreshModels",
                json!({"wait_for_completion": true}),
            )
            .await;
            let mut rows = reply["models"].as_array().unwrap().clone();
            rows.retain(|row| row["node_id"] == node.as_str());
            if !rows.is_empty() {
                break rows;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("the host's recipe is listed");
    let row = |id: &str| {
        rows.iter()
            .find(|row| row["id"] == id)
            .unwrap_or_else(|| panic!("no {id} in {rows:?}"))
    };
    assert_eq!(row("llama_cpp/recipe:r")["recipe"]["state"], "ready");
    assert_eq!(row("llama_cpp/recipe:r")["recipe"]["support"], "supported");
    assert_eq!(
        row("llama_cpp/recipe:r@flash")["recipe"]["support"],
        "unsupported"
    );

    let session = client
        .handle
        .new_session(NewSessionRequest::new(dir.path().to_path_buf()))
        .await
        .unwrap()
        .session_id
        .to_string();
    let endpoint = client.handle.registry.lock().await.get(&session).cloned();
    let endpoint = endpoint.expect("the session is live");
    let select = |model: &str| crate::agent::session_control::SessionModelSelection {
        model_id: format!("llama_cpp/{model}"),
        provider_node_id: Some(node.clone()),
    };
    let refused = endpoint
        .set_session_model(select("recipe:r@flash"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            &refused,
            crate::error::AgentError::ModelSelectionRejected { data, .. }
                if data["error"] == "recipe_not_supported" && data["node"] == node.as_str()
        ),
        "{refused:?}"
    );
    let bound = endpoint
        .set_session_model(select("recipe:r"))
        .await
        .expect("the recipe is selected");
    assert_eq!(
        bound.previous.effective_model.provider, "mock",
        "the refused selection left the model unchanged"
    );
    assert_eq!(
        bound.current.effective_model.provider_node_id.as_deref(),
        Some(node.as_str())
    );

    let prompt = PromptRequest::new(
        session.clone(),
        vec![ContentBlock::Text(TextContent::new("hello"))],
    );
    let mut events = client.handle.subscribe_events();
    tokio::time::timeout(Duration::from_secs(30), client.handle.prompt(prompt))
        .await
        .expect("the turn ends")
        .expect("the turn succeeds");
    let mut window = None;
    while let Ok(event) = events.try_recv() {
        if let AgentEventKind::ProviderChanged { context_limit, .. } = event.kind() {
            window = *context_limit;
        }
    }
    assert_eq!(
        window,
        Some(65_536),
        "the session reports the recipe's window"
    );

    let built = std::fs::read_to_string(dir.path().join("built")).unwrap();
    assert!(!built.is_empty());
    for config in built.lines() {
        let config: Value = serde_json::from_str(config).unwrap();
        // The cached file itself, so that nothing is fetched for the peer.
        let model = std::path::Path::new(config["model"].as_str().unwrap());
        assert!(model.starts_with(dir.path()), "{config}");
        assert!(model.ends_with("snapshots/abc/m.gguf"), "{config}");
        assert_eq!(config["n_ctx"], 65_536, "{config}");
        for leaked in ["shards", "mmproj_path", "mmproj_use_gpu"] {
            assert!(
                config.get(leaked).is_none(),
                "{leaked} of the profile: {config}"
            );
        }
    }

    stop_node(host).await;
}

/// The session host H of the test below. It gives the client session access only, and the node
/// with the recipe gives H nothing.
#[tokio::test]
#[ignore = "subprocess of a_hosted_session_runs_a_recipe_of_a_third_node_with_a_pass"]
async fn third_node_session_host_helper() {
    use tokio::io::AsyncReadExt;

    let dir = PathBuf::from(std::env::var_os("QMT_TEST_RECIPE_HOST_DIR").expect("directory"));
    let recipe_peer = schedule_mesh_peer_id(&dir.join("host.key"));
    let mut config = schedule_mesh_config(
        dir.join("session-host.key"),
        std::env::var("QMT_TEST_RECIPE_LISTEN").expect("listen address"),
    );
    config.peers.push(format!(
        "{}/p2p/{recipe_peer}",
        std::env::var("QMT_TEST_RECIPE_NODE").expect("recipe node address")
    ));
    let host = RealStorageHandleFixture::new().await;
    let runtime = crate::mesh_access::bootstrap_mesh_runtime(&config)
        .await
        .unwrap();
    let mesh = runtime.as_mesh_handle();
    host.handle.set_mesh(mesh.clone());
    let store = mesh.quota_store();
    let key = PeerGrantKey {
        host: querymt_remote::NodeId::from_peer_id(*mesh.peer_id()),
        peer: querymt_remote::NodeId::from_peer_id(schedule_mesh_peer_id(&dir.join("client.key"))),
    };
    let revision = store.grant(&key).await.unwrap().revision;
    let sessions_only = PeerGrant::Custom {
        sessions: true,
        filesystem: false,
        shell: false,
        providers: vec![],
    };
    store
        .replace_grant(&key, revision, sessions_only)
        .await
        .unwrap();
    let actors =
        crate::agent::remote::remote_setup::spawn_and_register_local_mesh_actors_with_name(
            &host.handle,
            mesh,
            Some("phone".into()),
        )
        .await;
    host.handle.start_extensions().await.unwrap();
    wait_for_catalog(mesh, &recipe_peer).await;

    std::fs::write(dir.join("session-host-ready"), "").unwrap();
    assert_eq!(tokio::io::stdin().read(&mut [0]).await.unwrap(), 0);
    actors.node_manager.stop_gracefully().await.unwrap();
    runtime.shutdown().await;
}

/// You prompt a session on H with a recipe of M. H may see nothing on M, and your grant there
/// names the recipe's weights: you check the recipe, your node signs a pass for it, and M charges
/// you (its helper waits for that before it stops). What the recipe cannot do is still told when
/// it is selected.
#[tokio::test]
async fn a_hosted_session_runs_a_recipe_of_a_third_node_with_a_pass() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: nextest runs each test in its own process, and nothing else runs yet.
    unsafe {
        std::env::set_var("QMT_CONFIG_DIR", dir.path().join("client-config"));
    }
    let (recipe_listen, host_listen) = (free_listen_address(), free_listen_address());
    let mut config =
        schedule_mesh_config(dir.path().join("client.key"), "/ip4/127.0.0.1/tcp/0".into());
    schedule_mesh_peer_id(config.identity_file.as_deref().unwrap());
    let recipe_peer = schedule_mesh_peer_id(&dir.path().join("host.key"));
    let host_peer = schedule_mesh_peer_id(&dir.path().join("session-host.key"));
    let recipe_node = start_node(dir.path(), "peer_recipe_host_helper", "ready", |command| {
        command.env("QMT_TEST_RECIPE_LISTEN", &recipe_listen);
    })
    .await;
    let session_host = start_node(
        dir.path(),
        "third_node_session_host_helper",
        "session-host-ready",
        |command| {
            command
                .env("QMT_CONFIG_DIR", dir.path().join("session-host-config"))
                .env("QMT_TEST_RECIPE_LISTEN", &host_listen)
                .env("QMT_TEST_RECIPE_NODE", &recipe_listen);
        },
    )
    .await;

    config
        .peers
        .push(format!("{recipe_listen}/p2p/{recipe_peer}"));
    config.peers.push(format!("{host_listen}/p2p/{host_peer}"));
    let runtime = crate::mesh_access::bootstrap_mesh_runtime(&config)
        .await
        .unwrap();
    let mesh = runtime.as_mesh_handle();
    wait_for_catalog(mesh, &recipe_peer).await;
    wait_for_catalog(mesh, &host_peer).await;
    let client = RealStorageHandleFixture::new().await;
    client.handle.set_mesh(mesh.clone());
    client.handle.start_extensions().await.unwrap();

    let created = ext_method_json(
        &client.handle,
        "querymt/remote/createSession",
        json!({"node_id": host_peer.to_string(), "attach": true}),
    )
    .await;
    let session = created["session_id"].as_str().unwrap().to_owned();
    let endpoint = client.handle.registry.lock().await.get(&session).cloned();
    let endpoint = endpoint.expect("the session is attached");
    let select = |model: &str| crate::agent::session_control::SessionModelSelection {
        model_id: format!("llama_cpp/{model}"),
        provider_node_id: Some(recipe_peer.to_string()),
    };
    let refused = endpoint
        .set_session_model(select("recipe:r@flash"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            &refused,
            crate::error::AgentError::ModelSelectionRejected { data, .. }
                if data["error"] == "recipe_not_supported"
        ),
        "{refused:?}"
    );
    let bound = endpoint
        .set_session_model(select("recipe:r"))
        .await
        .expect("the session host takes the recipe its client checked");
    assert_eq!(bound.current.effective_model.model, "recipe:r");

    let prompt = PromptRequest::new(session, vec![ContentBlock::Text(TextContent::new("hello"))]);
    tokio::time::timeout(Duration::from_secs(30), endpoint.prompt_agent(prompt))
        .await
        .expect("the turn ends")
        .expect("the turn runs with the client's pass");
    assert!(dir.path().join("built").exists(), "the recipe node ran it");

    stop_node(session_host).await;
    stop_node(recipe_node).await;
}
