//! The composition root's repository knowledge delivery: the extension that
//! prepares a new session and selects the cards of a prompt and of a finished
//! `index` call.
//!
//! Resolves the session's effective checkout through the host registry and runs
//! the in-process adapters from
//! [`crate::knowledge::repository::adapters`]. Everything here is additive and
//! fail-open: a disabled stage, an unbound checkout, a blocking-task failure or
//! any selector error yields no contribution and never an error for the turn or
//! the tool call. The kernel admits what this selects (the budget stays on the
//! turn) and drops the cards a pre-tool hook already attached.

use crate::agent::agent_config::KernelContext;
use crate::knowledge::repository::adapters::{
    IndexCall, PromptInput, orientation_contributions, post_index_contributions,
};
use crate::knowledge::repository::delivery::{DELIVERY_TIMEOUT, run_bounded};
use crate::knowledge::repository::policy::GET_TOOL;
use querymt_agent_core::HookContextContribution;
use querymt_agent_core::stage::StageError;
use querymt_agent_runtime::config::MemberBuildSpec;
use querymt_agent_runtime::extension::hook_stages::{
    PostToolUseRequest, PostToolUseResult, SessionPrepared, SessionPreparedOutcome,
    UserPromptSubmitRequest, UserPromptSubmitResult,
};
use querymt_agent_runtime::extension::{
    AgentRuntimeBuilder, Extension, ExtensionFactory, ExtensionId, Handles, InstallError,
    MemberBuilder, MemberInstaller, Phase, StageCx,
};
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Longest the orientation stage waits while a session-start warm-up is still
/// building the index. Only a cold first build gets this; a warm index never
/// waits that long.
const WARMUP_TIMEOUT: Duration = Duration::from_secs(8);

/// Whether cards may name `repo_knowledge_get`: the tool is registered for
/// this agent and allowed by the session's tool policy. Otherwise cards keep
/// navigable relative citations without suggesting an unavailable call.
fn fetch_available(config: &KernelContext, tool_config: &crate::agent::core::ToolConfig) -> bool {
    config.tool_registry.find(GET_TOOL).is_some()
        && tool_config.allows(crate::config::ToolRef::builtin(GET_TOOL))
}

/// Whether the stable retrieval policy applies: repository knowledge is
/// enabled and both `repo_knowledge_query` and `repo_knowledge_get` are
/// registered and allowed by the tool policy. Explicit allowlists stay
/// authoritative; this never grants a tool.
pub(crate) fn policy_applies(config: &KernelContext) -> bool {
    config.repository_knowledge().is_some()
        && crate::knowledge::repository::policy::should_attach(|name| {
            config.tool_registry.find(name).is_some()
                && config
                    .tool_config
                    .allows(crate::config::ToolRef::builtin(name))
        })
}

/// Attach the one stable retrieval policy to a newly created session's stored
/// system prompt. Called once at creation, never on load/resume or per turn,
/// so existing prefixes are untouched and parts cannot accumulate. When the
/// feature is enabled but the retrieval tools are excluded, no instruction is
/// added and the mismatch is reported to the host log. Failures are logged and
/// leave the session as it was.
pub(crate) async fn attach_policy(config: &KernelContext, session_id: &str) {
    let Some(_) = config.repository_knowledge() else {
        return;
    };
    if !policy_applies(config) {
        // The report is about the runtime: an agent that does not select the
        // tools is not a mismatch while another agent of the runtime can use them.
        if !config.another_agent_has_retrieval_tools() {
            tracing::warn!(
                session_id,
                "repository knowledge is enabled but repo_knowledge_query/get are not usable; \
                 retrieval guidance omitted (tool allowlists are authoritative)"
            );
        }
        return;
    }
    let store = config.provider.history_store();
    let current = match store.get_session_llm_config(session_id).await {
        Ok(Some(current)) => current,
        _ => return,
    };
    let mut params = current
        .params
        .as_ref()
        .and_then(|json| serde_json::from_value::<querymt::LLMParams>(json.clone()).ok())
        .unwrap_or_default()
        .provider(&current.provider)
        .model(&current.model);
    if !append_policy_once(&mut params.system) {
        return;
    }
    let result = async {
        let updated = store.create_or_get_llm_config(&params).await?;
        store.set_session_llm_config(session_id, updated.id).await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(session_id, %error, "failed to attach repository retrieval policy");
    }
}

