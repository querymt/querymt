//! Delegation by worktree handoff: a delegate runs in an earlier delegation's
//! isolated worktree by ownership handoff. Scripted delegates over a real git
//! repository and a real managed-workspace service; the "coder" edits are
//! written into the worktree by the test, between delegations.

use crate::test_utils::{DelegateBehavior, HarnessMember, TestHarness};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_kernel::agent::session_mcp::{
    SessionMcpAttachment, SessionMcpAttachmentContext, SessionMcpAttachmentSource,
};
use querymt_agent_kernel::session::backend::StorageBackend;
use querymt_agent_kernel::session::domain::{Delegation, DelegationStatus, ForkOrigin};
use querymt_agent_services::worktree::{DelegationIsolation, WorkspaceLifecycle, WorkspaceRecord};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

const WAIT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(crate) enum Terminal {
    Completed(String),
    Failed(String),
    Cancelled,
}

impl Terminal {
    pub(crate) fn completed(self) -> String {
        match self {
            Self::Completed(text) => text,
            other => panic!("expected the delegation to complete, got {other:?}"),
        }
    }

    fn failed(self) -> String {
        match self {
            Self::Failed(error) => error,
            other => panic!("expected the delegation to fail, got {other:?}"),
        }
    }
}

fn member(id: &str, behavior: DelegateBehavior) -> HarnessMember {
    (id.to_string(), behavior, None)
}

/// MCP source whose resolution always fails: a member using it can create its
/// session row and take ownership, but never start its actor.
struct FailingAttachments;

#[async_trait::async_trait]
impl SessionMcpAttachmentSource for FailingAttachments {
    async fn attachments(
        &self,
        _context: &SessionMcpAttachmentContext,
    ) -> Result<Vec<SessionMcpAttachment>, querymt_agent_kernel::acp::protocol::Error> {
        Err(querymt_agent_kernel::acp::protocol::Error::internal_error()
            .data("injected actor start failure"))
    }
}

/// Records a delegation of the harness's parent session and asks the
/// orchestrator to run it on behalf of `parent_session`.
pub(crate) async fn request(
    h: &TestHarness,
    parent_session: &str,
    target: &str,
    isolation: DelegationIsolation,
    handoff_from: Option<&str>,
) -> (
    Delegation,
    tokio::sync::broadcast::Receiver<Arc<querymt_agent_core::events::EventEnvelope>>,
) {
    let delegation = h
        .turn
        .state
        .record_delegation(
            target.into(),
            "do the work".into(),
            None,
            None,
            None,
            isolation,
            h.env.turn_authority().stored_origin(),
        )
        .await
        .expect("record delegation");
    let events = h.config.subscribe_events();
    h.config.emit_event(
        parent_session,
        AgentEventKind::DelegationRequested {
            delegation: delegation.clone(),
            tool_call_id: None,
            batch_id: None,
            cycle_id: None,
            handoff_from: handoff_from.map(str::to_owned),
        },
    );
    (delegation, events)
}

