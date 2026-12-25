//! Delegations left running by an exited process are closed when their
//! parent session is loaded (design D7). The harness runs the real delegation
//! extension on a database file, so the stage the load raises reaches it and
//! the storage has a run-lease root.

use crate::handoff_tests::{coder_done, request, wait_terminal};
use crate::test_utils::{DelegateBehavior, TestHarness};
use querymt_agent_core::events::{AgentEvent, AgentEventKind, EventOrigin};
use querymt_agent_kernel::extension::hook_stages::SessionReconcile;
use querymt_agent_kernel::session::backend::StorageBackend;
use querymt_agent_kernel::session::domain::{
    Delegation, DelegationStatus, ForkOrigin, ForkPointType,
};
use querymt_agent_kernel::session::load_snapshot::load_session_snapshot;
use querymt_agent_kernel::session::projection::NewDurableEvent;
use querymt_agent_kernel::session::store::{RemoteSessionBookmark, SessionStore};
use querymt_agent_services::session::run_lease::RunLeaseRoot;
use querymt_agent_services::worktree::DelegationIsolation;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

const WAIT: Duration = Duration::from_secs(30);

async fn journal(h: &TestHarness, session_id: &str, kind: AgentEventKind) {
    h.storage
        .event_journal()
        .append_durable(&NewDurableEvent {
            session_seq: None,
            session_id: session_id.to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            source_node_id: None,
            source_seq: None,
            kind,
        })
        .await
        .expect("journal event");
}

/// A delegation of the parent session as an exited process left it: stored
/// `running`, requested in the journal without waking the listener, and, when
/// `linked`, forked into a child session (whose id is returned). The journal
/// is written directly: no listener runs it.
async fn left_by_exited_process(
    h: &TestHarness,
    isolation: DelegationIsolation,
    handoff_from: Option<&str>,
    linked: bool,
) -> (Delegation, String) {
    let parent = h.parent_session_id().to_owned();
    let delegation = h
        .turn
        .state
        .record_delegation(
            "agent".into(),
            "do the work".into(),
            None,
            None,
            None,
            isolation,
            h.env.turn_authority().stored_origin(),
        )
        .await
        .expect("record delegation");
    journal(
        h,
        &parent,
        AgentEventKind::DelegationRequested {
            delegation: delegation.clone(),
            tool_call_id: None,
            batch_id: None,
            cycle_id: None,
            handoff_from: handoff_from.map(str::to_owned),
        },
    )
    .await;
    let child = uuid::Uuid::new_v4().to_string();
    if linked {
        journal(
            h,
            &parent,
            AgentEventKind::SessionForked {
                parent_session_id: parent.clone(),
                child_session_id: child.clone(),
                target_agent_id: "agent".into(),
                origin: ForkOrigin::Delegation,
                fork_point_type: ForkPointType::ProgressEntry,
                fork_point_ref: delegation.public_id.clone(),
                instructions: None,
                selected_model_id: None,
                selected_provider_node_id: None,
            },
        )
        .await;
    }
    assert!(
        h.storage
            .transition_delegation_status(
                &delegation.public_id,
                DelegationStatus::Requested,
                DelegationStatus::Running,
            )
            .await
            .expect("claim"),
        "the delegation was requested"
    );
    (delegation, child)
}

/// The events of a served load snapshot of the parent session.
async fn load(h: &TestHarness) -> Vec<AgentEvent> {
    load_session_snapshot(
        &h.delegator,
        h.storage.view_store().expect("view store"),
        h.parent_session_id(),
    )
    .await
    .expect("snapshot")
    .audit
    .events
}

fn failures(events: &[AgentEvent], delegation_id: &str) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            AgentEventKind::DelegationFailed {
                delegation_id: id,
                error,
            } if id == delegation_id => Some(error.clone()),
            _ => None,
        })
        .collect()
}

async fn status(h: &TestHarness, delegation_id: &str) -> DelegationStatus {
    h.storage
        .get_delegation(delegation_id)
        .await
        .expect("get delegation")
        .expect("delegation exists")
        .status
}

#[tokio::test]
async fn running_delegation_of_an_exited_process() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, false).await;
    let (delegation, _child) =
        left_by_exited_process(&h, DelegationIsolation::Shared, None, true).await;

    // The served snapshot already holds the closing event.
    let events = load(&h).await;
    let failed = failures(&events, &delegation.public_id);
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].contains("exited"), "{}", failed[0]);
    assert_eq!(
        status(&h, &delegation.public_id).await,
        DelegationStatus::Failed
    );
}

