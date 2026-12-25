//! Scripted-provider helpers for delegation tests: a parent session driven by
//! a mock provider, real local delegate handles with scripted behaviours, and
//! the middleware stubs that produce them.

use crate::roster::{Member, MemberAgent, MemberOrigin};
use crate::{AgentInfo, DelegationOrchestrator};
use anyhow::Result;
use mockall::Sequence;
use querymt::LLMParams;
use querymt::chat::ReasoningEffort;
use querymt_agent_core::events::StopType;
use querymt_agent_core::model::AgentMessage;
use querymt_agent_kernel::agent::AgentRuntime as AgentHandle;
use querymt_agent_kernel::agent::agent_config::KernelContext;
use querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder;
use querymt_agent_kernel::agent::core::ToolPolicy;
use querymt_agent_kernel::agent::execution::CycleOutcome;
use querymt_agent_kernel::agent::execution::turn::{Turn, TurnEnv};
use querymt_agent_kernel::middleware::{
    HookCx, Middleware, StepVerdict, Stop, TurnInfo, TurnMiddleware,
};
use querymt_agent_kernel::session::backend::StorageBackend;
use querymt_agent_kernel::session::runtime::RuntimeContext;
use querymt_agent_kernel::session::sqlite_storage::SqliteStorage;
use querymt_agent_kernel::session::store::{SessionExecutionConfig, SessionStore};
use querymt_agent_kernel::test_utils::helpers::empty_plugin_registry;
use querymt_agent_kernel::test_utils::{
    Act, MockChatResponse, MockLlmProvider, ScriptedMiddleware, SharedLlmProvider,
    TestProviderFactory, mock_plugin_registry, mock_plugin_registry_in, mock_querymt_tool_call,
};
use std::collections::HashMap;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::sync::{Mutex, Notify};

/// Stops before the first model request with `StepLimit`, simulating a
/// delegate stopped by middleware before completing its work. `StepLimit`
/// (maps to `StopReason::MaxTurnRequests`) rather than `ContextThreshold`
/// avoids triggering the auto-compaction loop.
fn always_stop() -> ScriptedMiddleware {
    ScriptedMiddleware::default().step_start([Act::Say(StepVerdict::Stop(Stop::new(
        StopType::StepLimit,
        "Step limit reached",
    )))])
}

/// Fires `ContextThreshold` on the first step, then passes through. This
/// simulates a full context window that triggers AI compaction.
fn context_threshold_once() -> ScriptedMiddleware {
    ScriptedMiddleware::default().step_start([
        Act::Say(StepVerdict::Stop(Stop::new(
            StopType::ContextThreshold,
            "Context token threshold reached, requesting compaction",
        ))),
        Act::Say(StepVerdict::Proceed),
    ])
}

/// Hold a delegate before its first LLM call to make cancellation deterministic.
#[derive(Clone)]
pub struct CancellationGateMiddleware {
    pub entered: Arc<Notify>,
    pub release: Arc<Notify>,
}

impl Middleware for CancellationGateMiddleware {
    fn name(&self) -> &'static str {
        "CancellationGateMiddleware"
    }

    fn begin_turn(&self, _turn: &TurnInfo<'_>) -> Box<dyn TurnMiddleware> {
        Box::new(self.clone())
    }
}

#[async_trait::async_trait]
impl TurnMiddleware for CancellationGateMiddleware {
    async fn on_step_start(
        &mut self,
        _cx: &mut HookCx<'_>,
    ) -> querymt_agent_kernel::middleware::Result<StepVerdict> {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(StepVerdict::Proceed)
    }
}

#[derive(Debug, Clone)]
pub enum DelegateBehavior {
    AlwaysOk,
    AlwaysFail,
    PauseBeforeLlmCall {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    },
    /// Delegate's execution is stopped by middleware (e.g. context threshold).
    /// This simulates a premature stop that should be treated as a delegation failure.
    StoppedByMiddleware,
    /// The provider breaks the delegate's reply off. Its ACP stop reason is an
    /// ordinary `end_turn`.
    BrokenOff,
    /// The delegate's session-start handler fails, so a new delegate session
    /// is created (and owns its workspace) but its finalization fails after
    /// the actor started.
    SessionStartFails,
    /// The delegate's session-start handler creates `entered` and then waits
    /// until `release` exists: the delegate's session creation (which owns
    /// its workspace by then) stays open for as long as the test wants. The
    /// delegate then completes.
    SessionStartGate {
        entered: std::path::PathBuf,
        release: std::path::PathBuf,
    },
    /// Delegate hits ContextThreshold, auto-compaction runs and succeeds, then
    /// the delegate resumes and completes normally. Verifies that the delegation
    /// orchestrator sees `EndTurn` (success) when compaction recovers the session.
    ContextThresholdCompactionSucceeds,
    /// Delegate hits ContextThreshold, auto-compaction runs but the LLM call
    /// fails. The state machine falls through to `Stopped(MaxTokens)`, which
    /// the delegation orchestrator must treat as a failure.
    ContextThresholdCompactionFails,
    /// Delegate hits ContextThreshold and auto-compaction succeeds, on a
    /// provider that declares `tool_updates` (a tool baseline is stored after
    /// the summary) and refuses assistant prefill: every request after the
    /// summary that ends on an assistant message fails with a non-retryable
    /// `InvalidRequest`. A request that ends with the `compaction` continuation
    /// notice completes the delegate. The incident of the delegation that
    /// failed one second after a good summary.
    ContextThresholdCompactionRefusesPrefill,
    /// [`Self::ContextThresholdCompactionRefusesPrefill`] reached the other
    /// way: no middleware fires, the delegate's prepared request is over its
    /// context window (`DELEGATE_CONTEXT_WINDOW_TOKENS`, through the
    /// `KernelContext::context_window_override` test seam) because its objective
    /// is long, so `transition_before_llm_call` asks for the compaction. The
    /// compacted request is far smaller than the window.
    RequestOverTheWindowRefusesPrefill,
    /// Delegate hits ContextThreshold and auto-compaction succeeds (a
    /// `tool_updates` provider, so a tool baseline follows the summary), then
    /// every later request fails with a non-retryable provider error. The
    /// delegation fails after a good summary was stored, whatever the reason.
    ContextThresholdCompactionThenFails,
}