/// Add the stable retrieval policy to a system prompt, unless an identical
/// part is already there. Returns whether a part was added. Existing parts are
/// never reordered or edited, so the prefix is unchanged.
fn append_policy_once(system: &mut Vec<querymt::params::SystemPrompt>) -> bool {
    use crate::knowledge::repository::policy::RETRIEVAL_POLICY;
    if system.iter().any(|part| part.text() == RETRIEVAL_POLICY) {
        return false;
    }
    system.push(RETRIEVAL_POLICY.into());
    true
}

/// Time one selection pass for a stage in the registry's local diagnostics.
fn record_selection(
    config: &KernelContext,
    stage: crate::knowledge::repository::DeliveryStage,
    started: Instant,
) {
    if let Some(registry) = config.repository_knowledge() {
        registry
            .diagnostics()
            .record_selection(stage, started.elapsed());
    }
}

/// The deadline for the orientation stage: the usual one, extended to
/// [`WARMUP_TIMEOUT`] from now while a session-start warm-up of this session's
/// own checkout is still running.
fn orientation_deadline(
    registry: &crate::knowledge::repository::RepositoryKnowledgeRegistry,
    cwd: Option<&std::path::Path>,
    usual: tokio::time::Instant,
) -> tokio::time::Instant {
    if registry.is_warming(cwd) {
        tracing::debug!(
            "repository knowledge: waiting up to {WARMUP_TIMEOUT:?} for the index warm-up \
             before the first prompt"
        );
        usual.max(tokio::time::Instant::now() + WARMUP_TIMEOUT)
    } else {
        usual
    }
}

/// Orientation cards for an accepted prompt, when the host enabled that
/// stage. Selected, not charged: the kernel charges them (see
/// [`raise_prompt_submit`]).
///
/// It runs before the user's prompt is stored, so "first task" reads the
/// session's own history.
pub(crate) async fn select_orientation(
    config: &KernelContext,
    session_id: &str,
    cwd: Option<&std::path::Path>,
    tool_config: &crate::agent::core::ToolConfig,
    prompt: &str,
    existing: &[HookContextContribution],
) -> Vec<HookContextContribution> {
    let (Some(registry), Some(delivery)) =
        (config.repository_knowledge(), config.repository_delivery())
    else {
        return Vec::new();
    };
    if !delivery.orientation {
        return Vec::new();
    }
    let max_cards = delivery.effective_max_cards();
    // First task of the session: nothing from the user is stored yet. A
    // history failure reads as "not first", the conservative answer.
    let deadline = tokio::time::Instant::now() + DELIVERY_TIMEOUT;
    let history = tokio::time::timeout_at(
        deadline,
        config.provider.history_store().get_history(session_id),
    )
    .await;
    let first_task = match history {
        Ok(Ok(history)) => !history
            .iter()
            .any(|message| message.role == querymt::chat::ChatRole::User),
        _ => false,
    };
    let fetch = fetch_available(config, tool_config);
    let cwd = cwd.map(|path| path.to_path_buf());
    let prompt = prompt.to_string();
    let existing = existing.to_vec();
    let started = Instant::now();
    // A cold first build outlasts the usual deadline; while the session-start
    // warm-up is running, the first prompt waits for it (bounded) instead of
    // going without its card.
    let deadline = orientation_deadline(&registry, cwd.as_deref(), deadline);
    let until = deadline.into_std();
    let selected = run_bounded(deadline, move || {
        let service = registry.service_for(cwd.as_deref()).ok()?;
        if !service.wait_until_idle(until) {
            return Some(Vec::new());
        }
        Some(orientation_contributions(
            &service,
            PromptInput {
                prompt: &prompt,
                first_task,
                max_cards,
                fetch_available: fetch,
            },
            &existing,
        ))
    })
    .await;
    record_selection(
        config,
        crate::knowledge::repository::DeliveryStage::Orientation,
        started,
    );
    selected
}