#[tokio::test]
async fn requested_delegation_without_a_child_is_closed() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, false).await;
    let parent = h.parent_session_id().to_owned();
    // Recorded and requested, never claimed: the process died before its
    // listener handled the request.
    let delegation = h
        .turn
        .state
        .record_delegation(
            "agent".into(),
            "do the work".into(),
            None,
            None,
            None,
            DelegationIsolation::Shared,
            h.env.turn_authority().stored_origin(),
        )
        .await
        .expect("record delegation");
    journal(
        &h,
        &parent,
        AgentEventKind::DelegationRequested {
            delegation: delegation.clone(),
            tool_call_id: None,
            batch_id: None,
            cycle_id: None,
            handoff_from: None,
        },
    )
    .await;

    let events = load(&h).await;
    assert_eq!(failures(&events, &delegation.public_id).len(), 1);
    assert_eq!(
        status(&h, &delegation.public_id).await,
        DelegationStatus::Failed
    );
}

#[tokio::test]
async fn retained_worktree_is_named_on_closure() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, true).await;
    // D1 ran in worktree W, which stays retained with its owner.
    let (d1, worktree) = coder_done(&h).await;
    // D2 continued W by `handoff_from` and its process exited: the worktree
    // is recorded under D1, and the reason has to name it and D1.
    let (d2, _child) = left_by_exited_process(
        &h,
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
        false,
    )
    .await;

    let events = load(&h).await;
    let failed = failures(&events, &d2.public_id);
    assert_eq!(failed.len(), 1, "{failed:?}");
    let reason = &failed[0];
    assert!(reason.contains("exited"), "{reason}");
    assert!(reason.contains(&worktree.id.to_string()), "{reason}");
    assert!(
        reason.contains(&format!("`handoff_from` = {}", d1.public_id)),
        "{reason}"
    );
    assert!(
        reason.contains(&worktree.checkout_path.display().to_string()),
        "{reason}"
    );
}

/// The terminal events of the delegation in the parent's journal.
async fn terminals(h: &TestHarness, delegation_id: &str) -> Vec<AgentEventKind> {
    h.storage
        .event_journal()
        .load_delegation_terminals(h.parent_session_id(), &[delegation_id.to_owned()])
        .await
        .expect("journal")
        .into_iter()
        .map(|event| event.kind)
        .collect()
}

/// An earlier version could leave an open delegation with its event: the next
/// load ends it without recording another.
#[tokio::test]
async fn closure_interrupted_after_its_event_is_finished() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, false).await;
    let (delegation, _child) =
        left_by_exited_process(&h, DelegationIsolation::Shared, None, true).await;
    journal(
        &h,
        h.parent_session_id(),
        AgentEventKind::DelegationFailed {
            delegation_id: delegation.public_id.clone(),
            error: "exited".into(),
        },
    )
    .await;

    load(&h).await;
    assert_eq!(terminals(&h, &delegation.public_id).await.len(), 1);
    assert_eq!(
        status(&h, &delegation.public_id).await,
        DelegationStatus::Failed
    );
}

async fn reopen(h: &TestHarness, child: &str) {
    h.storage
        .patch_session_lifecycle(
            child,
            &querymt_agent_kernel::session::lifecycle::SessionLifecyclePatch {
                resolved: Some(false),
                archived: None,
                ..Default::default()
            },
        )
        .await
        .expect("reopen the child");
}

/// A delegation an exited process left running, with a stored child session
/// nobody has resolved or reopened yet.
async fn left_with_a_stored_child(h: &TestHarness) -> (Delegation, String) {
    let child = h
        .storage
        .create_session(
            None,
            None,
            Some(h.parent_session_id().to_owned()),
            Some(ForkOrigin::Delegation),
        )
        .await
        .expect("child session")
        .public_id;
    let (open, _) = left_by_exited_process(h, DelegationIsolation::Shared, None, false).await;
    journal(
        h,
        h.parent_session_id(),
        AgentEventKind::SessionForked {
            parent_session_id: h.parent_session_id().to_owned(),
            child_session_id: child.clone(),
            target_agent_id: open.target_agent_id.clone(),
            origin: ForkOrigin::Delegation,
            fork_point_type: ForkPointType::ProgressEntry,
            fork_point_ref: open.public_id.clone(),
            instructions: None,
            selected_model_id: None,
            selected_provider_node_id: None,
        },
    )
    .await;
    (open, child)
}