/// The context window of a delegate in [`DelegateBehavior::RequestOverTheWindowRefusesPrefill`].
///
/// Above what compaction keeps of the original task (a capped excerpt, about
/// 4,200 tokens), so the compacted request fits.
pub const DELEGATE_CONTEXT_WINDOW_TOKENS: u32 = 8_000;

/// A [`SharedLlmProvider`] that declares `tool_updates`, as Anthropic does.
struct ToolUpdatesProvider(SharedLlmProvider);

#[async_trait::async_trait]
impl querymt::chat::ChatProvider for ToolUpdatesProvider {
    fn capabilities(&self) -> querymt::chat::ChatCapabilities {
        querymt::chat::ChatCapabilities::NONE.with_tool_updates(true)
    }

    async fn chat(
        &self,
        call: &querymt::chat::ChatCall<'_>,
    ) -> Result<querymt::chat::ChatOutput, querymt::error::LLMError> {
        self.0.chat(call).await
    }
}

#[async_trait::async_trait]
impl querymt::completion::CompletionProvider for ToolUpdatesProvider {
    async fn complete(
        &self,
        req: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, querymt::error::LLMError> {
        self.0.complete(req).await
    }
}

#[async_trait::async_trait]
impl querymt::embedding::EmbeddingProvider for ToolUpdatesProvider {
    async fn embed(&self, input: Vec<String>) -> Result<Vec<Vec<f32>>, querymt::error::LLMError> {
        self.0.embed(input).await
    }
}

#[async_trait::async_trait]
impl querymt::LLMProvider for ToolUpdatesProvider {
    fn tools(&self) -> Option<&[querymt::chat::Tool]> {
        self.0.tools()
    }

    async fn call_tool(
        &self,
        name: &str,
        args: serde_json::Value,
    ) -> Result<Vec<querymt::chat::ToolResultPart>, querymt::error::LLMError> {
        self.0.call_tool(name, args).await
    }
}

/// Builds [`ToolUpdatesProvider`]s over one shared mock.
struct ToolUpdatesFactory(SharedLlmProvider);

impl querymt::plugin::LLMProviderFactory for ToolUpdatesFactory {
    fn name(&self) -> &str {
        "mock"
    }

    fn config_schema(&self) -> String {
        "{}".to_string()
    }

    fn from_config(
        &self,
        _cfg: &str,
    ) -> Result<Box<dyn querymt::LLMProvider>, querymt::error::LLMError> {
        Ok(Box::new(ToolUpdatesProvider(self.0.clone())))
    }

    fn list_models<'a>(
        &'a self,
        _cfg: &str,
    ) -> querymt::plugin::Fut<'a, Result<Vec<String>, querymt::error::LLMError>> {
        Box::pin(async { Ok(vec!["mock-model".to_string()]) })
    }
}

/// A handler of stage `S` that creates `entered` when it starts and answers
/// the default outcome once `release` exists: it holds the stage's raiser for
/// as long as the test wants.
pub(crate) struct FileGate<S> {
    entered: std::path::PathBuf,
    release: std::path::PathBuf,
    stage: std::marker::PhantomData<fn(&S)>,
}

impl<S: querymt_agent_core::stage::Stage + 'static> FileGate<S> {
    /// The stages that carry a gate on `S`.
    pub(crate) fn stages(
        entered: &std::path::Path,
        release: &std::path::Path,
    ) -> querymt_agent_kernel::extension::scripted_stage_tests::Stages {
        let gate = Arc::new(Self {
            entered: entered.to_path_buf(),
            release: release.to_path_buf(),
            stage: std::marker::PhantomData,
        });
        querymt_agent_kernel::extension::scripted_stage_tests::Stages::new(move |b| {
            querymt_agent_kernel::extension::scripted_stage_tests::state_owner_rules_and_workspace_changes(b);
            b.handler::<S>(gate);
        })
    }
}

#[async_trait::async_trait]
impl<S: querymt_agent_core::stage::Stage + 'static> querymt_agent_kernel::extension::Handles<S>
    for FileGate<S>
{
    fn phase(&self) -> querymt_agent_kernel::extension::Phase {
        querymt_agent_kernel::extension::Phase::Decide
    }

    async fn handle(
        &self,
        _cx: &querymt_agent_kernel::extension::StageCx<'_>,
        _stage: &S,
        _out: &mut S::Outcome,
    ) -> Result<(), querymt_agent_core::stage::StageError> {
        std::fs::write(&self.entered, b"").expect("the gate file");
        while !self.release.is_file() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Ok(())
    }
}

/// The provider lock a [`TestHarness::new_with_watchdog_and_profile`] parent
/// is bound with.
pub const LOCKED_PROFILE_FINGERPRINT: &str = "profile-fingerprint";
pub const LOCKED_PROFILE_LOCK_DIGEST: &str = "provider-lock";
pub const LOCKED_PROFILE_LOCKS_JSON: &str = "{\"mock\":{}}";

/// One member of a workspace harness: id, behaviour and an optional MCP
/// attachment source.
pub type HarnessMember = (
    String,
    DelegateBehavior,
    Option<Arc<dyn querymt_agent_kernel::agent::session_mcp::SessionMcpAttachmentSource>>,
);

/// A real git repository and the managed-workspace service delegates share,
/// for isolated-delegation tests.
pub struct WorkspaceFixture {
    pub service: Arc<querymt_agent_services::worktree::WorkspaceService>,
    pub repo: TempDir,
    pub _storage_root: TempDir,
}

