//! A real command hook at each of the fifteen hook stages, through an agent
//! that has the production composition (`Agent::builder()`: what
//! `crate::local_handle` installs plus the hooks extension, listed the way the
//! builder lists it). Each test asserts what the kernel did with the hook's
//! answer: what the model was sent, whether a tool ran, whether a prompt was
//! refused. The engine's own contract (matchers, wire format, timeouts) is
//! tested with the engine.
//!
//! `pre_compaction` and `post_compaction` are covered by the handoff tests of
//! `handle/worktree_ops_ext.rs` (`hook_supplies_a_handoff_summary`,
//! `post_compaction_hook_appends_to_a_handoff_summary`), which run a real
//! command hook through a handle with the same composition.

use crate::api::{Agent, AgentInfra};
use crate::config::{
    HookCommandConfig, HookHandlerConfig, HooksConfig, MatcherGroupConfig, Permissions,
};
use crate::test_utils::{
    MockChatResponse, MockLlmProvider, SharedLlmProvider, TestProviderFactory,
    mock_plugin_registry_in, mock_querymt_tool_call,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The text of every request the model was sent, in order.
type Requests = Arc<Mutex<Vec<String>>>;

/// The model's answer to request number `index` (from 0), given its messages.
pub(super) type Script<R = MockChatResponse> = dyn Fn(usize, &[querymt::chat::ChatMessage]) -> Result<R, querymt::error::LLMError>
    + Send
    + Sync;

fn flatten(messages: &[querymt::chat::ChatMessage]) -> String {
    messages
        .iter()
        .flat_map(|message| message.portable_input_parts())
        .map(|part| match part {
            querymt::chat::ChatInputPart::Text { text } => text,
            other => format!("{other:?}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One matcher group running `command`.
pub(super) fn group(command: String) -> Vec<MatcherGroupConfig> {
    vec![MatcherGroupConfig {
        matcher: None,
        hooks: vec![HookHandlerConfig::Command(HookCommandConfig {
            command,
            timeout_sec: Some(10),
            ..HookCommandConfig::default()
        })],
    }]
}

/// A hook that records its stdin as `<name>.json` under `dir` and prints
/// `output` (no single quote in it).
pub(super) fn recording(dir: &Path, name: &str, output: &str) -> Vec<MatcherGroupConfig> {
    group(format!(
        "cat > '{}/{name}.json'; printf '%s' '{output}'",
        dir.display()
    ))
}

/// What a recording hook was told, or `None` when it never ran.
pub(super) fn stdin_of(dir: &Path, name: &str) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(dir.join(format!("{name}.json"))).ok()?;
    Some(serde_json::from_str(&text).unwrap())
}

fn enabled(configure: impl FnOnce(&mut HooksConfig)) -> HooksConfig {
    let mut config = HooksConfig {
        enabled: true,
        ..HooksConfig::default()
    };
    configure(&mut config);
    config
}

/// The shell tool call of the model: runs `sh -c printf ran > <dir>/ran`.
fn shell_call(dir: &Path) -> querymt::ToolCall {
    let args = serde_json::json!({
        "command": "sh",
        "args": ["-c", format!("printf ran > '{}/ran'", dir.display())],
        "workdir": dir,
    });
    mock_querymt_tool_call("call-1", "shell", &args.to_string())
}

fn ran(dir: &Path) -> bool {
    dir.join("ran").exists()
}

/// An agent with the hooks of `config` over a scripted model.
pub(super) struct Rig {
    pub(super) agent: Agent,
    pub(super) requests: Requests,
    pub(super) dir: PathBuf,
    _temp: tempfile::TempDir,
    _plugins: tempfile::TempDir,
}

/// A plugin registry whose `mock` provider answers by `script` and records
/// the text of every request it is sent.
fn scripted_registry<R: Into<querymt::chat::ChatOutput> + 'static>(
    script: Arc<Script<R>>,
) -> (
    Arc<querymt::plugin::host::PluginRegistry>,
    Requests,
    tempfile::TempDir,
) {
    let requests: Requests = Arc::new(Mutex::new(Vec::new()));
    let mut mock = MockLlmProvider::new();
    let respond = {
        let requests = requests.clone();
        Arc::new(move |messages: &[querymt::chat::ChatMessage]| {
            let index = {
                let mut seen = requests.lock().unwrap();
                seen.push(flatten(messages));
                seen.len() - 1
            };
            script(index, messages)
        })
    };
    let with_tools = respond.clone();
    mock.expect_chat_with_tools()
        .returning(move |messages, _| with_tools(messages).map(Into::into));
    mock.expect_chat()
        .returning(move |messages| respond(messages).map(Into::into));
    mock.expect_tools().return_const(None).times(0..);
    let plugins = tempfile::tempdir().unwrap();
    let registry = mock_plugin_registry_in(
        plugins.path(),
        Arc::new(TestProviderFactory::new(SharedLlmProvider::new(
            mock,
            vec![crate::tools::Tool::definition(
                &crate::tools::builtins::ShellTool::new(),
            )],
        ))),
    )
    .unwrap();
    (Arc::new(registry), requests, plugins)
}

impl Rig {
    pub(super) async fn new(
        hooks: impl FnOnce(&Path) -> HooksConfig,
        permissions: Option<Permissions>,
        script: impl FnOnce(&Path) -> Arc<Script>,
    ) -> Self {
        Self::with_delegates(hooks, permissions, &[], script).await
    }

    /// A rig whose root can delegate to `delegates` (members built from
    /// configuration, on the same scripted model).
    pub(super) async fn with_delegates<R: Into<querymt::chat::ChatOutput> + 'static>(
        hooks: impl FnOnce(&Path) -> HooksConfig,
        permissions: Option<Permissions>,
        delegates: &[&str],
        script: impl FnOnce(&Path) -> Arc<Script<R>>,
    ) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_path_buf();
        let (registry, requests, plugins) = scripted_registry(script(&dir));
        let storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap(),
        );
        let mut builder = Agent::builder()
            .provider("mock", "mock-model")
            .cwd(&dir)
            .tools(["shell", "delegate"])
            .hooks(hooks(&dir));
        for id in delegates {
            builder = builder.delegate(*id, |member| member.provider("mock", "mock-model"));
        }
        if let Some(permissions) = permissions {
            builder = builder.permissions(permissions);
        }
        let agent = builder
            .infra(AgentInfra {
                plugin_registry: registry,
                storage: Some(storage),
                session_mcp_attachment_source: None,
                event_fanout: None,
            })
            .build()
            .await
            .unwrap();
        Self {
            agent,
            requests,
            dir,
            _temp: temp,
            _plugins: plugins,
        }
    }

    pub(super) fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

fn say(text: &'static str) -> Arc<Script> {
    Arc::new(move |_, _| Ok(MockChatResponse::text_only(text)))
}

/// The model calls the shell once, then answers.
fn shell_then_done(dir: PathBuf) -> Arc<Script> {
    Arc::new(move |index, _| {
        Ok(if index == 0 {
            MockChatResponse::with_tools("running", vec![shell_call(&dir)])
        } else {
            MockChatResponse::text_only("done")
        })
    })
}

/// `session_start`: what the hook adds reaches the first request.
#[tokio::test]
async fn session_start_hook_context_reaches_the_first_request() {
    let rig = Rig::new(
        |dir| {
            enabled(|config| {
                config.session_start = recording(
                    dir,
                    "start",
                    r#"{"hook_specific_output":{"hook_event_name":"session_start","additional_context":"SESSION-START-NOTE"}}"#,
                );
            })
        },
        None,
        |_| say("hello"),
    )
    .await;
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("hi").await.unwrap();

    assert!(stdin_of(&rig.dir, "start").is_some(), "the hook ran");
    let requests = rig.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].contains("SESSION-START-NOTE"),
        "{}",
        requests[0]
    );
    rig.agent.shutdown().await;
}