/// What the post-tool stage needs to know about one finished call.
pub(crate) struct FinishedCall<'a> {
    pub tool_name: &'a str,
    pub tool_source: &'a str,
    pub execution_is_error: bool,
    pub result_is_error: bool,
    pub output_suppressed: bool,
    pub tool_use_id: &'a str,
    pub args: &'a Value,
}

/// A finished call with owned fields, so it can move into blocking work and
/// be viewed as an [`IndexCall`] on either side of that move.
struct OwnedCall {
    tool_name: String,
    tool_source: String,
    execution_is_error: bool,
    result_is_error: bool,
    output_suppressed: bool,
    tool_use_id: String,
    args: Value,
    cwd: Option<std::path::PathBuf>,
}

impl OwnedCall {
    fn borrow(&self) -> IndexCall<'_> {
        IndexCall {
            tool_name: &self.tool_name,
            tool_source: &self.tool_source,
            execution_is_error: self.execution_is_error,
            result_is_error: self.result_is_error,
            output_suppressed: self.output_suppressed,
            tool_use_id: &self.tool_use_id,
            args: &self.args,
            cwd: self.cwd.as_deref(),
        }
    }
}

/// Knowledge-for-path context for a successful built-in `index` call, when the
/// host enabled that stage. Selected, not charged: the kernel charges the
/// cards where it stores the call's result.
async fn select_index(
    config: &KernelContext,
    cwd: Option<&std::path::Path>,
    tool_config: &crate::agent::core::ToolConfig,
    call: &FinishedCall<'_>,
    existing: &[HookContextContribution],
) -> Vec<HookContextContribution> {
    let (Some(registry), Some(delivery)) =
        (config.repository_knowledge(), config.repository_delivery())
    else {
        return Vec::new();
    };
    if !delivery.index_context {
        return Vec::new();
    }
    let max_cards = delivery.effective_max_cards();
    let fetch = fetch_available(config, tool_config);
    let cwd = cwd.map(|path| path.to_path_buf());
    let owned = OwnedCall {
        tool_name: call.tool_name.to_string(),
        tool_source: call.tool_source.to_string(),
        execution_is_error: call.execution_is_error,
        result_is_error: call.result_is_error,
        output_suppressed: call.output_suppressed,
        tool_use_id: call.tool_use_id.to_string(),
        args: call.args.clone(),
        cwd,
    };
    let existing = existing.to_vec();
    // Ineligible calls are rejected before the checkout is touched.
    if !owned.borrow().eligible() {
        return Vec::new();
    }
    let deadline = tokio::time::Instant::now() + DELIVERY_TIMEOUT;
    let started = Instant::now();
    let until = deadline.into_std();
    let selected = run_bounded(deadline, move || {
        let service = registry.service_for(owned.cwd.as_deref()).ok()?;
        if !service.wait_until_idle(until) {
            return Some(Vec::new());
        }
        Some(post_index_contributions(
            &service,
            &owned.borrow(),
            max_cards,
            fetch,
            &existing,
        ))
    })
    .await;
    record_selection(
        config,
        crate::knowledge::repository::DeliveryStage::IndexContext,
        started,
    );
    selected
}

/// Repository knowledge delivery, as the handler of every runtime: it
/// prepares a new session, and selects the cards of a prompt and of a
/// finished `index` call. The kernel admits them (the budget stays on the
/// turn) and drops the ones a pre-tool hook already attached.
pub(crate) struct Delivery {
    /// What a member of this runtime gets of it; `None` for a member.
    member_installer: Option<Arc<dyn MemberInstaller>>,
}