/// A git repository with one commit and a workspace service over `storage`.
fn workspace_fixture(storage: &SqliteStorage) -> WorkspaceFixture {
    let repo = querymt_agent_services::worktree::test_support::init_repo();
    let files = [("README.md", "hello\n")];
    querymt_agent_services::worktree::test_support::commit_files(repo.path(), "initial", &files);
    querymt_agent_services::worktree::test_support::materialize(repo.path(), &files);
    let storage_root = TempDir::new().expect("workspace storage root");
    let service = Arc::new(querymt_agent_services::worktree::WorkspaceService::new(
        Arc::new(querymt_agent_services::worktree::GixRepoOps::new()),
        storage
            .workspace_repository()
            .expect("sqlite storage exposes a workspace repository"),
        storage_root.path(),
    ));
    WorkspaceFixture {
        service,
        repo,
        _storage_root: storage_root,
    }
}

type SlotOut = Arc<Mutex<Option<Arc<crate::service::ServiceSlot>>>>;

/// The real delegation extension, which hands its slot to `slot_out` when the
/// runtime installs it.
fn delegation_extension_factory(
    params: crate::service::ServiceParams,
    slot_out: SlotOut,
) -> querymt_agent_kernel::extension::ExtensionFactory {
    Box::new(move |env| {
        let slot = env.state.get_or_init(crate::service::ServiceSlot::default);
        *slot_out.try_lock().expect("the slot is set once") = Some(slot.clone());
        Arc::new(crate::service::DelegationExtension::new(
            slot,
            Arc::default(),
            params,
        ))
    })
}

/// Starts the runtime's extensions and returns the orchestrator the delegation
/// extension started.
async fn start_delegation_service(
    delegator: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
    slot_out: &SlotOut,
) -> Arc<DelegationOrchestrator> {
    delegator
        .start_extensions()
        .await
        .expect("the extensions start");
    let slot = slot_out
        .lock()
        .await
        .clone()
        .expect("the delegation extension was installed");
    slot.orchestrator()
        .expect("the delegation service is started")
}

/// How [`TestHarness::build_with`] differs from the default harness.
#[derive(Default, Clone)]
pub(crate) struct HarnessVariant {
    /// The profile the orchestrator serves and the parent session is bound
    /// to (with a provider lock).
    pub profile_id: Option<String>,
    /// The database is a file in a temporary directory, so the storage has a
    /// run-lease root (an in-memory one has none).
    pub on_disk: bool,
    /// The delegation service is the real extension, started with the
    /// runtime, instead of an orchestrator the harness wires by hand: the
    /// stages the runtime raises reach the extension's handlers.
    pub extension: bool,
}

pub struct TestHarness {
    pub config: Arc<KernelContext>,
    /// The root handle the orchestrator is weakly bound to.
    pub delegator: Arc<querymt_agent_kernel::agent::AgentRuntime>,
    pub env: TurnEnv,
    pub(crate) turn: Turn,
    pub provider: Arc<Mutex<MockLlmProvider>>,
    pub orchestrator_handle: Option<tokio::task::JoinHandle<()>>,
    pub workspace: Option<WorkspaceFixture>,
    pub storage: Arc<SqliteStorage>,
    /// The orchestrator that serves the harness: the one the harness wired,
    /// or the one the delegation extension started.
    pub(crate) orchestrator: Arc<DelegationOrchestrator>,
    /// Holds the database file of an on-disk harness.
    pub db_dir: Option<TempDir>,
    pub _temp_dir: TempDir,
}

impl TestHarness {
    /// A harness on a database file with the real delegation extension
    /// started, with a real git repository and workspace service when
    /// `workspace` is set: the storage has a run-lease root, and loading
    /// the parent session raises the stage the extension handles.
    #[cfg(test)]
    pub(crate) async fn new_on_disk(behavior: DelegateBehavior, workspace: bool) -> Self {
        let members = ["agent", "agent1", "agent2"]
            .map(|id| (id.to_string(), behavior.clone(), None))
            .to_vec();
        Self::build_with(
            vec![],
            members,
            None,
            workspace,
            None,
            None,
            HarnessVariant {
                on_disk: true,
                extension: true,
                ..HarnessVariant::default()
            },
        )
        .await
    }

    /// The id of the harness's parent session.
    pub fn parent_session_id(&self) -> &str {
        &self.env.session_id
    }

    /// Records a shared-workspace delegation of the parent session to
    /// `agent`, stored with the origin of `authority`.
    pub async fn record_shared_delegation(
        &self,
        agent: &str,
        objective: &str,
        authority: &querymt_agent_kernel::agent::session_actor::TurnAuthority,
    ) -> querymt_agent_kernel::session::domain::Delegation {
        self.turn
            .state
            .record_delegation(
                agent.into(),
                objective.into(),
                None,
                None,
                None,
                querymt_agent_services::worktree::DelegationIsolation::Shared,
                authority.stored_origin(),
            )
            .await
            .unwrap()
    }

    pub async fn new(history: Vec<AgentMessage>, behavior: DelegateBehavior) -> Self {
        Self::new_with_delegate_reasoning(history, behavior, None).await
    }

    pub async fn new_with_delegate_reasoning(
        history: Vec<AgentMessage>,
        behavior: DelegateBehavior,
        delegate_reasoning_effort: Option<ReasoningEffort>,
    ) -> Self {
        let members = ["agent", "agent1", "agent2"]
            .map(|id| (id.to_string(), behavior.clone(), None))
            .to_vec();
        Self::build(history, members, delegate_reasoning_effort, false, None).await
    }

    /// A harness whose parent runs `stages` (for example a `pre_delegation`
    /// command that records its input).
    pub async fn new_with_stages(
        behavior: DelegateBehavior,
        stages: querymt_agent_kernel::extension::scripted_stage_tests::Stages,
    ) -> Self {
        let members = ["agent", "agent1", "agent2"]
            .map(|id| (id.to_string(), behavior.clone(), None))
            .to_vec();
        Self::build(vec![], members, None, false, Some(stages)).await
    }

    /// A harness whose parent session runs in a real git repository and whose
    /// delegates and orchestrator share a managed-workspace service, so
    /// isolated delegation allocates real worktrees.
    #[cfg(test)]
    pub async fn new_with_workspace(behavior: DelegateBehavior) -> Self {
        let members = ["agent", "agent1", "agent2"]
            .map(|id| (id.to_string(), behavior.clone(), None))
            .to_vec();
        Self::new_with_workspace_members(members).await
    }

