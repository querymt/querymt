//! Accepting a delegated result retires its worktree when
//! `after_accept = "remove"` (task 7.10, the check of the owner route).
//!
//! `accept_delegation_result` needs the session layer to stop the worktree's
//! session. A runtime that cannot reach it answers "this runtime cannot stop
//! the worktree's session". Each test builds the production composition
//! (`Agent::builder()`), lets a delegate write a file in an isolated
//! worktree, and then has a model call the tool in a turn of the runtime
//! under test, so the tool runs with the context the kernel builds. The
//! worktree must be gone and the reply must not carry that line.
//!
//! A profile runtime is built by `Agent::builder_from_config(..).build()`
//! (`profiles.rs`), the same route as the root, so it has no test of its own.

use crate::acp::protocol::{ContentBlock, NewSessionRequest, PromptRequest, TextContent};
use crate::api::{Agent, AgentInfra};
use crate::elicitation::ElicitationResponse;
use crate::events::AgentEventKind;
use crate::send_agent::SendAgent as _;
use crate::test_utils::{
    MockChatResponse, MockLlmProvider, SharedLlmProvider, TestProviderFactory,
    mock_plugin_registry_in, mock_querymt_tool_call,
};
use querymt_agent_core::config::workspace::AfterAccept;
use querymt_agent_kernel::session::StorageBackend as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the scripted model does, and what it saw.
#[derive(Default)]
struct Script {
    /// `false`: the root delegates and the delegate writes a file. `true`:
    /// the next request calls `accept_delegation_result`.
    accept: bool,
    root_requests: usize,
    delegate_requests: usize,
    accept_calls: usize,
    /// The delegation id and the result commit of the acceptance hint in a
    /// completion message.
    hint: Option<(String, String)>,
    /// The request that follows the acceptance call, with its tool result.
    reply: Option<String>,
}

/// The value after `marker` up to the next quote.
fn value_after(text: &str, marker: &str) -> Option<String> {
    let start = text.find(marker)? + marker.len();
    Some(text[start..].split('"').next()?.to_string())
}

struct Scene {
    agent: Agent,
    /// The root session that delegated (only it may accept the result).
    session: String,
    script: Arc<Mutex<Script>>,
    repo: tempfile::TempDir,
    checkout: PathBuf,
    _plugins: tempfile::TempDir,
    _storage_root: tempfile::TempDir,
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?}");
}

/// Allows every permission asked once.
fn approve_everything(agent: &Agent) -> tokio::task::JoinHandle<()> {
    let handle = agent.inner().clone();
    let mut events = handle.subscribe_events();
    tokio::spawn(async move {
        while let Ok(envelope) = events.recv().await {
            if let AgentEventKind::PermissionRequested { permission_id, .. } = envelope.kind() {
                let _ = querymt_agent_kernel::elicitation::resolve_elicitation_from_connection(
                    &handle,
                    None,
                    permission_id,
                    "conn",
                    ElicitationResponse::permission_selected("allow_once"),
                )
                .await;
            }
        }
    })
}

/// A root with a managed workspace (`after_accept = "remove"`) and a delegate
/// `coder` in an isolated worktree, after one delegation of the root that
/// wrote `coder.txt` there.
async fn scene() -> Scene {
    let repo = querymt_agent_services::worktree::test_support::init_repo();
    let files = [("README.md", "hello\n")];
    querymt_agent_services::worktree::test_support::commit_files(repo.path(), "initial", &files);
    querymt_agent_services::worktree::test_support::materialize(repo.path(), &files);
    git(repo.path(), &["reset", "-q"]);

    let script: Arc<Mutex<Script>> = Arc::default();
    let record = script.clone();
    let mut mock = MockLlmProvider::new();
    mock.expect_chat_with_tools()
        .returning(move |messages, tools| {
            let text = messages
                .iter()
                .flat_map(|message| message.portable_input_parts())
                .map(|part| match part {
                    querymt::chat::ChatInputPart::Text { text } => text,
                    other => format!("{other:?}"),
                })
                .collect::<Vec<_>>()
                .join("\n");
            let is_root = tools
                .unwrap_or_default()
                .iter()
                .any(|tool| tool.function.name == "delegate");
            let mut script = record.lock().unwrap();
            if let (Some(id), Some(commit)) = (
                value_after(&text, "delegation_id=\""),
                value_after(&text, "result_commit=\""),
            ) {
                script.hint = Some((id, commit));
            }
            let response = if script.accept {
                if script.accept_calls == 0 {
                    script.accept_calls += 1;
                    let (id, commit) = script.hint.clone().expect("the completion carried a hint");
                    MockChatResponse::with_tools(
                        "accepting",
                        vec![mock_querymt_tool_call(
                            "call-accept",
                            "accept_delegation_result",
                            &serde_json::json!({"delegation_id": id, "result_commit": commit})
                                .to_string(),
                        )],
                    )
                } else {
                    script.reply.get_or_insert(text);
                    MockChatResponse::text_only("done")
                }
            } else if is_root {
                script.root_requests += 1;
                if script.root_requests == 1 {
                    MockChatResponse::with_tools(
                        "delegating",
                        vec![mock_querymt_tool_call(
                            "call-delegate",
                            "delegate",
                            r#"{"target_agent_id":"coder","objective":"write coder.txt"}"#,
                        )],
                    )
                } else {
                    MockChatResponse::text_only("done")
                }
            } else {
                script.delegate_requests += 1;
                if script.delegate_requests == 1 {
                    MockChatResponse::with_tools(
                        "writing",
                        vec![mock_querymt_tool_call(
                            "call-write",
                            "write_file",
                            r#"{"path":"coder.txt","content":"A"}"#,
                        )],
                    )
                } else {
                    MockChatResponse::text_only("done")
                }
            };
            Ok(response.into())
        });
    mock.expect_chat()
        .returning(|_| Ok(MockChatResponse::text_only("done").into()));
    mock.expect_tools().return_const(None).times(0..);
    let plugins = tempfile::tempdir().unwrap();
    let registry = mock_plugin_registry_in(
        plugins.path(),
        Arc::new(TestProviderFactory::new(SharedLlmProvider::new(
            mock,
            vec![],
        ))),
    )
    .unwrap();
    let storage = Arc::new(
        crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .unwrap(),
    );
    let storage_root = tempfile::tempdir().unwrap();
    let service = Arc::new(
        querymt_agent_services::worktree::WorkspaceService::new(
            Arc::new(querymt_agent_services::worktree::GixRepoOps::new()),
            storage
                .workspace_repository()
                .expect("sqlite storage exposes a workspace repository"),
            storage_root.path(),
        )
        .with_after_accept(AfterAccept::Remove),
    );
    let agent = Agent::builder()
        .provider("mock", "mock-model")
        .cwd(repo.path())
        .tools(["delegate", "accept_delegation_result"])
        .workspace_service(service.clone())
        .delegate("coder", |member| {
            member
                .provider("mock", "mock-model")
                .tools(["write_file", "accept_delegation_result"])
                .isolation(crate::worktree::DelegationIsolation::Isolated)
        })
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await
        .unwrap();
    let _approvals = approve_everything(&agent);

    // The first delegation: the root delegates, the delegate writes a file
    // in its own worktree.
    let root = agent.inner().clone();
    let session = prompt(&root, None, repo.path(), "delegate it").await;
    let (delegation_id, _) = script
        .lock()
        .unwrap()
        .hint
        .clone()
        .expect("the root was told how to accept the result");
    let record = service
        .registry()
        .get_workspace_by_delegation(&delegation_id)
        .await
        .unwrap()
        .expect("the delegation has a worktree");
    assert!(record.checkout_path.exists(), "the worktree exists");
    Scene {
        agent,
        session,
        script,
        repo,
        checkout: record.checkout_path.clone(),
        _plugins: plugins,
        _storage_root: storage_root,
    }
}