/// The delivery handlers a member of the runtime gets.
struct DeliveryMember;

impl MemberInstaller for DeliveryMember {
    fn install_member(
        &self,
        _member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        builder.extension(Delivery::member_factory());
        Ok(())
    }
}

impl Delivery {
    const ID: ExtensionId = ExtensionId::new("knowledge delivery");

    /// The factory the composition root lists: the extension of a root, which
    /// gives its members the delivery handlers too.
    pub(crate) fn factory() -> ExtensionFactory {
        Box::new(|_| {
            Arc::new(Self {
                member_installer: Some(Arc::new(DeliveryMember)),
            })
        })
    }

    /// The extension of a member: the handlers, and no member installer.
    fn member_factory() -> ExtensionFactory {
        Box::new(|_| {
            Arc::new(Self {
                member_installer: None,
            })
        })
    }
}

/// Registers the delivery handlers on `b`, as a member of a root has them.
#[cfg(test)]
pub(crate) fn register(b: &mut AgentRuntimeBuilder) {
    b.extension(Arc::new(Delivery {
        member_installer: None,
    }))
    .expect("the delivery extension installs");
}

impl Extension for Delivery {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        if let Some(installer) = &self.member_installer {
            b.ports().member_installer(installer.clone());
        }
        // Repository knowledge delivery answers three stages of every runtime,
        // a member's included; it answers nothing without repository
        // knowledge.
        b.handler::<SessionPrepared>(self.clone());
        b.handler::<UserPromptSubmitRequest>(self.clone());
        b.handler::<PostToolUseRequest>(self);
        Ok(())
    }
}

#[async_trait::async_trait]
impl Handles<SessionPrepared> for Delivery {
    fn phase(&self) -> Phase {
        Phase::Enrich
    }

