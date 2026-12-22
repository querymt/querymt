use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use mockall::Sequence;
use querymt::chat::{
    ChatFunctionCallItem, ChatOutput, ChatOutputItem, ChatOutputProvenance, ChatOutputStatus,
    ChatReasoningItem, ChatReasoningPart, FinishReason, FunctionTool, Tool, ToolResultPart,
};
use querymt::error::LLMError;
use serde_json::json;
use tempfile::TempDir;

use crate::acp::protocol::{ContentBlock, ImageContent, StopReason};
use crate::agent::core::ToolPolicy;
use crate::agent::execution::CycleOutcome;
use crate::extension::hook_stages::{
    PreToolPermissionDecision, PreToolUseRequest, PreToolUseResult, StopRequest, StopResult,
};
use crate::extension::scripted_stage_tests::{
    Scripted, Stages, state_owner_rules_and_workspace_changes,
};
use crate::session::domain::{TaskKind, TaskStatus};
use crate::test_utils::{Act, MockChatResponse, ScriptedMiddleware, mock_querymt_tool_call};
use crate::tools::{Tool as AgentTool, ToolContext, ToolError, ToolExecutionClass};
use querymt_agent_core::events::AgentEventKind;

// Mock implementations moved to crate::test_utils::mocks

// The harness is a gated fixture module (DEV-154); only this line stands for it here.
use crate::agent::execution::turn_harness_tests::{
    TestHarness, expect_tool_batch_then_done, stored_tool_results,
};

struct SchedulingTool {
    name: &'static str,
    class: ToolExecutionClass,
    delay_ms: u64,
    result: &'static str,
    log: Arc<StdMutex<Vec<String>>>,
    cancel_on_start: bool,
    /// File this tool claims to write (drives conflict-aware scheduling).
    write_path: Option<std::path::PathBuf>,
}

#[async_trait]
impl AgentTool for SchedulingTool {
    fn name(&self) -> &str {
        self.name
    }

    fn definition(&self) -> Tool {
        provider_tool(self.name)
    }

    fn execution_class(&self) -> ToolExecutionClass {
        self.class
    }

    fn file_access(
        &self,
        _args: &serde_json::Value,
        _cwd: Option<&std::path::Path>,
    ) -> crate::tools::FileAccess {
        match &self.write_path {
            Some(path) => crate::tools::FileAccess::writes([path.clone()]),
            None => crate::tools::FileAccess::None,
        }
    }

    async fn call(
        &self,
        _args: serde_json::Value,
        context: &dyn ToolContext,
    ) -> Result<Vec<ToolResultPart>, ToolError> {
        self.log
            .lock()
            .unwrap()
            .push(format!("start:{}", self.name));
        if self.cancel_on_start {
            context.cancellation_token().cancel();
        }
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        self.log.lock().unwrap().push(format!("end:{}", self.name));
        Ok(vec![ToolResultPart::text(self.result)])
    }
}

fn scheduling_tool(
    name: &'static str,
    class: ToolExecutionClass,
    delay_ms: u64,
    result: &'static str,
    log: &Arc<StdMutex<Vec<String>>>,
) -> Arc<dyn AgentTool> {
    Arc::new(SchedulingTool {
        name,
        class,
        delay_ms,
        result,
        log: log.clone(),
        cancel_on_start: false,
        write_path: None,
    })
}

/// A `ParallelSafe` tool that declares a write to `path`.
fn writing_tool(
    name: &'static str,
    path: &std::path::Path,
    delay_ms: u64,
    cancel_on_start: bool,
    log: &Arc<StdMutex<Vec<String>>>,
) -> Arc<dyn AgentTool> {
    Arc::new(SchedulingTool {
        name,
        class: ToolExecutionClass::ParallelSafe,
        delay_ms,
        result: "ok",
        log: log.clone(),
        cancel_on_start,
        write_path: Some(path.to_path_buf()),
    })
}

/// Test tool whose declared write target is the `path` argument it is given
/// *after* preparation, so hooks can redirect it. Optionally creates a marker
/// file and/or cancels the run when it starts.
struct PathTool {
    name: &'static str,
    class: ToolExecutionClass,
    delay_ms: u64,
    log: Arc<StdMutex<Vec<String>>>,
    /// Arguments of every invocation, in order.
    seen_args: Arc<StdMutex<Vec<serde_json::Value>>>,
    create_marker: Option<std::path::PathBuf>,
    cancel_on_start: bool,
}

#[async_trait]
impl AgentTool for PathTool {
    fn name(&self) -> &str {
        self.name
    }

    fn definition(&self) -> Tool {
        Tool {
            tool_type: "function".to_string(),
            function: FunctionTool {
                name: self.name.to_string(),
                description: "path test tool".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": {"path": {"type": "string"}}
                }),
                strict: None,
            },
        }
    }

    fn execution_class(&self) -> ToolExecutionClass {
        self.class
    }

    fn file_access(
        &self,
        args: &serde_json::Value,
        _cwd: Option<&std::path::Path>,
    ) -> crate::tools::FileAccess {
        match args.get("path").and_then(|path| path.as_str()) {
            Some(path) => crate::tools::FileAccess::writes([std::path::PathBuf::from(path)]),
            None => crate::tools::FileAccess::None,
        }
    }

    async fn call(
        &self,
        args: serde_json::Value,
        context: &dyn ToolContext,
    ) -> Result<Vec<ToolResultPart>, ToolError> {
        self.seen_args.lock().unwrap().push(args);
        self.log
            .lock()
            .unwrap()
            .push(format!("start:{}", self.name));
        if let Some(marker) = &self.create_marker {
            std::fs::write(marker, "x").unwrap();
        }
        if self.cancel_on_start {
            context.cancellation_token().cancel();
        }
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        self.log.lock().unwrap().push(format!("end:{}", self.name));
        Ok(vec![ToolResultPart::text("ok")])
    }
}

fn path_tool(
    name: &'static str,
    class: ToolExecutionClass,
    delay_ms: u64,
    log: &Arc<StdMutex<Vec<String>>>,
) -> PathTool {
    PathTool {
        name,
        class,
        delay_ms,
        log: log.clone(),
        seen_args: Arc::new(StdMutex::new(Vec::new())),
        create_marker: None,
        cancel_on_start: false,
    }
}

/// What a scripted `pre_tool_use` handler answers for one tool.
type PreToolAnswer = Arc<dyn Fn(&PreToolUseRequest) -> PreToolUseResult + Send + Sync>;

/// `pre_tool_use` handler answering per tool: `(tool name, answer)`. A call
/// of another tool gets the stage's default outcome.
fn pre_tool_hooks(entries: &[(&str, PreToolAnswer)]) -> Stages {
    let entries: Vec<(String, PreToolAnswer)> = entries
        .iter()
        .map(|(tool, answer)| ((*tool).to_string(), answer.clone()))
        .collect();
    Stages::new(move |b| {
        state_owner_rules_and_workspace_changes(b);
        b.handler::<PreToolUseRequest>(Scripted::<PreToolUseRequest>::answering(move |request| {
            Ok(entries
                .iter()
                .find(|(tool, _)| *tool == request.tool_name)
                .map(|(_, answer)| answer(request))
                .unwrap_or_default())
        }));
    })
}

/// Answer that allows the call with `input` in place of the model's.
fn rewrites_input(input: serde_json::Value) -> PreToolAnswer {
    Arc::new(move |_| PreToolUseResult {
        permission_decision: Some(PreToolPermissionDecision::Allow),
        updated_input: Some(input.clone()),
        ..Default::default()
    })
}

/// Answer that rewrites the tool input to `{"path": target}`.
fn redirect_hook(target: &std::path::Path) -> PreToolAnswer {
    rewrites_input(json!({"path": target.to_str().unwrap()}))
}

/// Answer that records `label` plus whether `marker` exists, in `log`.
fn probe_hook(label: &str, marker: &std::path::Path, log: &std::path::Path) -> PreToolAnswer {
    let (label, marker, log) = (label.to_string(), marker.to_path_buf(), log.to_path_buf());
    Arc::new(move |_| {
        use std::io::Write;
        let state = if marker.exists() {
            "marker"
        } else {
            "no-marker"
        };
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .unwrap();
        writeln!(file, "{label}:{state}").unwrap();
        PreToolUseResult::default()
    })
}

/// `stop` handler answering `answer(request)`.
fn stop_hooks(answer: impl Fn(&StopRequest) -> StopResult + Send + Sync + 'static) -> Stages {
    Stages::new(move |b| {
        state_owner_rules_and_workspace_changes(b);
        b.handler::<StopRequest>(Scripted::<StopRequest>::answering(move |request| {
            Ok(answer(request))
        }));
    })
}

/// What a `stop` hook that asks for another step with `context` answers.
fn stop_continues(context: &str) -> StopResult {
    StopResult {
        should_continue: true,
        block_reason: Some("budget remains".into()),
        additional_contexts: vec![context.into()],
        ..Default::default()
    }
}

fn read_lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn provider_tool(name: &str) -> Tool {
    Tool {
        tool_type: "function".to_string(),
        function: FunctionTool {
            name: name.to_string(),
            description: "test tool".to_string(),
            parameters: json!({"type": "object", "properties": {}}),
            strict: None,
        },
    }
}