/// One turn of `session` of `runtime` (a new session in `cwd` when `None`);
/// returns the session id.
async fn prompt(
    runtime: &Arc<crate::agent::AgentRuntime>,
    session: Option<&str>,
    cwd: &std::path::Path,
    text: &str,
) -> String {
    let session = match session {
        Some(session) => session.to_string(),
        None => runtime
            .new_session(NewSessionRequest::new(cwd.to_path_buf()))
            .await
            .unwrap()
            .session_id
            .to_string(),
    };
    tokio::time::timeout(
        Duration::from_secs(60),
        runtime.prompt(PromptRequest::new(
            session.clone(),
            vec![ContentBlock::Text(TextContent::new(text))],
        )),
    )
    .await
    .expect("the turn ends")
    .expect("the turn succeeds");
    session
}

/// A root runtime reaches its session layer: the root session that delegated
/// accepts the result in a turn, the worktree is retired and the reply has
/// no line that says the runtime cannot stop the worktree's session.
#[tokio::test]
async fn accept_retires_the_worktree_in_a_root() {
    let scene = scene().await;
    let root = scene.agent.inner().clone();
    scene.script.lock().unwrap().accept = true;

    prompt(&root, Some(&scene.session), scene.repo.path(), "accept it").await;

    let reply = scene
        .script
        .lock()
        .unwrap()
        .reply
        .clone()
        .expect("the model saw the tool's reply");
    assert!(
        !reply.contains("cannot stop the worktree's session"),
        "{reply}"
    );
    assert!(reply.contains("The worktree was removed"), "{reply}");
    assert!(!scene.checkout.exists(), "the checkout is removed");
    root.shutdown().await;
}

/// Tools look up the service the worktree extension registered, for a root
/// and for a member, the placement provider is present for both, and the
/// owner a tool reaches is the runtime itself, for a root once started and
/// for a member once built. (Task 7.10 pinned the looked-up service against
/// the configuration's field with `Arc::ptr_eq`; task 8.11 part 3 removed the
/// field, and with it that half of the test, by the user's answer A on
/// deviations.md DEV-169 (5).)
#[tokio::test]
async fn tools_look_up_the_configurations_service_and_their_own_runtime_as_owner() {
    use querymt_agent_kernel::extension::scripted_commands_tests::tool_state_for_tests;
    use querymt_agent_services::worktree::{OwnerHostSlot, WorkspaceService};
    let scene = scene().await;
    let root = scene.agent.inner().clone();
    let member = scene
        .agent
        .delegate("coder")
        .expect("the delegate is built");
    for runtime in [&root, &member] {
        let ports = runtime.extension_turn_ports();
        tool_state_for_tests(&ports)
            .get::<Arc<WorkspaceService>>()
            .expect("the worktree extension registered the service");
        assert!(
            runtime.ports().session_placement().is_some(),
            "the placement provider is present"
        );
        let host = tool_state_for_tests(&ports)
            .get::<Arc<OwnerHostSlot>>()
            .expect("the worktree extension registered its owner slot")
            .host()
            .expect("the slot is filled");
        assert_eq!(
            Arc::as_ptr(&host).cast::<()>(),
            Arc::as_ptr(runtime).cast::<()>(),
            "the owner is the runtime itself"
        );
    }
    root.shutdown().await;
}
