//! `[agent.vars]` at session creation: what the stored system prompt holds.

use super::member::{
    DelegateBuildParams, MemberBuildSpec, MemberContext, available_local_tool_names,
    build_local_member,
};
use querymt::LLMParams;
use querymt_agent_runtime::agent::LocalAgentHandle;
use querymt_agent_runtime::agent::agent_config_builder::AgentConfigBuilder;
use querymt_agent_runtime::config::{Config, ConfigSource, SingleAgentConfig, load_config};
use querymt_agent_runtime::session::sqlite_storage::SqliteStorage;
use querymt_agent_runtime::template::TemplateVars;
use querymt_agent_runtime::test_utils::warn_capture::WarnEvents;
use querymt_agent_runtime::test_utils::{MockLlmProvider, SharedLlmProvider, TestProviderFactory};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The rendered system prompt parts stored for a new session of `handle`.
pub(crate) async fn new_session_system(
    handle: &LocalAgentHandle,
    cwd: Option<PathBuf>,
) -> Vec<String> {
    let provider = &handle.config.provider;
    let session = provider
        .create_session(cwd, None, &Default::default())
        .await
        .expect("session is created");
    let stored = provider
        .history_store()
        .get_session_llm_config(&session.session().public_id)
        .await
        .expect("config lookup")
        .expect("session has an LLM config");
    let params: LLMParams =
        serde_json::from_value(stored.params.expect("stored params")).expect("params parse");
    params
        .system
        .iter()
        .map(|part| part.text().to_string())
        .collect()
}

struct Fixture {
    registry: Arc<querymt::plugin::host::PluginRegistry>,
    storage: Arc<SqliteStorage>,
    _dir: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    let factory = Arc::new(TestProviderFactory::new(SharedLlmProvider::new(
        MockLlmProvider::new(),
        vec![],
    )));
    let (registry, dir) =
        querymt_agent_runtime::test_utils::mock_plugin_registry(factory).expect("registry");
    Fixture {
        registry: Arc::new(registry),
        storage: Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap()),
        _dir: dir,
    }
}

impl Fixture {
    /// A root agent the way `Agent::from_config` wires it: the config's vars
    /// and the config folder.
    fn root(&self, config: &SingleAgentConfig) -> Arc<LocalAgentHandle> {
        let mut llm = LLMParams::new().provider("mock").model("mock-model");
        for part in &config.agent.system {
            llm = llm.system(part.resolved().expect("resolved prompt"));
        }
        let vars = TemplateVars::new(
            config.agent.vars.clone(),
            config.agent.hooks.base_dir.clone(),
        )
        .expect("vars are valid");
        let built = AgentConfigBuilder::new(self.registry.clone(), self.storage.clone(), llm)
            .with_agent_id("root")
            .with_template_vars(vars)
            .build();
        Arc::new(LocalAgentHandle::from_config(Arc::new(built)))
    }

    /// The configured delegate `id`, lowered and built as a roster does.
    fn delegate(&self, config: &SingleAgentConfig, id: &str) -> Arc<LocalAgentHandle> {
        let delegate = config
            .delegates
            .iter()
            .find(|d| d.id == id)
            .expect("delegate exists")
            .clone();
        let mut spec =
            MemberBuildSpec::from_delegate_config(delegate, &[], &available_local_tool_names())
                .expect("delegate lowers");
        spec.llm_config = Some(
            spec.llm_config
                .take()
                .expect("llm config")
                .provider("mock")
                .model("mock-model"),
        );
        spec.template_vars = spec
            .template_vars
            .clone()
            .with_profile_dir(config.agent.hooks.base_dir.clone());
        let ctx = MemberContext::new(
            DelegateBuildParams::for_tests(self.registry.clone()),
            Default::default(),
            self.storage.clone(),
            Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
        );
        build_local_member(&spec, &ctx).expect("delegate builds")
    }
}

async fn load_single(source: impl Into<ConfigSource>) -> Box<SingleAgentConfig> {
    match load_config(source).await.expect("config loads") {
        Config::Single(single) => single,
        Config::Multi(_) => panic!("expected a single agent"),
    }
}

fn write_profile(dir: &Path, toml: &str) -> PathBuf {
    let path = dir.join("coder.toml");
    std::fs::write(&path, toml).unwrap();
    path
}