    /// [`Self::new_with_workspace`] with explicit members: each has its own
    /// behaviour and optionally an MCP attachment source (to inject a start
    /// failure).
    #[cfg(test)]
    pub async fn new_with_workspace_members(members: Vec<HarnessMember>) -> Self {
        Self::build(vec![], members, None, true, None).await
    }

    /// [`Self::new_with_workspace_members`] whose root runs `stages` (the
    /// orchestrator's delegation stages).
    #[cfg(test)]
    pub async fn new_with_workspace_members_and_stages(
        members: Vec<HarnessMember>,
        stages: querymt_agent_kernel::extension::scripted_stage_tests::Stages,
    ) -> Self {
        Self::build(vec![], members, None, true, Some(stages)).await
    }

    /// A harness whose orchestrator runs `settings` and watches its delegates
    /// with the silence limit `wait_timeout` (`None` turns the watchdog off),
    /// which may be below one second. `workspace` adds a real git repository
    /// and workspace service, as [`Self::new_with_workspace_members`].
    pub async fn new_with_watchdog(
        members: Vec<HarnessMember>,
        workspace: bool,
        settings: querymt_agent_config::config::DelegationSettings,
        wait_timeout: Option<std::time::Duration>,
    ) -> Self {
        Self::build_with(
            vec![],
            members,
            None,
            workspace,
            None,
            Some((settings, wait_timeout)),
            HarnessVariant::default(),
        )
        .await
    }

    /// [`Self::new_with_watchdog`] whose orchestrator serves `profile_id` and
    /// whose parent session is bound to it with a provider lock
    /// ([`LOCKED_PROFILE_FINGERPRINT`], [`LOCKED_PROFILE_LOCK_DIGEST`],
    /// [`LOCKED_PROFILE_LOCKS_JSON`]).
    pub async fn new_with_watchdog_and_profile(
        members: Vec<HarnessMember>,
        workspace: bool,
        settings: querymt_agent_config::config::DelegationSettings,
        wait_timeout: Option<std::time::Duration>,
        profile_id: &str,
    ) -> Self {
        Self::build_with(
            vec![],
            members,
            None,
            workspace,
            None,
            Some((settings, wait_timeout)),
            HarnessVariant {
                profile_id: Some(profile_id.to_owned()),
                ..HarnessVariant::default()
            },
        )
        .await
    }

    async fn build(
        history: Vec<AgentMessage>,
        members: Vec<HarnessMember>,
        delegate_reasoning_effort: Option<ReasoningEffort>,
        with_workspace: bool,
        stages: Option<querymt_agent_kernel::extension::scripted_stage_tests::Stages>,
    ) -> Self {
        Self::build_with(
            history,
            members,
            delegate_reasoning_effort,
            with_workspace,
            stages,
            None,
            HarnessVariant::default(),
        )
        .await
    }

