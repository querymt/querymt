//! The fixtures of `delegation_loop_tests` that other packages' tests reuse
//! (task 8.3, deviations.md DEV-60 (a)): the orchestrator helpers and the
//! scenario of a managed verification that is cancelled. This module holds no
//! test; the tests are in `delegation_loop_tests` (`cfg(test)`).

use crate::DelegationOrchestrator;
use crate::test_utils::{DelegateBehavior, TestHarness};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_runtime::session::domain::{Delegation, DelegationStatus};
use std::sync::Arc;
use time::OffsetDateTime;

/// An orchestrator over the roster of `config`, bound to a fresh root handle.
/// The root is leaked: the orchestrator holds it weakly and tests end soon after.
pub(crate) fn orchestrator_for(
    parent: &Arc<querymt_agent_runtime::agent::LocalAgentHandle>,
) -> DelegationOrchestrator {
    orchestrator_with(parent, &Default::default())
}

/// [`orchestrator_for`] with explicit delegation settings.
pub(crate) fn orchestrator_with(
    parent: &Arc<querymt_agent_runtime::agent::LocalAgentHandle>,
    settings: &querymt_agent_runtime::config::DelegationSettings,
) -> DelegationOrchestrator {
    let root = Arc::new(querymt_agent_runtime::agent::LocalAgentHandle::from_config(
        parent.config.clone(),
    ));
    let orchestrator = DelegationOrchestrator::new(
        &root,
        crate::members::roster_of(parent).expect("the parent has a roster"),
        settings,
        None,
    );
    std::mem::forget(root);
    orchestrator
}

/// The built local member `id` of `parent`'s roster.
pub(crate) fn delegate_of(
    parent: &querymt_agent_runtime::agent::LocalAgentHandle,
    id: &str,
) -> Arc<querymt_agent_runtime::agent::LocalAgentHandle> {
    crate::members::roster_of(parent)
        .expect("roster")
        .snapshot()
        .get(id)
        .and_then(|member| member.agent().and_then(|agent| agent.as_local().cloned()))
        .expect("built local delegate")
}

/// What a composition's check sees while the verifier is live.
pub struct VerifyingScenario<'a> {
    pub config: &'a Arc<querymt_agent_runtime::agent::agent_config::AgentConfig>,
    pub parent_id: &'a str,
    pub delegation: &'a Delegation,
    pub activity: &'a [querymt_agent_runtime::control::delegation_notifications::DelegationUpdateNotification],
}