/// The closure's resolution can reach the child's owner after the user
/// reopened the child: the reopen wins.
#[tokio::test]
async fn closure_does_not_undo_a_reopen() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, false).await;
    let (open, child) = left_with_a_stored_child(&h).await;
    reopen(&h, &child).await;

    load(&h).await;
    assert_eq!(status(&h, &open.public_id).await, DelegationStatus::Failed);
    assert!(!h.session_lifecycle(&child).await.resolved);
}

/// Like every other ending, the closure marks the child session resolved,
/// once: a later load leaves a child the user reopened alone.
#[tokio::test]
async fn closure_resolves_the_child_session_once() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, false).await;
    let (open, child) = left_with_a_stored_child(&h).await;

    load(&h).await;
    assert_eq!(status(&h, &open.public_id).await, DelegationStatus::Failed);
    assert!(h.session_lifecycle(&child).await.resolved);

    reopen(&h, &child).await;
    load(&h).await;
    assert!(!h.session_lifecycle(&child).await.resolved);
    assert_eq!(terminals(&h, &open.public_id).await.len(), 1);
}

/// A delegation that outlasts shutdown's grace is reported by shutdown.
#[tokio::test]
async fn shutdown_reports_the_delegation_it_cuts_off() {
    let gate = tempfile::TempDir::new().expect("gate directory");
    let (entered, release) = (gate.path().join("entered"), gate.path().join("release"));
    let h = TestHarness::new_on_disk(
        DelegateBehavior::SessionStartGate {
            entered: entered.clone(),
            release: release.clone(),
        },
        false,
    )
    .await;
    let parent = h.parent_session_id().to_owned();
    let (delegation, _events) =
        request(&h, &parent, "agent", DelegationIsolation::Shared, None).await;
    tokio::time::timeout(WAIT, async {
        while !entered.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the delegate's session is being created");

    h.orchestrator.cancel_active_delegations().await;
    let events = terminals(&h, &delegation.public_id).await;
    assert!(
        matches!(
            events.as_slice(),
            [AgentEventKind::DelegationCancelled { .. }]
        ),
        "{events:?}"
    );
    assert_eq!(
        status(&h, &delegation.public_id).await,
        DelegationStatus::Cancelled
    );
    std::fs::write(&release, b"").expect("open the gate");
}

/// The worktree a cut-off delegation took over by handoff is registered under
/// the delegation that created it: shutdown's report still names it.
#[tokio::test]
async fn shutdown_names_the_worktree_a_delegation_continued() {
    let gate = tempfile::TempDir::new().expect("gate directory");
    let (entered, release) = (gate.path().join("entered"), gate.path().join("release"));
    // Open for the first delegate, closed for its successor.
    std::fs::write(&release, b"").expect("open the gate");
    let h = TestHarness::new_on_disk(
        DelegateBehavior::SessionStartGate {
            entered: entered.clone(),
            release: release.clone(),
        },
        true,
    )
    .await;
    let (d1, worktree) = coder_done(&h).await;
    h.orchestrator.wait_until_idle().await;
    std::fs::remove_file(&release).expect("close the gate");
    std::fs::remove_file(&entered).expect("the first delegate passed the gate");

    let parent = h.parent_session_id().to_owned();
    let (d2, _events) = request(
        &h,
        &parent,
        "agent",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    tokio::time::timeout(WAIT, async {
        while !entered.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the successor's session is being created");

    h.orchestrator.cancel_active_delegations().await;
    let events = terminals(&h, &d2.public_id).await;
    std::fs::write(&release, b"").expect("open the gate");
    let [
        AgentEventKind::DelegationCancelled {
            reason: Some(reason),
            ..
        },
    ] = events.as_slice()
    else {
        panic!("{events:?}");
    };
    assert!(reason.contains("shut down"), "{reason}");
    assert!(reason.contains(&worktree.id.to_string()), "{reason}");
}

/// A delegation whose lease cannot be taken is failed before it is claimed:
/// run without one, another process could close it and lose its result.
#[tokio::test]
async fn delegation_without_an_obtainable_lease_does_not_run() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, false).await;
    // A file where the lease directory belongs: every attempt is an I/O error.
    let leases = delegation_leases(&h);
    std::fs::create_dir_all(leases.parent().expect("run lease root")).expect("run lease root");
    std::fs::write(&leases, b"").expect("block the lease directory");

    let parent = h.parent_session_id().to_owned();
    let (delegation, mut events) =
        request(&h, &parent, "agent", DelegationIsolation::Shared, None).await;
    let terminal = wait_terminal(&mut events, &delegation.public_id).await;
    let crate::handoff_tests::Terminal::Failed(error) = terminal else {
        panic!("the delegation must not run");
    };
    assert!(error.contains("lease"), "{error}");
    assert_eq!(
        status(&h, &delegation.public_id).await,
        DelegationStatus::Failed
    );
}

/// The common case: an isolated delegation without `handoff_from` created
/// its own worktree, which stays retained with edits, and its process exited
/// before it ended. The worktree is recorded under the delegation itself.
#[tokio::test]
async fn stale_delegation_owning_its_worktree_is_named_on_closure() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, true).await;
    // W has edits and is recorded under D, whose process exited before D
    // ended: D is stored `running`, its child is linked in the journal and
    // nobody holds the child's lease.
    let (_, mut worktree) = coder_done(&h).await;
    let (d, _child) = left_by_exited_process(&h, DelegationIsolation::Isolated, None, true).await;
    worktree.ownership.delegation_id = Some(d.public_id.clone());
    h.workspace
        .as_ref()
        .expect("workspace")
        .service
        .registry()
        .update_workspace(worktree.clone())
        .await
        .expect("record the worktree under D");

    let events = load(&h).await;
    let failed = failures(&events, &d.public_id);
    assert_eq!(failed.len(), 1, "{failed:?}");
    let reason = &failed[0];
    assert!(reason.contains("exited"), "{reason}");
    assert!(reason.contains(&worktree.id.to_string()), "{reason}");
    assert!(
        reason.contains(&format!("`handoff_from` = {}", d.public_id)),
        "{reason}"
    );
    assert!(
        reason.contains(&worktree.checkout_path.display().to_string()),
        "{reason}"
    );
    assert_eq!(status(&h, &d.public_id).await, DelegationStatus::Failed);
}

const HELPER_PATH: &str = "exited_delegation_tests::hold_lease_helper";

/// Re-execute this test binary running the `#[ignore]` helper below, which
/// holds the lease `id` of the lease root `lease_root`.
fn spawn_helper(id: &str, lease_root: &Path, marker: &Path) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", HELPER_PATH, "--ignored", "--nocapture"])
        .env("QMT_LEASE_ID", id)
        .env("QMT_LEASE_ROOT", lease_root)
        .env("QMT_LEASE_MARKER", marker)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn wait_for_marker(marker: &Path) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !marker.exists() {
        assert!(
            Instant::now() < deadline,
            "helper never signalled readiness"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Helper process: take a lease (a session's run lease or a delegation's),
/// signal readiness, then hold it.
#[test]
#[ignore]
fn hold_lease_helper() {
    let root = RunLeaseRoot::new(std::env::var_os("QMT_LEASE_ROOT").unwrap().into());
    let id = std::env::var("QMT_LEASE_ID").unwrap();
    let marker = PathBuf::from(std::env::var_os("QMT_LEASE_MARKER").unwrap());
    let _lease = root.try_acquire(&id).unwrap().expect("lease free");
    std::fs::write(marker, b"held").unwrap();
    std::thread::sleep(Duration::from_secs(60));
}

/// The process holding a lease exits: the next load closes the delegation
/// (the OS may release a terminated process's lock a moment later).
async fn exit_and_expect_closure(h: &TestHarness, mut helper: Child, delegation_id: &str) {
    helper.kill().unwrap();
    helper.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let events = load(h).await;
        if failures(&events, delegation_id).len() == 1 {
            break;
        }
        assert!(Instant::now() < deadline, "the delegation was never closed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(status(h, delegation_id).await, DelegationStatus::Failed);
}

/// The lease root of the delegations of the harness's storage.
fn delegation_leases(h: &TestHarness) -> PathBuf {
    h.storage
        .run_lease_root()
        .expect("lease root")
        .join("delegations")
}

#[tokio::test]
async fn delegation_running_in_another_process_is_left_alone() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, false).await;
    let (delegation, child) =
        left_by_exited_process(&h, DelegationIsolation::Shared, None, true).await;
    let lease_root = h.storage.run_lease_root().expect("lease root");
    let marker = h.db_dir.as_ref().unwrap().path().join("lease-held");
    let helper = spawn_helper(&child, &lease_root, &marker);
    wait_for_marker(&marker);

    // The child's lease is held by a live process: nothing changes.
    let events = load(&h).await;
    assert!(failures(&events, &delegation.public_id).is_empty());
    assert_eq!(
        status(&h, &delegation.public_id).await,
        DelegationStatus::Running
    );

    exit_and_expect_closure(&h, helper, &delegation.public_id).await;
}

/// DEV-33: the process that executes a delegation holds its own lease, which
/// covers the time the child session's lease is not held (setup, result
/// capture, a remote child).
#[tokio::test]
async fn delegation_lease_held_by_another_process_is_left_alone() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, false).await;
    // Linked to a child whose run lease is free.
    let (delegation, child) =
        left_by_exited_process(&h, DelegationIsolation::Shared, None, true).await;
    let leases = delegation_leases(&h);
    let marker = h.db_dir.as_ref().unwrap().path().join("lease-held");
    let helper = spawn_helper(&delegation.public_id, &leases, &marker);
    wait_for_marker(&marker);
    let session_root = RunLeaseRoot::new(h.storage.run_lease_root().expect("lease root"));
    assert!(
        session_root.try_acquire(&child).unwrap().is_some(),
        "the child's lease is free"
    );

    let events = load(&h).await;
    assert!(failures(&events, &delegation.public_id).is_empty());
    assert_eq!(
        status(&h, &delegation.public_id).await,
        DelegationStatus::Running
    );
    let journal = h
        .storage
        .event_journal()
        .load_session_stream(h.parent_session_id(), None, None)
        .await
        .expect("journal");
    assert!(
        journal
            .iter()
            .all(|event| !matches!(&event.kind, AgentEventKind::DelegationFailed { .. })),
        "no event is recorded"
    );

    exit_and_expect_closure(&h, helper, &delegation.public_id).await;
}