    async fn build_with(
        history: Vec<AgentMessage>,
        members: Vec<HarnessMember>,
        delegate_reasoning_effort: Option<ReasoningEffort>,
        with_workspace: bool,
        stages: Option<querymt_agent_kernel::extension::scripted_stage_tests::Stages>,
        watchdog: Option<(
            querymt_agent_config::config::DelegationSettings,
            Option<std::time::Duration>,
        )>,
        variant: HarnessVariant,
    ) -> Self {
        let profile_id = variant.profile_id.clone();
        let provider = Arc::new(Mutex::new(MockLlmProvider::new()));
        let shared_provider = SharedLlmProvider {
            inner: provider.clone(),
            tools: Vec::new().into_boxed_slice(),
        };
        let factory = Arc::new(TestProviderFactory::new(shared_provider));
        let (registry, temp_dir) = mock_plugin_registry(factory).expect("plugin registry");
        let registry = Arc::new(registry);

        // Use a single shared in-memory SQLite store for orchestrator and delegates.
        let db_dir = variant
            .on_disk
            .then(|| TempDir::new().expect("database directory"));
        let db_path = match &db_dir {
            Some(dir) => dir.path().join("sessions.db"),
            None => ":memory:".into(),
        };
        let shared_storage = Arc::new(
            SqliteStorage::connect(db_path)
                .await
                .expect("shared sqlite storage"),
        );
        let store: Arc<dyn SessionStore> = shared_storage.clone();

        let provider_context = querymt_agent_kernel::session::provider::SessionProvider::new(
            registry.clone(),
            store.clone(),
            LLMParams::new().provider("mock").model("mock-model"),
        )
        .with_agent_id(Some("parent".into()));
        let provider_context = Arc::new(provider_context);

        let workspace = with_workspace.then(|| workspace_fixture(&shared_storage));
        let workspace_service = workspace.as_ref().map(|fixture| fixture.service.clone());
        // A harness with a workspace runs the real worktree extension, which
        // only the package's own tests can name (a dev-dependency).
        #[cfg(not(test))]
        assert!(
            workspace_service.is_none(),
            "a workspace harness exists in the package's own tests only"
        );

        // Create the parent session via SessionProvider so LLM config is set up.
        let context = provider_context
            .create_session(
                workspace
                    .as_ref()
                    .map(|fixture| fixture.repo.path().to_path_buf()),
                None,
                &SessionExecutionConfig::default(),
            )
            .await
            .expect("create parent session");
        let session_id = context.session().public_id.clone();
        if let Some(profile_id) = &profile_id {
            store
                .set_session_runtime_binding(
                    &session_id,
                    profile_id,
                    None,
                    Some(LOCKED_PROFILE_FINGERPRINT),
                    Some(LOCKED_PROFILE_LOCK_DIGEST),
                    Some(LOCKED_PROFILE_LOCKS_JSON),
                )
                .await
                .expect("bind the parent to its profile");
        }

        // Seed any initial history into the real store.
        for msg in &history {
            store
                .add_message(&session_id, msg.clone())
                .await
                .expect("seed history message");
        }

        let mut runtime_context = RuntimeContext::new(store.clone(), session_id.clone())
            .await
            .expect("runtime context");
        runtime_context
            .load_working_context()
            .await
            .expect("load context");

        // Create delegate agents as real AgentRuntimes.
        // All delegates share the same in-memory SQLite store so parent_session_id
        // resolves correctly when creating delegation sessions.
        let roster = crate::roster::test_roster_on(registry.clone(), shared_storage.clone());
        for (id, behavior, attachments) in members {
            let delegate_handle = build_delegate_handle_in(
                behavior,
                store.clone(),
                delegate_reasoning_effort,
                workspace_service.clone(),
                attachments,
            )
            .await;
            roster
                .add(Member::built(
                    agent_info(&id),
                    MemberOrigin::Config,
                    MemberAgent::Local(delegate_handle),
                ))
                .expect("unique delegate id");
        }

        let (settings, wait_timeout) = match watchdog {
            Some((settings, wait_timeout)) => (settings, Some(wait_timeout)),
            None => (Default::default(), None),
        };
        let mut config_builder =
            querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder::from_provider(
                shared_storage.clone(),
                provider_context,
                shared_storage.event_journal(),
            )
            .with_tool_policy(ToolPolicy::ProviderOnly);
        // The turn asks the `delegate` tool what a finished call sets off, so
        // the harness registers the tool `build_root` registers (its calls
        // still run on the mock provider).
        let waiter = Arc::new(crate::wait::DelegationWaiter::new(
            shared_storage.event_journal(),
            config_builder.event_fanout(),
            settings.wait_policy.clone(),
        ));
        config_builder.tool_registry_mut().add(Arc::new(
            crate::delegate::DelegateTool::new(roster.clone(), waiter)
                .with_workspace_service(workspace_service.clone()),
        ));
        let config = Arc::new(config_builder.build());

        // The root handle owns its own session registry.
        let mut extensions = stages.map(|stages| stages.factories()).unwrap_or_default();
        let overrides =
            querymt_agent_core::delegation::model_overrides::DelegateModelOverrideStore::default();
        extensions.push(crate::members::members_factory_with(
            roster.clone(),
            overrides.clone(),
        ));
        // The placement provider is the real one, the factory the composition
        // root lists (task 8.11, deviations.md DEV-179).
        #[cfg(test)]
        if workspace_service.is_some() {
            extensions.push(querymt_agent_worktree::WorktreeExtension::factory(
                workspace_service.clone(),
            ));
        }
        let slot_out = SlotOut::default();
        if variant.extension {
            let params = crate::service::ServiceParams {
                config: config.clone(),
                roster: roster.clone(),
                overrides: overrides.clone(),
                settings: settings.clone(),
                cwd: None,
                routing_table: None,
                profile_id: profile_id.clone(),
                plugin_registry: registry.clone(),
                session_store: store.clone(),
                workspace_service: workspace_service.clone(),
            };
            extensions.insert(0, delegation_extension_factory(params, slot_out.clone()));
        }
        let delegator = Arc::new(querymt_agent_kernel::agent::AgentRuntime::from_config_with(
            config.clone(),
            extensions,
        ));

        let (orchestrator, orchestrator_handle) = if variant.extension {
            (start_delegation_service(&delegator, &slot_out).await, None)
        } else {
            let mut orchestrator = DelegationOrchestrator::new(&delegator, roster, &settings, None)
                .with_delegate_model_overrides(overrides);
            if let Some(wait_timeout) = wait_timeout {
                orchestrator = orchestrator.with_wait_timeout(wait_timeout);
            }
            if let Some(profile_id) = profile_id {
                orchestrator = orchestrator.with_profile_id(profile_id);
            }
            if let Some(service) = &workspace_service {
                orchestrator = orchestrator.with_workspace_service(service.clone());
            }
            let orchestrator = Arc::new(orchestrator);
            let handle = orchestrator.start_listening(config.event_sink.fanout());
            (orchestrator, Some(handle))
        };

        // Create a SessionRuntime for the execution context
        let session_runtime = querymt_agent_kernel::agent::core::SessionRuntime::new(
            None,
            HashMap::new(),
            querymt_agent_kernel::agent::core::McpToolState::empty(),
        );

        let (mut env, turn) = querymt_agent_kernel::test_utils::turn_parts(
            &config,
            context,
            session_runtime,
            runtime_context,
        )
        .await;
        // The `delegate` tool is registered only for its `after_call`: the
        // calls of the harness still run on the mock provider and the
        // request does not offer the tool.
        env.tool_config.policy = ToolPolicy::ProviderOnly;

        Self {
            config,
            delegator,
            env,
            turn,
            provider,
            orchestrator_handle,
            workspace,
            storage: shared_storage,
            orchestrator,
            db_dir,
            _temp_dir: temp_dir,
        }
    }

    pub fn stop_harness_orchestrator(&mut self) {
        if let Some(handle) = self.orchestrator_handle.take() {
            handle.abort();
        }
    }

    pub async fn run(&mut self) -> CycleOutcome {
        self.turn.history =
            querymt_agent_kernel::agent::execution::turn::History::load(&self.env.session_handle)
                .await
                .expect("history loads");
        querymt_agent_kernel::agent::execution::run_turn(
            &self.config,
            &self.env,
            &mut self.turn,
            querymt_agent_kernel::agent::core::AgentMode::Build,
        )
        .await
        .expect("state machine")
    }

    pub async fn set_parent_reasoning_effort(&self, effort: Option<ReasoningEffort>) {
        let store = self.config.provider.history_store();
        let current = store
            .get_session_llm_config(&self.env.session_id)
            .await
            .expect("parent config lookup")
            .expect("parent config");
        let mut params = current
            .params
            .map(serde_json::from_value::<LLMParams>)
            .transpose()
            .expect("deserialize parent params")
            .unwrap_or_default()
            .provider(&current.provider)
            .model(&current.model);
        params.reasoning_effort = effort;
        let updated = store
            .create_or_get_llm_config(&params)
            .await
            .expect("create parent config");
        store
            .set_session_llm_config(&self.env.session_id, updated.id)
            .await
            .expect("set parent config");
    }