/// Stops at step start (for the first `stop_steps` steps) with a model token
/// limit, and recovers every stop it is offered.
fn stop_then_recover(stop_steps: usize) -> ScriptedMiddleware {
    use crate::middleware::{StepVerdict, Stop, StopVerdict};
    let stop = || {
        Act::Say(StepVerdict::Stop(Stop::new(
            querymt_agent_core::events::StopType::ModelTokenLimit,
            "cut off",
        )))
    };
    // The last act repeats: the steps after the last stop proceed.
    let steps: Vec<_> = if stop_steps == usize::MAX {
        vec![stop()]
    } else {
        (0..stop_steps)
            .map(|_| stop())
            .chain([Act::Say(StepVerdict::Proceed)])
            .collect()
    };
    ScriptedMiddleware::default()
        .step_start(steps)
        .stopped([Act::Say(StopVerdict::Recover)])
}

/// Count `MiddlewareStopped` events currently buffered on `events`.
async fn drain_middleware_stopped(
    events: &mut tokio::sync::broadcast::Receiver<
        std::sync::Arc<querymt_agent_core::events::EventEnvelope>,
    >,
) -> usize {
    let mut stopped = 0;
    while let Ok(Ok(envelope)) =
        tokio::time::timeout(Duration::from_millis(50), events.recv()).await
    {
        stopped += usize::from(matches!(
            envelope.kind(),
            AgentEventKind::MiddlewareStopped { .. }
        ));
    }
    stopped
}

#[tokio::test]
async fn recovering_middleware_suppresses_the_stop_and_the_run_continues() {
    let mut harness = TestHarness::new(vec![], None).await;
    let middleware = stop_then_recover(1);
    harness.install_stop_recovery(middleware.clone(), 5);
    harness
        .provider_mut()
        .await
        .expect_chat()
        .returning(|_| Ok(MockChatResponse::text_only("done").into()))
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);
    let mut events = harness.config.subscribe_events();

    let outcome = harness.run().await;

    assert_eq!(outcome, CycleOutcome::Completed);
    assert_eq!(middleware.count("stopped"), 1);
    assert_eq!(
        drain_middleware_stopped(&mut events).await,
        0,
        "a recovered stop must not be published"
    );
}