const HEAD: &str = "[agent]\nprovider = \"mock\"\nmodel = \"mock-model\"\n";

#[tokio::test]
async fn relative_file_path_is_read_next_to_the_profile() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("prompts")).unwrap();
    std::fs::write(dir.path().join("prompts/conventions.md"), "Use tabs.\n").unwrap();
    let profile = write_profile(
        dir.path(),
        &format!(
            "{HEAD}system = \"Rules: {{{{ vars.conventions }}}}\"\n\
             [agent.vars]\nconventions = {{ file = \"prompts/conventions.md\" }}\n"
        ),
    );
    let config = load_single(profile).await;
    let fx = fixture().await;
    // Another working directory must not matter.
    let elsewhere = tempfile::tempdir().unwrap();
    let system = new_session_system(&fx.root(&config), Some(elsewhere.path().to_path_buf())).await;
    assert_eq!(system, ["Rules: Use tabs."]);
}

#[tokio::test]
async fn environment_var_is_read_at_session_creation() {
    let name = "QMT_TEST_TEMPLATE_VARS_JIRA_AT_CREATION";
    assert!(std::env::var(name).is_err());
    let config = load_single(ConfigSource::Toml(format!(
        "{HEAD}system = \"Jira: {{{{ vars.jira }}}}\"\n[agent.vars]\njira = {{ env = \"{name}\" }}\n"
    )))
    .await;
    let fx = fixture().await;
    let root = fx.root(&config);
    // SAFETY: nextest runs each test in its own process.
    unsafe { std::env::set_var(name, "ALPHA") };
    assert_eq!(new_session_system(&root, None).await, ["Jira: ALPHA"]);
    // A new session reads again; the first one's prompt stays as stored.
    unsafe { std::env::set_var(name, "BETA") };
    assert_eq!(new_session_system(&root, None).await, ["Jira: BETA"]);
}

#[cfg(unix)]
#[tokio::test]
async fn failing_command_falls_back_through_the_default_filter() {
    let warnings = WarnEvents::default();
    let _guard = warnings.install();
    let config = load_single(ConfigSource::Toml(format!(
        "{HEAD}system = \"Branch: {{{{ vars.branch | default('none') }}}}\"\n\
         [agent.vars]\nbranch = {{ command = \"exit 3\" }}\n"
    )))
    .await;
    let fx = fixture().await;
    let system = new_session_system(&fx.root(&config), None).await;
    assert_eq!(system, ["Branch: none"]);
    assert!(
        warnings.warned_about_var("branch"),
        "{:?}",
        warnings.events()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn timed_out_command_does_not_block_the_session() {
    let config = load_single(ConfigSource::Toml(format!(
        "{HEAD}system = \"Slow: {{{{ vars.slow | default('none') }}}}\"\n\
         [agent.vars]\nslow = {{ command = \"sleep 30\", timeout_sec = 1 }}\n"
    )))
    .await;
    let fx = fixture().await;
    let root = fx.root(&config);
    let started = Instant::now();
    let system = new_session_system(&root, None).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(system, ["Slow: none"]);
}

const DELEGATING: &str = "[[delegates]]\nid = \"coder\"\nprovider = \"mock\"\nmodel = \"mock-model\"\n\
                          system = \"Team: {{ vars.team }}\"\n";

#[tokio::test]
async fn delegate_sees_agent_vars() {
    let config = load_single(ConfigSource::Toml(format!(
        "{HEAD}[agent.vars]\nteam = \"platform\"\n{DELEGATING}"
    )))
    .await;
    let fx = fixture().await;
    let system = new_session_system(&fx.delegate(&config, "coder"), None).await;
    assert_eq!(system, ["Team: platform"]);
}

#[tokio::test]
async fn delegate_var_overrides_agent_var() {
    let config = load_single(ConfigSource::Toml(format!(
        "{HEAD}system = \"Team: {{{{ vars.team }}}}\"\n[agent.vars]\nteam = \"platform\"\n\
         {DELEGATING}[delegates.vars]\nteam = \"tools\"\n"
    )))
    .await;
    let fx = fixture().await;
    let delegate = new_session_system(&fx.delegate(&config, "coder"), None).await;
    assert_eq!(delegate, ["Team: tools"]);
    let root = new_session_system(&fx.root(&config), None).await;
    assert_eq!(root, ["Team: platform"]);
}