/// The scenario of `managed_verification_cancel_keeps_idle_child_and_live_cleanup_distinct`;
/// `while_verifying` runs once the verifier is live and its child is idle, and
/// a package with a remote route checks the owner's snapshot there.
pub async fn managed_verification_cancel_scenario(
    while_verifying: impl for<'a> FnOnce(
        VerifyingScenario<'a>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = ()> + 'a>,
    >,
) {
    use querymt_agent_runtime::control::delegation_notifications::{
        DelegationActivity, DelegationStage,
    };
    let mut harness = TestHarness::new(vec![], DelegateBehavior::AlwaysOk).await;
    harness.stop_harness_orchestrator();
    let config = harness.config.clone();
    let store = config.provider.history_store();
    let parent_id = harness.env.session_id.clone();
    let parent = store.get_session(&parent_id).await.unwrap().unwrap();
    let release_file = harness._temp_dir.path().join("verification-release");
    let entered_file = harness._temp_dir.path().join("verification-entered");
    let delegation = store
        .create_delegation(Delegation {
            id: 0,
            public_id: String::new(),
            session_id: parent.id,
            task_id: None,
            target_agent_id: "agent".into(),
            objective: "bounded verification cleanup".into(),
            objective_hash: querymt_agent_core::hash::RapidHash::new(b"bounded verification cleanup"),
            context: None,
            constraints: None,
            expected_output: None,
            verification_spec: Some(querymt_agent_services::verification::VerificationSpec {
                description: "wait for test release".into(),
                strategy: Default::default(),
                steps: vec![querymt_agent_services::verification::VerificationStep::ToolCall {
                    tool_name: "shell".into(),
                    arguments: serde_json::json!({"command": "sh", "args": ["-c", ": > \"$2\"; i=0; while test ! -f \"$1\" && test $i -lt 500; do i=$((i+1)); sleep 0.01; done; test -f \"$1\"", "qmt-verification", release_file, entered_file], "workdir": harness._temp_dir.path()}),
                    expectation: querymt_agent_services::verification::Expectation::Success,
                    error_message: None,
                }],
            }),
            status: DelegationStatus::Requested,
            isolation: Default::default(),
            retry_count: 0,
            created_at: OffsetDateTime::now_utc(),
            completed_at: None,
            planning_summary: None,
        })
        .await
        .unwrap();
    let mut verification_tools = querymt_agent_runtime::tools::ToolRegistry::new();
    verification_tools.add(Arc::new(
        querymt_agent_runtime::tools::builtins::ShellTool::new(),
    ));
    let settings = querymt_agent_runtime::config::DelegationSettings {
        verification: true,
        cancel_grace_secs: 2,
        ..Default::default()
    };
    let orchestrator = Arc::new({
        let mut orchestrator = orchestrator_with(&harness.delegator, &settings);
        orchestrator.tool_registry = Arc::new(verification_tools);
        orchestrator
    });
    let listener = orchestrator.start_listening(config.event_sink.fanout());
    let mut events = config.subscribe_events();
    config.emit_event(
        &parent_id,
        AgentEventKind::DelegationRequested {
            delegation: delegation.clone(),
            tool_call_id: None,
            batch_id: None,
            cycle_id: None,
            handoff_from: None,
        },
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.unwrap();
            if matches!(
                event.kind(),
                AgentEventKind::DelegationStageChanged {
                    stage: Some(DelegationStage::Verifying),
                    ..
                }
            ) {
                break;
            }
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !entered_file.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("actual verification shell must be waiting before cancellation");
    let activity = config.event_sink.live_delegation_activity(&parent_id);
    let child_id = activity[0].child_session_id.clone().unwrap();
    let local = delegate_of(&harness.delegator, "agent");
    let child = local
        .observe_session_runtimes(std::slice::from_ref(&child_id))
        .await
        .remove(&child_id)
        .unwrap();
    assert_eq!(
        child.phase,
        querymt_agent_runtime::agent::messages::SessionRuntimePhase::Idle
    );
    assert_eq!(activity[0].stage, Some(DelegationStage::Verifying));
    while_verifying(VerifyingScenario {
        config: &config,
        parent_id: &parent_id,
        delegation: &delegation,
        activity: &activity,
    })
    .await;
    assert!(
        store
            .transition_delegation_status(
                &delegation.public_id,
                DelegationStatus::Running,
                DelegationStatus::Cancelled
            )
            .await
            .unwrap()
    );
    config.emit_event(
        &parent_id,
        AgentEventKind::DelegationCancelRequested {
            delegation_id: delegation.public_id.clone(),
        },
    );
    config.emit_event(
        &parent_id,
        AgentEventKind::DelegationCancelled {
            delegation_id: delegation.public_id.clone(),
            reason: None,
        },
    );
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let event = events.recv().await.unwrap();
            if matches!(
                event.kind(),
                AgentEventKind::DelegationStageChanged {
                    stage: Some(DelegationStage::CancelRequested),
                    ..
                }
            ) {
                break;
            }
        }
    })
    .await
    .unwrap();
    let during = config.event_sink.live_delegation_activity(&parent_id);
    assert_eq!(during[0].activity, DelegationActivity::Live);
    assert_eq!(
        during[0].state,
        querymt_agent_runtime::control::delegation_notifications::DelegationUpdateState::Cancelled
    );
    assert_eq!(during[0].stage, Some(DelegationStage::CancelRequested));
    tokio::fs::write(release_file, "released").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let event = events.recv().await.unwrap();
            if matches!(
                event.kind(),
                AgentEventKind::DelegationStageChanged { stage: None, .. }
            ) {
                break;
            }
        }
    })
    .await
    .unwrap();
    assert!(
        config
            .event_sink
            .live_delegation_activity(&parent_id)
            .is_empty()
    );
    orchestrator.cancel_active_delegations().await;
    listener.abort();
}
