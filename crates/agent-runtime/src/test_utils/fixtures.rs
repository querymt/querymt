//! Canonical test fixtures for agent integration tests.
//!
//! Three composable tiers:
//! - [`TestStorage`] — raw storage only (fastest, no agent)
//! - [`TestAgent`] — storage + KernelContext + AgentHandle

use crate::acp::protocol::{Error, ExtRequest};
use crate::agent::AgentRuntime as AgentHandle;
use crate::agent::agent_config_builder::AgentConfigBuilder;
use crate::agent::execution::turn::{Turn, TurnEnv};
use crate::send_agent::SendAgent;
use crate::session::backend::StorageBackend;
use crate::session::sqlite_storage::SqliteStorage;
use crate::test_utils::helpers::empty_plugin_registry;
use querymt::LLMParams;
pub use querymt_agent_sqlite::test_support::TestStorage;
use serde_json::value::RawValue;
use std::sync::Arc;
use tempfile::TempDir;

// ── Tier 2 ── storage + KernelContext + AgentHandle ────────────────────────────

/// Storage + KernelContext + AgentHandle for integration tests.
pub struct TestAgent {
    pub storage: Arc<SqliteStorage>,
    pub config: Arc<crate::agent::agent_config::KernelContext>,
    pub handle: Arc<AgentHandle>,
    pub _tempdir: TempDir,
    /// Whether runs get the inert model instead of resolving one; set by
    /// [`TestAgent::with_inert_model`].
    inert_model: bool,
}

impl TestAgent {
    #[doc(hidden)]
    pub async fn with_mock_provider(provider: crate::test_utils::SharedLlmProvider) -> Self {
        let (registry, tempdir) = crate::test_utils::mock_plugin_registry(Arc::new(
            crate::test_utils::TestProviderFactory::new(provider),
        ))
        .unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let mut config = AgentConfigBuilder::new(
            Arc::new(registry),
            storage.clone(),
            LLMParams::new().provider("mock").model("mock-model"),
        )
        .build();
        config.execution_policy.rate_limit.default_wait_secs = 1;
        config.execution_policy.rate_limit.transport_wait_secs = 1;
        config.execution_policy.rate_limit.jitter_ratio = 0.0;
        let config = Arc::new(config);
        let handle = Arc::new(AgentHandle::from_config(config.clone()));
        Self {
            storage,
            config,
            handle,
            _tempdir: tempdir,
            inert_model: false,
        }
    }

    /// This agent with a runtime composed with `extensions` (the mesh's, for
    /// the tests of a runtime that joins a mesh).
    #[must_use]
    pub fn with_extensions(mut self, extensions: Vec<crate::extension::ExtensionFactory>) -> Self {
        self.handle = Arc::new(AgentHandle::from_config_with(
            self.config.clone(),
            extensions,
        ));
        self
    }

    /// This agent with a runtime that has no extensions installed, for tests
    /// that install a composition of their own.
    #[cfg(test)]
    pub(crate) fn without_extensions(mut self) -> Self {
        self.handle = Arc::new(AgentHandle::from_config_uninstalled(self.config.clone()));
        self
    }

    /// This agent, with runs that use the inert model of
    /// [`inert_turn_parts`] instead of resolving the session's provider: for
    /// tests that use the environment for something other than a model
    /// request and have no provider to resolve.
    pub(crate) fn with_inert_model(mut self) -> Self {
        self.inert_model = true;
        self
    }

    /// A run over a new session: the read-only [`TurnEnv`] and the mutable
    /// [`Turn`], built as `execute_prompt_inner` builds them. The session's
    /// model is resolved, and a failure to resolve it fails the test, unless
    /// the agent was built [`with_inert_model`](Self::with_inert_model).
    pub(crate) async fn turn(&self) -> (TurnEnv, Turn) {
        self.turn_with_mcp(crate::agent::core::McpToolState::empty())
            .await
    }

    /// The id of the session of a new turn (see [`Self::turn`]).
    pub async fn new_turn_session_id(&self) -> String {
        self.turn().await.0.session_id
    }