#[tokio::test]
async fn recovery_guard_publishes_the_stop_after_the_limit() {
    let mut harness = TestHarness::new(vec![], None).await;
    // Stops on every step and recovers every time it is asked.
    let middleware = stop_then_recover(usize::MAX);
    harness.install_stop_recovery(middleware.clone(), 2);
    let mut events = harness.config.subscribe_events();

    let outcome = harness.run().await;

    assert!(
        matches!(
            &outcome,
            CycleOutcome::Stopped {
                stop_reason: StopReason::MaxTokens,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert_eq!(
        middleware.count("stopped"),
        2,
        "middleware is consulted at most max_stop_recoveries times"
    );
    assert_eq!(
        middleware.count("step_start"),
        3,
        "the initial attempt plus one per recovery"
    );
    assert_eq!(drain_middleware_stopped(&mut events).await, 1);
}

#[tokio::test]
async fn stop_without_a_recovering_middleware_is_published_immediately() {
    let mut harness = TestHarness::new(vec![], None).await;
    harness.install_stop_recovery(stop_at_every_step(), 5);
    let mut events = harness.config.subscribe_events();

    let outcome = harness.run().await;

    assert!(matches!(outcome, CycleOutcome::Stopped { .. }));
    assert_eq!(drain_middleware_stopped(&mut events).await, 1);
}

/// Stops before every model request and recovers nothing.
fn stop_at_every_step() -> ScriptedMiddleware {
    use crate::middleware::{StepVerdict, Stop};
    ScriptedMiddleware::default().step_start([Act::Say(StepVerdict::Stop(Stop::new(
        querymt_agent_core::events::StopType::Other,
        "stopped",
    )))])
}

async fn run_completion_guard_case(
    policy_enabled: bool,
    tools: Vec<Tool>,
    status: TaskStatus,
    kind: TaskKind,
    expected_requests: usize,
) {
    let mut harness = TestHarness::new_with_tools(vec![], None, tools).await;
    harness.enable_task_completion_guard(policy_enabled);
    harness.set_task(status, kind);
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .returning(|_, _| Ok(MockChatResponse::text_only("done").into()))
        .times(expected_requests);

    assert_eq!(harness.run().await, CycleOutcome::Completed);
}

/// Stop hook that always asks for another step; the configured cap bounds it.
/// Returns how many "cap reached" stop notices were published.
async fn run_stop_hook_cap_case(
    max_stop_hook_continuations: Option<u32>,
    expected_requests: usize,
) -> usize {
    // A provider tool keeps the request on the `chat_with_tools` path.
    let mut harness =
        TestHarness::new_with_tools(vec![], None, vec![provider_tool("update_task")]).await;
    let hooks = stop_hooks(|_| stop_continues("keep going"));
    let mut policy = harness.config.execution_policy.clone();
    if let Some(max) = max_stop_hook_continuations {
        policy.max_stop_hook_continuations = max;
    }
    let mut config = crate::agent::agent_config_builder::AgentConfigBuilder::from_provider(
        harness.config.storage.clone(),
        harness.config.provider.clone(),
        harness.config.event_sink.journal().clone(),
    )
    .with_tool_policy(ToolPolicy::ProviderOnly)
    .with_execution_policy(policy)
    .build();
    hooks.apply(&mut config);
    harness.config = Arc::new(config);
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .returning(|_, _| Ok(MockChatResponse::text_only("done").into()))
        .times(expected_requests);
    let mut events = harness.config.subscribe_events();

    assert_eq!(harness.run().await, CycleOutcome::Completed);

    let mut cap_notices = 0;
    while let Ok(Ok(envelope)) =
        tokio::time::timeout(Duration::from_millis(50), events.recv()).await
    {
        if let AgentEventKind::HookNotice {
            event_name,
            is_error: true,
            message,
        } = envelope.kind()
            && event_name == "stop"
            && message.contains("max_stop_hook_continuations")
        {
            cap_notices += 1;
        }
    }
    cap_notices
}

/// A token-limit stop that middleware does not recover reaches Stop hooks
/// with `stop_reason = "ModelTokenLimit"`; a blocking hook continues the run.
#[tokio::test]
async fn stop_hook_can_continue_after_unrecovered_token_limit_stop() {
    let mut harness =
        TestHarness::new_with_tools(vec![], None, vec![provider_tool("update_task")]).await;
    // Blocks only token-limit stops, so the normal end of turn completes.
    let hooks = stop_hooks(|request| {
        if request.stop_reason == "ModelTokenLimit" {
            stop_continues("continue")
        } else {
            StopResult::default()
        }
    });
    let mut policy = harness.config.execution_policy.clone();
    // Middleware is never asked to recover, so the stop reaches the hook.
    policy.max_stop_recoveries = 0;
    let mut config = crate::agent::agent_config_builder::AgentConfigBuilder::from_provider(
        harness.config.storage.clone(),
        harness.config.provider.clone(),
        harness.config.event_sink.journal().clone(),
    )
    .with_tool_policy(ToolPolicy::ProviderOnly)
    .with_execution_policy(policy)
    .with_middleware(stop_then_recover(1))
    .build();
    hooks.apply(&mut config);
    harness.config = Arc::new(config);
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .returning(|_, _| Ok(MockChatResponse::text_only("done").into()))
        .times(1);

    assert_eq!(harness.run().await, CycleOutcome::Completed);
}

/// Rebuild the harness's configuration with `hooks` on the stop stage.
fn install_stop_hooks(harness: &mut TestHarness, hooks: Stages) {
    let mut config = crate::agent::agent_config_builder::AgentConfigBuilder::from_provider(
        harness.config.storage.clone(),
        harness.config.provider.clone(),
        harness.config.event_sink.journal().clone(),
    )
    .with_tool_policy(ToolPolicy::ProviderOnly)
    .with_execution_policy(harness.config.execution_policy.clone())
    .build();
    hooks.apply(&mut config);
    harness.config = Arc::new(config);
}

/// The stop stage sees the text of the reply the turn loop just stored.
#[tokio::test]
async fn turn_passes_the_final_reply_to_the_stop_stage() {
    let mut harness =
        TestHarness::new_with_tools(vec![], None, vec![provider_tool("update_task")]).await;
    let seen: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
    let seen_by_hook = seen.clone();
    let hooks = stop_hooks(move |request| {
        seen_by_hook
            .lock()
            .unwrap()
            .push(request.last_assistant_message.clone());
        StopResult::default()
    });
    install_stop_hooks(&mut harness, hooks);
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .returning(|_, _| Ok(MockChatResponse::text_only("Merged 3.1. STATUS: DONE").into()))
        .times(1);

    assert_eq!(harness.run().await, CycleOutcome::Completed);

    assert_eq!(
        seen.lock().unwrap().as_slice(),
        ["Merged 3.1. STATUS: DONE"]
    );
}

/// A cut-off reply that is only reasoning is not stored. The stop stage gets its
/// (empty) text, not the text of the older reply that history still ends with.
#[tokio::test]
async fn reasoning_only_cut_off_passes_no_older_reply_to_the_stop_stage() {
    use querymt::chat::{ChatOutput, FinishReason};

    let mut harness =
        TestHarness::new_with_tools(vec![], None, vec![provider_tool("update_task")]).await;
    let seen: Arc<StdMutex<Vec<(String, String)>>> = Arc::new(StdMutex::new(Vec::new()));
    let seen_by_hook = seen.clone();
    // The first reply is sent round again, so the second one follows it.
    let hooks = stop_hooks(move |request| {
        seen_by_hook.lock().unwrap().push((
            request.stop_reason.clone(),
            request.last_assistant_message.clone(),
        ));
        if request.stop_reason == "EndTurn" {
            stop_continues("continue")
        } else {
            StopResult::default()
        }
    });
    install_stop_hooks(&mut harness, hooks);
    let mut replies = vec![
        ChatOutput::from(MockChatResponse::text_only("STATUS: DONE")),
        ChatOutput::from_projections(
            Some("pondering".into()),
            None,
            None,
            None,
            Some(FinishReason::Length),
        ),
    ]
    .into_iter();
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .returning(move |_, _| Ok(replies.next().expect("two requests")))
        .times(2);

    let outcome = harness.run().await;
    assert!(
        matches!(outcome, CycleOutcome::Stopped { .. }),
        "{outcome:?}"
    );

    assert_eq!(
        seen.lock().unwrap().as_slice(),
        [
            ("EndTurn".to_string(), "STATUS: DONE".to_string()),
            ("ModelTokenLimit".to_string(), String::new()),
        ]
    );
}

/// Without streaming too, a reply the provider says it failed to produce is
/// discarded and requested again: its call does not run and is not stored.
#[tokio::test(start_paused = true)]
async fn non_streamed_error_reply_is_discarded_and_requested_again() {
    use querymt::chat::{ChatOutput, FinishReason};

    let mut harness =
        TestHarness::new_with_tools(vec![], None, vec![provider_tool("update_task")]).await;
    let call = querymt::ToolCall {
        id: "call_bad".into(),
        call_type: "function".into(),
        function: querymt::FunctionCall {
            name: "update_task".into(),
            arguments: "{}".into(),
        },
    };
    let mut replies = vec![
        ChatOutput::from_projections(
            None,
            None,
            Some(vec![call]),
            None,
            Some(FinishReason::Error),
        ),
        ChatOutput::from(MockChatResponse::text_only("done")),
    ]
    .into_iter();
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .returning(move |_, _| Ok(replies.next().expect("two requests")))
        .times(2);

    let outcome = harness.run().await;
    assert!(matches!(outcome, CycleOutcome::Completed), "{outcome:?}");
}

/// "Prefix is stable after a reload": a Stop-hook continuation is sent to the
/// model, so a session loaded from storage must contain it at the same place.
/// Storage is what a reload reads, so the continuation has to be stored.
#[tokio::test]
async fn durable_prefix_is_stable_after_a_reload() {
    use querymt_agent_core::model::{MessagePart, NoticeSource};

    let mut harness =
        TestHarness::new_with_tools(vec![], None, vec![provider_tool("update_task")]).await;
    let hooks = stop_hooks(|_| stop_continues("keep going"));
    install_stop_hooks(&mut harness, hooks);
    let sent: Arc<StdMutex<Vec<Vec<String>>>> = Arc::new(StdMutex::new(Vec::new()));
    let sent_for_mock = sent.clone();
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .returning(move |messages, _| {
            sent_for_mock
                .lock()
                .unwrap()
                .push(messages.iter().map(|message| message.text()).collect());
            Ok(MockChatResponse::text_only("done").into())
        })
        .times(2);

    assert_eq!(harness.run().await, CycleOutcome::Completed);

    // The second request carried the continuation message.
    let sent = sent.lock().unwrap().clone();
    let continuation = sent[1]
        .iter()
        .find(|text| text.contains("budget remains"))
        .expect("second request carries the Stop-hook continuation")
        .clone();

    // A reload reads storage: the continuation must be there, as a notice.
    let stored_notice = harness
        .stored_messages
        .lock()
        .unwrap()
        .iter()
        .flat_map(|message| message.parts.iter())
        .find_map(|part| match part {
            MessagePart::Notice {
                source: NoticeSource::StopHook,
                content,
            } => Some(content.clone()),
            _ => None,
        });
    assert_eq!(
        stored_notice.as_deref(),
        Some(continuation.as_str()),
        "the continuation sent to the model is not in stored history"
    );
}

#[tokio::test]
async fn stop_hook_continues_once_by_default() {
    // The hook keeps asking, so the default cap of 1 is hit and the user is told.
    assert_eq!(run_stop_hook_cap_case(None, 2).await, 1);
}

#[tokio::test]
async fn stop_hook_continuations_follow_configured_cap() {
    assert_eq!(run_stop_hook_cap_case(Some(3), 4).await, 1);
}

#[tokio::test]
async fn stop_hook_is_advisory_when_cap_is_zero() {
    assert_eq!(run_stop_hook_cap_case(Some(0), 1).await, 1);
}

#[tokio::test]
async fn completion_guard_continues_exactly_once_in_execution_flow() {
    run_completion_guard_case(
        true,
        vec![provider_tool("complete_task")],
        TaskStatus::Active,
        TaskKind::Finite,
        2,
    )
    .await;
}

#[tokio::test]
async fn completion_guard_does_not_continue_when_disabled() {
    run_completion_guard_case(
        false,
        vec![provider_tool("complete_task")],
        TaskStatus::Active,
        TaskKind::Finite,
        1,
    )
    .await;
}

#[tokio::test]
async fn completion_guard_does_not_continue_without_complete_task() {
    run_completion_guard_case(
        true,
        vec![provider_tool("update_task")],
        TaskStatus::Active,
        TaskKind::Finite,
        1,
    )
    .await;
}

#[tokio::test]
async fn completion_guard_does_not_continue_for_non_finite_task() {
    for kind in [TaskKind::Recurring, TaskKind::Evolving] {
        run_completion_guard_case(
            true,
            vec![provider_tool("complete_task")],
            TaskStatus::Active,
            kind,
            1,
        )
        .await;
    }
}

#[tokio::test]
async fn completion_guard_does_not_continue_for_non_active_task() {
    for status in [TaskStatus::Done, TaskStatus::Paused, TaskStatus::Cancelled] {
        run_completion_guard_case(
            true,
            vec![provider_tool("complete_task")],
            status,
            TaskKind::Finite,
            1,
        )
        .await;
    }
}

#[tokio::test]
async fn invalid_steering_conversion_does_not_persist_history() {
    let mut harness = TestHarness::new(vec![], None).await;
    let inbox = Arc::new(crate::agent::turn_control::SteeringInbox::new(
        querymt_agent_core::model::TurnId::new(),
    ));
    inbox
        .push(
            "input-1".to_string(),
            None,
            vec![ContentBlock::Image(ImageContent::new("%%%", "image/png"))],
        )
        .await
        .expect("direct inbox insertion bypasses admission validation");
    harness.env.steering = Some(inbox);
    let result = crate::agent::execution::apply_pending_steering(
        &harness.config,
        &harness.env,
        &mut harness.turn,
        crate::agent::execution::SteeringBoundary::NextRequest,
        false,
    )
    .await;

    assert!(result.is_err());
    assert_eq!(harness.history_writes.load(Ordering::SeqCst), 0);
}

/// run-history-consistency / Storing an assistant reply fails.
#[tokio::test]
async fn storing_an_assistant_reply_fails() {
    let mut user = querymt_agent_core::model::AgentMessage::new(
        "sess-test".into(),
        querymt::chat::ChatRole::User,
    );
    user.parts
        .push(querymt_agent_core::model::MessagePart::Text {
            content: "go".into(),
        });
    let mut harness = TestHarness::new(vec![user], None).await;
    harness.fail_assistant_writes.store(true, Ordering::SeqCst);
    // The reply calls a tool: were it kept, a second request would follow.
    let calls = vec![mock_querymt_tool_call("call-a", "unknown_tool", "{}")];
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .returning(move |_| Ok(MockChatResponse::with_tools("", calls.clone()).into()));
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    harness.turn.history =
        crate::agent::execution::turn::History::load(&harness.env.session_handle)
            .await
            .unwrap();
    let result = crate::agent::execution::run_turn(
        &harness.config,
        &harness.env,
        &mut harness.turn,
        crate::agent::core::AgentMode::Build,
    )
    .await;

    let error = result.expect_err("the run fails with the store's error");
    // The text is what it always was; the store's error is the typed source.
    assert_eq!(
        error.to_string(),
        "Failed to store assistant message: disk full"
    );
    match &error {
        crate::agent::execution::TurnError::History { what, source } => {
            assert_eq!(*what, "Failed to store assistant message");
            assert!(
                matches!(source, crate::session::error::SessionError::Other(message) if message == "disk full"),
                "{source:?}"
            );
        }
        other => panic!("expected a history error, got {other:?}"),
    }
    assert!(std::error::Error::source(&error).is_some());
    assert!(error.llm_error().is_none());
    // One request was sent; the unstored reply is not in what a next one would carry.
    assert!(
        harness
            .turn
            .history
            .as_slice()
            .iter()
            .all(|message| { message.role != querymt::chat::ChatRole::Assistant })
    );
}

#[tokio::test]
async fn test_simple_completion_no_tools() {
    let mut harness = TestHarness::new(vec![], None).await;
    harness
        .provider_mut()
        .await
        .expect_chat()
        .returning(|_| Ok(MockChatResponse::text_only("done").into()))
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let outcome = harness.run().await;

    assert_eq!(outcome, CycleOutcome::Completed);
}

#[tokio::test]
async fn test_provider_tools_passed_to_llm() {
    let tool = Tool {
        tool_type: "function".to_string(),
        function: FunctionTool {
            name: "remote_tool".to_string(),
            description: "test tool".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {},
                "required": [],
            }),
            strict: None,
        },
    };
    let mut harness = TestHarness::new_with_tools(vec![], None, vec![tool.clone()]).await;
    let mut seq = Sequence::new();

    harness.provider_mut().await.expect_chat().times(0);
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_, tools| {
            let tools = tools.expect("tools provided");
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0].function.name, tool.function.name);
            Ok(MockChatResponse::text_only("done").into())
        });

    let outcome = harness.run().await;

    assert_eq!(outcome, CycleOutcome::Completed);
}