pub(crate) async fn wait_terminal(
    events: &mut tokio::sync::broadcast::Receiver<Arc<querymt_agent_core::events::EventEnvelope>>,
    delegation_id: &str,
) -> Terminal {
    tokio::time::timeout(WAIT, async {
        loop {
            let event = events.recv().await.expect("event stream");
            match event.kind() {
                AgentEventKind::DelegationCompleted {
                    delegation_id: id,
                    result,
                } if id == delegation_id => {
                    return Terminal::Completed(result.clone().unwrap_or_default());
                }
                AgentEventKind::DelegationFailed {
                    delegation_id: id,
                    error,
                } if id == delegation_id => return Terminal::Failed(error.clone()),
                AgentEventKind::DelegationCancelled {
                    delegation_id: id, ..
                } if id == delegation_id => {
                    return Terminal::Cancelled;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the delegation reaches a terminal state")
}

#[tokio::test]
async fn fork_and_delegation_do_not_inherit() {
    use querymt_agent_core::protocol::{ForkSessionRequest, LoadSessionRequest};
    use querymt_agent_kernel::agent::SessionMaterializer;
    use querymt_agent_kernel::agent::handle::mcp_resume_tests::tools_request;
    use querymt_agent_kernel::send_agent::SendAgent as _;
    use querymt_agent_kernel::test_utils::mcp_resume_rig::NativeFixture;

    let h = TestHarness::new_with_workspace(DelegateBehavior::AlwaysOk).await;
    let parent = h.parent_session_id();
    let cwd = h.workspace.as_ref().unwrap().repo.path();
    store_compaction(&h, parent, "parent history", vec![]).await;
    let peer = Arc::new(NativeFixture::default());
    let scope = peer.scope();
    h.delegator
        .load_session_scoped(
            LoadSessionRequest::new(parent.to_owned(), cwd).mcp_servers(NativeFixture::servers()),
            Some(&scope),
        )
        .await
        .unwrap();
    assert!(
        tools_request(&h.delegator, parent)
            .await
            .unwrap()
            .tools
            .iter()
            .any(|tool| tool.name == "inspect_project")
    );

    let (delegation, terminal) = delegate(&h, "agent", DelegationIsolation::Isolated, None).await;
    terminal.completed();
    let child = owner(&workspace_of(&h, &delegation.public_id).await);
    assert_ne!(child, parent);
    assert!(
        tools_request(&h.delegator, &child)
            .await
            .unwrap()
            .servers
            .is_empty()
    );

    let request =
        || ForkSessionRequest::new(parent.to_owned(), cwd).mcp_servers(NativeFixture::servers());
    let error = SessionMaterializer::new(h.config.clone())
        .prepare_fork_session(request())
        .await
        .expect_err("the public preparation path must not silently drop native declarations");
    assert_eq!(i32::from(error.code), -32602);
    let error = h.delegator.fork_session(request()).await.unwrap_err();
    assert_eq!(i32::from(error.code), -32602);

    let fork = h
        .delegator
        .fork_session(ForkSessionRequest::new(parent.to_owned(), cwd))
        .await
        .unwrap();
    h.delegator
        .load_session(LoadSessionRequest::new(fork.session_id.clone(), cwd))
        .await
        .unwrap();
    assert!(
        tools_request(&h.delegator, fork.session_id.0.as_ref())
            .await
            .unwrap()
            .servers
            .is_empty()
    );
    assert_eq!(*peer.operations.lock(), ["discover", "list"]);
}

/// Run a delegation of the harness's parent session to its end.
pub(super) async fn delegate(
    h: &TestHarness,
    target: &str,
    isolation: DelegationIsolation,
    handoff_from: Option<&str>,
) -> (Delegation, Terminal) {
    let parent = h.env.session_id.clone();
    delegate_as(h, &parent, target, isolation, handoff_from).await
}

async fn delegate_as(
    h: &TestHarness,
    parent_session: &str,
    target: &str,
    isolation: DelegationIsolation,
    handoff_from: Option<&str>,
) -> (Delegation, Terminal) {
    let (delegation, mut events) =
        request(h, parent_session, target, isolation, handoff_from).await;
    let terminal = wait_terminal(&mut events, &delegation.public_id).await;
    (delegation, terminal)
}

fn service(h: &TestHarness) -> Arc<querymt_agent_services::worktree::WorkspaceService> {
    h.workspace
        .as_ref()
        .expect("workspace harness")
        .service
        .clone()
}

pub(super) async fn workspace_of(h: &TestHarness, delegation_id: &str) -> WorkspaceRecord {
    service(h)
        .registry()
        .get_workspace_by_delegation(delegation_id)
        .await
        .expect("registry")
        .unwrap_or_else(|| panic!("no worktree for delegation {delegation_id}"))
}

async fn worktrees(h: &TestHarness) -> Vec<WorkspaceRecord> {
    service(h)
        .registry()
        .list_workspaces()
        .await
        .expect("list workspaces")
}

pub(super) fn owner(record: &WorkspaceRecord) -> String {
    record
        .ownership
        .owner_session_id
        .clone()
        .expect("the worktree has an owner")
}

fn write(record: &WorkspaceRecord, name: &str, content: &str) {
    std::fs::write(record.session_cwd().join(name), content).expect("write into the worktree");
}

async fn result_commits(h: &TestHarness, record: &WorkspaceRecord) -> Vec<String> {
    service(h)
        .registry()
        .list_results(&record.id)
        .await
        .expect("results")
        .into_iter()
        .filter_map(|result| result.result_commit)
        .collect()
}

/// The coder delegation of the standard scenario: D1 completed in worktree W.
pub(super) async fn coder_done(h: &TestHarness) -> (Delegation, WorkspaceRecord) {
    let (d1, terminal) = delegate(h, "agent", DelegationIsolation::Isolated, None).await;
    terminal.completed();
    let w = workspace_of(h, &d1.public_id).await;
    write(&w, "coder.txt", "A");
    (d1, w)
}

#[tokio::test]
async fn reviewer_takes_over_a_coders_worktree() {
    let h = TestHarness::new_with_workspace(DelegateBehavior::AlwaysOk).await;
    let (d1, w1) = coder_done(&h).await;
    let coder_session = owner(&w1);
    let earlier_results = result_commits(&h, &w1).await;

    let (_d2, terminal) = delegate(
        &h,
        "agent1",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    terminal.completed();

    // The same worktree: no new one, same branch and baseline, the coder's
    // edits are there.
    assert_eq!(worktrees(&h).await.len(), 1, "no new worktree");
    let w2 = workspace_of(&h, &d1.public_id).await;
    assert_eq!(w2.id, w1.id);
    assert_eq!(w2.branch.as_str(), w1.branch.as_str());
    assert_eq!(format!("{:?}", w2.baseline), format!("{:?}", w1.baseline));
    assert_eq!(w2.checkout_path, w1.checkout_path);
    assert_eq!(
        std::fs::read_to_string(w2.session_cwd().join("coder.txt")).unwrap(),
        "A"
    );
    // Earlier results are unchanged (the reviewer adds its own).
    let results = result_commits(&h, &w2).await;
    assert!(
        earlier_results
            .iter()
            .all(|commit| results.contains(commit))
    );

    // The reviewer owns it and runs in its execution cwd; the coder's session
    // no longer does and is told who does.
    let reviewer_session = owner(&w2);
    assert_ne!(reviewer_session, coder_session);
    let store = h.config.provider.history_store();
    let reviewer = store
        .get_session(&reviewer_session)
        .await
        .unwrap()
        .expect("reviewer session");
    assert_eq!(reviewer.cwd, Some(w2.session_cwd()));
    assert!(
        !member_holds(&h, "agent", &coder_session).await,
        "the previous owner's actor was unloaded"
    );
    let registry = service(&h).registry().clone();
    assert!(
        registry
            .get_workspace_by_session(&coder_session)
            .await
            .unwrap()
            .is_none(),
        "the coder's session owns nothing any more"
    );
    assert_eq!(
        registry.transferred_to(&coder_session).await.unwrap(),
        Some(reviewer_session)
    );
}

/// The member (not the root) holds a delegate's actor in a config-file run.
async fn member_holds(h: &TestHarness, member: &str, session_id: &str) -> bool {
    let member = crate::members::roster_of(&h.delegator)
        .expect("roster")
        .local_member(member)
        .expect("local member");
    member.registry.lock().await.get(session_id).is_some()
}

/// In a config-file run a delegate's actor lives in its member's registry, not
/// the root's. Stopping that owner must unload it there, or a `/worktree
/// handoff` would move the worktree under a loaded actor.
#[tokio::test]
async fn handoff_unloads_an_idle_delegate_owner_in_a_config_runtime() {
    let h = TestHarness::new_with_workspace(DelegateBehavior::AlwaysOk).await;
    let (_d1, w1) = coder_done(&h).await;
    let coder_session = owner(&w1);
    assert!(
        member_holds(&h, "agent", &coder_session).await,
        "the idle coder is still loaded in its member"
    );
    assert!(
        h.delegator
            .registry
            .lock()
            .await
            .get(&coder_session)
            .is_none(),
        "the root's own registry does not hold it"
    );

    let handed = querymt_agent_services::worktree::WorktreeOps::new(service(&h))
        .handoff(
            &*h.delegator,
            &querymt_agent_services::worktree::WorkspaceTarget::Workspace(w1.id.to_string()),
            Default::default(),
        )
        .await
        .expect("handoff of an idle delegate's worktree");

    assert_eq!(handed.previous_session_id, coder_session);
    assert!(
        !member_holds(&h, "agent", &coder_session).await,
        "the member's actor was unloaded before the transfer"
    );
    assert_eq!(
        owner(
            &service(&h)
                .registry()
                .get_workspace(&w1.id)
                .await
                .unwrap()
                .unwrap()
        ),
        handed.session_id
    );
}

#[tokio::test]
async fn delegation_handoff_to_a_delegate_session() {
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
    assert!(
        journaled.iter().any(|event| matches!(
            &event.kind,
            AgentEventKind::WorktreeOwnershipTransferred {
                workspace_id,
                successor_session_id,
                summary_seeded: false,
                ..
            } if *workspace_id == w1.id.to_string() && *successor_session_id == reviewer_session
        )),
        "the previous owner's stream records the transfer to the delegate session"
    );
}

#[tokio::test]
async fn delegate_handoff_successor_keeps_delegation_lineage() {
    let h = TestHarness::new_with_workspace(DelegateBehavior::AlwaysOk).await;
    let parent = h.env.session_id.clone();
    let (d1, w1) = coder_done(&h).await;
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
    let store = h.config.provider.history_store();
    let reviewer = store.get_session(&reviewer_session).await.unwrap().unwrap();
    assert_eq!(reviewer.fork_origin, Some(ForkOrigin::Delegation));
    let (parent_of_reviewer, _) = store
        .get_session_ref_by_internal_id(reviewer.parent_session_id.expect("a parent"))
        .await
        .unwrap()
        .expect("parent row");
    assert_eq!(
        parent_of_reviewer, parent,
        "the delegating session, not the previous owner"
    );
    assert_ne!(parent_of_reviewer, owner_before(&w1));
}

fn owner_before(record: &WorkspaceRecord) -> String {
    owner(record)
}

#[tokio::test]
async fn handoff_from_a_failed_or_cancelled_delegation() {
    // A failed delegation keeps its retained worktree and its edits.
    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::AlwaysFail),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.failed();
    let w = workspace_of(&h, &d1.public_id).await;
    write(&w, "partial.txt", "half done");
    let (_d2, terminal) = delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    terminal.completed();
    let after = workspace_of(&h, &d1.public_id).await;
    assert_eq!(after.id, w.id);
    assert_ne!(owner(&after), owner(&w));
    assert_eq!(
        std::fs::read_to_string(after.session_cwd().join("partial.txt")).unwrap(),
        "half done"
    );
    assert_eq!(worktrees(&h).await.len(), 1);

    // A cancelled delegation likewise.
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let h = TestHarness::new_with_workspace_members(vec![
        member(
            "coder",
            DelegateBehavior::PauseBeforeLlmCall {
                entered: entered.clone(),
                release,
            },
        ),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let parent = h.env.session_id.clone();
    let (d1, mut events) = request(&h, &parent, "coder", DelegationIsolation::Isolated, None).await;
    tokio::time::timeout(WAIT, entered.notified())
        .await
        .expect("the coder starts");
    // The coder has changed something before it is cancelled: an unchanged
    // worktree would be removed (see the test below).
    let w = workspace_of(&h, &d1.public_id).await;
    write(&w, "partial.txt", "half done");
    h.config.emit_event(
        &parent,
        AgentEventKind::DelegationCancelRequested {
            delegation_id: d1.public_id.clone(),
        },
    );
    let reason = cancelled_reason(&mut events, &d1.public_id).await;
    // The parent model reads this reason: it names the worktree's delegation to
    // continue in by handoff.
    assert!(
        reason.contains(&format!("`handoff_from` = {}", d1.public_id)),
        "{reason}"
    );
    // Let the cancelled coder's turn wind down before taking its worktree.
    tokio::time::sleep(Duration::from_millis(300)).await;
    delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await
    .1
    .completed();
    let after = workspace_of(&h, &d1.public_id).await;
    assert_eq!(after.id, w.id);
    assert_ne!(owner(&after), owner(&w));
    assert_eq!(
        std::fs::read_to_string(after.session_cwd().join("partial.txt")).unwrap(),
        "half done"
    );
}

/// The reason of the `delegation_cancelled` event of `delegation_id`; a
/// cancelled isolated delegation always carries one (where its worktree is).
async fn cancelled_reason(
    events: &mut tokio::sync::broadcast::Receiver<Arc<querymt_agent_core::events::EventEnvelope>>,
    delegation_id: &str,
) -> String {
    tokio::time::timeout(WAIT, async {
        loop {
            let event = events.recv().await.expect("event stream");
            if let AgentEventKind::DelegationCancelled {
                delegation_id: id,
                reason,
            } = event.kind()
                && id == delegation_id
            {
                return reason
                    .clone()
                    .expect("a cancelled isolated delegation has a reason");
            }
        }
    })
    .await
    .expect("the delegation is cancelled")
}

/// A coder cancelled before it changed anything leaves no worktree behind: a
/// retry starts from a fresh one, and the reason says so instead of offering a
/// handoff.
#[tokio::test]
async fn cancelling_an_unchanged_delegate_removes_its_worktree() {
    let entered = Arc::new(Notify::new());
    let h = TestHarness::new_with_workspace_members(vec![member(
        "coder",
        DelegateBehavior::PauseBeforeLlmCall {
            entered: entered.clone(),
            release: Arc::new(Notify::new()),
        },
    )])
    .await;
    let parent = h.env.session_id.clone();
    let (d1, mut events) = request(&h, &parent, "coder", DelegationIsolation::Isolated, None).await;
    tokio::time::timeout(WAIT, entered.notified())
        .await
        .expect("the coder starts");
    let w = workspace_of(&h, &d1.public_id).await;
    assert!(w.checkout_path.exists());
    h.config.emit_event(
        &parent,
        AgentEventKind::DelegationCancelRequested {
            delegation_id: d1.public_id.clone(),
        },
    );
    let reason = cancelled_reason(&mut events, &d1.public_id).await;
    assert!(
        reason.contains("had no changes and was removed"),
        "{reason}"
    );
    assert!(!reason.contains("`handoff_from` = "), "{reason}");
    let after = workspace_of(&h, &d1.public_id).await;
    assert_eq!(after.lifecycle, WorkspaceLifecycle::Removed);
    assert!(!after.checkout_path.exists());
}

/// Removing the worktree of a cancelled delegate waits for the checkout to
/// be free, at most for the grace period. A removal that cannot happen in
/// that time keeps the worktree `Ready`, and the cancellation is published
/// naming it.
#[tokio::test]
async fn cancellation_is_published_when_cleanup_outlasts_the_grace_period() {
    let entered = Arc::new(Notify::new());
    let settings = querymt_agent_config::config::DelegationSettings {
        cancel_grace_secs: 1,
        ..Default::default()
    };
    let h = TestHarness::new_with_watchdog(
        vec![member(
            "coder",
            DelegateBehavior::PauseBeforeLlmCall {
                entered: entered.clone(),
                release: Arc::new(Notify::new()),
            },
        )],
        true,
        settings,
        None,
    )
    .await;
    let parent = h.env.session_id.clone();
    let (d1, mut events) = request(&h, &parent, "coder", DelegationIsolation::Isolated, None).await;
    tokio::time::timeout(WAIT, entered.notified())
        .await
        .expect("the coder starts");
    let w = workspace_of(&h, &d1.public_id).await;
    // Something else executing in the checkout keeps the removal waiting
    // (`owner_active`) past the grace period.
    let activity = querymt_agent_services::worktree::gate::CheckoutActivityLease::acquire(
        service(&h).storage_root(),
        &w.checkout_path,
        false,
    )
    .expect("a shared activity lease");
    h.config.emit_event(
        &parent,
        AgentEventKind::DelegationCancelRequested {
            delegation_id: d1.public_id.clone(),
        },
    );

    let reason = cancelled_reason(&mut events, &d1.public_id).await;

    assert!(
        reason.contains(&format!("`handoff_from` = {}", d1.public_id)),
        "{reason}"
    );
    drop(activity);
    let after = workspace_of(&h, &d1.public_id).await;
    assert_eq!(after.lifecycle, WorkspaceLifecycle::Ready);
    assert!(after.checkout_path.exists());
}

// ── Seeding the previous owner's compaction summary (D7) ──────────────────

/// Stores a compaction pair for `session`, then `after` (each entry one user
/// message), as an automatic compaction and the notices after it would.
async fn store_compaction(
    h: &TestHarness,
    session: &str,
    summary: &str,
    after: Vec<Vec<querymt_agent_core::model::MessagePart>>,
) {
    let store = h.config.provider.history_store();
    let (request, answer) =
        querymt_agent_kernel::session::compaction::SessionCompaction::create_compaction_messages(
            session, summary, 10,
        );
    store.add_message(session, request).await.unwrap();
    store.add_message(session, answer).await.unwrap();
    for parts in after {
        let mut message = querymt_agent_core::model::AgentMessage::new(
            session.to_string(),
            querymt::chat::ChatRole::User,
        );
        message.parts = parts;
        store.add_message(session, message).await.unwrap();
    }
}

/// The notice an automatic compaction stores and the tool baseline after it.
fn continuation_and_baseline() -> Vec<Vec<querymt_agent_core::model::MessagePart>> {
    use querymt_agent_core::model::MessagePart;
    vec![
        vec![MessagePart::Notice {
            source: querymt_agent_core::model::NoticeSource::Compaction,
            content: "continue the task".into(),
        }],
        vec![MessagePart::ToolBaseline {
            tools: Vec::new(),
            origin: "mock/mock-model".into(),
        }],
    ]
}

/// The compaction summary a delegate session starts with, when it does: the
/// first two stored messages are a compaction request and its summary.
async fn seeded_summary(h: &TestHarness, session: &str) -> Option<String> {
    use querymt_agent_core::model::MessagePart;
    let history = h
        .config
        .provider
        .history_store()
        .get_history(session)
        .await
        .unwrap();
    let first = history.first()?;
    let second = history.get(1)?;
    if !matches!(
        first.parts.first(),
        Some(MessagePart::CompactionRequest { .. })
    ) {
        return None;
    }
    second.parts.iter().find_map(|part| match part {
        MessagePart::Compaction { summary, .. } => Some(summary.clone()),
        _ => None,
    })
}

/// What the previous owner's stream says about the handoff to `successor`.
async fn announced_summary_seeded(h: &TestHarness, previous: &str, successor: &str) -> bool {
    h.storage
        .event_journal()
        .load_session_stream(previous, None, None)
        .await
        .unwrap()
        .iter()
        .find_map(|event| match &event.kind {
            AgentEventKind::WorktreeOwnershipTransferred {
                successor_session_id,
                summary_seeded,
                ..
            } if successor_session_id == successor => Some(*summary_seeded),
            _ => None,
        })
        .expect("the handoff is announced on the previous owner's stream")
}

/// A failed coder that stored a compaction: the reviewer starts with the
/// coder's summary, before its delegation prompt, and the event says so.
#[tokio::test]
async fn delegation_handoff_seeds_the_previous_owners_compaction_summary() {
    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::AlwaysFail),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.failed();
    let coder_session = owner(&workspace_of(&h, &d1.public_id).await);
    store_compaction(
        &h,
        &coder_session,
        "The coder's summary of the parser work",
        continuation_and_baseline(),
    )
    .await;

    delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await
    .1
    .completed();

    let successor = owner(&workspace_of(&h, &d1.public_id).await);
    assert_ne!(successor, coder_session);
    assert_eq!(
        seeded_summary(&h, &successor).await.as_deref(),
        Some("The coder's summary of the parser work"),
        "the summary is the delegate's first exchange, with no added line"
    );
    let history = h
        .config
        .provider
        .history_store()
        .get_history(&successor)
        .await
        .unwrap();
    assert!(
        history.len() > 2,
        "the delegation prompt follows the seeded summary: {history:?}"
    );
    assert!(announced_summary_seeded(&h, &coder_session, &successor).await);
}

#[tokio::test]
async fn same_agent_continues_a_completed_delegation() {
    let h = TestHarness::new_with_workspace(DelegateBehavior::AlwaysOk).await;
    let (d1, w1) = coder_done(&h).await;
    let coder_session = owner(&w1);
    store_compaction(
        &h,
        &coder_session,
        "Summary of the completed coder",
        continuation_and_baseline(),
    )
    .await;

    delegate(
        &h,
        "agent",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await
    .1
    .completed();

    let successor = owner(&workspace_of(&h, &d1.public_id).await);
    assert_eq!(
        seeded_summary(&h, &successor).await.as_deref(),
        Some("Summary of the completed coder")
    );
    assert!(announced_summary_seeded(&h, &coder_session, &successor).await);
}

#[tokio::test]
async fn different_agent_after_a_completed_delegation() {
    let h = TestHarness::new_with_workspace(DelegateBehavior::AlwaysOk).await;
    let (d1, w1) = coder_done(&h).await;
    let coder_session = owner(&w1);
    store_compaction(
        &h,
        &coder_session,
        "Summary of the completed coder",
        continuation_and_baseline(),
    )
    .await;

    delegate(
        &h,
        "agent1",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await
    .1
    .completed();

    let successor = owner(&workspace_of(&h, &d1.public_id).await);
    assert_eq!(seeded_summary(&h, &successor).await, None);
    assert!(!announced_summary_seeded(&h, &coder_session, &successor).await);
}

/// A reviewer after a completed coder is not handed the coder's brief.
#[tokio::test]
async fn reviewer_after_a_completed_coder_is_not_seeded() {
    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::AlwaysOk),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.completed();
    let coder_session = owner(&workspace_of(&h, &d1.public_id).await);
    store_compaction(
        &h,
        &coder_session,
        "Implement the parser change",
        continuation_and_baseline(),
    )
    .await;

    delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await
    .1
    .completed();

    let reviewer = owner(&workspace_of(&h, &d1.public_id).await);
    assert_eq!(seeded_summary(&h, &reviewer).await, None);
}

/// A summary the previous owner worked past is labelled as older.
#[tokio::test]
async fn seeded_summary_is_older_than_the_previous_owners_last_work() {
    use querymt_agent_core::model::MessagePart;
    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::AlwaysFail),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.failed();
    let coder_session = owner(&workspace_of(&h, &d1.public_id).await);
    let mut after = continuation_and_baseline();
    after.push(vec![MessagePart::Text {
        content: "now the lexer too".into(),
    }]);
    store_compaction(&h, &coder_session, "Summary before the lexer work", after).await;

    delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await
    .1
    .completed();

    let successor = owner(&workspace_of(&h, &d1.public_id).await);
    let seeded = seeded_summary(&h, &successor).await.expect("seeded");
    assert!(
        seeded.starts_with("Summary before the lexer work"),
        "{seeded}"
    );
    assert!(
        seeded.ends_with(
            "The previous owner continued after this summary; its later edits are in this workspace."
        ),
        "{seeded}"
    );
}

/// A continuation notice and tool baseline after the summary are not work.
#[tokio::test]
async fn seeded_summary_after_a_continuation_notice_is_current() {
    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::AlwaysFail),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.failed();
    let coder_session = owner(&workspace_of(&h, &d1.public_id).await);
    store_compaction(
        &h,
        &coder_session,
        "Current summary",
        continuation_and_baseline(),
    )
    .await;

    delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await
    .1
    .completed();

    let successor = owner(&workspace_of(&h, &d1.public_id).await);
    assert_eq!(
        seeded_summary(&h, &successor).await.as_deref(),
        Some("Current summary")
    );
}

/// A session stored by a build before the continuation notice existed ends on
/// `[request, summary, tool_baseline]`: that summary is current too.
#[tokio::test]
async fn seeded_summary_from_a_pre_fix_session() {
    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::AlwaysFail),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.failed();
    let coder_session = owner(&workspace_of(&h, &d1.public_id).await);
    let baseline_only = continuation_and_baseline().split_off(1);
    store_compaction(&h, &coder_session, "Pre-fix summary", baseline_only).await;

    delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await
    .1
    .completed();

    let successor = owner(&workspace_of(&h, &d1.public_id).await);
    assert_eq!(
        seeded_summary(&h, &successor).await.as_deref(),
        Some("Pre-fix summary")
    );
}

/// The summary cannot be stored for the delegate: the delegation fails
/// before the delegate runs and the workspace stays with the previous owner.
#[tokio::test]
async fn seeding_fails() {
    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::AlwaysFail),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.failed();
    let coder_session = owner(&workspace_of(&h, &d1.public_id).await);
    store_compaction(
        &h,
        &coder_session,
        "Summary that cannot be copied",
        continuation_and_baseline(),
    )
    .await;
    h.storage
        .conn_for_test()
        .lock()
        .execute_batch(
            "CREATE TRIGGER reject_seed BEFORE INSERT ON messages \
             BEGIN SELECT RAISE(ABORT, 'seed rejected'); END;",
        )
        .unwrap();

    let (_d2, terminal) = delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    let error = terminal.failed();
    assert!(error.contains("seed rejected"), "{error}");

    let after = workspace_of(&h, &d1.public_id).await;
    assert_eq!(after.lifecycle, WorkspaceLifecycle::Ready, "{after:?}");
    assert_eq!(owner(&after), coder_session, "ownership is unchanged");
    assert_eq!(
        service(&h)
            .registry()
            .transferred_to(&coder_session)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        h.config
            .provider
            .history_store()
            .list_child_sessions(&h.env.session_id)
            .await
            .unwrap()
            .len(),
        1,
        "the successor row was discarded"
    );
}

/// The incident: a delegate compacts automatically, then fails its next
/// request. The delegation that takes over its worktree starts with its
/// summary.
#[tokio::test]
async fn handoff_from_a_delegate_that_failed_after_compacting() {
    let h = TestHarness::new_with_workspace_members(vec![
        member(
            "coder",
            DelegateBehavior::ContextThresholdCompactionThenFails,
        ),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.failed();
    let coder_session = owner(&workspace_of(&h, &d1.public_id).await);

    delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await
    .1
    .completed();

    let successor = owner(&workspace_of(&h, &d1.public_id).await);
    let seeded = seeded_summary(&h, &successor)
        .await
        .expect("the delegate starts with the failed delegate's summary");
    assert!(
        seeded.starts_with("Summary of previous conversation context."),
        "{seeded}"
    );
    assert!(announced_summary_seeded(&h, &coder_session, &successor).await);
}

#[tokio::test]
async fn second_round_after_a_review() {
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

    // Another round names the same (worktree's) delegation again.
    delegate(
        &h,
        "agent2",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await
    .1
    .completed();
    let third = owner(&workspace_of(&h, &d1.public_id).await);
    assert_ne!(third, reviewer_session);
    assert_ne!(third, coder_session);
    assert_eq!(
        service(&h)
            .registry()
            .transferred_to(&reviewer_session)
            .await
            .unwrap(),
        Some(third)
    );
    assert_eq!(worktrees(&h).await.len(), 1);
}

#[tokio::test]
async fn completion_names_the_worktrees_delegation() {
    let h = TestHarness::new_with_workspace(DelegateBehavior::AlwaysOk).await;
    let (d1, _w1) = coder_done(&h).await;

    let (d2, terminal) = delegate(
        &h,
        "agent1",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    let text = terminal.completed();

    let w = workspace_of(&h, &d1.public_id).await;
    let latest = result_commits(&h, &w).await.pop().expect("a result");
    assert!(
        text.contains(&format!(
            "accept_delegation_result(delegation_id=\"{}\"",
            d1.public_id
        )),
        "{text}"
    );
    assert!(
        !text.contains(&format!("delegation_id=\"{}\"", d2.public_id)),
        "{text}"
    );
    assert!(
        text.contains(&latest) || text.contains(&latest[..7]),
        "{text}"
    );
}

/// Every refusal fails the delegation with its code, leaves the owner
/// unchanged and allocates no worktree.
async fn assert_refused(
    h: &TestHarness,
    terminal: Terminal,
    code: &str,
    expected_owner: Option<&str>,
    worktree_count: usize,
    source: &str,
) {
    let error = terminal.failed();
    assert!(error.contains(code), "expected {code} in: {error}");
    assert_eq!(worktrees(h).await.len(), worktree_count, "no new worktree");
    if let Some(expected_owner) = expected_owner {
        assert_eq!(
            owner(&workspace_of(h, source).await),
            expected_owner,
            "ownership unchanged"
        );
    }
}

#[tokio::test]
async fn handoff_from_another_sessions_delegation() {
    let h = TestHarness::new_with_workspace(DelegateBehavior::AlwaysOk).await;
    let (d1, w1) = coder_done(&h).await;
    let other = h
        .config
        .provider
        .create_session(
            Some(h.workspace.as_ref().unwrap().repo.path().to_path_buf()),
            None,
            &querymt_agent_kernel::session::store::SessionExecutionConfig::default(),
        )
        .await
        .expect("second session")
        .session()
        .public_id
        .clone();

    let (_d2, terminal) = delegate_as(
        &h,
        &other,
        "agent1",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    assert_refused(
        &h,
        terminal,
        "not_parent_session",
        Some(&owner(&w1)),
        1,
        &d1.public_id,
    )
    .await;
}

#[tokio::test]
async fn handoff_from_a_shared_delegation() {
    let h = TestHarness::new_with_workspace(DelegateBehavior::AlwaysOk).await;
    let (d1, terminal) = delegate(&h, "agent", DelegationIsolation::Shared, None).await;
    terminal.completed();

    let (_d2, terminal) = delegate(
        &h,
        "agent1",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    let error = terminal.failed();
    assert!(error.contains("no_isolated_workspace"), "{error}");
    assert!(worktrees(&h).await.is_empty(), "nothing was allocated");
}

#[tokio::test]
async fn owner_still_running() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let h = TestHarness::new_with_workspace_members(vec![
        member(
            "coder",
            DelegateBehavior::PauseBeforeLlmCall {
                entered: entered.clone(),
                release: release.clone(),
            },
        ),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let parent = h.env.session_id.clone();
    let (d1, mut d1_events) =
        request(&h, &parent, "coder", DelegationIsolation::Isolated, None).await;
    tokio::time::timeout(WAIT, entered.notified())
        .await
        .expect("the coder is mid-turn");
    let w = workspace_of(&h, &d1.public_id).await;
    let coder_session = owner(&w);

    let (_d2, terminal) = delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    assert_refused(
        &h,
        terminal,
        "owner_active",
        Some(&coder_session),
        1,
        &d1.public_id,
    )
    .await;

    // The running owner was not interrupted: it still finishes its turn.
    release.notify_one();
    wait_terminal(&mut d1_events, &d1.public_id)
        .await
        .completed();
}

#[tokio::test]
async fn unknown_delegation_handoff() {
    let h = TestHarness::new_with_workspace(DelegateBehavior::AlwaysOk).await;
    let (_d, terminal) = delegate(
        &h,
        "agent",
        DelegationIsolation::Isolated,
        Some("no-such-delegation"),
    )
    .await;
    let error = terminal.failed();
    assert!(error.contains("no-such-delegation"), "{error}");
    assert!(worktrees(&h).await.is_empty(), "nothing was allocated");
}

#[tokio::test]
async fn delegate_successor_fails_to_start() {
    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::AlwaysOk),
        (
            "reviewer".to_string(),
            DelegateBehavior::AlwaysOk,
            Some(Arc::new(FailingAttachments) as Arc<dyn SessionMcpAttachmentSource>),
        ),
    ])
    .await;
    let (d1, w1) = {
        let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
        terminal.completed();
        let w = workspace_of(&h, &d1.public_id).await;
        (d1, w)
    };
    let coder_session = owner(&w1);

    let (_d2, terminal) = delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    let error = terminal.failed();
    assert!(error.contains("injected actor start failure"), "{error}");

    // Never failed, never ownerless: it is back with the previous owner.
    let after = workspace_of(&h, &d1.public_id).await;
    assert_eq!(after.lifecycle, WorkspaceLifecycle::Ready, "{after:?}");
    assert_eq!(owner(&after), coder_session);
    assert_eq!(worktrees(&h).await.len(), 1);
    let store = h.config.provider.history_store();
    assert_eq!(
        store
            .list_child_sessions(&h.env.session_id)
            .await
            .unwrap()
            .len(),
        1,
        "the failed successor's row was discarded"
    );
    assert_eq!(
        service(&h)
            .registry()
            .transferred_to(&coder_session)
            .await
            .unwrap(),
        None,
        "the previous owner is writable again, not a handed-off session"
    );
    assert_eq!(
        store
            .get_delegation(&d1.public_id)
            .await
            .unwrap()
            .map(|delegation| delegation.status),
        Some(DelegationStatus::Complete)
    );
}

/// Ownership has moved to the delegate and its actor started, then the
/// session's finalization fails: the workspace goes back to the previous
/// owner, as for a failed actor start.
#[tokio::test]
async fn delegate_successor_fails_after_its_actor_started() {
    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::AlwaysOk),
        member("reviewer", DelegateBehavior::SessionStartFails),
    ])
    .await;
    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.completed();
    let coder_session = owner(&workspace_of(&h, &d1.public_id).await);

    let (_d2, terminal) = delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    let error = terminal.failed();
    // The worktree is back with its owner, so the report offers the handoff.
    assert!(
        error.contains(&format!("`handoff_from` = {}", d1.public_id)),
        "{error}"
    );

    let after = workspace_of(&h, &d1.public_id).await;
    assert_eq!(after.lifecycle, WorkspaceLifecycle::Ready, "{after:?}");
    assert_eq!(owner(&after), coder_session, "back with the previous owner");
    assert_eq!(worktrees(&h).await.len(), 1);
    assert_eq!(
        h.config
            .provider
            .history_store()
            .list_child_sessions(&h.env.session_id)
            .await
            .unwrap()
            .len(),
        1,
        "the failed successor's row was discarded"
    );
    assert_eq!(
        service(&h)
            .registry()
            .transferred_to(&coder_session)
            .await
            .unwrap(),
        None,
        "the previous owner is writable again"
    );

    // The worktree can be handed on again.
    let (_d3, terminal) = delegate(
        &h,
        "coder",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    terminal.completed();
}

/// The failure report reads the worktree's state when it is made: it offers
/// `handoff_from` exactly when the worktree is `Ready` with an owner, which
/// is what `begin_handoff` requires (the old report read the record taken at
/// allocation and always offered it).
#[tokio::test]
async fn failure_report_follows_the_worktrees_actual_state() {
    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::SessionStartFails),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;

    let error = terminal.failed();

    // The coder's session failed in its finalization, after it was stored
    // and bound: the worktree stays `Ready` with that (unloaded) session as
    // its owner, so the report offers the handoff.
    let after = workspace_of(&h, &d1.public_id).await;
    assert_eq!(after.lifecycle, WorkspaceLifecycle::Ready, "{after:?}");
    assert!(after.ownership.owner_session_id.is_some(), "{after:?}");
    assert!(error.contains(&after.id.to_string()), "{error}");
    assert!(
        error.contains(&format!("`handoff_from` = {}", d1.public_id)),
        "{error}"
    );

    // And the handoff it offers works.
    let (_d2, terminal) = delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    terminal.completed();
}

/// The files of a [`DelegateBehavior::SessionStartGate`].
fn session_start_gate() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::TempDir::new().expect("gate dir");
    let (entered, release) = (dir.path().join("entered"), dir.path().join("release"));
    (dir, entered, release)
}

/// Cancels `delegation_id` while its delegate's session is being created
/// (held open by the gate), waits until the run is cut off and its terminal
/// step has begun, and only then lets the creation finish.
async fn cancel_during_session_creation(
    h: &TestHarness,
    parent: &str,
    delegation_id: &str,
    entered: &std::path::Path,
    release: &std::path::Path,
) {
    tokio::time::timeout(WAIT, async {
        while !entered.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the delegate's session is being created");
    let mut stages = h.config.subscribe_events();
    h.config.emit_event(
        parent,
        AgentEventKind::DelegationCancelRequested {
            delegation_id: delegation_id.to_owned(),
        },
    );
    // The cancellation is published twice: once when it is requested, and
    // again by the terminal step as it begins, after the run was cut off
    // (`cancel_grace_secs` is 1) and before it waits for the creation, up to
    // `TERMINAL_STEP_LIMIT`. Releasing the gate before the second would let
    // the run finish the creation itself.
    tokio::time::timeout(WAIT, async {
        let mut seen = 0;
        while seen < 2 {
            let event = stages.recv().await.expect("event stream");
            if let AgentEventKind::DelegationStageChanged {
                delegation_id: id,
                stage: Some(querymt_agent_services::control::delegation_notifications::DelegationStage::CancelRequested),
                ..
            } = event.kind()
                && id == delegation_id
            {
                seen += 1;
            }
        }
    })
    .await
    .expect("the cut-off run's terminal step begins");
    std::fs::write(release, "").expect("release the gate");
}

fn one_second_grace() -> querymt_agent_config::config::DelegationSettings {
    querymt_agent_config::config::DelegationSettings {
        cancel_grace_secs: 1,
        ..Default::default()
    }
}

/// A handoff delegation cut off while its successor session is being created:
/// the creation finishes on its own task, so ownership is not left half
/// moved. The cancellation is reported with the worktree's real state, the
/// successor is stopped and resolved and its checkout hold ended, its profile
/// route is persisted, and the worktree can be handed on again.
#[tokio::test]
async fn a_handoff_cut_off_during_session_creation_leaves_a_usable_worktree() {
    let (_gate, entered, release) = session_start_gate();
    let h = TestHarness::new_with_watchdog_and_profile(
        vec![
            member("coder", DelegateBehavior::AlwaysOk),
            member(
                "reviewer",
                DelegateBehavior::SessionStartGate {
                    entered: entered.clone(),
                    release: release.clone(),
                },
            ),
        ],
        true,
        one_second_grace(),
        None,
        "locked-profile",
    )
    .await;
    let parent = h.env.session_id.clone();
    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.completed();
    let coder_session = owner(&workspace_of(&h, &d1.public_id).await);

    let (d2, mut events) = request(
        &h,
        &parent,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    cancel_during_session_creation(&h, &parent, &d2.public_id, &entered, &release).await;
    let reason = cancelled_reason(&mut events, &d2.public_id).await;

    // The successor owns the worktree and is a session that can run: its
    // startup barrier is gone.
    let after = workspace_of(&h, &d1.public_id).await;
    assert_eq!(after.lifecycle, WorkspaceLifecycle::Ready, "{after:?}");
    let successor = owner(&after);
    assert_ne!(successor, coder_session, "ownership moved to the successor");
    assert!(
        h.config
            .provider
            .history_store()
            .get_pending_fork_isolation(&successor)
            .await
            .unwrap()
            .is_none(),
        "the successor is not left behind its startup barrier"
    );
    // The creating task persisted the successor's route: it restores under
    // the parent's profile and provider lock, as the reviewer.
    let route = h
        .config
        .provider
        .history_store()
        .get_session_runtime_binding(&successor)
        .await
        .unwrap()
        .expect("the successor's profile route");
    assert_eq!(route.profile_id, "locked-profile");
    assert_eq!(route.agent_id.as_deref(), Some("reviewer"));
    assert_eq!(
        route.provider_lock_digest.as_deref(),
        Some(crate::test_utils::LOCKED_PROFILE_LOCK_DIGEST)
    );
    assert!(
        reason.contains(&format!("`handoff_from` = {}", d1.public_id)),
        "{reason}"
    );
    h.orchestrator.wait_until_idle().await;
    // The creating task finished what the cut-off run could not: the
    // successor is the delegation's child, so the terminal step resolved it,
    // and the transfer is on the previous owner's stream.
    assert!(
        h.config
            .provider
            .history_store()
            .get_session_lifecycle(&successor)
            .await
            .expect("the successor's lifecycle")
            .resolved,
        "the successor was resolved by the cancelled delegation"
    );
    let journaled = h
        .storage
        .event_journal()
        .load_session_stream(&coder_session, None, None)
        .await
        .unwrap();
    assert!(
        journaled.iter().any(|event| matches!(
            &event.kind,
            AgentEventKind::WorktreeOwnershipTransferred { successor_session_id, .. }
                if *successor_session_id == successor
        )),
        "the previous owner's stream records the transfer"
    );
    // The run never got to announce its child; the terminal step did, once,
    // so the parent's journal links the successor to its delegation. The
    // coder's normal run announced its child with the confirmed model.
    let parent_stream = h
        .storage
        .event_journal()
        .load_session_stream(&parent, None, None)
        .await
        .unwrap();
    let forks = |child: &str| {
        parent_stream
            .iter()
            .filter_map(|event| match &event.kind {
                AgentEventKind::SessionForked {
                    child_session_id,
                    fork_point_ref,
                    selected_model_id,
                    ..
                } if child_session_id == child => {
                    Some((fork_point_ref.clone(), selected_model_id.clone()))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let successor_forks = forks(&successor);
    assert_eq!(successor_forks.len(), 1, "{successor_forks:?}");
    assert_eq!(successor_forks[0].0, d2.public_id);
    let coder_forks = forks(&coder_session);
    assert_eq!(coder_forks.len(), 1, "{coder_forks:?}");
    assert_eq!(coder_forks[0].0, d1.public_id);
    assert!(coder_forks[0].1.is_some(), "{coder_forks:?}");

    // Stopped, resolved and no longer held: the worktree is handed on again.
    let (_d3, terminal) = delegate(
        &h,
        "coder",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    terminal.completed();
    assert_eq!(worktrees(&h).await.len(), 1);
}

/// A fresh delegation cut off while its session is being created: the session
/// the creating task makes is the delegation's child, so the terminal step
/// stops it and reports the worktree as it then is: removed (it holds
/// nothing), or retained under that session with the id to continue from.
#[tokio::test]
async fn a_fresh_delegation_cut_off_during_session_creation_is_cleaned_up() {
    let (_gate, entered, release) = session_start_gate();
    let h = TestHarness::new_with_watchdog(
        vec![member(
            "coder",
            DelegateBehavior::SessionStartGate {
                entered: entered.clone(),
                release: release.clone(),
            },
        )],
        true,
        one_second_grace(),
        None,
    )
    .await;
    let parent = h.env.session_id.clone();
    let (d1, mut events) = request(&h, &parent, "coder", DelegationIsolation::Isolated, None).await;
    cancel_during_session_creation(&h, &parent, &d1.public_id, &entered, &release).await;
    let reason = cancelled_reason(&mut events, &d1.public_id).await;

    let all = worktrees(&h).await;
    assert_eq!(all.len(), 1, "{all:?}");
    let after = &all[0];
    match after.lifecycle {
        // The cleanup had time left: nothing was in the worktree.
        WorkspaceLifecycle::Removed => {
            assert!(
                reason.contains("had no changes and was removed"),
                "{reason}"
            );
        }
        // It ran out of its grace period: kept, owned by the stopped and
        // resolved child.
        WorkspaceLifecycle::Ready => {
            let child = owner(after);
            h.orchestrator.wait_until_idle().await;
            assert!(
                h.config
                    .provider
                    .history_store()
                    .get_session_lifecycle(&child)
                    .await
                    .expect("the child's lifecycle")
                    .resolved,
                "the child was resolved by the cancelled delegation"
            );
            assert!(
                reason.contains(&format!("`handoff_from` = {}", d1.public_id)),
                "{reason}"
            );
        }
        other => panic!("unexpected worktree state {other}: {reason}"),
    }
}

/// A post-delegation handler that holds the delegation in its finishing phase
/// (after the delegate's turn, before the result is published) until
/// `release` exists; it creates `entered` when it starts.
fn finishing_gate(
    entered: &std::path::Path,
    release: &std::path::Path,
) -> querymt_agent_kernel::extension::scripted_stage_tests::Stages {
    crate::test_utils::FileGate::<
        querymt_agent_services::control::delegation_stages::PostDelegationRequest,
    >::stages(entered, release)
}

/// After its delegate's turn the delegation still works in the checkout
/// (verification, the history read, the result capture). Its idle delegate
/// is neither unloaded nor handed off until the delegation has ended.
#[tokio::test]
async fn handoff_waits_for_a_finishing_delegation() {
    let gate = tempfile::TempDir::new().unwrap();
    let entered = gate.path().join("entered");
    let release = gate.path().join("release");
    let h = TestHarness::new_with_workspace_members_and_stages(
        vec![
            member("coder", DelegateBehavior::AlwaysOk),
            member("reviewer", DelegateBehavior::AlwaysOk),
        ],
        finishing_gate(&entered, &release),
    )
    .await;
    let parent = h.env.session_id.clone();
    let (d1, mut d1_events) =
        request(&h, &parent, "coder", DelegationIsolation::Isolated, None).await;
    tokio::time::timeout(WAIT, async {
        while !entered.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the coder's delegation is finishing");
    let w = workspace_of(&h, &d1.public_id).await;
    let coder_session = owner(&w);

    // A delegation by handoff is refused and changes nothing.
    let (_d2, terminal) = delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    assert_refused(
        &h,
        terminal,
        "owner_active",
        Some(&coder_session),
        1,
        &d1.public_id,
    )
    .await;
    // So is `/worktree handoff`.
    let err = querymt_agent_services::worktree::WorktreeOps::new(service(&h))
        .handoff(
            &*h.delegator,
            &querymt_agent_services::worktree::WorkspaceTarget::Workspace(w.id.to_string()),
            Default::default(),
        )
        .await
        .expect_err("the finishing delegation holds the worktree");
    assert_eq!(err.code(), "owner_active", "{err}");
    assert!(
        member_holds(&h, "coder", &coder_session).await,
        "the finishing delegate was not unloaded"
    );

    // Once the delegation ends it publishes its own result, and the worktree
    // can be handed on.
    std::fs::write(&release, b"").unwrap();
    let text = wait_terminal(&mut d1_events, &d1.public_id)
        .await
        .completed();
    assert!(text.contains("Workspace result"), "{text}");
    delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await
    .1
    .completed();
    assert_ne!(owner(&workspace_of(&h, &d1.public_id).await), coder_session);
}

#[tokio::test]
async fn accept_coder_work_plus_reviewer_fixes() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::AlwaysOk),
        member(
            "reviewer",
            DelegateBehavior::PauseBeforeLlmCall {
                entered: entered.clone(),
                release: release.clone(),
            },
        ),
    ])
    .await;
    let repo = fixture_repo_with_index(&h);

    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.completed();
    let w = workspace_of(&h, &d1.public_id).await;
    write(&w, "coder.txt", "A"); // the coder changed file A
    let r1 = result_commits(&h, &w).await;

    // The reviewer fixes file B during its own run, so the result its
    // completion publishes holds A and B.
    let parent = h.env.session_id.clone();
    let (d2, mut events) = request(
        &h,
        &parent,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    tokio::time::timeout(WAIT, entered.notified())
        .await
        .expect("the reviewer is mid-turn");
    write(&w, "reviewer.txt", "B");
    release.notify_one();
    let text = wait_terminal(&mut events, &d2.public_id).await.completed();
    let r2 = suggested_commit(&text, &d1.public_id);
    assert!(!r1.iter().any(|commit| commit.starts_with(&r2)));

    // Exactly the call the completion text suggests, through the tool.
    let outcome = accept_via_tool(&h, &d1.public_id, &r2).await;
    assert!(outcome.starts_with("Integrated"), "{outcome}");

    let changed = git(&repo, &["show", "--name-only", "--format=", "HEAD"]);
    let mut files: Vec<&str> = changed.lines().collect();
    files.sort_unstable();
    assert_eq!(
        files,
        ["coder.txt", "reviewer.txt"],
        "one commit with A and B"
    );
    assert_eq!(
        git(&repo, &["rev-list", "--count", "HEAD"]).trim(),
        "2",
        "exactly one new commit on the parent's branch"
    );
}

/// The worktree keeps the failed coder's delegation id, but the result was
/// produced by the completed reviewer: accepting it as the completion text
/// says is judged on the reviewer's run.
#[tokio::test]
async fn accept_after_a_failed_coder() {
    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::AlwaysFail),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let repo = fixture_repo_with_index(&h);

    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.failed();
    let w = workspace_of(&h, &d1.public_id).await;
    write(&w, "coder.txt", "A");

    let (_d2, terminal) = delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    let text = terminal.completed();
    let r2 = suggested_commit(&text, &d1.public_id);

    let outcome = accept_via_tool(&h, &d1.public_id, &r2).await;
    assert!(outcome.starts_with("Integrated"), "{outcome}");
    let changed = git(&repo, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(changed.trim(), "coder.txt");

    // A result of the failed run itself is still refused.
    let store = h.config.provider.history_store();
    assert_eq!(
        store
            .get_delegation(&d1.public_id)
            .await
            .unwrap()
            .map(|delegation| delegation.status),
        Some(DelegationStatus::Failed)
    );
    write(&w, "late.txt", "C");
    let published = querymt_agent_services::worktree::WorktreeOps::new(service(&h))
        .publish(&querymt_agent_services::worktree::WorkspaceTarget::Workspace(w.id.to_string()))
        .await
        .expect("publish without a delegation");
    let unowned = published.result.result_commit.expect("result commit");
    let outcome = accept_via_tool(&h, &d1.public_id, &unowned).await;
    assert!(outcome.contains("delegation_not_complete"), "{outcome}");
}

/// With `after_accept = "remove"`, accepting a reviewed result through the
/// tool removes the worktree although the reviewer's idle actor is still
/// loaded in its member: the root unloads it first, as `/worktree merge
/// --remove` does.
#[tokio::test]
async fn accept_removes_the_worktree_under_a_loaded_reviewer() {
    use querymt_agent_core::config::workspace::AfterAccept;
    use querymt_agent_services::tools::Tool as _;

    let h = TestHarness::new_with_workspace_members(vec![
        member("coder", DelegateBehavior::AlwaysOk),
        member("reviewer", DelegateBehavior::AlwaysOk),
    ])
    .await;
    let repo = fixture_repo_with_index(&h);
    let (d1, terminal) = delegate(&h, "coder", DelegationIsolation::Isolated, None).await;
    terminal.completed();
    let w = workspace_of(&h, &d1.public_id).await;
    write(&w, "coder.txt", "A");
    let (_d2, terminal) = delegate(
        &h,
        "reviewer",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    let text = terminal.completed();
    let r2 = suggested_commit(&text, &d1.public_id);
    let reviewer = owner(&workspace_of(&h, &d1.public_id).await);
    assert!(
        member_holds(&h, "reviewer", &reviewer).await,
        "the idle reviewer is still loaded in its member"
    );
    // Its actor holds the checkout: archiving without stopping it first is
    // refused, which is why retirement goes through the session layer.
    let w_now = workspace_of(&h, &d1.public_id).await;
    assert!(
        service(&h).manager().archive(&w_now).await.is_err(),
        "a loaded reviewer blocks a direct archive"
    );

    // The harness's service with `after_accept = "remove"`.
    let shared = service(&h);
    let removing = Arc::new(
        querymt_agent_services::worktree::WorkspaceService::new(
            shared.ops().clone(),
            shared.registry().clone(),
            shared.storage_root(),
        )
        .with_after_accept(AfterAccept::Remove),
    );
    let context = querymt_agent_services::tools::context_impl::AgentToolContext::new(
        h.env.session_id.clone(),
        Some(repo.clone()),
        None,
    )
    .with_extensions(tool_state(removing, Some(h.delegator.clone())))
    .with_session_store(h.config.provider.history_store());
    let outcome = querymt_agent_services::tools::builtins::AcceptDelegationResultTool::new()
        .call(
            serde_json::json!({ "delegation_id": d1.public_id, "result_commit": r2 }),
            &context,
        )
        .await
        .expect("the tool runs")
        .iter()
        .filter_map(|part| part.as_text())
        .collect::<Vec<_>>()
        .join("\n");

    assert!(outcome.starts_with("Integrated"), "{outcome}");
    assert!(outcome.contains("The worktree was removed"), "{outcome}");
    assert!(!w.checkout_path.exists(), "the checkout is removed");
    assert!(
        !member_holds(&h, "reviewer", &reviewer).await,
        "the reviewer's actor was unloaded first"
    );
    assert_eq!(
        git(&repo, &["show", "--name-only", "--format=", "HEAD"]).trim(),
        "coder.txt"
    );
}

/// A result the branch already holds (merged by hand here) retires the
/// worktree like one the acceptance committed, as a merge does.
#[tokio::test]
async fn accept_without_changes_retires_the_worktree() {
    use querymt_agent_core::config::workspace::AfterAccept;
    use querymt_agent_services::tools::Tool as _;

    let h = TestHarness::new_with_workspace(DelegateBehavior::AlwaysOk).await;
    let repo = fixture_repo_with_index(&h);
    let (d1, w) = coder_done(&h).await;
    let (_d2, terminal) = delegate(
        &h,
        "agent1",
        DelegationIsolation::Isolated,
        Some(&d1.public_id),
    )
    .await;
    let result = suggested_commit(&terminal.completed(), &d1.public_id);
    std::fs::write(repo.join("coder.txt"), "A").unwrap();
    git(&repo, &["add", "coder.txt"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "by hand"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);

    let shared = service(&h);
    let removing = Arc::new(
        querymt_agent_services::worktree::WorkspaceService::new(
            shared.ops().clone(),
            shared.registry().clone(),
            shared.storage_root(),
        )
        .with_after_accept(AfterAccept::Remove),
    );
    let context = querymt_agent_services::tools::context_impl::AgentToolContext::new(
        h.env.session_id.clone(),
        Some(repo.clone()),
        None,
    )
    .with_extensions(tool_state(removing, Some(h.delegator.clone())))
    .with_session_store(h.config.provider.history_store());
    let outcome = querymt_agent_services::tools::builtins::AcceptDelegationResultTool::new()
        .call(
            serde_json::json!({ "delegation_id": d1.public_id, "result_commit": result }),
            &context,
        )
        .await
        .expect("the tool runs")
        .iter()
        .filter_map(|part| part.as_text())
        .collect::<Vec<_>>()
        .join("\n");

    assert!(outcome.contains("Nothing to integrate"), "{outcome}");
    assert!(outcome.contains("The worktree was removed"), "{outcome}");
    assert!(!w.checkout_path.exists(), "the checkout is removed");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
}

/// What the extensions of a runtime register for its tools
/// (`AgentRuntimeBuilder::tool_state`): the workspace service, and the
/// session layer when `owner` is given.
fn tool_state(
    service: Arc<querymt_agent_services::worktree::WorkspaceService>,
    owner: Option<Arc<querymt_agent_kernel::agent::AgentRuntime>>,
) -> Arc<querymt_agent_core::type_map::TypeMap> {
    let mut state = querymt_agent_core::type_map::TypeMap::new();
    state.insert(service);
    if let Some(owner) = owner {
        let slot = Arc::new(querymt_agent_services::worktree::OwnerHostSlot::new());
        let weak: std::sync::Weak<querymt_agent_kernel::agent::AgentRuntime> =
            Arc::downgrade(&owner);
        slot.bind(weak);
        state.insert(slot);
    }
    Arc::new(state)
}

/// The fixture repository is built without an index; integration needs one.
fn fixture_repo_with_index(h: &TestHarness) -> std::path::PathBuf {
    let repo = h.workspace.as_ref().unwrap().repo.path().to_path_buf();
    git(&repo, &["reset", "-q"]);
    repo
}

/// The `result_commit` a completion text tells the orchestrator to accept
/// under `delegation_id`.
fn suggested_commit(text: &str, delegation_id: &str) -> String {
    let marker =
        format!("accept_delegation_result(delegation_id=\"{delegation_id}\", result_commit=\"");
    let start = text
        .find(&marker)
        .unwrap_or_else(|| panic!("no acceptance hint for {delegation_id}: {text}"))
        + marker.len();
    text[start..]
        .split('"')
        .next()
        .expect("a commit")
        .to_string()
}

/// Calls `accept_delegation_result` as the orchestrator's model does: the
/// real tool, in the delegating session, with the store's statuses.
async fn accept_via_tool(h: &TestHarness, delegation_id: &str, result_commit: &str) -> String {
    use querymt_agent_services::tools::Tool as _;
    let repo = h.workspace.as_ref().unwrap().repo.path().to_path_buf();
    let context = querymt_agent_services::tools::context_impl::AgentToolContext::new(
        h.env.session_id.clone(),
        Some(repo),
        None,
    )
    .with_extensions(tool_state(service(h), None))
    .with_session_store(h.config.provider.history_store());
    let parts = querymt_agent_services::tools::builtins::AcceptDelegationResultTool::new()
        .call(
            serde_json::json!({
                "delegation_id": delegation_id,
                "result_commit": result_commit,
            }),
            &context,
        )
        .await
        .expect("the tool runs");
    parts
        .iter()
        .filter_map(|part| part.as_text())
        .collect::<Vec<_>>()
        .join("\n")
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[tokio::test]
async fn handoff_is_disclosed_to_the_caller_and_hooks() {
    use mockall::Sequence;
    use querymt_agent_kernel::extension::scripted_stage_tests::{Scripted, Stages};
    use querymt_agent_kernel::test_utils::{MockChatResponse, mock_querymt_tool_call};
    use querymt_agent_services::control::delegation_stages::PreDelegationRequest;

    let pre_delegation = Scripted::<PreDelegationRequest>::recording();
    let installed = pre_delegation.clone();
    let hooks = Stages::new(move |b| {
        querymt_agent_kernel::extension::scripted_stage_tests::state_owner_rules_and_workspace_changes(b);
        b.handler::<PreDelegationRequest>(installed);
    });
    let mut h = TestHarness::new_with_stages(DelegateBehavior::AlwaysOk, hooks).await;
    let parent = h.env.session_id.clone();
    let mut events = h.config.subscribe_events();

    let call = mock_querymt_tool_call(
        "call-1",
        "delegate",
        r#"{"target_agent_id":"agent","objective":"review it","handoff_from":"del-coder"}"#,
    );
    let mut seq = Sequence::new();
    h.provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_| {
            Ok(MockChatResponse::with_tools("Delegating", vec![call.clone()]).into())
        });
    h.provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(MockChatResponse::text_only("Done").into()));
    h.provider_mut()
        .await
        .expect_call_tool()
        .returning(|_, _| {
            Ok(vec![querymt::chat::ToolResultPart::Text {
                text: "queued".to_string(),
            }])
        })
        .times(1);
    h.provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);
    h.run().await;

    // The hook input carries the request, read-only.
    let input = pre_delegation.seen().pop().expect("hook ran");
    assert_eq!(input.handoff_from.as_deref(), Some("del-coder"));

    // The event carries it.
    let requested = tokio::time::timeout(WAIT, async {
        loop {
            let event = events.recv().await.unwrap();
            if let AgentEventKind::DelegationRequested { handoff_from, .. } = event.kind() {
                break handoff_from.clone();
            }
        }
    })
    .await
    .expect("delegation requested");
    assert_eq!(requested.as_deref(), Some("del-coder"));

    // The tool result tells the caller it is neither a new nor a shared checkout.
    let history = h
        .config
        .provider
        .history_store()
        .get_history(&parent)
        .await
        .unwrap();
    let rendered = format!("{history:?}");
    assert!(
        rendered.contains("existing worktree of delegation del-coder"),
        "{rendered}"
    );
}