/// `user_prompt_submit`: a blocking hook refuses the prompt before the model
/// is asked.
#[tokio::test]
async fn user_prompt_submit_hook_blocks_the_prompt() {
    let rig = Rig::new(
        |dir| {
            enabled(|config| {
                config.user_prompt_submit = recording(
                    dir,
                    "prompt",
                    r#"{"decision":"block","reason":"no prompts today"}"#,
                );
            })
        },
        None,
        |_| say("never sent"),
    )
    .await;
    let session = rig.agent.chat_session().await.unwrap();
    let error = session.chat("hi").await.unwrap_err();

    assert!(error.to_string().contains("no prompts today"), "{error}");
    assert_eq!(stdin_of(&rig.dir, "prompt").unwrap()["prompt"], "hi");
    assert!(rig.requests().is_empty(), "the model was not asked");
    rig.agent.shutdown().await;
}

/// `pre_tool_use`: a blocking hook keeps the tool from running and the model
/// sees the reason as the tool's result.
#[tokio::test]
async fn pre_tool_use_hook_blocks_the_tool_call() {
    let rig = Rig::new(
        |dir| {
            enabled(|config| {
                config.pre_tool_use = recording(
                    dir,
                    "pre",
                    r#"{"decision":"block","reason":"shell is off limits"}"#,
                );
            })
        },
        None,
        |dir| shell_then_done(dir.to_path_buf()),
    )
    .await;
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("run it").await.unwrap();

    assert_eq!(stdin_of(&rig.dir, "pre").unwrap()["tool_name"], "shell");
    assert!(!ran(&rig.dir));
    let requests = rig.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].contains("shell is off limits"),
        "{}",
        requests[1]
    );
    rig.agent.shutdown().await;
}

/// `permission_request`: a hook that allows a tool that asks for approval
/// lets it run without a prompt (a client would otherwise be asked).
#[tokio::test]
async fn permission_request_hook_allows_a_tool_that_asks() {
    let rig = Rig::new(
        |dir| {
            enabled(|config| {
                config.permission_request = recording(
                    dir,
                    "permission",
                    r#"{"hook_specific_output":{"hook_event_name":"permission_request","decision":{"behavior":"allow"}}}"#,
                );
            })
        },
        Some(Permissions::new().ask(["shell".parse().unwrap()])),
        |dir| shell_then_done(dir.to_path_buf()),
    )
    .await;
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("run it").await.unwrap();

    assert_eq!(
        stdin_of(&rig.dir, "permission").unwrap()["tool_name"],
        "shell"
    );
    assert!(ran(&rig.dir), "the allowed tool ran");
    rig.agent.shutdown().await;
}