/// Parallel tool calls must produce a single User message with all tool_result
/// blocks rather than separate messages per result. The Anthropic API requires
/// every `tool_use` id in an assistant message to have a matching `tool_result`
/// in the *immediately following* user message; splitting results across
/// multiple consecutive user messages violates this constraint.
#[tokio::test]
async fn test_parallel_tool_results_in_single_user_message() {
    let mut harness = TestHarness::new(vec![], None).await;
    let tool_calls = vec![
        mock_querymt_tool_call("call-1", "remote_tool", r#"{"a":1}"#),
        mock_querymt_tool_call("call-2", "remote_tool", r#"{"b":2}"#),
        mock_querymt_tool_call("call-3", "remote_tool", r#"{"c":3}"#),
    ];

    let seen_history = Arc::new(StdMutex::new(None::<Vec<querymt::chat::ChatMessage>>));
    let seen_history_clone = seen_history.clone();
    let mut seq = Sequence::new();

    // First LLM call returns 3 parallel tool calls.
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(
            move |_| Ok(MockChatResponse::with_tools("thinking", tool_calls.clone()).into()),
        );
    // Second LLM call — capture the history to assert on message structure.
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |messages| {
            *seen_history_clone.lock().unwrap() = Some(messages.to_vec());
            Ok(MockChatResponse::text_only("done").into())
        });
    harness
        .provider_mut()
        .await
        .expect_call_tool()
        .returning(|_, _| {
            Ok(vec![querymt::chat::ToolResultPart::Text {
                text: "tool output".to_string(),
            }])
        })
        .times(3);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let outcome = harness.run().await;
    assert_eq!(outcome, CycleOutcome::Completed);

    let history = seen_history
        .lock()
        .unwrap()
        .clone()
        .expect("second chat should capture history");

    // Count User messages that contain at least one tool result input part.
    let user_tool_result_messages: Vec<_> = history
        .iter()
        .filter(|msg| msg.role == querymt::chat::ChatRole::User && msg.has_tool_result())
        .collect();

    // All 3 tool results must be in a SINGLE user message, not 3 separate ones.
    assert_eq!(
        user_tool_result_messages.len(),
        1,
        "expected 1 user message with all tool results, got {}",
        user_tool_result_messages.len()
    );

    // That single message should contain exactly 3 tool result parts.
    let tool_result_count = user_tool_result_messages[0]
        .portable_input_parts()
        .iter()
        .filter(|p| p.is_tool_result())
        .count();
    assert_eq!(
        tool_result_count, 3,
        "expected 3 tool results in the single user message, got {}",
        tool_result_count
    );
}

#[tokio::test]
async fn mixed_scheduler_runs_contiguous_parallel_groups_before_stateful_boundaries() {
    let mut harness = TestHarness::new(vec![], None).await;
    let log = Arc::new(StdMutex::new(Vec::new()));
    harness.with_builtin_tools(vec![
        scheduling_tool("parallel_a", ToolExecutionClass::ParallelSafe, 5, "a", &log),
        scheduling_tool(
            "parallel_b",
            ToolExecutionClass::ParallelSafe,
            30,
            "b",
            &log,
        ),
        scheduling_tool("serial", ToolExecutionClass::SerialStateful, 0, "s", &log),
        scheduling_tool("parallel_c", ToolExecutionClass::ParallelSafe, 0, "c", &log),
    ]);
    let calls = vec![
        mock_querymt_tool_call("call-a", "parallel_a", "{}"),
        mock_querymt_tool_call("call-b", "parallel_b", "{}"),
        mock_querymt_tool_call("call-s", "serial", "{}"),
        mock_querymt_tool_call("call-c", "parallel_c", "{}"),
    ];
    let mut seq = Sequence::new();
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_, _| Ok(MockChatResponse::with_tools("", calls.clone()).into()));
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_, _| Ok(MockChatResponse::text_only("done").into()));

    assert_eq!(harness.run().await, CycleOutcome::Completed);
    let log = log.lock().unwrap().clone();
    let position = |entry: &str| log.iter().position(|item| item == entry).unwrap();
    assert!(position("start:parallel_b") < position("end:parallel_a"));
    assert!(position("end:parallel_a") < position("start:serial"));
    assert!(position("end:parallel_b") < position("start:serial"));
    assert!(position("end:serial") < position("start:parallel_c"));
}

#[tokio::test]
async fn mixed_scheduler_skips_suffix_after_clarification_boundary() {
    let mut harness = TestHarness::new(vec![], None).await;
    let log = Arc::new(StdMutex::new(Vec::new()));
    harness.with_builtin_tools(vec![
        scheduling_tool(
            "clarify",
            ToolExecutionClass::ClarificationBoundary,
            0,
            "use option b",
            &log,
        ),
        scheduling_tool(
            "suffix",
            ToolExecutionClass::ParallelSafe,
            0,
            "suffix",
            &log,
        ),
    ]);
    let calls = vec![
        mock_querymt_tool_call("call-q", "clarify", "{}"),
        mock_querymt_tool_call("call-suffix", "suffix", "{}"),
    ];
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .returning(move |_, _| Ok(MockChatResponse::with_tools("", calls.clone()).into()))
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .returning(|_, _| Ok(MockChatResponse::text_only("done").into()))
        .times(1);
    let outcome = harness.run().await;

    assert_eq!(outcome, CycleOutcome::Completed);
    assert!(
        !log.lock()
            .unwrap()
            .iter()
            .any(|entry| entry.contains("suffix"))
    );
}

