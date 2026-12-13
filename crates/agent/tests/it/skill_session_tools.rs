//! The session-bound `skill` tool and the skill problem notice, through a
//! real handle that takes prompts. Moved from the kernel's
//! `agent/execution/transitions.rs` with the skills extension (task 7.4a):
//! the tests need the real skills code and a turn. A prompt makes one model
//! request, which is what the kernel tests drove directly; the catalog is
//! installed by the skills extension's factory.

use querymt::LLMParams;
use querymt_agent_core::events::{AgentEventKind, EventEnvelope, SkillProblemInfo};
use querymt_agent_runtime::acp::protocol::{
    ContentBlock, NewSessionRequest, PromptRequest, TextContent,
};
use querymt_agent_runtime::agent::LocalAgentHandle;
use querymt_agent_runtime::agent::agent_config_builder::AgentConfigBuilder;
use querymt_agent_runtime::send_agent::SendAgent;
use querymt_agent_runtime::skills::extension::{SkillsSetup, factory as skills_factory};
use querymt_agent_runtime::skills::{SkillCatalog, SkillPermissions, SkillRegistry, SkillSource};
use querymt_agent_runtime::test_utils::{
    MockChatResponse, MockLlmProvider, SharedLlmProvider, TestProviderFactory, mock_plugin_registry,
};
use std::sync::Arc;
use tokio::sync::{Mutex, broadcast};

/// Which catalog the agent has.
enum Catalog {
    /// None: no skills extension.
    None,
    /// An empty one.
    Empty,
    /// One that reads the folder the session works in.
    ReadsSessionFolder,
}

/// A handle over a mock provider that answers every request with text.
struct Run {
    handle: LocalAgentHandle,
    session: String,
    events: broadcast::Receiver<Arc<EventEnvelope>>,
    folder: tempfile::TempDir,
    _plugin_dir: tempfile::TempDir,
}

impl Run {
    async fn new(catalog: Catalog) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let provider = Arc::new(Mutex::new(MockLlmProvider::new()));
        {
            let mut mock = provider.lock().await;
            mock.expect_chat_with_tools()
                .times(0..)
                .returning(|_, _| Ok(MockChatResponse::text_only("ok").into()));
            mock.expect_chat()
                .times(0..)
                .returning(|_| Ok(MockChatResponse::text_only("ok").into()));
        }
        let shared = SharedLlmProvider {
            inner: provider,
            tools: vec![].into_boxed_slice(),
        };
        let factory = Arc::new(TestProviderFactory::new(shared));
        let (plugin_registry, plugin_dir) = mock_plugin_registry(factory).expect("plugin registry");
        let storage = Arc::new(
            querymt_agent_runtime::session::sqlite_storage::SqliteStorage::connect(
                ":memory:".into(),
            )
            .await
            .expect("create sqlite storage"),
        );
        let config = Arc::new(
            AgentConfigBuilder::new(
                Arc::new(plugin_registry),
                storage,
                LLMParams::new().provider("mock").model("mock-model"),
            )
            .build(),
        );
        let sources = match catalog {
            Catalog::None => None,
            Catalog::Empty => Some(vec![]),
            Catalog::ReadsSessionFolder => {
                Some(vec![SkillSource::Configured(folder.path().to_path_buf())])
            }
        };
        let extensions = sources
            .map(|sources| {
                let catalog = Arc::new(SkillCatalog::from_parts(
                    SkillRegistry::new(),
                    Arc::new(SkillPermissions::default()),
                    sources,
                    false,
                    folder.path().to_path_buf(),
                ));
                vec![skills_factory(SkillsSetup::with_catalog(catalog))]
            })
            .unwrap_or_default();
        let events = config.subscribe_events();
        let handle = LocalAgentHandle::from_config_with(config, extensions);
        let session = handle
            .new_session(NewSessionRequest::new(folder.path().to_path_buf()))
            .await
            .unwrap()
            .session_id
            .to_string();
        Self {
            handle,
            session,
            events,
            folder,
            _plugin_dir: plugin_dir,
        }
    }

    async fn prompt(&self) {
        self.handle
            .prompt(PromptRequest::new(
                self.session.clone(),
                vec![ContentBlock::Text(TextContent::new("hello"))],
            ))
            .await
            .unwrap();
    }

    /// A skill definition without a description: an `invalid_definition`.
    fn add_malformed(&self, name: &str) {
        let dir = self.folder.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\n---\nBody\n"),
        )
        .unwrap();
    }

    fn remove(&self, name: &str) {
        std::fs::remove_dir_all(self.folder.path().join(name)).unwrap();
    }

    /// Prepare one model request and return the skill problem lists
    /// announced while doing so.
    async fn request(&mut self) -> Vec<Vec<SkillProblemInfo>> {
        self.prompt().await;
        let mut announced = Vec::new();
        // Delivery through the fanout is asynchronous: collect until the
        // stream stays quiet.
        let quiet = std::time::Duration::from_millis(150);
        while let Ok(Ok(event)) = tokio::time::timeout(quiet, self.events.recv()).await {
            if let AgentEventKind::SkillProblemsChanged { problems } = event.kind() {
                announced.push(problems.clone());
            }
        }
        announced
    }

    /// The tools of the first `ToolsAvailable` event the run emits.
    async fn tools_event(&mut self) -> Vec<querymt::chat::Tool> {
        self.prompt().await;
        let deadline = std::time::Duration::from_secs(2);
        while let Ok(Ok(event)) = tokio::time::timeout(deadline, self.events.recv()).await {
            if let AgentEventKind::ToolsAvailable { tools, .. } = event.kind() {
                return tools.clone();
            }
        }
        panic!("no ToolsAvailable event emitted");
    }
}