    pub async fn expect_single_delegation(&mut self) {
        let delegate_call = mock_querymt_tool_call(
            "call-1",
            "delegate",
            r#"{"target_agent_id":"agent","objective":"task"}"#,
        );
        let mut seq = Sequence::new();
        self.provider_mut()
            .await
            .expect_chat()
            .times(1)
            .in_sequence(&mut seq)
            .returning(move |_| {
                Ok(
                    MockChatResponse::with_tools("Delegating task", vec![delegate_call.clone()])
                        .into(),
                )
            });
        self.provider_mut()
            .await
            .expect_chat()
            .times(1)
            .in_sequence(&mut seq)
            .returning(|_| Ok(MockChatResponse::text_only("Done").into()));
        self.provider_mut()
            .await
            .expect_call_tool()
            .returning(|_, _| {
                Ok(vec![querymt::chat::ToolResultPart::Text {
                    text: "ok".to_string(),
                }])
            })
            .times(1);
        self.provider_mut()
            .await
            .expect_tools()
            .return_const(None)
            .times(0..);
    }

    pub async fn run_single_delegation(&mut self) -> CycleOutcome {
        self.expect_single_delegation().await;
        self.run().await
    }

    pub async fn run_single_delegation_without_child_tool(&mut self) -> CycleOutcome {
        let delegate_call = mock_querymt_tool_call(
            "call-1",
            "delegate",
            r#"{"target_agent_id":"agent","objective":"task"}"#,
        );
        let mut seq = Sequence::new();
        self.provider_mut()
            .await
            .expect_chat()
            .times(1)
            .in_sequence(&mut seq)
            .returning(move |_| {
                Ok(
                    MockChatResponse::with_tools("Delegating task", vec![delegate_call.clone()])
                        .into(),
                )
            });
        self.provider_mut()
            .await
            .expect_chat()
            .times(1)
            .in_sequence(&mut seq)
            .returning(|_| Ok(MockChatResponse::text_only("Done").into()));
        self.provider_mut()
            .await
            .expect_call_tool()
            .returning(|_, _| {
                Ok(vec![querymt::chat::ToolResultPart::Text {
                    text: "ok".to_string(),
                }])
            })
            .times(1);
        self.provider_mut()
            .await
            .expect_tools()
            .return_const(None)
            .times(0..);

        self.run().await
    }

    pub async fn child_sessions(&self) -> Vec<String> {
        self.config
            .provider
            .history_store()
            .list_child_sessions(&self.env.session_id)
            .await
            .expect("child sessions")
    }

    pub async fn session_lifecycle(
        &self,
        session_id: &str,
    ) -> querymt_agent_kernel::session::lifecycle::SessionLifecycle {
        self.config
            .provider
            .history_store()
            .get_session_lifecycle(session_id)
            .await
            .expect("session lifecycle")
    }

    pub async fn child_llm_params(&self) -> (String, LLMParams) {
        let store = self.config.provider.history_store();
        let child_sessions = store
            .list_child_sessions(&self.env.session_id)
            .await
            .expect("child sessions");
        let child_session_id = child_sessions.first().expect("child session id");
        let config = store
            .get_session_llm_config(child_session_id)
            .await
            .expect("child config lookup")
            .expect("child config");
        let params = config
            .params
            .map(serde_json::from_value::<LLMParams>)
            .transpose()
            .expect("deserialize child params")
            .unwrap_or_default();

        (config.model, params)
    }

    pub async fn provider_mut(&self) -> tokio::sync::MutexGuard<'_, MockLlmProvider> {
        self.provider.lock().await
    }
}

/// Build a delegate `AgentHandle` that shares the given store with the
/// orchestrator, ensuring parent_session_id resolves correctly.
pub async fn build_delegate_handle(
    behavior: DelegateBehavior,
    shared_store: Arc<dyn SessionStore>,
    reasoning_effort: Option<ReasoningEffort>,
) -> Arc<querymt_agent_kernel::agent::AgentRuntime> {
    build_delegate_handle_in(behavior, shared_store, reasoning_effort, None, None).await
}