#[tokio::test]
async fn mixed_scheduler_cancellation_stores_one_result_per_call() {
    let mut harness = TestHarness::new(vec![], None).await;
    let log = Arc::new(StdMutex::new(Vec::new()));
    let cancelling: Arc<dyn AgentTool> = Arc::new(SchedulingTool {
        name: "cancel",
        class: ToolExecutionClass::SerialStateful,
        delay_ms: 0,
        result: "cancelled",
        log: log.clone(),
        cancel_on_start: true,
        write_path: None,
    });
    harness.with_builtin_tools(vec![
        cancelling,
        scheduling_tool("after_a", ToolExecutionClass::ParallelSafe, 0, "a", &log),
        scheduling_tool("after_b", ToolExecutionClass::ParallelSafe, 0, "b", &log),
    ]);
    let calls = vec![
        mock_querymt_tool_call("call-cancel", "cancel", "{}"),
        mock_querymt_tool_call("call-a", "after_a", "{}"),
        mock_querymt_tool_call("call-b", "after_b", "{}"),
    ];
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .returning(move |_, _| Ok(MockChatResponse::with_tools("", calls.clone()).into()))
        .times(1);

    assert_eq!(harness.run().await, CycleOutcome::Cancelled);
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|entry| entry.starts_with("start:"))
            .count(),
        1
    );
    let stored = harness.stored_messages.lock().unwrap();
    let result_call_ids: BTreeSet<_> = stored
        .iter()
        .flat_map(|message| message.parts.iter())
        .filter_map(|part| match part {
            querymt_agent_core::model::MessagePart::ToolResult { call_id, .. } => {
                Some(call_id.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        result_call_ids,
        BTreeSet::from(["call-a", "call-b", "call-cancel"])
    );
}

fn edit_args(path: &std::path::Path, old: &str, new: &str) -> String {
    json!({
        "file_path": path.to_str().unwrap(),
        "old_string": old,
        "new_string": new,
    })
    .to_string()
}

/// Regression for the lost-update incident: several real `edit` calls on one
/// file in a single response must all persist.
#[tokio::test]
async fn same_file_edits_in_one_batch_all_persist() {
    let mut harness = TestHarness::new(vec![], None).await;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("design.md");
    let lines: Vec<String> = (0..8).map(|i| format!("line-{i}")).collect();
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();

    harness.with_builtin_tools(vec![Arc::new(crate::tools::builtins::EditTool::new())]);
    let calls: Vec<_> = (0..8)
        .map(|i| {
            mock_querymt_tool_call(
                &format!("call-{i}"),
                "edit",
                &edit_args(&path, &format!("line-{i}"), &format!("edited-{i}")),
            )
        })
        .collect();
    expect_tool_batch_then_done(&harness, calls, true).await;

    assert_eq!(harness.run().await, CycleOutcome::Completed);

    let content = std::fs::read_to_string(&path).unwrap();
    for i in 0..8 {
        assert!(
            content.contains(&format!("edited-{i}")),
            "edit {i} was lost: {content}"
        );
        assert!(!content.contains(&format!("line-{i}\n")));
    }
    let results = stored_tool_results(&harness);
    let expected: Vec<_> = (0..8).map(|i| (format!("call-{i}"), false)).collect();
    assert_eq!(results, expected, "results must be in call order, all ok");
}

/// Edit B's `old_string` only exists once edit A has been applied, so the batch
/// only succeeds if A runs to completion before B starts.
#[tokio::test]
async fn dependent_same_file_edits_run_in_model_order() {
    let mut harness = TestHarness::new(vec![], None).await;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("a.md");
    std::fs::write(&path, "alpha\n").unwrap();

    harness.with_builtin_tools(vec![Arc::new(crate::tools::builtins::EditTool::new())]);
    let calls = vec![
        mock_querymt_tool_call("call-a", "edit", &edit_args(&path, "alpha", "beta")),
        mock_querymt_tool_call("call-b", "edit", &edit_args(&path, "beta", "gamma")),
    ];
    expect_tool_batch_then_done(&harness, calls, true).await;

    assert_eq!(harness.run().await, CycleOutcome::Completed);

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "gamma\n");
    assert_eq!(
        stored_tool_results(&harness),
        vec![("call-a".to_string(), false), ("call-b".to_string(), false)]
    );
}

/// Calls on different files, and calls from tools that declare no access, are
/// not serialized behind a conflicting pair.
#[tokio::test]
async fn non_conflicting_writes_still_overlap_while_conflicting_ones_serialize() {
    let mut harness = TestHarness::new(vec![], None).await;
    let log = Arc::new(StdMutex::new(Vec::new()));
    let shared = std::path::PathBuf::from("/ws/shared.md");
    let other = std::path::PathBuf::from("/ws/other.md");
    harness.with_builtin_tools(vec![
        writing_tool("w1", &shared, 30, false, &log),
        writing_tool("w2", &shared, 0, false, &log),
        writing_tool("w3", &other, 30, false, &log),
    ]);
    let calls = vec![
        mock_querymt_tool_call("call-1", "w1", "{}"),
        mock_querymt_tool_call("call-2", "w2", "{}"),
        mock_querymt_tool_call("call-3", "w3", "{}"),
    ];
    expect_tool_batch_then_done(&harness, calls, true).await;

    assert_eq!(harness.run().await, CycleOutcome::Completed);

    let log = log.lock().unwrap().clone();
    let position = |entry: &str| log.iter().position(|item| item == entry).unwrap();
    // Same file: w2 starts only after w1 finished.
    assert!(position("end:w1") < position("start:w2"));
    // Different file: w3 overlaps with w1.
    assert!(position("start:w3") < position("end:w1"));
}

/// A call waiting on a conflicting earlier call still gets exactly one
/// (cancelled) result when the user cancels, and never starts.
#[tokio::test]
async fn cancellation_while_conflicting_call_waits_yields_one_result_per_call() {
    let mut harness = TestHarness::new(vec![], None).await;
    let log = Arc::new(StdMutex::new(Vec::new()));
    let shared = std::path::PathBuf::from("/ws/shared.md");
    harness.with_builtin_tools(vec![
        writing_tool("first", &shared, 0, true, &log),
        writing_tool("second", &shared, 0, false, &log),
        writing_tool("third", &shared, 0, false, &log),
    ]);
    let calls = vec![
        mock_querymt_tool_call("call-1", "first", "{}"),
        mock_querymt_tool_call("call-2", "second", "{}"),
        mock_querymt_tool_call("call-3", "third", "{}"),
    ];
    expect_tool_batch_then_done(&harness, calls, false).await;

    assert_eq!(harness.run().await, CycleOutcome::Cancelled);

    let started: Vec<_> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|entry| entry.starts_with("start:"))
        .cloned()
        .collect();
    assert_eq!(started, vec!["start:first".to_string()]);

    let results = stored_tool_results(&harness);
    let ids: Vec<_> = results.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["call-1", "call-2", "call-3"], "one result per call");
    // The calls that were still waiting report cancellation.
    assert!(results[1].1 && results[2].1);
}

#[tokio::test]
async fn test_single_tool_call_cycle() {
    let mut harness = TestHarness::new(vec![], None).await;
    let tool_call = mock_querymt_tool_call("call-1", "remote_tool", "{}");
    let mut seq = Sequence::new();

    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_| Ok(MockChatResponse::with_tools("", vec![tool_call.clone()]).into()));
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(MockChatResponse::text_only("done").into()));
    harness
        .provider_mut()
        .await
        .expect_call_tool()
        .returning(|_, _| {
            Ok(vec![querymt::chat::ToolResultPart::Text {
                text: "tool output".to_string(),
            }])
        })
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let outcome = harness.run().await;

    assert_eq!(outcome, CycleOutcome::Completed);
}

/// Per-step bookkeeping spans that are exported only at debug level.
const BOOKKEEPING_SPANS: [&str; 7] = [
    "middleware.driver",
    "agent.execution.middleware.turn_start",
    "agent.execution.middleware.step_start",
    "agent.execution.middleware.after_llm",
    "agent.execution.middleware.turn_end",
    "agent.tool.side_effects",
    "agent.request.cache_breakpoints",
];

/// Run one turn with a tool call and a final answer and return the spans
/// exported at info level (`info_level`) or at every level.
async fn spans_of_a_tool_turn(info_level: bool) -> Vec<opentelemetry_sdk::trace::SpanData> {
    use querymt_agent_services::tools::trace_support::genai_trace::{capture, capture_info};

    let mut harness = TestHarness::new(vec![], None).await;
    // A middleware that changes nothing, so the driver spans have a driver to name.
    harness.install_stop_recovery(ScriptedMiddleware::default(), 5);
    let tool_call = mock_querymt_tool_call("call-1", "remote_tool", "{}");
    let mut seq = Sequence::new();
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_| Ok(MockChatResponse::with_tools("", vec![tool_call.clone()]).into()));
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(MockChatResponse::text_only("done").into()));
    harness
        .provider_mut()
        .await
        .expect_call_tool()
        .returning(|_, _| Ok(vec![ToolResultPart::text("tool output")]))
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);
    let turn = harness.run();
    let (outcome, spans) = if info_level {
        capture_info(turn).await
    } else {
        capture(turn).await
    };
    assert_eq!(outcome, CycleOutcome::Completed);
    spans
}

/// Default telemetry level (info): the per-step bookkeeping spans are not
/// exported, the work spans are.
#[tokio::test]
async fn default_level_omits_bookkeeping_spans_and_keeps_work_spans() {
    use querymt_agent_services::tools::trace_support::genai_trace::attr;

    let spans = spans_of_a_tool_turn(true).await;
    let names: Vec<&str> = spans.iter().map(|span| span.name.as_ref()).collect();
    for name in BOOKKEEPING_SPANS {
        assert!(!names.contains(&name), "{name} exported at info: {names:?}");
    }
    let operation = |wanted: &str| {
        spans.iter().any(|span| {
            attr(span, "gen_ai.operation.name")
                == Some(&opentelemetry::Value::from(wanted.to_string()))
        })
    };
    assert!(
        names.contains(&"agent.tool.invoke"),
        "agent.tool.invoke span missing: {names:?}"
    );
    assert!(operation("chat"), "model request span missing: {names:?}");
    assert!(
        operation("execute_tool"),
        "execute_tool span missing: {names:?}"
    );
}

/// Debug level: the same turn exports the bookkeeping spans again.
#[tokio::test]
async fn debug_level_exports_bookkeeping_spans() {
    let spans = spans_of_a_tool_turn(false).await;
    let names: Vec<&str> = spans.iter().map(|span| span.name.as_ref()).collect();
    for name in [
        "middleware.driver",
        "agent.tool.side_effects",
        "agent.request.cache_breakpoints",
        "agent.execution.middleware.step_start",
    ] {
        assert!(names.contains(&name), "{name} missing at debug: {names:?}");
    }
}

/// Same-turn tool loop must keep encrypted reasoning on the second request.
///
/// `store=false` Responses continuation needs `encrypted_content` on the
/// assistant turn that is actually sent after the tool result. The live loop
/// already has that output; converting it with no target portable-projects it
/// away before `BeforeLlmCall`.
#[tokio::test]
async fn same_turn_tool_loop_keeps_encrypted_reasoning_on_second_request() {
    let mut harness = TestHarness::new(vec![], None).await;
    let mut seq = Sequence::new();
    let second_request = Arc::new(StdMutex::new(Vec::new()));
    let second_request_for_mock = second_request.clone();

    const ENCRYPTED: &str = "encrypted-continuation";
    let first_output = ChatOutput {
        response_id: Some("resp_loop".into()),
        status: Some(ChatOutputStatus::Completed),
        finish_reason: Some(FinishReason::ToolCalls),
        provenance: Some(ChatOutputProvenance {
            provider: "mock".into(),
            protocol: "responses".into(),
            model: "mock-model".into(),
            endpoint: "https://api.openai.com/v1/responses".into(),
        }),
        items: vec![
            ChatOutputItem::Reasoning(ChatReasoningItem {
                id: Some("rs_1".into()),
                summary: vec![ChatReasoningPart::text("thinking")],
                content: Vec::new(),
                encrypted_content: Some(ENCRYPTED.into()),
                signature: Some("sig".into()),
                status: None,
                extensions: Default::default(),
            }),
            ChatOutputItem::FunctionCall(ChatFunctionCallItem {
                item_id: Some("fc_1".into()),
                call_id: "call-1".into(),
                name: "remote_tool".into(),
                arguments: "{}".into(),
                status: None,
                extensions: Default::default(),
            }),
        ],
        ..ChatOutput::default()
    };

    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_| Ok(first_output.clone()));
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |messages| {
            *second_request_for_mock.lock().unwrap() = messages.to_vec();
            Ok(MockChatResponse::text_only("done").into())
        });
    harness
        .provider_mut()
        .await
        .expect_call_tool()
        .returning(|_, _| {
            Ok(vec![querymt::chat::ToolResultPart::Text {
                text: "tool output".to_string(),
            }])
        })
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let outcome = harness.run().await;
    assert_eq!(outcome, CycleOutcome::Completed);

    let second_request = second_request.lock().unwrap();
    let encrypted = second_request.iter().find_map(|message| {
        message.output()?.items.iter().find_map(|item| match item {
            ChatOutputItem::Reasoning(reasoning) => reasoning.encrypted_content.clone(),
            _ => None,
        })
    });
    assert_eq!(
        encrypted.as_deref(),
        Some(ENCRYPTED),
        "second same-turn request must keep encrypted reasoning on the outbound assistant turn"
    );
}