    async fn handle(
        &self,
        cx: &StageCx<'_>,
        stage: &SessionPrepared,
        _out: &mut SessionPreparedOutcome,
    ) -> Result<(), StageError> {
        if let Some(config) = cx.kernel() {
            attach_policy(config, &stage.session_id).await;
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl Handles<UserPromptSubmitRequest> for Delivery {
    fn phase(&self) -> Phase {
        Phase::Enrich
    }

    async fn handle(
        &self,
        cx: &StageCx<'_>,
        stage: &UserPromptSubmitRequest,
        out: &mut UserPromptSubmitResult,
    ) -> Result<(), StageError> {
        let (Some(config), Some(tools)) = (cx.kernel(), cx.tools()) else {
            return Ok(());
        };
        let Some(tool_config) = tools.tool_config() else {
            return Ok(());
        };
        let cards = select_orientation(
            config,
            &stage.session_id,
            tools.cwd(),
            tool_config,
            &stage.prompt,
            &out.context_contributions,
        )
        .await;
        out.context_contributions.extend(cards);
        Ok(())
    }
}

#[async_trait::async_trait]
impl Handles<PostToolUseRequest> for Delivery {
    fn phase(&self) -> Phase {
        Phase::Enrich
    }

    async fn handle(
        &self,
        cx: &StageCx<'_>,
        stage: &PostToolUseRequest,
        out: &mut PostToolUseResult,
    ) -> Result<(), StageError> {
        let (Some(config), Some(tools)) = (cx.kernel(), cx.tools()) else {
            return Ok(());
        };
        let Some(tool_config) = tools.tool_config() else {
            return Ok(());
        };
        // A blocked, redacted or suppressed result must not regain
        // information through enrichment: decided from what the hooks of the
        // stage have answered so far, as the call site did after the raise.
        let output_suppressed = out.should_block
            || out.stop_reason.is_some()
            || out
                .content
                .as_ref()
                .is_some_and(|content| *content != stage.content)
            || out.is_error.is_some_and(|flag| flag != stage.is_error);
        let cards = select_index(
            config,
            tools.cwd(),
            tool_config,
            &FinishedCall {
                tool_name: &stage.tool_name,
                tool_source: &stage.tool_source,
                execution_is_error: stage.execution_is_error,
                result_is_error: out.is_error.unwrap_or(stage.is_error),
                output_suppressed,
                tool_use_id: &stage.tool_use_id,
                args: &stage.tool_input,
            },
            &out.context_contributions,
        )
        .await;
        out.context_contributions.extend(cards);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn appended_once_after_an_unchanged_prefix() {
        use querymt::params::SystemPrompt;
        let mut system: Vec<SystemPrompt> = vec!["base one".into(), "base two".into()];
        let before = system.clone();
        assert!(append_policy_once(&mut system));
        assert_eq!(&system[..2], &before[..]);
        assert_eq!(system.len(), 3);
        for _ in 0..5 {
            assert!(!append_policy_once(&mut system));
        }
        assert_eq!(system.len(), 3, "repeated attachment must not accumulate");
    }

    #[tokio::test]
    async fn a_running_warm_up_extends_only_the_orientation_deadline() {
        use crate::config::RepositoryKnowledgeSettings;
        use crate::knowledge::repository::RepositoryKnowledgeRegistry;
        let tmp = tempfile::tempdir().unwrap();
        let registry = RepositoryKnowledgeRegistry::from_settings_in(
            &RepositoryKnowledgeSettings::enabled(),
            tmp.path().join("config"),
        )
        .unwrap();
        let repo = tmp.path().join("repo");
        let other = tmp.path().join("other");
        for dir in [&repo, &other] {
            std::fs::create_dir_all(dir.join(".git")).unwrap();
        }
        let usual = tokio::time::Instant::now() + DELIVERY_TIMEOUT;
        assert_eq!(
            orientation_deadline(&registry, Some(&repo), usual),
            usual,
            "warm index"
        );

        // Held open by the guard, so the check cannot race a finishing warm-up.
        let guard = registry.track_warming(&repo).expect("resolvable checkout");
        let extended = orientation_deadline(&registry, Some(&repo), usual);
        assert!(extended > usual + Duration::from_secs(5), "warming");
        assert_eq!(
            orientation_deadline(&registry, Some(&other), usual),
            usual,
            "another checkout's warm-up never delays this one"
        );
        drop(guard);
        assert_eq!(
            orientation_deadline(&registry, Some(&repo), usual),
            usual,
            "finished"
        );
    }

    async fn session_system(
        config: &KernelContext,
        session_id: &str,
    ) -> Vec<querymt::params::SystemPrompt> {
        let stored = config
            .provider
            .history_store()
            .get_session_llm_config(session_id)
            .await
            .unwrap()
            .unwrap();
        stored
            .params
            .as_ref()
            .and_then(|p| p.get("system"))
            .and_then(|s| s.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| serde_json::from_value(i.clone()).ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    async fn config_with(
        tools_excluded: bool,
        enabled: bool,
    ) -> (KernelContext, tempfile::TempDir) {
        use crate::agent::agent_config_builder::AgentConfigBuilder;
        use crate::config::RepositoryKnowledgeSettings;
        let (plugins, dir) = crate::test_utils::helpers::empty_plugin_registry().unwrap();
        let storage = std::sync::Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap(),
        );
        let llm = querymt::LLMParams::new()
            .provider("mock")
            .model("mock-model")
            .system("base one")
            .system("base two");
        let mut builder = AgentConfigBuilder::new(std::sync::Arc::new(plugins), storage, llm);
        if enabled {
            builder =
                builder.with_repository_knowledge(crate::knowledge::host::registry_from_settings(
                    &RepositoryKnowledgeSettings::enabled(),
                ));
        }
        let mut config = builder.build();
        if tools_excluded {
            config
                .tool_config
                .deny
                .insert(crate::config::ToolRef::builtin("repo_knowledge_get"));
        }
        (config, dir)
    }

    #[tokio::test]
    async fn policy_is_attached_once_after_an_unchanged_prefix() {
        let (config, _dir) = config_with(false, true).await;
        let session = config
            .provider
            .create_session(None, None, &config.execution_config_snapshot())
            .await
            .unwrap();
        let id = session.session().public_id.clone();
        let before = session_system(&config, &id).await;
        assert_eq!(before.len(), 2);

        attach_policy(&config, &id).await;
        let after = session_system(&config, &id).await;
        assert_eq!(after.len(), 3);
        assert_eq!(&after[..2], &before[..], "existing prefix is unchanged");
        assert_eq!(
            after[2].text(),
            crate::knowledge::repository::policy::RETRIEVAL_POLICY
        );

        // Repeating (e.g. a second creation path) never accumulates parts.
        attach_policy(&config, &id).await;
        assert_eq!(session_system(&config, &id).await, after);
    }

    #[tokio::test]
    async fn no_policy_when_disabled_or_retrieval_tools_are_excluded() {
        for (excluded, enabled) in [(false, false), (true, true)] {
            let (config, _dir) = config_with(excluded, enabled).await;
            let session = config
                .provider
                .create_session(None, None, &config.execution_config_snapshot())
                .await
                .unwrap();
            let id = session.session().public_id.clone();
            let before = session_system(&config, &id).await;
            attach_policy(&config, &id).await;
            assert_eq!(
                session_system(&config, &id).await,
                before,
                "excluded={excluded} enabled={enabled}: system prompt must be untouched"
            );
        }
    }

    /// Scenario "Tools are excluded": the configuration mismatch is reported
    /// to the host log, and only when the feature is enabled.
    #[tokio::test]
    async fn excluded_retrieval_tools_are_reported_as_a_configuration_mismatch() {
        #[derive(Clone, Default)]
        struct Captured(std::sync::Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Captured {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let logs = |excluded: bool, enabled: bool| async move {
            let captured = Captured::default();
            let writer = captured.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(move || writer.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::WARN)
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);
            let (config, _dir) = config_with(excluded, enabled).await;
            let session = config
                .provider
                .create_session(None, None, &config.execution_config_snapshot())
                .await
                .unwrap();
            attach_policy(&config, &session.session().public_id).await;
            String::from_utf8(captured.0.lock().unwrap().clone()).unwrap()
        };
        let mismatch = "repo_knowledge_query/get are not usable";
        let excluded = logs(true, true).await;
        assert!(excluded.contains(mismatch), "{excluded}");
        assert!(!logs(false, true).await.contains(mismatch), "usable tools");
        assert!(
            !logs(false, false).await.contains(mismatch),
            "feature disabled"
        );
    }

    // ── Several agents over one runtime (delegate-repository-knowledge) ─────

    /// An agent over `registry` whose tools are restricted to `allow`, counted
    /// in the runtime-wide retrieval marker `marker`.
    async fn agent_over(
        registry: &std::sync::Arc<crate::knowledge::repository::RepositoryKnowledgeRegistry>,
        marker: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
        allow: &[&str],
    ) -> (KernelContext, tempfile::TempDir) {
        use crate::agent::agent_config_builder::AgentConfigBuilder;
        let (plugins, dir) = crate::test_utils::helpers::empty_plugin_registry().unwrap();
        let storage = std::sync::Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap(),
        );
        let llm = querymt::LLMParams::new()
            .provider("mock")
            .model("mock-model")
            .system("base one");
        let config = AgentConfigBuilder::new(std::sync::Arc::new(plugins), storage, llm)
            .with_repository_knowledge(Some(registry.clone()))
            .with_repository_retrieval_marker(marker.clone())
            .with_allowed_tools(
                allow
                    .iter()
                    .map(|name| name.parse::<crate::config::ToolSpec>().unwrap())
                    .collect::<Vec<_>>(),
            )
            .build();
        (config, dir)
    }

    fn shared_registry() -> (
        std::sync::Arc<crate::knowledge::repository::RepositoryKnowledgeRegistry>,
        tempfile::TempDir,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let registry = crate::knowledge::repository::RepositoryKnowledgeRegistry::from_settings_in(
            &crate::config::RepositoryKnowledgeSettings::enabled(),
            tmp.path().join("config"),
        )
        .unwrap();
        (registry, tmp)
    }

    async fn new_session_id(config: &KernelContext) -> String {
        config
            .provider
            .create_session(None, None, &config.execution_config_snapshot())
            .await
            .unwrap()
            .session()
            .public_id
            .clone()
    }

    fn policy_count(system: &[querymt::params::SystemPrompt]) -> usize {
        system
            .iter()
            .filter(|part| part.text() == crate::knowledge::repository::policy::RETRIEVAL_POLICY)
            .count()
    }

    #[tokio::test]
    async fn delegate_with_retrieval_tools_receives_guidance_when_the_root_does_not() {
        let (registry, _tmp) = shared_registry();
        let marker = Default::default();
        let (root, _d1) = agent_over(&registry, &marker, &["read_tool"]).await;
        let (explorer, _d2) = agent_over(
            &registry,
            &marker,
            &["read_tool", "repo_knowledge_query", "repo_knowledge_get"],
        )
        .await;

        let explorer_id = new_session_id(&explorer).await;
        attach_policy(&explorer, &explorer_id).await;
        assert_eq!(
            policy_count(&session_system(&explorer, &explorer_id).await),
            1
        );

        let root_id = new_session_id(&root).await;
        attach_policy(&root, &root_id).await;
        assert_eq!(policy_count(&session_system(&root, &root_id).await), 0);
    }

    #[tokio::test]
    async fn delegate_without_the_fetch_tool_receives_no_guidance() {
        let (registry, _tmp) = shared_registry();
        let marker = Default::default();
        let (explorer, _d) =
            agent_over(&registry, &marker, &["read_tool", "repo_knowledge_query"]).await;
        let id = new_session_id(&explorer).await;
        attach_policy(&explorer, &id).await;
        assert_eq!(policy_count(&session_system(&explorer, &id).await), 0);
    }

    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    const MISMATCH: &str = "repo_knowledge_query/get are not usable";

    /// The warnings logged while `config` attaches the policy to a new session.
    async fn warnings_of_root_session(config: &KernelContext) -> String {
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let id = new_session_id(config).await;
        attach_policy(config, &id).await;
        String::from_utf8(captured.0.lock().unwrap().clone()).unwrap()
    }

    #[tokio::test]
    async fn root_without_retrieval_tools_is_not_reported_when_a_delegate_has_them() {
        let (registry, _tmp) = shared_registry();
        let marker = Default::default();
        let (root, _d1) = agent_over(&registry, &marker, &["read_tool"]).await;
        let (_explorer, _d2) = agent_over(
            &registry,
            &marker,
            &["repo_knowledge_query", "repo_knowledge_get"],
        )
        .await;
        let logs = warnings_of_root_session(&root).await;
        assert!(!logs.contains(MISMATCH), "{logs}");
    }

    #[tokio::test]
    async fn runtime_where_no_agent_has_retrieval_tools_is_reported() {
        let (registry, _tmp) = shared_registry();
        let marker = Default::default();
        let (root, _d1) = agent_over(&registry, &marker, &["read_tool"]).await;
        let (_coder, _d2) = agent_over(&registry, &marker, &["read_tool", "edit"]).await;
        let logs = warnings_of_root_session(&root).await;
        assert!(logs.contains(MISMATCH), "{logs}");
    }
}
