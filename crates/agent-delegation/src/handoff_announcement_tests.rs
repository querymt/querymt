//! The kernel's handoff announcement as delegation uses it
//! (`LocalAgentHandle::announce_ownership_transfer`, deviations.md DEV-83).
//! Kept out of the `test-support` module `handoff_tests`, whose size is
//! pinned by `scripts/count-test-support.py`; it uses that module's helpers.

use super::handoff_tests::{coder_done, delegate, owner, workspace_of};
use crate::test_utils::{DelegateBehavior, TestHarness};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_runtime::session::backend::StorageBackend as _;
use querymt_agent_runtime::worktree::DelegationIsolation;

/// The announcement of a delegation handoff leaves no ordered stream of the
/// previous owner behind: no actor remains to retire it, so the announcing
/// step does (pins `announce_ownership_transfer`, which delegation calls in
/// place of the worktree package's `HandoffHost::announce_handoff`).
#[tokio::test]
async fn delegation_handoff_announcement_retires_the_previous_owners_stream() {
    let h = TestHarness::new_with_workspace(DelegateBehavior::AlwaysOk).await;
    let (d1, w1) = coder_done(&h).await;
    let coder_session = owner(&w1);

    delegate(
        &h,
        "agent1",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await
    .1
    .completed();

    let reviewer_session = owner(&workspace_of(&h, &d1.public_id).await);
    let journaled = h
        .storage
        .event_journal()
        .load_session_stream(&coder_session, None, None)
        .await
        .unwrap();
    let announced = journaled
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                AgentEventKind::WorktreeOwnershipTransferred { successor_session_id, .. }
                    if *successor_session_id == reviewer_session
            )
        })
        .count();
    assert_eq!(announced, 1, "announced once");
    assert_eq!(
        journaled
            .last()
            .map(|event| &event.kind)
            .map(|kind| matches!(kind, AgentEventKind::WorktreeOwnershipTransferred { .. })),
        Some(true),
        "the announcement is the tip of the previous owner's stream"
    );
    assert!(
        !h.config
            .event_sink
            .retire_session_stream(&coder_session)
            .await,
        "no live stream of the previous owner remains to retire"
    );
}