#[tokio::test]
async fn test_multiple_tool_calls_batch() {
    let mut harness = TestHarness::new(vec![], None).await;
    let tool_calls = vec![
        mock_querymt_tool_call("call-1", "remote_tool", "{}"),
        mock_querymt_tool_call("call-2", "remote_tool", "{}"),
    ];
    let mut seq = Sequence::new();

    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_| Ok(MockChatResponse::with_tools("", tool_calls.clone()).into()));
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(MockChatResponse::text_only("done").into()));
    harness
        .provider_mut()
        .await
        .expect_call_tool()
        .returning(|_, _| {
            Ok(vec![querymt::chat::ToolResultPart::Text {
                text: "tool output".to_string(),
            }])
        })
        .times(2);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let outcome = harness.run().await;

    assert_eq!(outcome, CycleOutcome::Completed);
}

#[tokio::test]
async fn test_cancel_before_llm_call() {
    let mut harness = TestHarness::new(vec![], None).await;
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    harness.env.cancellation_token.cancel();
    let outcome = harness.run().await;

    assert_eq!(outcome, CycleOutcome::Cancelled);
}

#[tokio::test]
async fn test_llm_error_returns_err() {
    let mut harness = TestHarness::new(vec![], None).await;
    harness
        .provider_mut()
        .await
        .expect_chat()
        .returning(|_| Err(LLMError::ProviderError("boom".into())))
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    harness.turn.history =
        crate::agent::execution::turn::History::load(&harness.env.session_handle)
            .await
            .unwrap();
    let result = crate::agent::execution::run_turn(
        &harness.config,
        &harness.env,
        &mut harness.turn,
        crate::agent::core::AgentMode::Build,
    )
    .await;

    assert!(result.is_err());
}

#[tokio::test]
async fn test_middleware_stops_execution() {
    let mut harness = TestHarness::new(vec![], None).await;
    // Rebuild config with the StopOnBeforeLlmCall middleware
    harness.config = Arc::new(
        crate::agent::agent_config_builder::AgentConfigBuilder::from_provider(
            harness.config.storage.clone(),
            harness.config.provider.clone(),
            harness.config.event_sink.journal().clone(),
        )
        .with_tool_policy(ToolPolicy::ProviderOnly)
        .with_middleware(stop_at_every_step())
        .build(),
    );
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let outcome = harness.run().await;

    assert!(
        matches!(
            &outcome,
            CycleOutcome::Stopped {
                stop_reason: StopReason::EndTurn,
                ..
            }
        ),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn stop_at_run_start_sends_no_model_request() {
    use crate::middleware::{StepVerdict, Stop};
    let stopper = ScriptedMiddleware::default().turn_start([Act::Say(StepVerdict::Stop(
        Stop::new(querymt_agent_core::events::StopType::Other, "at start"),
    ))]);
    let mut harness = TestHarness::new(vec![], None).await;
    harness.install_stop_recovery(stopper.clone(), 5);
    // No `expect_chat`: a model request would fail the run.
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let outcome = harness.run().await;

    assert!(
        matches!(
            &outcome,
            CycleOutcome::Stopped { reason, .. } if reason == "at start"
        ),
        "{outcome:?}"
    );
    assert_eq!(stopper.count("turn_start"), 1);
    assert_eq!(
        stopper.count("step_start"),
        0,
        "the run ended before its first step"
    );
}

#[tokio::test]
async fn middleware_error_keeps_its_source() {
    use crate::agent::execution::TurnError;
    use crate::middleware::{MiddlewareError, StepVerdict};
    let failing = ScriptedMiddleware::default().step_start([Act::<StepVerdict>::Fail]);
    let mut harness = TestHarness::new(vec![], None).await;
    harness.install_stop_recovery(failing.clone(), 5);
    // No `expect_chat`: the run fails before a model request.
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let error = harness
        .run_result()
        .await
        .expect_err("a failing hook fails the run");

    match &error {
        TurnError::Middleware { name, source } => {
            assert_eq!(*name, "ScriptedMiddleware");
            assert!(
                matches!(source, MiddlewareError::ExecutionError(message) if message == "test error"),
                "{source:?}"
            );
        }
        other => panic!("expected a middleware error, got {other:?}"),
    }
    // The source is reachable through the standard chain, not only in the text.
    let source = std::error::Error::source(&error).expect("the error has a source");
    assert!(source.downcast_ref::<MiddlewareError>().is_some());
    assert!(error.llm_error().is_none());
}

/// The model is resolved before the run's environment exists, so a run that
/// starts cancelled never builds a provider and ends as cancelled. (The
/// scenarios of a provider that cannot be built, is built after a failure,
/// or is waited for are driven through the session actor, which resolves the
/// model: `provider_resolution_tests.rs`.)
#[tokio::test]
async fn resolve_model_for_a_cancelled_run_is_cancelled() {
    let harness = TestHarness::new(vec![], None).await;
    let cancelled = tokio_util::sync::CancellationToken::new();
    cancelled.cancel();

    let model = crate::agent::execution::resolve_model(
        &harness.config,
        &harness.env.session_handle,
        &cancelled,
    )
    .await
    .expect("a cancelled run is not an error");

    assert!(model.is_none(), "no model is resolved for a cancelled run");
}

/// Provider setup is its own span, not an attempt of a request, and it
/// happens once per run.
#[tokio::test]
async fn resolve_model_is_traced_as_provider_init_and_is_not_a_chat_retry() {
    use querymt_agent_services::tools::trace_support::genai_trace::{attr, capture};

    let harness = TestHarness::new(vec![], None).await;
    let token = tokio_util::sync::CancellationToken::new();

    let (model, spans) = capture(crate::agent::execution::resolve_model(
        &harness.config,
        &harness.env.session_handle,
        &token,
    ))
    .await;

    assert!(model.expect("resolves").is_some());
    let operations: Vec<_> = spans
        .iter()
        .filter(|span| span.name == "agent.llm.call_with_retry")
        .map(|span| attr(span, "operation").cloned())
        .collect();
    assert_eq!(
        operations,
        vec![Some(opentelemetry::Value::from("provider_init"))],
        "one setup retry wrapper and no chat attempt"
    );
    assert!(
        spans
            .iter()
            .any(|span| span.name == "agent.execution.provider_init"),
        "provider init span"
    );
}

#[tokio::test]
async fn continuation_at_the_end_of_a_run_sends_another_request() {
    use crate::middleware::EndVerdict;
    let continuer = ScriptedMiddleware::default().turn_end([
        Act::Notice("one more check", EndVerdict::Continue),
        Act::Say(EndVerdict::Finish),
    ]);
    let mut harness = TestHarness::new(vec![], None).await;
    harness.install_stop_recovery(continuer.clone(), 5);
    let seen = Arc::new(StdMutex::new(Vec::<String>::new()));
    let recorded = seen.clone();
    harness
        .provider_mut()
        .await
        .expect_chat()
        .returning(move |messages| {
            recorded.lock().unwrap().push(
                messages
                    .iter()
                    .map(|message| message.text())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            Ok(MockChatResponse::text_only("done").into())
        })
        .times(2);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let outcome = harness.run().await;

    assert_eq!(outcome, CycleOutcome::Completed);
    let seen = seen.lock().unwrap();
    assert!(!seen[0].contains("one more check"));
    assert!(
        seen[1].contains("one more check"),
        "the notice is sent with the continuation"
    );
}

#[tokio::test]
async fn notices_queued_before_a_stop_are_stored_when_the_stop_is_recovered() {
    use crate::middleware::{StepVerdict, Stop, StopVerdict};
    let queues = ScriptedMiddleware::default()
        .step_start([Act::Notice("kept across the stop", StepVerdict::Proceed)]);
    let stops_once = ScriptedMiddleware::default()
        .step_start([
            Act::Say(StepVerdict::Stop(Stop::new(
                querymt_agent_core::events::StopType::ModelTokenLimit,
                "cut off",
            ))),
            Act::Say(StepVerdict::Proceed),
        ])
        .stopped([Act::Say(StopVerdict::Recover)]);
    let mut harness = TestHarness::new(vec![], None).await;
    harness.install_stop_recovery(queues, 5);
    harness.config = {
        let mut config = (*harness.config).clone();
        config.middleware_drivers.push(Arc::new(stops_once));
        Arc::new(config)
    };
    let seen = Arc::new(StdMutex::new(Vec::<String>::new()));
    let recorded = seen.clone();
    harness
        .provider_mut()
        .await
        .expect_chat()
        .returning(move |messages| {
            recorded.lock().unwrap().push(
                messages
                    .iter()
                    .map(|message| message.text())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            Ok(MockChatResponse::text_only("done").into())
        })
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let outcome = harness.run().await;

    assert_eq!(outcome, CycleOutcome::Completed);
    assert!(seen.lock().unwrap()[0].contains("kept across the stop"));
}

#[tokio::test]
async fn test_tool_error_continues() {
    let mut harness = TestHarness::new(vec![], None).await;
    let tool_call = mock_querymt_tool_call("call-1", "remote_tool", "{}");
    let mut seq = Sequence::new();

    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_| Ok(MockChatResponse::with_tools("", vec![tool_call.clone()]).into()));
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(MockChatResponse::text_only("done").into()));
    harness
        .provider_mut()
        .await
        .expect_call_tool()
        .returning(|_, _| Err(LLMError::ProviderError("fail".into())))
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let outcome = harness.run().await;

    assert_eq!(outcome, CycleOutcome::Completed);
}

#[tokio::test]
async fn test_tool_binary_output_survives_follow_up_turn_until_compaction() {
    let mut harness = TestHarness::new(vec![], None).await;
    let tool_call = mock_querymt_tool_call("call-1", "remote_tool", "{}");
    let seen_history = Arc::new(StdMutex::new(None::<Vec<querymt::chat::ChatMessage>>));
    let seen_history_clone = seen_history.clone();
    let mut seq = Sequence::new();

    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_| Ok(MockChatResponse::with_tools("", vec![tool_call.clone()]).into()));
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |messages| {
            *seen_history_clone.lock().unwrap() = Some(messages.to_vec());
            Ok(MockChatResponse::text_only("done").into())
        });
    harness
        .provider_mut()
        .await
        .expect_call_tool()
        .returning(|_, _| {
            Ok(vec![
                querymt::chat::ToolResultPart::Attachment(Box::new(
                    querymt::chat::MediaPart::new(
                        querymt::chat::MediaKind::Image,
                        Some("image/png".parse().unwrap()),
                        querymt::chat::MediaSource::Inline {
                            data: vec![0u8; 32],
                        },
                    )
                    .unwrap(),
                )),
                querymt::chat::ToolResultPart::Attachment(Box::new(
                    querymt::chat::MediaPart::new(
                        querymt::chat::MediaKind::Document,
                        Some("application/pdf".parse().unwrap()),
                        querymt::chat::MediaSource::Inline {
                            data: vec![1u8; 64],
                        },
                    )
                    .unwrap(),
                )),
                querymt::chat::ToolResultPart::Text {
                    text: "small text".to_string(),
                },
            ])
        })
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let outcome = harness.run().await;

    assert_eq!(outcome, CycleOutcome::Completed);

    let history = seen_history
        .lock()
        .unwrap()
        .clone()
        .expect("second chat should capture history");
    let tool_result_message = history
        .iter()
        .find(|msg| msg.has_tool_result())
        .expect("history should contain tool result message");

    let tool_result_content = tool_result_message
        .portable_input_parts()
        .into_iter()
        .find_map(|part| match part {
            querymt::chat::ChatInputPart::ToolResult(result) => Some(result),
            _ => None,
        })
        .expect("tool result part should exist");

    assert!(matches!(
        &tool_result_content.parts[0],
        querymt::chat::ToolResultPart::Attachment(_)
    ));
    assert!(matches!(
        &tool_result_content.parts[1],
        querymt::chat::ToolResultPart::Attachment(_)
    ));
    assert!(matches!(
        &tool_result_content.parts[2],
        querymt::chat::ToolResultPart::Text { text } if text == "small text"
    ));
}