/// DEV-31, DEV-42: while its parent's run lives, a `requested` delegation is
/// on its way to the listener, and a `running` one may belong to a process
/// that holds no delegation lease (an older version).
#[tokio::test]
async fn delegation_of_a_live_parent_run_is_left_alone() {
    for open in [DelegationStatus::Requested, DelegationStatus::Running] {
        let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, false).await;
        let parent = h.parent_session_id().to_owned();
        let (delegation, _child) =
            left_by_exited_process(&h, DelegationIsolation::Shared, None, false).await;
        if open == DelegationStatus::Requested {
            assert!(
                h.storage
                    .transition_delegation_status(
                        &delegation.public_id,
                        DelegationStatus::Running,
                        open,
                    )
                    .await
                    .expect("status")
            );
        }
        let lease_root = h.storage.run_lease_root().expect("lease root");
        let marker = h.db_dir.as_ref().unwrap().path().join("lease-held");
        let helper = spawn_helper(&parent, &lease_root, &marker);
        wait_for_marker(&marker);

        load(&h).await;
        assert!(terminals(&h, &delegation.public_id).await.is_empty());
        assert_eq!(status(&h, &delegation.public_id).await, open);

        exit_and_expect_closure(&h, helper, &delegation.public_id).await;
    }
}

/// DEV-33: from `accept` to the final status write the executing process
/// holds the delegation's lease; afterwards the lease file is gone.
#[tokio::test]
async fn executing_process_holds_the_delegation_lease() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let h = TestHarness::new_on_disk(
        DelegateBehavior::PauseBeforeLlmCall {
            entered: entered.clone(),
            release: release.clone(),
        },
        false,
    )
    .await;
    let parent = h.parent_session_id().to_owned();
    let (delegation, mut events) =
        request(&h, &parent, "agent", DelegationIsolation::Shared, None).await;
    tokio::time::timeout(WAIT, entered.notified())
        .await
        .expect("the delegate reached its gate");

    let leases = RunLeaseRoot::new(delegation_leases(&h));
    assert!(
        leases.try_acquire(&delegation.public_id).unwrap().is_none(),
        "the executing process holds the delegation's lease"
    );

    release.notify_one();
    wait_terminal(&mut events, &delegation.public_id)
        .await
        .completed();
    // The lease drops after the final status write, and its file is removed.
    let path = leases.lease_path(&delegation.public_id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while path.exists() {
        assert!(
            Instant::now() < deadline,
            "the lease file was never removed"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        leases.try_acquire(&delegation.public_id).unwrap().is_some(),
        "the lease is free after the run"
    );
}

#[tokio::test]
async fn closing_is_idempotent() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, false).await;
    let (delegation, _child) =
        left_by_exited_process(&h, DelegationIsolation::Shared, None, true).await;

    // Two loads at once, then a third: one closure.
    let (first, second) = tokio::join!(load(&h), load(&h));
    drop((first, second));
    let events = load(&h).await;
    assert_eq!(failures(&events, &delegation.public_id).len(), 1);

    // The stored status is final: a later load changes nothing.
    let again = load(&h).await;
    assert_eq!(failures(&again, &delegation.public_id).len(), 1);
    assert_eq!(
        status(&h, &delegation.public_id).await,
        DelegationStatus::Failed
    );
}