    /// Like [`Self::turn`], with the given live MCP tool state.
    pub async fn turn_with_mcp(
        &self,
        mcp_tool_state: Arc<crate::agent::core::McpToolState>,
    ) -> (TurnEnv, Turn) {
        self.turn_with(None, mcp_tool_state).await
    }

    /// Like [`Self::turn`], rooted at `cwd`.
    pub async fn turn_in(&self, cwd: std::path::PathBuf) -> (TurnEnv, Turn) {
        self.turn_with(Some(cwd), crate::agent::core::McpToolState::empty())
            .await
    }

    async fn turn_with(
        &self,
        cwd: Option<std::path::PathBuf>,
        mcp_tool_state: Arc<crate::agent::core::McpToolState>,
    ) -> (TurnEnv, Turn) {
        let session_handle = self
            .config
            .provider
            .create_session(None, None, &Default::default())
            .await
            .unwrap();
        let session_id = session_handle.session().public_id.clone();
        let state = crate::session::runtime::RuntimeContext::new(
            self.storage.session_store(),
            session_id.clone(),
        )
        .await
        .unwrap();
        let runtime =
            crate::agent::core::SessionRuntime::new(cwd, Default::default(), mcp_tool_state);
        if self.inert_model {
            inert_turn_parts(&self.config, session_handle, runtime, state).await
        } else {
            turn_parts(&self.config, session_handle, runtime, state).await
        }
    }

    /// Minimal agent with in-memory SQLite, no event observer. Its runtime
    /// has the members' port and host, as the composition root lists them.
    pub async fn new() -> Self {
        let (registry, tempdir) = empty_plugin_registry().expect("empty plugin registry");
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("create in-memory sqlite"),
        );
        let registry = Arc::new(registry);
        let builder = AgentConfigBuilder::new(
            registry.clone(),
            storage.clone(),
            LLMParams::new().provider("mock").model("mock"),
        );
        let config = Arc::new(builder.build());
        let handle = Arc::new(AgentHandle::from_config(config.clone()));
        Self {
            storage,
            config,
            handle,
            _tempdir: tempdir,
            inert_model: false,
        }
    }

    /// A fixture whose agent has the scripted `commands` as its slash
    /// commands (the kernel cannot build the skills extension, task 8.4).
    pub async fn with_scripted_commands(
        commands: Arc<crate::extension::scripted_commands_tests::ScriptedCommands>,
    ) -> Self {
        let (plugin_registry, tempdir) = empty_plugin_registry().expect("empty plugin registry");
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("create in-memory sqlite"),
        );
        let builder = AgentConfigBuilder::new(
            Arc::new(plugin_registry),
            storage.clone(),
            LLMParams::new().provider("mock").model("mock"),
        );
        let config = Arc::new(builder.build());
        let handle = Arc::new(AgentHandle::from_config(config.clone()));
        commands.install_on(&config);
        Self {
            storage,
            config,
            handle,
            _tempdir: tempdir,
            inert_model: false,
        }
    }

    /// Like `new()` but with event journal wired (previously had event observer).
    ///
    /// Observer was a no-op; now this is identical to `new()` with event journal.
    pub async fn with_observer() -> Self {
        let (registry, tempdir) = empty_plugin_registry().expect("empty plugin registry");
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("create in-memory sqlite"),
        );
        let builder = AgentConfigBuilder::new(
            Arc::new(registry),
            storage.clone(),
            LLMParams::new().provider("mock").model("mock"),
        );
        let config = Arc::new(builder.build());
        let handle = Arc::new(AgentHandle::from_config(config.clone()));
        Self {
            storage,
            config,
            handle,
            _tempdir: tempdir,
            inert_model: false,
        }
    }

    /// Create a session and return its public ID.
    pub async fn create_session(&self) -> String {
        self.storage
            .session_store()
            .create_session(None, None, None, None)
            .await
            .expect("create session")
            .public_id
    }
}