/// An aliased spelling (`filePath`, `oldString`, ...) and the canonical spelling
/// name the same file. Access is declared from the normalised arguments, so the
/// dependent edits are serialized and applied in model order.
#[tokio::test]
async fn aliased_and_canonical_edits_on_one_file_run_in_order() {
    let mut harness = TestHarness::new(vec![], None).await;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("a.md");
    std::fs::write(&path, "alpha\n").unwrap();

    harness.with_builtin_tools(vec![Arc::new(crate::tools::builtins::EditTool::new())]);
    let aliased = json!({
        "filePath": path.to_str().unwrap(),
        "oldString": "alpha",
        "newString": "beta",
    })
    .to_string();
    let calls = vec![
        mock_querymt_tool_call("call-a", "edit", &aliased),
        mock_querymt_tool_call("call-b", "edit", &edit_args(&path, "beta", "gamma")),
    ];
    expect_tool_batch_then_done(&harness, calls, true).await;

    assert_eq!(harness.run().await, CycleOutcome::Completed);

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "gamma\n");
    assert_eq!(
        stored_tool_results(&harness),
        vec![("call-a".to_string(), false), ("call-b".to_string(), false)]
    );
}

/// Raw arguments name disjoint files, but a pre-tool hook redirects both calls
/// to one file. The scheduler plans from the post-hook arguments, so the calls
/// never overlap.
#[tokio::test]
async fn hook_redirected_disjoint_writes_never_run_concurrently() {
    let mut harness = TestHarness::new(vec![], None).await;
    let dir = TempDir::new().unwrap();
    let shared = dir.path().join("shared.md");
    let log = Arc::new(StdMutex::new(Vec::new()));
    let first = path_tool("pw1", ToolExecutionClass::ParallelSafe, 40, &log);
    let second = path_tool("pw2", ToolExecutionClass::ParallelSafe, 0, &log);
    let seen = second.seen_args.clone();
    harness.with_builtin_tools_and_hooks(
        vec![Arc::new(first), Arc::new(second)],
        pre_tool_hooks(&[
            ("pw1", redirect_hook(&shared)),
            ("pw2", redirect_hook(&shared)),
        ]),
    );
    let calls = vec![
        mock_querymt_tool_call(
            "call-1",
            "pw1",
            &json!({"path": dir.path().join("a.md").to_str().unwrap()}).to_string(),
        ),
        mock_querymt_tool_call(
            "call-2",
            "pw2",
            &json!({"path": dir.path().join("b.md").to_str().unwrap()}).to_string(),
        ),
    ];
    expect_tool_batch_then_done(&harness, calls, true).await;

    assert_eq!(harness.run().await, CycleOutcome::Completed);

    let log = log.lock().unwrap().clone();
    let position = |entry: &str| log.iter().position(|item| item == entry).unwrap();
    assert!(
        position("end:pw1") < position("start:pw2"),
        "redirected writers must be serialized: {log:?}"
    );
    assert_eq!(
        seen.lock().unwrap().clone(),
        vec![json!({"path": shared.to_str().unwrap()})],
        "the tool sees the hook-adjusted arguments"
    );
    assert_eq!(
        stored_tool_results(&harness),
        vec![("call-1".to_string(), false), ("call-2".to_string(), false)]
    );
}

/// Calls after a stateful barrier are prepared (and their hooks run) only after
/// the barrier completed, so they observe its effects. Calls before the barrier
/// are prepared before it ran.
#[tokio::test]
async fn hooks_of_calls_after_a_stateful_barrier_observe_its_effects() {
    let mut harness = TestHarness::new(vec![], None).await;
    let dir = TempDir::new().unwrap();
    let marker = dir.path().join("state.marker");
    let hook_log = dir.path().join("hooks.log");
    let log = Arc::new(StdMutex::new(Vec::new()));
    let mut barrier = path_tool("serial", ToolExecutionClass::SerialStateful, 0, &log);
    barrier.create_marker = Some(marker.clone());
    harness.with_builtin_tools_and_hooks(
        vec![
            Arc::new(path_tool(
                "before",
                ToolExecutionClass::ParallelSafe,
                0,
                &log,
            )),
            Arc::new(barrier),
            Arc::new(path_tool(
                "after",
                ToolExecutionClass::ParallelSafe,
                0,
                &log,
            )),
        ],
        pre_tool_hooks(&[
            ("before", probe_hook("before", &marker, &hook_log)),
            ("after", probe_hook("after", &marker, &hook_log)),
        ]),
    );
    let calls = vec![
        mock_querymt_tool_call("call-1", "before", "{}"),
        mock_querymt_tool_call("call-2", "serial", "{}"),
        mock_querymt_tool_call("call-3", "after", "{}"),
    ];
    expect_tool_batch_then_done(&harness, calls, true).await;

    assert_eq!(harness.run().await, CycleOutcome::Completed);

    assert_eq!(
        read_lines(&hook_log),
        vec!["before:no-marker".to_string(), "after:marker".to_string()]
    );
    assert_eq!(
        stored_tool_results(&harness),
        vec![
            ("call-1".to_string(), false),
            ("call-2".to_string(), false),
            ("call-3".to_string(), false)
        ]
    );
}