#[tokio::test]
async fn remote_parent_is_not_reconciled() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, false).await;
    let (delegation, _child) =
        left_by_exited_process(&h, DelegationIsolation::Shared, None, true).await;
    h.storage
        .save_remote_session_bookmark(&RemoteSessionBookmark {
            session_id: h.parent_session_id().to_owned(),
            node_id: "node-a".into(),
            peer_label: "peer".into(),
            cwd: None,
            created_at: 0,
            title: None,
            fork_origin: None,
        })
        .await
        .expect("bookmark");

    // The stage a load or an actor materialization raises.
    h.config
        .raise(SessionReconcile {
            session_id: h.parent_session_id().to_owned(),
        })
        .await
        .expect("the stage is raised");
    h.config
        .event_sink
        .session_stream(h.parent_session_id())
        .flush()
        .await;

    let events = h
        .storage
        .event_journal()
        .load_session_stream(h.parent_session_id(), None, None)
        .await
        .expect("journal");
    assert!(
        events
            .iter()
            .all(|event| !matches!(&event.kind, AgentEventKind::DelegationFailed { .. })),
        "a remote parent's delegations are closed by its host"
    );
    assert_eq!(
        status(&h, &delegation.public_id).await,
        DelegationStatus::Running
    );
}

/// A delegation the listener has accepted but not yet registered (waiting for
/// its claim, or between the claim and `active.insert`) is executed by this
/// process, whatever its status and journal say.
#[tokio::test]
async fn accepted_delegation_is_not_closed_before_it_is_registered() {
    let h = TestHarness::new_on_disk(DelegateBehavior::AlwaysOk, false).await;
    let (delegation, _child) =
        left_by_exited_process(&h, DelegationIsolation::Shared, None, false).await;

    let accepted = h.orchestrator.accept(&delegation.public_id);
    let events = load(&h).await;
    assert!(failures(&events, &delegation.public_id).is_empty());
    assert_eq!(
        status(&h, &delegation.public_id).await,
        DelegationStatus::Running
    );

    // Refused or ended without a registration: it is stale like any other.
    drop(accepted);
    let events = load(&h).await;
    assert_eq!(failures(&events, &delegation.public_id).len(), 1);
}

/// A delegation this process runs stays open across a load of its parent.
#[tokio::test]
async fn delegation_executed_by_this_process_stays_open() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let h = TestHarness::new_on_disk(
        DelegateBehavior::PauseBeforeLlmCall {
            entered: entered.clone(),
            release: release.clone(),
        },
        false,
    )
    .await;
    let parent = h.parent_session_id().to_owned();
    let (delegation, mut events) =
        request(&h, &parent, "agent", DelegationIsolation::Shared, None).await;
    tokio::time::timeout(WAIT, entered.notified())
        .await
        .expect("the delegate reached its gate");

    let snapshot = load(&h).await;
    assert!(failures(&snapshot, &delegation.public_id).is_empty());
    assert_eq!(
        status(&h, &delegation.public_id).await,
        DelegationStatus::Running
    );

    release.notify_one();
    wait_terminal(&mut events, &delegation.public_id)
        .await
        .completed();
    assert_eq!(
        status(&h, &delegation.public_id).await,
        DelegationStatus::Complete
    );
}
