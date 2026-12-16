//! The two mode-reminder tests of the kernel's `agent/history_consistency_tests.rs`, moved
//! with `AgentModeMiddleware` (task 8.8; DEV-150 point 1; names and assertions are
//! unchanged). They run the real loop over the kernel's `Run`/`Setup`/`ScriptedProvider`
//! rig (`querymt_agent_runtime::test_utils::history_rig`); the copy this file held is
//! deleted (task 9.5, deviations.md DEV-195, the user's answer Q4).

use std::sync::Arc;

use querymt::chat::{ChatMessage, ChatOutput, FinishReason};
use querymt_agent_core::history::filter_to_effective_history;
use querymt_agent_core::model::{AgentMessage, MessagePart, NoticeSource};
use querymt_agent_runtime::extension::AgentRuntimeBuilder;
use querymt_agent_runtime::extension::hook_stages::PreCompactionRequest;
use querymt_agent_runtime::extension::hook_stages::PreCompactionResult;
use querymt_agent_runtime::extension::scripted_stage_tests::{
    Scripted, Stages, state_owner_rules_and_workspace_changes,
};
use querymt_agent_runtime::middleware::Middleware;
use querymt_agent_runtime::test_utils::history_rig::{Run, ScriptedProvider, Setup, done, usage};
use querymt_agent_runtime::test_utils::{CompactionTrigger, mock_querymt_tool_call};

use crate::AgentModeMiddleware;

// ---- scripted replies ----

/// A reply that calls `write_file` once and reports `used` tokens of context.
fn write_call(index: usize, used: u32) -> ChatOutput {
    ChatOutput::from_projections(
        None,
        Some("writing".into()),
        Some(vec![mock_querymt_tool_call(
            &format!("write-{index}"),
            "write_file",
            &serde_json::json!({"path": format!("step-{index}.txt"), "content": "x"}).to_string(),
        )]),
        Some(usage(used)),
        Some(FinishReason::ToolCalls),
    )
}

fn text_of(messages: &[ChatMessage]) -> String {
    serde_json::to_string(messages).unwrap()
}
/// The stages of a run that has handlers: what `register` adds, and the two
/// predicates the hooks extension registers when it is enabled.
fn stages_with(register: impl FnOnce(&mut AgentRuntimeBuilder) + Send + 'static) -> Stages {
    Stages::new(|b| {
        state_owner_rules_and_workspace_changes(b);
        register(b);
    })
}

/// A `pre_compaction` handler that supplies the summary.
fn register_summary(b: &mut AgentRuntimeBuilder, summary: &str) {
    let summary = summary.to_string();
    b.handler::<PreCompactionRequest>(Scripted::<PreCompactionRequest>::with(move || {
        PreCompactionResult {
            custom_summary: Some(summary.clone()),
            ..Default::default()
        }
    }));
}

fn custom_summary_hooks(summary: &str) -> Stages {
    let summary = summary.to_string();
    stages_with(move |b| register_summary(b, &summary))
}

/// The messages stored after the compaction summary, in an effective history.
fn after_the_summary(effective: &[AgentMessage]) -> &[AgentMessage] {
    let at = effective
        .iter()
        .position(|message| {
            message
                .parts
                .iter()
                .any(|part| matches!(part, MessagePart::Compaction { .. }))
        })
        .expect("the history holds a compaction summary");
    &effective[at + 1..]
}

fn notice_sources(message: &AgentMessage) -> Vec<NoticeSource> {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            MessagePart::Notice { source, .. } => Some(*source),
            _ => None,
        })
        .collect()
}

/// run-history-consistency / Continuation and mode reminder share one message.
#[tokio::test]
async fn continuation_and_mode_reminder_share_one_message() {
    use querymt_agent_runtime::agent::core::AgentMode;

    let provider = ScriptedProvider::new(false, |index| match index {
        0 => write_call(0, 900),
        _ => done(10),
    });
    let mut reminders = std::collections::HashMap::new();
    reminders.insert(AgentMode::Plan, "plan reminder".to_string());
    let run = Run::new(
        provider,
        compacting_run_setup(vec![Arc::new(AgentModeMiddleware::with_reminders(
            reminders,
        ))]),
    )
    .await;
    run.fixture
        .handle
        .local_session_ref(&run.session)
        .await
        .expect("session actor")
        .set_mode(AgentMode::Plan)
        .await
        .expect("set mode");

    run.prompt("run 0").await;

    let effective = filter_to_effective_history(run.stored().await);
    let notice_messages: Vec<_> = after_the_summary(&effective)
        .iter()
        .filter(|message| !notice_sources(message).is_empty())
        .collect();
    assert_eq!(
        notice_messages.len(),
        1,
        "one message after the summary holds the notices: {notice_messages:?}"
    );
    let mut sources = notice_sources(notice_messages[0]);
    sources.sort_by_key(|source| format!("{source:?}"));
    assert_eq!(sources, [NoticeSource::AgentMode, NoticeSource::Compaction]);
    run.assert_matches_a_reload(2);
}

/// The compaction in the middle of a run removes what the run had stored; the
/// next request stores it again.
fn compacting_run_setup(extra: Vec<Arc<dyn Middleware>>) -> Setup {
    let mut middleware: Vec<Arc<dyn Middleware>> = extra;
    middleware.push(Arc::new(CompactionTrigger::at_window(1000)));
    Setup {
        stages: Some(custom_summary_hooks("what happened so far")),
        middleware,
        ..Setup::default()
    }
}

fn count_parts(
    stored: &[querymt_agent_core::model::AgentMessage],
    matches: impl Fn(&MessagePart) -> bool,
) -> usize {
    stored
        .iter()
        .flat_map(|message| &message.parts)
        .filter(|part| matches(part))
        .count()
}

/// run-history-consistency / Mode reminder compacted away is stored again.
#[tokio::test]
async fn mode_reminder_compacted_away_is_stored_again() {
    use querymt_agent_runtime::agent::core::AgentMode;

    let provider = ScriptedProvider::new(false, |index| match index {
        0 => write_call(0, 900),
        _ => done(10),
    });
    let mut reminders = std::collections::HashMap::new();
    reminders.insert(AgentMode::Plan, "plan reminder".to_string());
    let run = Run::new(
        provider,
        compacting_run_setup(vec![Arc::new(AgentModeMiddleware::with_reminders(
            reminders,
        ))]),
    )
    .await;
    run.fixture
        .handle
        .local_session_ref(&run.session)
        .await
        .expect("session actor")
        .set_mode(AgentMode::Plan)
        .await
        .expect("set mode");

    run.prompt("run 0").await;

    let stored = run.stored().await;
    assert!(
        count_parts(&stored, |part| matches!(
            part,
            MessagePart::Compaction { .. }
        )) > 0
    );
    assert_eq!(
        count_parts(&stored, |part| matches!(
            part,
            MessagePart::Notice {
                source: NoticeSource::AgentMode,
                ..
            }
        )),
        2,
        "stored before the compaction and again after it"
    );
    assert!(text_of(&run.provider.seen()[1].messages).contains("plan reminder"));
    run.assert_matches_a_reload(2);
}