/// [`build_delegate_handle`] that can run isolated delegations: it shares the
/// given managed-workspace service.
#[expect(clippy::too_many_lines, reason = "baseline debt; split, do not copy")]
pub async fn build_delegate_handle_in(
    behavior: DelegateBehavior,
    shared_store: Arc<dyn SessionStore>,
    reasoning_effort: Option<ReasoningEffort>,
    workspace_service: Option<Arc<querymt_agent_services::worktree::WorkspaceService>>,
    attachments: Option<
        Arc<dyn querymt_agent_kernel::agent::session_mcp::SessionMcpAttachmentSource>,
    >,
) -> Arc<querymt_agent_kernel::agent::AgentRuntime> {
    #[cfg(not(test))]
    assert!(
        workspace_service.is_none(),
        "a delegate with a workspace exists in the package's own tests only"
    );
    let delegate_provider = Arc::new(Mutex::new(MockLlmProvider::new()));
    {
        let mut mock = delegate_provider.lock().await;
        match &behavior {
            DelegateBehavior::AlwaysOk
            | DelegateBehavior::SessionStartFails
            | DelegateBehavior::SessionStartGate { .. } => {
                mock.expect_chat()
                    .times(0..)
                    .returning(|_| Ok(MockChatResponse::text_only("Task complete").into()));
            }
            DelegateBehavior::AlwaysFail => {
                mock.expect_chat().times(0..).returning(|_| {
                    Err(querymt::error::LLMError::ProviderError(
                        "Invalid patch: line mismatch".to_string(),
                    ))
                });
            }
            DelegateBehavior::PauseBeforeLlmCall { .. } => {
                mock.expect_chat()
                    .times(0..)
                    .returning(|_| Ok(MockChatResponse::text_only("Task complete").into()));
            }
            DelegateBehavior::BrokenOff => {
                mock.expect_chat().times(0..).returning(|_| {
                    let mut reply: querymt::chat::ChatOutput =
                        MockChatResponse::text_only("Half a rep").into();
                    reply.finish_reason = Some(querymt::chat::FinishReason::Other);
                    Ok(reply)
                });
            }
            DelegateBehavior::StoppedByMiddleware => {
                // The LLM will never be called because the middleware stops execution
                // before the LLM call. Set up a fallback that would succeed if reached.
                mock.expect_chat()
                    .times(0..)
                    .returning(|_| Ok(MockChatResponse::text_only("Task complete").into()));
            }
            DelegateBehavior::ContextThresholdCompactionSucceeds => {
                // ContextThresholdOnceMiddleware fires ContextThreshold on the first
                // BeforeLlmCall. The state machine then calls run_ai_compaction which
                // calls provider.chat() for the compaction summary. After that succeeds,
                // the state machine loops back and the middleware passes through, so
                // provider.chat() is called again for the normal conversation turn.
                let mut seq = Sequence::new();
                // 1st chat call: compaction summary
                mock.expect_chat()
                    .times(1)
                    .in_sequence(&mut seq)
                    .returning(|_| {
                        Ok(
                            MockChatResponse::text_only(
                                "Summary of previous conversation context.",
                            )
                            .into(),
                        )
                    });
                // 2nd chat call: normal delegate completion
                mock.expect_chat()
                    .times(1)
                    .in_sequence(&mut seq)
                    .returning(|_| Ok(MockChatResponse::text_only("Task complete").into()));
            }
            DelegateBehavior::ContextThresholdCompactionRefusesPrefill
            | DelegateBehavior::RequestOverTheWindowRefusesPrefill => {
                // The first chat call is the compaction summary. Every later
                // one is a request of the delegate: a model that refuses
                // prefill rejects one that ends on an assistant message, and
                // the delegate completes when it ends with the continuation.
                let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                mock.expect_chat().times(0..).returning(move |messages| {
                    if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        return Ok(MockChatResponse::text_only(
                            "Summary of previous conversation context.",
                        )
                        .into());
                    }
                    let last = messages.last().expect("a request has messages");
                    if last.role == querymt::chat::ChatRole::Assistant {
                        return Err(querymt::error::LLMError::InvalidRequest(
                            "This model does not support assistant message prefill. \
                             The conversation must end with a user message."
                                .to_string(),
                        ));
                    }
                    assert!(
                        last.text().contains(
                            querymt_agent_kernel::agent::execution::COMPACTION_CONTINUATION_NOTICE
                        ),
                        "the request ends with the compaction continuation notice, got: {}",
                        last.text()
                    );
                    Ok(MockChatResponse::text_only("Task complete").into())
                });
            }
            DelegateBehavior::ContextThresholdCompactionThenFails => {
                let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                mock.expect_chat().times(0..).returning(move |_| {
                    if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        return Ok(MockChatResponse::text_only(
                            "Summary of previous conversation context.",
                        )
                        .into());
                    }
                    Err(querymt::error::LLMError::InvalidRequest(
                        "the provider refused the request".to_string(),
                    ))
                });
            }
            DelegateBehavior::ContextThresholdCompactionFails => {
                // ContextThresholdOnceMiddleware fires ContextThreshold. The state
                // machine calls run_ai_compaction which calls provider.chat() — this
                // fails. The state machine falls through to Stopped(MaxTokens).
                // No retries: we set max_retries=0 in the compaction config.
                mock.expect_chat().times(0..).returning(|_| {
                    Err(querymt::error::LLMError::ProviderError(
                        "Compaction LLM call failed: service unavailable".to_string(),
                    ))
                });
            }
        }
        mock.expect_tools().return_const(None).times(0..);
    }

    let delegate_shared = SharedLlmProvider {
        inner: delegate_provider,
        tools: Vec::new().into_boxed_slice(),
    };
    let delegate_temp_dir = TempDir::new().expect("temp dir");
    let delegate_plugin_registry = Arc::new(
        if matches!(
            behavior,
            DelegateBehavior::ContextThresholdCompactionRefusesPrefill
                | DelegateBehavior::RequestOverTheWindowRefusesPrefill
                | DelegateBehavior::ContextThresholdCompactionThenFails
        ) {
            querymt_agent_kernel::test_utils::helpers::mock_plugin_registry_for(
                delegate_temp_dir.path(),
                Arc::new(ToolUpdatesFactory(delegate_shared)),
            )
        } else {
            mock_plugin_registry_in(
                delegate_temp_dir.path(),
                Arc::new(TestProviderFactory::new(delegate_shared)),
            )
        }
        .expect("plugin registry"),
    );

    let mut delegate_params = LLMParams::new().provider("mock").model("mock-model");
    delegate_params.reasoning_effort = reasoning_effort;
    let delegate_session_provider = Arc::new(
        querymt_agent_kernel::session::provider::SessionProvider::new(
            delegate_plugin_registry,
            shared_store,
            delegate_params,
        )
        .with_agent_id(Some("reader".into())),
    );
    let delegate_event_storage = Arc::new(
        SqliteStorage::connect(":memory:".into())
            .await
            .expect("create delegate event journal storage"),
    );

    let mut max_steps = 1;
    let mut builder =
        querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder::from_provider(
            delegate_event_storage.clone(),
            delegate_session_provider,
            delegate_event_storage.event_journal(),
        )
        .with_tool_policy(ToolPolicy::ProviderOnly)
        .with_max_steps(max_steps)
        .with_execution_timeout_secs(30);

    if let Some(source) = attachments {
        builder = builder.with_session_mcp_attachment_source(source);
    }

    if let DelegateBehavior::PauseBeforeLlmCall { entered, release } = &behavior {
        builder = builder.with_middleware(CancellationGateMiddleware {
            entered: entered.clone(),
            release: release.clone(),
        });
    }

    if matches!(behavior, DelegateBehavior::StoppedByMiddleware) {
        builder = builder.with_middleware(always_stop());
    }

    use querymt_agent_kernel::extension::hook_stages::SessionStartRequest;
    let session_start_stages = match &behavior {
        DelegateBehavior::SessionStartFails => Some(
            querymt_agent_kernel::extension::scripted_stage_tests::Stages::new(|b| {
                querymt_agent_kernel::extension::scripted_stage_tests::state_owner_rules_and_workspace_changes(b);
                b.handler::<SessionStartRequest>(
                    querymt_agent_kernel::extension::scripted_stage_tests::Scripted::<
                        SessionStartRequest,
                    >::answering(|_| {
                        Err(querymt_agent_core::stage::StageError::handler(
                            <SessionStartRequest as querymt_agent_core::stage::Stage>::NAME,
                            "injected session start failure",
                        ))
                    }),
                );
            }),
        ),
        DelegateBehavior::SessionStartGate { entered, release } => {
            Some(FileGate::<SessionStartRequest>::stages(entered, release))
        }
        _ => None,
    };

    if matches!(
        behavior,
        DelegateBehavior::ContextThresholdCompactionSucceeds
            | DelegateBehavior::ContextThresholdCompactionFails
            | DelegateBehavior::ContextThresholdCompactionRefusesPrefill
            | DelegateBehavior::RequestOverTheWindowRefusesPrefill
            | DelegateBehavior::ContextThresholdCompactionThenFails
    ) {
        if matches!(
            behavior,
            DelegateBehavior::RequestOverTheWindowRefusesPrefill
        ) {
            // No middleware: the prepared request itself is over the window.
            builder = builder.with_context_window_override(DELEGATE_CONTEXT_WINDOW_TOKENS);
        } else {
            // Install middleware that triggers ContextThreshold once, then passes through.
            builder = builder.with_middleware(context_threshold_once());
        }

        // Enable auto-compaction with zero retries so the test doesn't sleep.
        builder = builder.with_compaction_config(querymt_agent_config::config::CompactionConfig {
            auto: true,
            provider: None,
            model: None,
            retry: querymt_agent_config::config::RetryConfig {
                max_retries: 0,
                initial_backoff_ms: 0,
                backoff_multiplier: 1.0,
            },
        });

        // Allow more steps so the delegate can continue after compaction.
        max_steps = 5;
        builder = builder.with_max_steps(max_steps);
    }

    // The step limit is enforced by a driver of the fixture's own (DEV-128 point 5.2):
    // `with_max_steps` only sets the setting.
    builder = builder.with_middleware(querymt_agent_kernel::test_utils::StepLimit::after(
        max_steps,
    ));
    let delegate_config = Arc::new(builder.build());

    // Leak the TempDir so its contents survive the test
    std::mem::forget(delegate_temp_dir);

    #[cfg_attr(
        not(test),
        expect(unused_mut, reason = "mutated in some build configs only")
    )]
    let mut extensions = session_start_stages
        .map(|stages| stages.factories())
        .unwrap_or_default();
    // The member has the real worktree extension, as the root's `member`
    // route gives it, if and only if it holds a service.
    #[cfg(test)]
    if workspace_service.is_some() {
        extensions.push(querymt_agent_worktree::WorktreeExtension::factory(
            workspace_service,
        ));
    }
    Arc::new(querymt_agent_kernel::agent::AgentRuntime::from_config_with(
        delegate_config,
        extensions,
    ))
}