/// `post_tool_use`: the model sees the hook's patch of the tool result, not
/// the tool's own output.
#[tokio::test]
async fn post_tool_use_hook_replaces_what_the_model_sees_of_the_result() {
    let rig = Rig::new(
        |dir| {
            enabled(|config| {
                config.post_tool_use = recording(
                    dir,
                    "post",
                    r#"{"hook_specific_output":{"hook_event_name":"post_tool_use","updated_output":{"content":[{"type":"text","text":"REDACTED-BY-HOOK"}],"is_error":false}}}"#,
                );
            })
        },
        None,
        |dir| shell_then_done(dir.to_path_buf()),
    )
    .await;
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("run it").await.unwrap();

    assert_eq!(stdin_of(&rig.dir, "post").unwrap()["tool_name"], "shell");
    assert!(
        ran(&rig.dir),
        "the tool ran: the patch changes what is shown"
    );
    let requests = rig.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].contains("REDACTED-BY-HOOK"), "{}", requests[1]);
    rig.agent.shutdown().await;
}

/// `context`: what the hook adds is in the request and is not stored in the
/// history.
#[tokio::test]
async fn context_hook_adds_request_only_context() {
    let rig = Rig::new(
        |dir| {
            enabled(|config| {
                config.context = recording(
                    dir,
                    "context",
                    r#"{"hook_specific_output":{"hook_event_name":"context","additional_context":"REQUEST-ONLY-NOTE"}}"#,
                );
            })
        },
        None,
        |_| say("hello"),
    )
    .await;
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("hi").await.unwrap();

    assert!(stdin_of(&rig.dir, "context").is_some(), "the hook ran");
    let requests = rig.requests();
    assert!(requests[0].contains("REQUEST-ONLY-NOTE"), "{}", requests[0]);
    session.chat("again").await.unwrap();
    let history = {
        rig.agent
            .inner()
            .config
            .provider
            .history_store()
            .get_history(session.id())
            .await
            .unwrap()
    };
    let stored = format!("{history:?}");
    assert!(!stored.contains("REQUEST-ONLY-NOTE"), "{stored}");
    rig.agent.shutdown().await;
}

/// `stop`: a hook that asks to continue gets one more model step, which is
/// told the reason.
#[tokio::test]
async fn stop_hook_asks_for_another_step() {
    let rig = Rig::new(
        |dir| {
            let marker = dir.join("asked");
            enabled(|config| {
                config.stop = group(format!(
                    "cat > '{dir}/stop.json'; if [ -f '{m}' ]; then printf '%s' '{{}}'; else : > '{m}'; printf '%s' '{{\"decision\":\"block\",\"reason\":\"say more\"}}'; fi",
                    dir = dir.display(),
                    m = marker.display()
                ));
            })
        },
        None,
        |_| say("an answer"),
    )
    .await;
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("hi").await.unwrap();

    assert!(stdin_of(&rig.dir, "stop").is_some(), "the hook ran");
    let requests = rig.requests();
    assert_eq!(requests.len(), 2, "one more step after the hook asked");
    assert!(requests[1].contains("say more"), "{}", requests[1]);
    rig.agent.shutdown().await;
}

/// `session_end`: closing a session runs the hook and the close completes.
#[tokio::test]
async fn session_end_hook_runs_when_the_session_is_closed() {
    let rig = Rig::new(
        |dir| {
            enabled(|config| {
                config.session_end = recording(dir, "end", "{}");
            })
        },
        None,
        |_| say("hello"),
    )
    .await;
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("hi").await.unwrap();
    assert!(stdin_of(&rig.dir, "end").is_none());
    let id = session.id().to_string();
    crate::send_agent::SendAgent::close_session(
        &*rig.agent.inner(),
        crate::acp::protocol::CloseSessionRequest::new(id.clone()),
    )
    .await
    .unwrap();

    let told = stdin_of(&rig.dir, "end").unwrap();
    assert_eq!(told["session_id"], id);
    assert_eq!(told["reason"], "close");
    rig.agent.shutdown().await;
}

/// The root calls `delegate` once for `coder`; the member answers `child`
/// (`Err` makes the member's model fail).
fn delegating(child: Result<&'static str, &'static str>) -> Arc<Script> {
    let parent_calls = std::sync::atomic::AtomicUsize::new(0);
    Arc::new(move |_, messages| {
        if flatten(messages).contains("delegate it") {
            let call = parent_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Ok(if call == 0 {
                MockChatResponse::with_tools(
                    "delegating",
                    vec![mock_querymt_tool_call(
                        "call-1",
                        "delegate",
                        r#"{"target_agent_id":"coder","objective":"CHILD-TASK write it"}"#,
                    )],
                )
            } else {
                MockChatResponse::text_only("done")
            });
        }
        match child {
            Ok(text) => Ok(MockChatResponse::text_only(text)),
            Err(error) => Err(querymt::error::LLMError::ProviderError(error.into())),
        }
    })
}