/// Sends the extension method `method` with empty params (`{}`) to the agent's handle and
/// returns the decoded JSON result.
pub async fn call(agent: &TestAgent, method: &str) -> Result<serde_json::Value, Error> {
    let params = RawValue::from_string("{}".into()).unwrap();
    agent
        .handle
        .ext_method(ExtRequest::new(method, Arc::from(params)))
        .await
        .map(|response| serde_json::from_str(response.0.get()).unwrap())
}

/// The read-only [`TurnEnv`] and mutable [`Turn`] of a run over `session_handle`,
/// with the defaults of an interactive build-mode run: no steering, no phase
/// reporter, no knowledge store, a fresh cancellation token and cycle accounting.
///
/// A run resolves its model before its environment exists, as the session
/// actor does; a fixture whose provider cannot be resolved fails here, with
/// the resolution error. Tests that need no provider use
/// [`inert_turn_parts`].
pub async fn turn_parts(
    config: &crate::agent::agent_config::KernelContext,
    session_handle: crate::session::provider::SessionHandle,
    runtime: Arc<crate::agent::core::SessionRuntime>,
    state: crate::session::runtime::RuntimeContext,
) -> (TurnEnv, Turn) {
    let model = session_handle
        .resolve_model()
        .await
        .expect("the fixture's provider resolves");
    turn_parts_with(config, session_handle, runtime, state, model).await
}

/// [`turn_parts`] for a test that uses the environment for something other
/// than a model request: its model is an inert one that declares nothing and
/// answers no request (mockall panics on an unexpected call), whatever the
/// session's provider is.
pub async fn inert_turn_parts(
    config: &crate::agent::agent_config::KernelContext,
    session_handle: crate::session::provider::SessionHandle,
    runtime: Arc<crate::agent::core::SessionRuntime>,
    state: crate::session::runtime::RuntimeContext,
) -> (TurnEnv, Turn) {
    let model = crate::session::provider::ResolvedModel {
        provider: Arc::new(crate::test_utils::MockLlmProvider::new()),
        profile: Arc::new(crate::middleware::ModelProfile::default()),
        provenance: None,
    };
    turn_parts_with(config, session_handle, runtime, state, model).await
}

async fn turn_parts_with(
    config: &crate::agent::agent_config::KernelContext,
    session_handle: crate::session::provider::SessionHandle,
    runtime: Arc<crate::agent::core::SessionRuntime>,
    state: crate::session::runtime::RuntimeContext,
    model: crate::session::provider::ResolvedModel,
) -> (TurnEnv, Turn) {
    let session_id = session_handle.session().public_id.clone();
    let cycle_accounting = querymt_agent_services::accounting::CycleAccounting::begin(
        runtime
            .accounting(&session_id, &config.event_sink)
            .await
            .unwrap(),
    );
    let tool_config = crate::agent::core::ToolConfig::default();
    let tool_set = TurnEnv::build_tool_set(config, &runtime, &session_id, &tool_config);
    let env = TurnEnv {
        session_id,
        turn_id: querymt_agent_core::model::TurnId::new(),
        runtime,
        session_handle,
        model,
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        tool_config,
        knowledge_store: None,
        repository_knowledge: None,
        event_sink: None,
        workspace_query_bridge: None,
        turn_mode: crate::agent::core::AgentMode::Build,
        steering: None,
        phase_reporter: None,
        turn_authority: crate::agent::session_actor::TurnAuthority::Local,
        policy: crate::extension::TurnPolicy::UNRESTRICTED,
        cycle_accounting,
        tool_set,
    };
    (env, Turn::new(state))
}

impl TurnEnv {
    /// This env with its tool set built from `config`, for tests that run a
    /// step under a config other than the one the fixture was created with.
    pub fn tools_from(mut self, config: &crate::agent::agent_config::KernelContext) -> Self {
        self.tool_set =
            Self::build_tool_set(config, &self.runtime, &self.session_id, &self.tool_config);
        self
    }
}