pub fn agent_info(id: &str) -> AgentInfo {
    AgentInfo {
        isolation: Default::default(),
        id: crate::roster::AgentId::try_from(id).expect("non-empty id"),
        name: format!("{} name", id),
        description: format!("{} description", id),
        capabilities: vec![],
        required_capabilities: vec![],
        meta: None,
    }
}

pub struct DelegateTestFixture {
    pub planner: Arc<AgentHandle>,
    pub planner_storage: Arc<dyn StorageBackend>,
    pub delegate: Arc<AgentHandle>,
    pub delegate_storage: Arc<dyn StorageBackend>,
}

impl DelegateTestFixture {
    /// Creates a new test fixture with snapshot support enabled.
    pub async fn new() -> Result<Self> {
        let (delegate_registry, _delegate_cfg_dir) = empty_plugin_registry()?;
        let delegate_storage = Arc::new(SqliteStorage::connect(":memory:".into()).await?);
        let delegate_builder = AgentConfigBuilder::new(
            Arc::new(delegate_registry),
            delegate_storage.clone(),
            LLMParams::new().provider("mock").model("mock-model"),
        );
        let delegate_config = Arc::new(delegate_builder.build());
        let delegate = Arc::new(querymt_agent_kernel::agent::AgentRuntime::from_config(
            delegate_config,
        ));

        let (planner_registry, _config_dir) = empty_plugin_registry()?;
        let planner_registry = Arc::new(planner_registry);
        let planner_storage = Arc::new(SqliteStorage::connect(":memory:".into()).await?);

        let roster =
            crate::roster::test_roster_on(planner_registry.clone(), planner_storage.clone());
        roster
            .add(crate::roster::Member::built(
                AgentInfo {
                    isolation: Default::default(),
                    id: crate::roster::AgentId::try_from("coder")?,
                    name: "Coder".to_string(),
                    description: "Delegate coder".to_string(),
                    capabilities: vec![],
                    required_capabilities: vec![],
                    meta: None,
                },
                crate::roster::MemberOrigin::Config,
                crate::roster::MemberAgent::Local(delegate.clone()),
            ))
            .map_err(anyhow::Error::from)?;

        let builder = AgentConfigBuilder::new(
            planner_registry,
            planner_storage.clone(),
            LLMParams::new().provider("mock").model("mock-model"),
        );
        let planner = Arc::new(querymt_agent_kernel::agent::AgentRuntime::from_config_with(
            builder.build().into(),
            vec![crate::members::members_factory(roster)],
        ));

        Ok(Self {
            planner,
            planner_storage,
            delegate,
            delegate_storage,
        })
    }
}