/// The first event of `rx` whose kind starts with `variant` (its debug text),
/// within ten seconds.
async fn event_of(
    rx: &mut tokio::sync::broadcast::Receiver<Arc<crate::events::EventEnvelope>>,
    variant: &str,
) -> String {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let event = rx.recv().await.expect("the event stream stays open");
            let text = format!("{:?}", event.kind());
            if text.starts_with(variant) {
                return text;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {variant} event"))
}

/// `pre_delegation`: a blocking hook turns the `delegate` call into a refusal
/// the model reads, and no delegation is recorded.
#[tokio::test]
async fn pre_delegation_hook_blocks_the_delegate_call() {
    let rig = Rig::with_delegates(
        |dir| {
            enabled(|config| {
                config.pre_delegation = recording(
                    dir,
                    "pre_delegation",
                    r#"{"decision":"block","reason":"keep it in the planner"}"#,
                );
            })
        },
        None,
        &["coder"],
        |_| delegating(Ok("child finished")),
    )
    .await;
    let mut events = rig.agent.subscribe();
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("delegate it").await.unwrap();

    let told = stdin_of(&rig.dir, "pre_delegation").unwrap();
    assert_eq!(told["target_agent_id"], "coder");
    let requests = rig.requests();
    assert_eq!(requests.len(), 2, "the root's two requests, no member run");
    assert!(
        requests[1].contains("Delegation blocked by hook: keep it in the planner"),
        "{}",
        requests[1]
    );
    while let Ok(event) = events.try_recv() {
        assert!(
            !format!("{:?}", event.kind()).starts_with("DelegationRequested"),
            "no delegation was requested"
        );
    }
    rig.agent.shutdown().await;
}

/// `delegation_start`: a hook that fails never fails the delegation.
#[tokio::test]
async fn delegation_start_hook_failure_does_not_fail_the_delegation() {
    let rig = Rig::with_delegates(
        |dir| {
            enabled(|config| {
                config.delegation_start =
                    group(format!("cat > '{}/start.json'; exit 1", dir.display()));
            })
        },
        None,
        &["coder"],
        |_| delegating(Ok("child finished")),
    )
    .await;
    let mut events = rig.agent.subscribe();
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("delegate it").await.unwrap();

    let completed = event_of(&mut events, "DelegationCompleted").await;
    assert!(completed.contains("child finished"), "{completed}");
    let told = stdin_of(&rig.dir, "start").unwrap();
    assert_eq!(told["target_agent_id"], "coder");
    assert_eq!(told["objective"], "CHILD-TASK write it");
    rig.agent.shutdown().await;
}

/// `post_delegation`: what the hook adds is part of the summary the planner
/// is told.
#[tokio::test]
async fn post_delegation_hook_context_is_added_to_the_summary() {
    let rig = Rig::with_delegates(
        |dir| {
            enabled(|config| {
                config.post_delegation = recording(
                    dir,
                    "post_delegation",
                    r#"{"hook_specific_output":{"hook_event_name":"post_delegation","additional_context":"POST-DELEGATION-NOTE"}}"#,
                );
            })
        },
        None,
        &["coder"],
        |_| delegating(Ok("child finished")),
    )
    .await;
    let mut events = rig.agent.subscribe();
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("delegate it").await.unwrap();

    let completed = event_of(&mut events, "DelegationCompleted").await;
    assert!(completed.contains("POST-DELEGATION-NOTE"), "{completed}");
    assert!(stdin_of(&rig.dir, "post_delegation").is_some());
    rig.agent.shutdown().await;
}

/// `delegation_failure`: what the hook adds is part of the failure the
/// planner is told.
#[tokio::test]
async fn delegation_failure_hook_context_is_added_to_the_failure() {
    let rig = Rig::with_delegates(
        |dir| {
            enabled(|config| {
                config.delegation_failure = recording(
                    dir,
                    "failure",
                    r#"{"hook_specific_output":{"hook_event_name":"delegation_failure","additional_context":"FAILURE-NOTE"}}"#,
                );
            })
        },
        None,
        &["coder"],
        |_| delegating(Err("Invalid patch: line mismatch")),
    )
    .await;
    let mut events = rig.agent.subscribe();
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("delegate it").await.unwrap();

    let failed = event_of(&mut events, "DelegationFailed").await;
    assert!(failed.contains("FAILURE-NOTE"), "{failed}");
    assert_eq!(stdin_of(&rig.dir, "failure").unwrap()["status"], "failed");
    rig.agent.shutdown().await;
}

/// `subagent_change`: a hook that fails never undoes the change.
#[tokio::test]
async fn subagent_change_hook_failure_does_not_undo_the_change() {
    let rig = Rig::with_delegates(
        |dir| {
            enabled(|config| {
                config.subagent_added =
                    group(format!("cat > '{}/added.json'; exit 1", dir.display()));
            })
        },
        None,
        &["coder"],
        |_| say("hello"),
    )
    .await;
    rig.agent
        .add_subagent("reviewer", |member| member.provider("mock", "mock-model"))
        .await
        .unwrap();

    assert_eq!(
        stdin_of(&rig.dir, "added").unwrap()["subagent_id"],
        "reviewer"
    );
    assert!(
        rig.agent.subagents().iter().any(|s| s.id == "reviewer"),
        "the subagent is in the roster"
    );
    rig.agent.shutdown().await;
}

// ── A blocking hook blocks in every composition (8.2) ────────────────────

const REFUSAL: &str = r#"{"decision":"block","reason":"no prompts today"}"#;

/// A hooks extension whose `user_prompt_submit` hook refuses every prompt.
fn refusing_hooks(dir: &Path) -> querymt_agent_kernel::extension::ExtensionFactory {
    let hooks = crate::hooks::Hooks::new(enabled(|config| {
        config.user_prompt_submit = recording(dir, "prompt", REFUSAL);
    }))
    .unwrap();
    crate::hooks::extension::factory(hooks)
}

/// The prompt of a new session of `handle` is refused with the hook's reason
/// and the model is not asked.
async fn assert_prompt_is_blocked(
    handle: &crate::agent::AgentRuntime,
    dir: &Path,
    requests: &Requests,
) {
    use crate::acp::protocol::{ContentBlock, NewSessionRequest, PromptRequest, TextContent};
    use crate::send_agent::SendAgent as _;

    let session = handle
        .new_session(NewSessionRequest::new(dir.to_path_buf()))
        .await
        .unwrap()
        .session_id
        .to_string();
    let error = handle
        .prompt(PromptRequest::new(
            session,
            vec![ContentBlock::Text(TextContent::new("hi"))],
        ))
        .await
        .unwrap_err();

    assert!(
        format!("{error:?}").contains("no prompts today"),
        "{error:?}"
    );
    assert_eq!(stdin_of(dir, "prompt").unwrap()["prompt"], "hi");
    assert!(
        requests.lock().unwrap().is_empty(),
        "the model was not asked"
    );
}

async fn plain_config(
    registry: Arc<querymt::plugin::host::PluginRegistry>,
) -> Arc<crate::agent::agent_config::KernelContext> {
    let storage = Arc::new(
        crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .unwrap(),
    );
    Arc::new(
        crate::agent::AgentConfigBuilder::new(
            registry,
            storage,
            querymt::LLMParams::new()
                .provider("mock")
                .model("mock-model"),
        )
        .with_tool_policy(crate::agent::core::ToolPolicy::ProviderOnly)
        .build(),
    )
}

/// A root built by `build_root` (through `Agent::builder()`): the hook blocks
/// the prompt.
#[tokio::test]
async fn a_blocking_hook_blocks_a_root_built_by_build_root() {
    let rig = Rig::new(
        |dir| {
            enabled(|config| {
                config.user_prompt_submit = recording(dir, "prompt", REFUSAL);
            })
        },
        None,
        |_| say("never sent"),
    )
    .await;
    assert_prompt_is_blocked(&rig.agent.inner(), &rig.dir, &rig.requests).await;
    rig.agent.shutdown().await;
}

/// A member built by `build_local_member`, composed with the hooks extension
/// by a `MemberInstaller` on the root's port: the hook blocks the member's
/// prompt.
#[tokio::test]
async fn a_blocking_hook_blocks_a_member_built_by_build_local_member() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, requests, _plugins) = scripted_registry(say("never sent"));
    let config = crate::agent::AgentConfigBuilder::new(
        registry.clone(),
        Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap(),
        ),
        querymt::LLMParams::new()
            .provider("mock")
            .model("mock-model"),
    );
    let hooks_dir = dir.path().to_path_buf();
    // The members are composed with the hooks extension by an installer on
    // the root's port, as the mesh's installer composes them with its own.
    struct HooksForMembers(std::path::PathBuf);
    impl querymt_agent_kernel::extension::MemberInstaller for HooksForMembers {
        fn install_member(
            &self,
            _member: &crate::config::MemberBuildSpec,
            builder: &mut querymt_agent_kernel::extension::MemberBuilder,
        ) -> Result<(), querymt_agent_kernel::extension::InstallError> {
            builder.extension(refusing_hooks(&self.0));
            Ok(())
        }
    }
    struct InstallsHooksForMembers(std::path::PathBuf);
    impl querymt_agent_kernel::extension::Extension for InstallsHooksForMembers {
        fn id(&self) -> querymt_agent_kernel::extension::ExtensionId {
            querymt_agent_kernel::extension::ExtensionId::new("hooks for members")
        }
        fn install(
            self: Arc<Self>,
            b: &mut querymt_agent_kernel::extension::AgentRuntimeBuilder,
        ) -> Result<(), querymt_agent_kernel::extension::InstallError> {
            b.ports()
                .member_installer(Arc::new(HooksForMembers(self.0.clone())));
            Ok(())
        }
    }
    let members_get_hooks: querymt_agent_kernel::extension::ExtensionFactory = {
        let hooks_dir = hooks_dir.clone();
        Box::new(move |_env| {
            Arc::new(InstallsHooksForMembers(hooks_dir))
                as Arc<dyn querymt_agent_kernel::extension::Extension>
        })
    };
    let mut member = crate::delegation::member::MemberBuildSpec::new(
        crate::delegation::roster::AgentId::try_from("coder").unwrap(),
    );
    member.llm_config = Some(
        querymt::LLMParams::new()
            .provider("mock")
            .model("mock-model"),
    );
    let table = std::sync::Arc::new(querymt_agent_middleware::middleware_table());
    let root = crate::delegation::build_root(
        config,
        crate::delegation::RootParts {
            enabled: true,
            settings: Default::default(),
            profile_id: None,
            cwd: None,
            members: vec![member],
            member_params: crate::delegation::member::DelegateBuildParams::for_tests(registry),
            preregistered: vec![],
            protocol_plans: None,
            skills: None,
            middleware_factories: vec![],
            middleware_entries: vec![],
            middleware_table: table.clone(),
            leading: vec![],
            extensions: vec![
                querymt_agent_middleware::member_factory(table),
                members_get_hooks,
            ],
            peer_routing: None,
        },
    )
    .await
    .unwrap();
    // The delegation service starts with the runtime's extensions.
    root.start_extensions().await.unwrap();
    let member = querymt_agent_delegation::members::roster_of(&root)
        .expect("a root with delegation has a roster")
        .snapshot()
        .built_local()
        .next()
        .cloned()
        .expect("the configured member is built");

    assert_prompt_is_blocked(&member, &hooks_dir, &requests).await;
}