/// Task 2.3: the session-bound `skill` tool reaches `ToolsAvailable`
/// for an agent with a catalog, but never the agent-level registry; an
/// agent without a catalog is unchanged.
#[tokio::test]
async fn tools_available_includes_session_skill_tool_only_with_a_catalog() {
    // No catalog: unchanged, no skill tool.
    let mut without = Run::new(Catalog::None).await;
    let tools = without.tools_event().await;
    assert!(!tools.iter().any(|t| t.function.name == "skill"));

    // Catalog: session tool is offered, agent registry still lacks it.
    let mut with = Run::new(Catalog::Empty).await;
    let tools = with.tools_event().await;
    assert!(tools.iter().any(|t| t.function.name == "skill"));
    assert!(with.handle.tool_registry().find("skill").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn problems_are_announced_on_the_first_model_request() {
    let mut run = Run::new(Catalog::ReadsSessionFolder).await;
    std::os::unix::fs::symlink(
        run.folder.path().join("missing"),
        run.folder.path().join("dangling"),
    )
    .unwrap();

    let announced = run.request().await;

    assert_eq!(announced.len(), 1, "{announced:?}");
    assert_eq!(announced[0].len(), 1);
    assert_eq!(announced[0][0].kind, "broken_link");
    assert!(announced[0][0].path.ends_with("dangling"));
}

#[tokio::test]
async fn unchanged_problems_are_not_announced_again() {
    let mut run = Run::new(Catalog::ReadsSessionFolder).await;
    run.add_malformed("bad");

    assert_eq!(run.request().await.len(), 1);
    assert!(run.request().await.is_empty());
    assert!(run.request().await.is_empty());
}

#[tokio::test]
async fn changed_problems_are_announced_again() {
    let mut run = Run::new(Catalog::ReadsSessionFolder).await;
    run.add_malformed("first");
    assert_eq!(run.request().await.len(), 1);

    run.add_malformed("second");
    let announced = run.request().await;

    assert_eq!(announced.len(), 1, "{announced:?}");
    assert_eq!(announced[0].len(), 2);
    assert!(announced[0].iter().any(|p| p.path.contains("first")));
    assert!(announced[0].iter().any(|p| p.path.contains("second")));
}

#[tokio::test]
async fn resolved_problems_are_announced_with_an_empty_list() {
    let mut run = Run::new(Catalog::ReadsSessionFolder).await;
    run.add_malformed("bad");
    assert_eq!(run.request().await.len(), 1);

    run.remove("bad");
    let announced = run.request().await;

    assert_eq!(announced, vec![Vec::new()]);
    assert!(
        run.request().await.is_empty(),
        "the empty list is announced once"
    );
}

#[tokio::test]
async fn session_without_problems_receives_no_skill_notice() {
    let mut run = Run::new(Catalog::ReadsSessionFolder).await;
    let dir = run.folder.path().join("fine");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: fine\ndescription: A fine skill\n---\nBody\n",
    )
    .unwrap();

    assert!(run.request().await.is_empty());
    assert!(run.request().await.is_empty());
}