/// Calls skipped after a clarification boundary are never prepared: their
/// hooks do not run and they get a synthetic result in model order.
#[tokio::test]
async fn clarification_skips_later_calls_without_running_their_hooks() {
    let mut harness = TestHarness::new(vec![], None).await;
    let dir = TempDir::new().unwrap();
    let marker = dir.path().join("never");
    let hook_log = dir.path().join("hooks.log");
    let log = Arc::new(StdMutex::new(Vec::new()));
    harness.with_builtin_tools_and_hooks(
        vec![
            scheduling_tool(
                "clarify",
                ToolExecutionClass::ClarificationBoundary,
                0,
                "use option b",
                &log,
            ),
            Arc::new(path_tool(
                "suffix",
                ToolExecutionClass::ParallelSafe,
                0,
                &log,
            )),
        ],
        pre_tool_hooks(&[("suffix", probe_hook("suffix", &marker, &hook_log))]),
    );
    let calls = vec![
        mock_querymt_tool_call("call-q", "clarify", "{}"),
        mock_querymt_tool_call("call-suffix", "suffix", "{}"),
    ];
    expect_tool_batch_then_done(&harness, calls, true).await;

    assert_eq!(harness.run().await, CycleOutcome::Completed);

    assert!(read_lines(&hook_log).is_empty(), "skipped call's hook ran");
    assert!(!log.lock().unwrap().iter().any(|e| e.contains("suffix")));
    let stored = stored_tool_results(&harness);
    assert_eq!(
        stored.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["call-q", "call-suffix"]
    );
}

/// Cancellation inside a barrier leaves later calls unprepared (no hooks) but
/// still yields exactly one cancelled result per call, in model order.
#[tokio::test]
async fn cancellation_leaves_later_calls_unprepared_with_ordered_results() {
    let mut harness = TestHarness::new(vec![], None).await;
    let dir = TempDir::new().unwrap();
    let marker = dir.path().join("never");
    let hook_log = dir.path().join("hooks.log");
    let log = Arc::new(StdMutex::new(Vec::new()));
    let mut cancelling = path_tool("cancel", ToolExecutionClass::SerialStateful, 0, &log);
    cancelling.cancel_on_start = true;
    harness.with_builtin_tools_and_hooks(
        vec![
            Arc::new(cancelling),
            Arc::new(path_tool(
                "later",
                ToolExecutionClass::ParallelSafe,
                0,
                &log,
            )),
        ],
        pre_tool_hooks(&[("later", probe_hook("later", &marker, &hook_log))]),
    );
    let calls = vec![
        mock_querymt_tool_call("call-1", "cancel", "{}"),
        mock_querymt_tool_call("call-2", "later", "{}"),
    ];
    expect_tool_batch_then_done(&harness, calls, false).await;

    assert_eq!(harness.run().await, CycleOutcome::Cancelled);

    assert!(
        read_lines(&hook_log).is_empty(),
        "unprepared call's hook ran"
    );
    assert!(!log.lock().unwrap().iter().any(|e| e.contains("later")));
    let stored = stored_tool_results(&harness);
    assert_eq!(
        stored.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["call-1", "call-2"]
    );
    assert!(stored[1].1, "unstarted call gets an error result");
}

/// Raw model arguments (aliased spellings, odd whitespace) stay byte-for-byte in
/// the stored assistant output and are what the next provider request replays,
/// while execution, events and the stored tool-result record use the canonical,
/// hook-adjusted effective arguments.
#[tokio::test]
async fn raw_arguments_stay_in_history_while_execution_uses_effective_arguments() {
    let mut harness = TestHarness::new(vec![], None).await;
    let dir = TempDir::new().unwrap();
    let requested = dir.path().join("requested.md");
    let redirected = dir.path().join("redirected.md");
    std::fs::write(&requested, "alpha\n").unwrap();
    std::fs::write(&redirected, "alpha\n").unwrap();

    let updated_input = json!({
        "filePath": redirected.to_str().unwrap(),
        "oldString": "alpha",
        "newString": "beta"
    });
    harness.with_builtin_tools_and_hooks(
        vec![Arc::new(crate::tools::builtins::EditTool::new())],
        pre_tool_hooks(&[("edit", rewrites_input(updated_input))]),
    );
    let mut events = harness.config.event_sink.fanout().subscribe();

    // Aliased spellings plus irregular whitespace: only a byte-exact copy of the
    // model output can reproduce this string.
    let raw_arguments = format!(
        "{{ \"filePath\" : {}, \"oldString\":\"alpha\" ,\"newString\" : \"gamma\" }}",
        serde_json::to_string(requested.to_str().unwrap()).unwrap()
    );
    let calls = vec![mock_querymt_tool_call("call-1", "edit", &raw_arguments)];

    // Capture what the second provider request replays for the assistant turn.
    let replayed: Arc<StdMutex<Vec<(String, String)>>> = Arc::new(StdMutex::new(Vec::new()));
    let captured = replayed.clone();
    let mut seq = Sequence::new();
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_, _| Ok(MockChatResponse::with_tools("", calls.clone()).into()));
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |messages, _| {
            *captured.lock().unwrap() = messages
                .iter()
                .flat_map(|m| m.function_calls())
                .map(|call| (call.call_id.clone(), call.arguments.clone()))
                .collect();
            Ok(MockChatResponse::text_only("done").into())
        });

    assert_eq!(harness.run().await, CycleOutcome::Completed);

    // Execution used the hook-adjusted effective target and values.
    assert_eq!(std::fs::read_to_string(&redirected).unwrap(), "beta\n");
    assert_eq!(std::fs::read_to_string(&requested).unwrap(), "alpha\n");

    let effective = json!({
        "file_path": redirected.to_str().unwrap(),
        "old_string": "alpha",
        "new_string": "beta",
    });

    let stored = harness.stored_messages.lock().unwrap().clone();
    // The assistant record keeps the raw arguments exactly as emitted.
    let stored_calls: Vec<_> = stored
        .iter()
        .flat_map(|message| message.function_calls())
        .collect();
    assert_eq!(stored_calls.len(), 1);
    assert_eq!(stored_calls[0].function.arguments, raw_arguments);

    // The tool-result record carries the canonical effective arguments.
    let result_arguments: Vec<String> = stored
        .iter()
        .flat_map(|message| message.parts.iter())
        .filter_map(|part| match part {
            querymt_agent_core::model::MessagePart::ToolResult {
                tool_arguments: Some(arguments),
                ..
            } => Some(arguments.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(result_arguments.len(), 1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&result_arguments[0]).unwrap(),
        effective
    );

    // Provider replay reads the raw assistant output, not the effective record.
    assert_eq!(
        replayed.lock().unwrap().clone(),
        vec![("call-1".to_string(), raw_arguments.clone())]
    );

    // The start event reports the effective arguments.
    let deadline = Duration::from_secs(5);
    let started = loop {
        let envelope = tokio::time::timeout(deadline, events.recv())
            .await
            .expect("ToolCallStart published")
            .expect("fanout open");
        if let AgentEventKind::ToolCallStart { arguments, .. } = envelope.kind() {
            break arguments.clone();
        }
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&started).unwrap(),
        effective
    );
}

// ── Native repository-knowledge delivery (tasks 5.6) ────────────────────────

mod repository_delivery {
    use super::*;
    use querymt_agent_core::model::MessagePart;

    /// `(call_id, is_error, text)` of stored tool results and the stored
    /// hook-context parts `(handler, tool_use_id, content)`, with the part
    /// index of each so ordering can be checked.
    struct Stored {
        results: Vec<(String, bool, String)>,
        contexts: Vec<(String, Option<String>, String)>,
        contexts_follow_results: bool,
    }

    fn stored(harness: &TestHarness) -> Stored {
        let mut out = Stored {
            results: Vec::new(),
            contexts: Vec::new(),
            contexts_follow_results: true,
        };
        for message in harness.stored_messages.lock().unwrap().iter() {
            let mut seen_context = false;
            for part in &message.parts {
                match part {
                    MessagePart::ToolResult {
                        call_id,
                        is_error,
                        content,
                        ..
                    } => {
                        out.contexts_follow_results &= !seen_context;
                        let text = content
                            .iter()
                            .filter_map(|b| b.as_text())
                            .collect::<Vec<_>>()
                            .join("\n");
                        out.results.push((call_id.clone(), *is_error, text));
                    }
                    MessagePart::HookContext {
                        handler_id,
                        tool_use_id,
                        content,
                        ..
                    } => {
                        seen_context = true;
                        out.contexts.push((
                            handler_id.clone(),
                            tool_use_id.clone(),
                            content.clone(),
                        ));
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// A provider that lists its tools runs only those: a call of another
    /// name is unavailable, as under a policy without provider tools.
    #[tokio::test]
    async fn a_tool_the_provider_does_not_list_is_unavailable() {
        let listed = querymt::chat::Tool {
            tool_type: "function".into(),
            function: querymt::chat::FunctionTool {
                name: "lookup".into(),
                description: "listed".into(),
                parameters: json!({"type": "object"}),
                strict: None,
            },
        };
        let mut harness = TestHarness::new_with_tools(vec![], None, vec![listed]).await;
        harness.env.tool_config.policy = ToolPolicy::BuiltInAndProvider;
        harness.provider_mut().await.expect_call_tool().times(0);
        let calls = vec![mock_querymt_tool_call("call-1", "unlisted", "{}")];
        expect_tool_batch_then_done(&harness, calls, true).await;
        assert_eq!(harness.run().await, CycleOutcome::Completed);
        let out = stored(&harness);
        assert_eq!(out.results.len(), 1);
        let (_, is_error, text) = &out.results[0];
        assert!(*is_error && text.contains("not available"), "{text}");
    }
}