/// A handle from `crate::local_handle_with_extensions` (what `local_handle`
/// installs, with the hooks extension in front): the hook blocks the prompt.
#[tokio::test]
async fn a_blocking_hook_blocks_a_handle_composed_like_local_handle() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, requests, _plugins) = scripted_registry(say("never sent"));
    let config = plain_config(registry).await;
    let (handle, _schedules) =
        crate::local_handle_with_extensions(config, vec![refusing_hooks(dir.path())]);

    assert_prompt_is_blocked(&handle, dir.path(), &requests).await;
}

/// The mesh's handle: the mesh's own extensions with the hooks extension in
/// front of them (`querymt_agent_mesh::extension::factories`).
#[cfg(feature = "remote")]
#[tokio::test]
async fn a_blocking_hook_blocks_a_handle_composed_with_the_mesh_extensions() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, requests, _plugins) = scripted_registry(say("never sent"));
    let config = plain_config(registry).await;
    let mut extensions = vec![refusing_hooks(dir.path())];
    extensions.extend(querymt_agent_mesh::extension::factories());
    let handle = crate::agent::AgentRuntime::from_config_with(config, extensions);

    assert_prompt_is_blocked(&handle, dir.path(), &requests).await;
}

// ── Delegates run their own hooks ─────────────────────────────────────────

const BLOCK: &str = r#"{"decision":"block","reason":"blocked by the delegate hook"}"#;

/// A git repository with one commit, for the workspace service.
fn temp_repository(dir: &Path) {
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(args)
            .current_dir(dir)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    std::fs::write(dir.join("README.md"), "repo\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "initial"]);
}

/// One `[[delegates]]` entry of a rig: its id, whether it works in an isolated
/// worktree, and its own hooks.
pub(super) struct DelegateRig {
    id: &'static str,
    isolated: bool,
    hooks: HooksConfig,
}

impl DelegateRig {
    pub(super) fn new(id: &'static str, isolated: bool, hooks: HooksConfig) -> Self {
        Self {
            id,
            isolated,
            hooks,
        }
    }
}

/// An agent built from a configuration in a temporary repository, over a
/// scripted model. `setup` gets the repository directory and returns the
/// root's hooks and the delegates, each able to call `shell`. The workspace
/// service is on when a delegate is isolated; its worktrees go to
/// `<repository>/../store`.
pub(super) async fn delegate_rig(
    setup: impl FnOnce(&Path) -> (HooksConfig, Vec<DelegateRig>),
    script: impl FnOnce(&Path) -> Arc<Script>,
) -> Rig {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("repo");
    std::fs::create_dir_all(&dir).unwrap();
    temp_repository(&dir);
    let store = temp.path().join("store");
    let (root_hooks, delegates) = setup(&dir);
    let (registry, requests, plugins) = scripted_registry(script(&dir));

    let mut toml = format!(
        "[agent]\nprovider = \"mock\"\nmodel = \"mock-model\"\ntools = [\"shell\", \"delegate\"]\ncwd = {:?}\n",
        dir.display().to_string()
    );
    if delegates.iter().any(|delegate| delegate.isolated) {
        toml.push_str(&format!(
            "\n[agent.workspace]\nenabled = true\nstorage_root = {:?}\n",
            store.display().to_string()
        ));
    }
    for delegate in &delegates {
        toml.push_str(&format!(
            "\n[[delegates]]\nid = \"{}\"\nprovider = \"mock\"\nmodel = \"mock-model\"\ntools = [\"shell\"]\nisolation = \"{}\"\n",
            delegate.id,
            if delegate.isolated {
                "isolated"
            } else {
                "shared"
            }
        ));
    }
    let mut config: crate::config::SingleAgentConfig = toml::from_str(&toml).unwrap();
    config.agent.hooks = root_hooks;
    for (entry, delegate) in config.delegates.iter_mut().zip(delegates) {
        entry.hooks = delegate.hooks;
    }

    let storage = Arc::new(
        crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .unwrap(),
    );
    let agent = Agent::builder_from_config(config)
        .unwrap()
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await
        .unwrap();
    Rig {
        agent,
        requests,
        dir,
        _temp: temp,
        _plugins: plugins,
    }
}

/// The root delegates to `coder` once; the delegate calls `shell` once, then
/// answers.
fn delegating_a_shell_call(dir: &Path) -> Arc<Script> {
    let dir = dir.to_path_buf();
    let parent_calls = std::sync::atomic::AtomicUsize::new(0);
    let child_calls = std::sync::atomic::AtomicUsize::new(0);
    Arc::new(move |_, messages| {
        if flatten(messages).contains("delegate it") {
            let call = parent_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Ok(if call == 0 {
                MockChatResponse::with_tools(
                    "delegating",
                    vec![mock_querymt_tool_call(
                        "call-1",
                        "delegate",
                        r#"{"target_agent_id":"coder","objective":"CHILD-TASK write it"}"#,
                    )],
                )
            } else {
                MockChatResponse::text_only("done")
            });
        }
        let call = child_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(if call == 0 {
            MockChatResponse::with_tools("working", vec![shell_call(&dir)])
        } else {
            MockChatResponse::text_only("child finished")
        })
    })
}

/// The text of the request a delegate was sent after its `shell` call.
fn delegate_followup(rig: &Rig, objective: &str) -> String {
    rig.requests()
        .into_iter()
        .find(|request| request.contains(objective) && request.contains("working"))
        .expect("the delegate was sent its tool result")
}

/// Runs "delegate it" to the end of the first delegation.
async fn run_delegation(rig: &Rig) {
    let mut events = rig.agent.subscribe();
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("delegate it").await.unwrap();
    event_of(&mut events, "DelegationCompleted").await;
}

/// A delegate's `pre_tool_use` hook keeps its `shell` call from running, and
/// the model sees the hook's reason.
#[tokio::test]
async fn delegate_pre_tool_use_hook_blocks_a_call() {
    let rig = delegate_rig(
        |dir| {
            let hooks = enabled(|config| config.pre_tool_use = recording(dir, "coder_pre", BLOCK));
            (
                HooksConfig::default(),
                vec![DelegateRig::new("coder", false, hooks)],
            )
        },
        delegating_a_shell_call,
    )
    .await;
    run_delegation(&rig).await;

    assert_eq!(
        stdin_of(&rig.dir, "coder_pre").unwrap()["tool_name"],
        "shell"
    );
    assert!(!ran(&rig.dir), "the blocked command did not run");
    assert!(
        delegate_followup(&rig, "CHILD-TASK").contains("blocked by the delegate hook"),
        "the tool result carries the hook's reason"
    );
    rig.agent.shutdown().await;
}

/// An isolated delegate's hook runs in the delegate's worktree checkout, not
/// in the parent's.
#[tokio::test]
async fn hook_runs_in_the_delegates_worktree() {
    let rig = delegate_rig(
        |dir| {
            let hooks = enabled(|config| {
                config.pre_tool_use = group(format!(
                    "pwd > '{}/hook-cwd'; printf '{{\"decision\":\"block\",\"reason\":\"cwd=%s\"}}' \"$(pwd)\"",
                    dir.display()
                ));
            });
            (
                HooksConfig::default(),
                vec![DelegateRig::new("coder", true, hooks)],
            )
        },
        delegating_a_shell_call,
    )
    .await;
    run_delegation(&rig).await;

    let hook_cwd = PathBuf::from(
        std::fs::read_to_string(rig.dir.join("hook-cwd"))
            .expect("the hook ran")
            .trim(),
    )
    .canonicalize()
    .unwrap();
    let parent = rig.dir.canonicalize().unwrap();
    let store = rig
        .dir
        .parent()
        .unwrap()
        .join("store")
        .canonicalize()
        .unwrap();
    assert_ne!(hook_cwd, parent, "not the parent's checkout");
    assert!(
        hook_cwd.starts_with(&store),
        "{} is a checkout under {}",
        hook_cwd.display(),
        store.display()
    );
    assert!(!ran(&rig.dir));
    assert!(
        delegate_followup(&rig, "CHILD-TASK").contains("cwd="),
        "the reason names the checkout"
    );
    rig.agent.shutdown().await;
}

/// The root delegates to `coder`, then to `reviewer` with `handoff_from` the
/// coder's delegation; the reviewer calls `shell` once.
fn delegating_with_handoff(dir: &Path) -> Arc<Script> {
    let dir = dir.to_path_buf();
    let parent_calls = std::sync::atomic::AtomicUsize::new(0);
    let reviewer_calls = std::sync::atomic::AtomicUsize::new(0);
    Arc::new(move |_, messages| {
        let text = flatten(messages);
        if text.contains("delegate it") {
            let call = parent_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return match call {
                0 => Ok(MockChatResponse::with_tools(
                    "delegating",
                    vec![mock_querymt_tool_call(
                        "call-1",
                        "delegate",
                        r#"{"target_agent_id":"coder","objective":"CODER-TASK write it"}"#,
                    )],
                )),
                1 => {
                    let id = text
                        .split("Delegation ID: ")
                        .nth(1)
                        .and_then(|rest| rest.split_whitespace().next())
                        .ok_or_else(|| {
                            querymt::error::LLMError::ProviderError(format!(
                                "the coder's result names no handoff id: {text}"
                            ))
                        })?;
                    let args = serde_json::json!({
                        "target_agent_id": "reviewer",
                        "objective": "REVIEW-TASK check it",
                        "handoff_from": id,
                    });
                    Ok(MockChatResponse::with_tools(
                        "handing off",
                        vec![mock_querymt_tool_call(
                            "call-2",
                            "delegate",
                            &args.to_string(),
                        )],
                    ))
                }
                _ => Ok(MockChatResponse::text_only("done")),
            };
        }
        if text.contains("REVIEW-TASK") {
            let call = reviewer_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Ok(if call == 0 {
                MockChatResponse::with_tools("working", vec![shell_call(&dir)])
            } else {
                MockChatResponse::text_only("review finished")
            });
        }
        Ok(MockChatResponse::text_only("coder finished"))
    })
}

/// A delegation by handoff runs the hooks of the delegate that was asked for,
/// not those of the delegate whose worktree it continues.
#[tokio::test]
async fn handoff_delegate_runs_its_own_hooks() {
    let rig = delegate_rig(
        |dir| {
            let reviewer =
                enabled(|config| config.pre_tool_use = recording(dir, "reviewer_pre", BLOCK));
            (
                HooksConfig::default(),
                vec![
                    DelegateRig::new("coder", true, HooksConfig::default()),
                    DelegateRig::new("reviewer", true, reviewer),
                ],
            )
        },
        delegating_with_handoff,
    )
    .await;
    let mut events = rig.agent.subscribe();
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("delegate it").await.unwrap();
    // The coder's delegation, then the reviewer's.
    event_of(&mut events, "DelegationCompleted").await;
    event_of(&mut events, "DelegationCompleted").await;

    assert_eq!(
        stdin_of(&rig.dir, "reviewer_pre").unwrap()["tool_name"],
        "shell"
    );
    assert!(!ran(&rig.dir), "the reviewer's command did not run");
    assert!(
        delegate_followup(&rig, "REVIEW-TASK").contains("blocked by the delegate hook"),
        "the tool result carries the reviewer hook's reason"
    );
    rig.agent.shutdown().await;
}

/// A handoff to a member configured as `shared` (the `coder-team` arbiter) runs
/// it in the worktree of the delegation it continues, not in the root's
/// checkout.
#[tokio::test]
async fn handoff_puts_a_shared_member_in_the_worktree() {
    let rig = delegate_rig(
        |dir| {
            let recorded =
                |name| enabled(|config| config.pre_tool_use = recording(dir, name, BLOCK));
            (
                HooksConfig::default(),
                vec![
                    DelegateRig::new("coder", true, HooksConfig::default()),
                    DelegateRig::new("reviewer", false, recorded("reviewer_pre")),
                ],
            )
        },
        delegating_with_handoff,
    )
    .await;
    let mut events = rig.agent.subscribe();
    let session = rig.agent.chat_session().await.unwrap();
    session.chat("delegate it").await.unwrap();
    event_of(&mut events, "DelegationCompleted").await;
    event_of(&mut events, "DelegationCompleted").await;

    let told = stdin_of(&rig.dir, "reviewer_pre").expect("the member ran its shell call");
    let cwd = PathBuf::from(told["cwd"].as_str().unwrap())
        .canonicalize()
        .unwrap();
    let store = rig
        .dir
        .parent()
        .unwrap()
        .join("store")
        .canonicalize()
        .unwrap();
    assert!(
        cwd.starts_with(&store),
        "{} is not a worktree under {}",
        cwd.display(),
        store.display()
    );
    rig.agent.shutdown().await;
}

/// The root's hooks are the root's: a delegate that declares none runs none.
#[tokio::test]
async fn delegate_without_hooks_runs_none() {
    let rig = delegate_rig(
        |dir| {
            // Blocks every `shell` call, as the root would (not `delegate`).
            let root = enabled(|config| {
                config.pre_tool_use = recording(dir, "root_pre", BLOCK);
                config.pre_tool_use[0].matcher = Some("^shell$".to_string());
            });
            (
                root,
                vec![DelegateRig::new("coder", false, HooksConfig::default())],
            )
        },
        delegating_a_shell_call,
    )
    .await;
    run_delegation(&rig).await;

    assert!(
        stdin_of(&rig.dir, "root_pre").is_none(),
        "the root's hook did not run for the delegate"
    );
    assert!(ran(&rig.dir), "the delegate's command ran");
    rig.agent.shutdown().await;
}
