//! Scenario tests of `WorktreeOps::gc` over a real repository: an unmanaged
//! source checkout (session `sess-src`) and a top-level worktree created from
//! it and owned by `sess-wt`.

use super::*;
use crate::worktree::GitRunner as _;
use crate::worktree::git::CliGit;
use crate::worktree::ops::WorkspaceTarget;
use crate::worktree::test_support::{commit_files, init_repo, materialize};
use crate::worktree::{
    BaselineMode, FaultInjectingRepoOps, GixRepoOps, SessionCreationOptions, WorkspaceService,
};
use parking_lot::Mutex as StdMutex;
use querymt_agent_core::config::workspace::WorkspaceGcSettings;
use querymt_agent_core::events::{ArchiveRemoval, SlashCommandRecord};
use querymt_agent_sqlite::repo_workspace::SqliteWorkspaceRepository;
use querymt_agent_sqlite::session::schema;
use rusqlite::Connection;
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

/// The session layer, reduced to what collection asks of it. Every session
/// is local and idle; `sess-src`'s cwd is `source_cwd`.
#[derive(Default)]
struct TestHost {
    source_cwd: std::sync::Mutex<Option<PathBuf>>,
    busy: std::sync::Mutex<std::collections::HashSet<String>>,
}

#[async_trait::async_trait]
impl OwnerHost for TestHost {
    async fn is_local(&self, _session_id: &str) -> Result<bool, WorktreeOpError> {
        Ok(true)
    }

    async fn quiesce_owner(&self, _session_id: &str) -> Result<(), WorktreeOpError> {
        Ok(())
    }

    async fn ensure_idle(&self, session_id: &str) -> Result<(), WorktreeOpError> {
        if self.busy.lock().unwrap().contains(session_id) {
            return Err(WorktreeOpError::rejected(
                "owner_active",
                format!("session {session_id} has a running turn or queued input"),
            ));
        }
        Ok(())
    }

    async fn session_cwd(&self, session_id: &str) -> Result<Option<PathBuf>, WorktreeOpError> {
        Ok(if session_id == "sess-src" {
            self.source_cwd.lock().unwrap().clone()
        } else {
            None
        })
    }

    async fn announce_archived(
        &self,
        _owner: &str,
        _workspace_id: &str,
        _by_session_id: Option<&str>,
        _slash_command: Option<&SlashCommandRecord>,
        _removal: Option<ArchiveRemoval>,
        _merged: Option<ArchiveMerge>,
    ) -> Option<i64> {
        None
    }
}

struct World {
    repo: TempDir,
    _storage: TempDir,
    ops: WorktreeOps,
    faults: Arc<FaultInjectingRepoOps>,
    record: WorkspaceRecord,
    host: TestHost,
}

async fn git(path: &Path, args: &[&str]) -> String {
    CliGit::new()
        .run(path, args)
        .await
        .and_then(|output| output.into_checked(args))
        .unwrap()
        .stdout_str()
        .trim()
        .to_string()
}

async fn world() -> World {
    world_with(30).await
}

async fn world_with(retain_refs_days: u32) -> World {
    let repo = init_repo();
    let files = [("file.txt", "one"), (".gitignore", "*.log\n")];
    commit_files(repo.path(), "init", &files);
    materialize(repo.path(), &files);
    // gix fixtures leave no index: build it so the checkout is clean.
    git(repo.path(), &["reset", "-q"]).await;
    let storage = TempDir::new().unwrap();
    let faults = Arc::new(FaultInjectingRepoOps::new(Arc::new(GixRepoOps::new())));
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON;", []).unwrap();
    schema::init_schema(&mut conn).unwrap();
    for id in ["sess-src", "sess-wt"] {
        conn.execute(
            "INSERT INTO sessions (public_id, name, created_at, updated_at) \
             VALUES (?1, ?1, '2026-01-15T00:00:00Z', '2026-01-15T00:00:00Z')",
            [id],
        )
        .unwrap();
    }
    let service = Arc::new(
        WorkspaceService::new(
            faults.clone(),
            Arc::new(SqliteWorkspaceRepository::new(Arc::new(StdMutex::new(
                conn,
            )))),
            storage.path(),
        )
        .with_gc_settings(WorkspaceGcSettings {
            after_integration: false,
            retain_refs_days,
        }),
    );
    let binding = service
        .allocate_for_new_session(
            repo.path(),
            &SessionCreationOptions::isolated_worktree(BaselineMode::Commit)
                .with_source_session("sess-src"),
        )
        .await
        .unwrap()
        .expect("isolation allocates");
    let record = service
        .bind_owner(&binding.record.id, "sess-wt")
        .await
        .unwrap();
    let host = TestHost::default();
    *host.source_cwd.lock().unwrap() = Some(repo.path().to_path_buf());
    World {
        repo,
        _storage: storage,
        ops: WorktreeOps::new(service),
        faults,
        record,
        host,
    }
}

impl World {
    fn wt(&self) -> &Path {
        &self.record.checkout_path
    }

    async fn commit_wt(&self, path: &str, content: &str) -> String {
        fs::write(self.wt().join(path), content).unwrap();
        git(self.wt(), &["add", path]).await;
        git(self.wt(), &["commit", "-q", "-m", path]).await;
        git(self.wt(), &["rev-parse", "HEAD"]).await
    }

    async fn publish(&self) -> String {
        self.ops
            .publish(&WorkspaceTarget::Workspace(self.record.id.to_string()))
            .await
            .unwrap()
            .result
            .result_commit
            .unwrap()
    }

    async fn gc(&self, dry_run: bool) -> WorktreeGcReport {
        self.ops
            .gc(&self.host, &self.record.repository.common_dir, dry_run)
            .await
            .unwrap()
    }

    async fn lifecycle(&self) -> WorkspaceLifecycle {
        self.ops
            .service()
            .registry()
            .get_workspace(&self.record.id)
            .await
            .unwrap()
            .unwrap()
            .lifecycle
    }

    async fn src(&self, args: &[&str]) -> String {
        git(self.repo.path(), args).await
    }

    /// Fast-forward (or merge) the managed branch of `record` into the source
    /// checkout, the way a user would by hand.
    async fn hand_merge(&self, record: &WorkspaceRecord) {
        self.src(&["merge", "-q", "--no-edit", record.branch.as_str()])
            .await;
    }

    /// A second, unowned workspace created from the same source session.
    async fn extra(&self) -> WorkspaceRecord {
        self.ops
            .service()
            .allocate_for_new_session(
                self.repo.path(),
                &SessionCreationOptions::isolated_worktree(BaselineMode::Commit)
                    .with_source_session("sess-src"),
            )
            .await
            .unwrap()
            .expect("isolation allocates")
            .record
    }

    async fn record_of(&self, record: &WorkspaceRecord) -> WorkspaceRecord {
        self.ops
            .service()
            .registry()
            .get_workspace(&record.id)
            .await
            .unwrap()
            .unwrap()
    }

    /// Pretend `record` was removed `days` days ago.
    async fn age(&self, record: &WorkspaceRecord, days: i64) {
        let mut current = self.record_of(record).await;
        current.updated_at = time::OffsetDateTime::now_utc() - time::Duration::days(days);
        self.ops
            .service()
            .registry()
            .update_workspace(current)
            .await
            .unwrap();
    }

    /// Everything collection could change, as text.
    async fn snapshot(&self, records: &[&WorkspaceRecord]) -> String {
        let mut out = self.src(&["for-each-ref"]).await;
        out.push_str(&self.src(&["worktree", "list", "--porcelain"]).await);
        for record in records {
            let current = self.record_of(record).await;
            out.push_str(&format!(
                "{} {} {} {}\n",
                current.id,
                current.lifecycle,
                current.updated_at,
                current.checkout_path.is_dir()
            ));
        }
        out
    }

    /// The entry of `record` in `report`.
    fn entry<'a>(report: &'a WorktreeGcReport, record: &WorkspaceRecord) -> &'a WorktreeGcEntry {
        report
            .entries
            .iter()
            .find(|e| e.workspace_id == record.id.as_str())
            .unwrap_or_else(|| panic!("{} is not listed: {report:?}", record.id))
    }

    /// A removed workspace with `commit_wt`/`publish` history: collect it,
    /// then age it by 40 days. Returns the result commit and its ref.
    async fn removed_and_aged(&self) -> (String, String) {
        self.commit_wt("file.txt", "merged").await;
        let commit = self.publish().await;
        self.hand_merge(&self.record).await;
        let report = self.gc(false).await;
        assert_eq!(
            World::entry(&report, &self.record).action,
            WorktreeGcAction::Removed,
            "{report:?}"
        );
        self.age(&self.record, 40).await;
        let results = self
            .ops
            .service()
            .registry()
            .list_results(&self.record.id)
            .await
            .unwrap();
        let result_ref = results[0].result_ref.clone().unwrap();
        (commit, result_ref)
    }

    /// Remove the checkout of an unmerged workspace the way the removal
    /// rules would have, and mark it removed 40 days ago.
    async fn force_removed_and_aged(&self) {
        git(
            self.repo.path(),
            &["worktree", "remove", "--force", self.wt().to_str().unwrap()],
        )
        .await;
        let moved = self
            .ops
            .service()
            .registry()
            .transition_lifecycle(
                &self.record.id,
                WorkspaceLifecycle::Ready,
                WorkspaceLifecycle::Removed,
            )
            .await
            .unwrap();
        assert!(moved);
        self.age(&self.record, 40).await;
    }
}

/// The creating session now runs in the workspace's own checkout. Its
/// committed, published result is trivially "contained" in that checkout,
/// but it is on no source branch: gc must not take the workspace itself as
/// the source checkout and remove it.
#[tokio::test]
async fn own_checkout_is_never_the_source_checkout() {
    let w = world().await;
    w.commit_wt("file.txt", "unmerged").await;
    w.publish().await;
    *w.host.source_cwd.lock().unwrap() = Some(w.wt().to_path_buf());

    for dry_run in [true, false] {
        let report = w.gc(dry_run).await;
        assert_eq!(report.entries.len(), 1, "{report:?}");
        let entry = &report.entries[0];
        assert_eq!(entry.action, WorktreeGcAction::Kept, "{entry:?}");
        assert_eq!(entry.reason, Some(WorktreeGcReason::CheckFailed));
        assert!(
            entry
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("wrong_target"),
            "{entry:?}"
        );
    }
    assert!(w.wt().is_dir());
    assert_eq!(w.lifecycle().await, WorkspaceLifecycle::Ready);
    assert_eq!(
        fs::read_to_string(w.repo.path().join("file.txt")).unwrap(),
        "one"
    );
}

/// The verdict gc reaches without the lease is checked again under it,
/// before the archive: a result retained since, or an edit to a workspace
/// found untouched, leaves the workspace as it was (`ready`, not archived).
#[tokio::test]
async fn verdict_is_checked_again_under_the_lease() {
    let w = world().await;
    let untouched = || ArchiveMerge {
        outcome: "no_changes".to_owned(),
        commit: None,
        branch: None,
    };

    // Found untouched, then written to.
    fs::write(w.wt().join("new.txt"), "late").unwrap();
    let done = w
        .ops
        .collect_follow_up(&w.host, &w.record, untouched(), None)
        .await;
    assert!(!done.archived && !done.removed, "{done:?}");
    assert_eq!(done.error.as_ref().unwrap().code, "not_integrated");
    assert_eq!(w.lifecycle().await, WorkspaceLifecycle::Ready);

    // Found untouched, then a result was retained.
    let result = w.publish().await;
    let done = w
        .ops
        .collect_follow_up(&w.host, &w.record, untouched(), None)
        .await;
    assert_eq!(done.error.as_ref().unwrap().code, "not_integrated");
    assert_eq!(w.lifecycle().await, WorkspaceLifecycle::Ready);

    // Found integrated at an older result than the latest one.
    fs::write(w.wt().join("new.txt"), "later").unwrap();
    w.publish().await;
    let done = w
        .ops
        .collect_follow_up(&w.host, &w.record, untouched(), Some(result))
        .await;
    assert_eq!(done.error.as_ref().unwrap().code, "not_integrated");
    assert_eq!(w.lifecycle().await, WorkspaceLifecycle::Ready);
    assert!(w.wt().join("new.txt").is_file());
}

/// Only a directory that is absent under an existing parent counts as
/// deleted; an unreachable parent (an unmounted volume) or a file in its
/// place is not proof, and gc does not reconcile it.
#[test]
fn checkout_gone_needs_proof() {
    let dir = TempDir::new().unwrap();
    assert_eq!(checkout_gone(dir.path()), Ok(false));
    assert_eq!(checkout_gone(&dir.path().join("gone")), Ok(true));
    assert!(checkout_gone(&dir.path().join("volume").join("checkout")).is_err());
    let file = dir.path().join("file");
    fs::write(&file, "x").unwrap();
    assert!(checkout_gone(&file).is_err());
}

#[tokio::test]
async fn dry_run_changes_nothing() {
    let w = world().await;
    let missing = w.extra().await;
    w.commit_wt("file.txt", "merged").await;
    w.publish().await;
    w.hand_merge(&w.record).await;
    fs::remove_dir_all(&missing.checkout_path).unwrap();

    let before = w.snapshot(&[&w.record, &missing]).await;
    let report = w.gc(true).await;
    assert!(report.dry_run);
    assert!(report.note.is_some());
    assert_eq!(report.entries.len(), 2, "{report:?}");
    let integrated = World::entry(&report, &w.record);
    assert_eq!(
        integrated.action,
        WorktreeGcAction::Removed,
        "{integrated:?}"
    );
    assert_eq!(integrated.lifecycle_after, "removed");
    let gone = World::entry(&report, &missing);
    assert_eq!(gone.action, WorktreeGcAction::Reconciled, "{gone:?}");
    assert_eq!(w.snapshot(&[&w.record, &missing]).await, before);
    assert!(w.wt().is_dir());
}

#[tokio::test]
async fn reply_lists_kept_workspaces_with_a_reason() {
    let w = world().await;
    w.host.busy.lock().unwrap().insert("sess-wt".to_owned());
    let report = w.gc(false).await;
    assert_eq!(report.entries.len(), 1, "{report:?}");
    let entry = &report.entries[0];
    assert_eq!(entry.action, WorktreeGcAction::Kept);
    assert_eq!(entry.reason, Some(WorktreeGcReason::OwnerActive));
    assert_eq!(entry.workspace_id, w.record.id.as_str());
    assert_eq!(entry.branch, w.record.branch.as_str());
    assert_eq!(entry.lifecycle_before, "ready");
    assert!(
        report.summary().contains("(owner_active)"),
        "{}",
        report.summary()
    );
    assert!(w.wt().is_dir());
}

#[tokio::test]
async fn workspace_merged_by_hand_is_removed() {
    let w = world().await;
    w.commit_wt("file.txt", "merged").await;
    w.publish().await;
    w.hand_merge(&w.record).await;
    let report = w.gc(false).await;
    let entry = World::entry(&report, &w.record);
    assert_eq!(entry.action, WorktreeGcAction::Removed, "{entry:?}");
    assert!(!entry.retained_refs.is_empty(), "{entry:?}");
    assert!(!w.wt().exists());
    assert_eq!(w.lifecycle().await, WorkspaceLifecycle::Removed);
}

#[tokio::test]
async fn accepted_workspace_left_behind_is_removed() {
    let w = world().await;
    w.commit_wt("file.txt", "accepted").await;
    let result = w.publish().await;
    // The integration record route: merged through the service, not by hand.
    let outcome = w
        .ops
        .service()
        .merge_workspace(&crate::worktree::integrate::MergeRequest {
            record: &w.record,
            result_commit: &result,
            source_session_cwd: Some(w.repo.path().to_path_buf()),
            history: crate::worktree::integrate::History::Squash,
        })
        .await
        .unwrap();
    assert!(
        matches!(outcome, crate::worktree::IntegrationOutcome::Integrated(_)),
        "{outcome:?}"
    );
    assert_eq!(w.lifecycle().await, WorkspaceLifecycle::Ready);
    let report = w.gc(false).await;
    let entry = World::entry(&report, &w.record);
    assert_eq!(entry.action, WorktreeGcAction::Removed, "{entry:?}");
    assert!(!w.wt().exists());
}

#[tokio::test]
async fn edits_after_the_integrated_result_keep_the_workspace() {
    let w = world().await;
    w.commit_wt("file.txt", "merged").await;
    w.publish().await;
    w.hand_merge(&w.record).await;
    fs::write(w.wt().join("late.txt"), "after").unwrap();
    let report = w.gc(false).await;
    let entry = World::entry(&report, &w.record);
    assert_eq!(entry.action, WorktreeGcAction::Kept, "{entry:?}");
    assert_eq!(
        entry.reason,
        Some(WorktreeGcReason::UnpreservedContent),
        "{entry:?}"
    );
    assert_eq!(entry.lifecycle_after, "archived");
    assert_eq!(w.lifecycle().await, WorkspaceLifecycle::Archived);
    assert!(w.wt().join("late.txt").is_file());
}

#[tokio::test]
async fn earlier_refused_removal_is_retried() {
    let w = world().await;
    w.commit_wt("file.txt", "merged").await;
    w.publish().await;
    w.hand_merge(&w.record).await;
    fs::write(w.wt().join("late.txt"), "after").unwrap();
    let report = w.gc(false).await;
    assert_eq!(
        World::entry(&report, &w.record).action,
        WorktreeGcAction::Kept
    );
    assert_eq!(w.lifecycle().await, WorkspaceLifecycle::Archived);

    // The working state matches the integrated result again.
    fs::remove_file(w.wt().join("late.txt")).unwrap();
    let report = w.gc(false).await;
    let entry = World::entry(&report, &w.record);
    assert_eq!(entry.action, WorktreeGcAction::Removed, "{entry:?}");
    assert_eq!(w.lifecycle().await, WorkspaceLifecycle::Removed);
    assert!(!w.wt().exists());
}

#[tokio::test]
async fn unmerged_work_is_kept() {
    let w = world().await;
    w.commit_wt("file.txt", "unmerged").await;
    w.publish().await;
    let before = w.snapshot(&[&w.record]).await;
    let report = w.gc(false).await;
    let entry = World::entry(&report, &w.record);
    assert_eq!(entry.action, WorktreeGcAction::Kept);
    assert_eq!(entry.reason, Some(WorktreeGcReason::NotIntegrated));
    assert_eq!(w.snapshot(&[&w.record]).await, before);
}

#[tokio::test]
async fn untouched_workspace_is_removed() {
    let w = world().await;
    let report = w.gc(false).await;
    let entry = World::entry(&report, &w.record);
    assert_eq!(entry.action, WorktreeGcAction::Removed, "{entry:?}");
    assert!(!w.wt().exists());
    assert_eq!(w.lifecycle().await, WorkspaceLifecycle::Removed);
}

/// DEV-18: a workspace allocated but not yet bound to its owner is held by
/// the allocation lease, so a collection leaves it alone until it is dropped.
#[tokio::test]
async fn allocated_unbound_workspace_is_kept_while_leased() {
    let w = world().await;
    let (binding, lease) = w
        .ops
        .service()
        .allocate_for_new_session_leased(
            w.repo.path(),
            &SessionCreationOptions::isolated_worktree(BaselineMode::Commit)
                .with_source_session("sess-src"),
        )
        .await
        .unwrap()
        .expect("isolation allocates");
    let fresh = binding.record;

    let report = w.gc(false).await;
    let entry = World::entry(&report, &fresh);
    assert_eq!(entry.action, WorktreeGcAction::Kept, "{entry:?}");
    assert_eq!(
        entry.reason,
        Some(WorktreeGcReason::OwnerActive),
        "{entry:?}"
    );
    assert!(fresh.checkout_path.exists());
    assert_eq!(
        w.record_of(&fresh).await.lifecycle,
        WorkspaceLifecycle::Ready
    );

    drop(lease);
    let report = w.gc(false).await;
    let entry = World::entry(&report, &fresh);
    assert_eq!(entry.action, WorktreeGcAction::Removed, "{entry:?}");
    assert!(!fresh.checkout_path.exists());
}

#[tokio::test]
async fn directory_deleted_by_hand() {
    let w = world().await;
    let registry = w.ops.service().registry();
    assert!(
        registry
            .transition_lifecycle(
                &w.record.id,
                WorkspaceLifecycle::Ready,
                WorkspaceLifecycle::Archived
            )
            .await
            .unwrap()
    );
    fs::remove_dir_all(w.wt()).unwrap();
    let report = w.gc(false).await;
    let entry = World::entry(&report, &w.record);
    assert_eq!(entry.action, WorktreeGcAction::Reconciled, "{entry:?}");
    assert_eq!(entry.lifecycle_before, "archived");
    assert_eq!(w.lifecycle().await, WorkspaceLifecycle::Removed);
    let listed = w.src(&["worktree", "list", "--porcelain"]).await;
    assert!(!listed.contains(w.wt().to_str().unwrap()), "{listed}");
    let branches = w.src(&["branch", "--list", w.record.branch.as_str()]).await;
    assert!(branches.contains(w.record.branch.as_str()), "{branches}");
}

/// Git keeps a locked registration, so neither collection nor removal may
/// retire the workspace of a checkout that is away for now.
#[tokio::test]
async fn locked_registration_of_a_missing_checkout_keeps_the_workspace() {
    let w = world().await;
    let record = w.extra().await;
    let checkout = record.checkout_path.as_path();
    w.src(&["worktree", "lock", checkout.to_str().unwrap()])
        .await;
    let away = checkout.with_extension("away");
    fs::rename(checkout, &away).unwrap();
    for dry_run in [true, false] {
        let report = w.gc(dry_run).await;
        let entry = World::entry(&report, &record);
        assert_eq!(entry.action, WorktreeGcAction::Kept, "{entry:?}");
        assert_eq!(entry.reason, Some(WorktreeGcReason::Refused));
        assert!(entry.detail.as_deref().unwrap().contains("locked"));
        assert_eq!(
            w.record_of(&record).await.lifecycle,
            WorkspaceLifecycle::Ready
        );
    }
    let manager = w.ops.service().manager();
    let err = manager.remove(&record).await.unwrap_err();
    assert!(err.to_string().contains("locked"), "{err}");
    assert_eq!(
        w.record_of(&record).await.lifecycle,
        WorkspaceLifecycle::Ready
    );
    let branch = record.branch.as_str();
    assert!(w.src(&["branch", "--list", branch]).await.contains(branch));

    // Unlocked, the next collection reconciles it.
    w.src(&["worktree", "unlock", checkout.to_str().unwrap()])
        .await;
    let report = w.gc(false).await;
    let entry = World::entry(&report, &record);
    assert_eq!(entry.action, WorktreeGcAction::Reconciled, "{entry:?}");
}

#[tokio::test]
async fn interrupted_removal_is_left_to_recovery() {
    let w = world().await;
    let registry = w.ops.service().registry();
    for (from, to) in [
        (WorkspaceLifecycle::Ready, WorkspaceLifecycle::Archived),
        (WorkspaceLifecycle::Archived, WorkspaceLifecycle::Removing),
    ] {
        assert!(
            registry
                .transition_lifecycle(&w.record.id, from, to)
                .await
                .unwrap()
        );
    }
    let report = w.gc(false).await;
    let entry = World::entry(&report, &w.record);
    assert_eq!(entry.action, WorktreeGcAction::Kept);
    assert_eq!(entry.reason, Some(WorktreeGcReason::RecoveryNeeded));
    assert!(
        entry
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("/worktree recover"),
        "{entry:?}"
    );
    assert_eq!(w.lifecycle().await, WorkspaceLifecycle::Removing);
}

#[tokio::test]
async fn old_integrated_refs_are_pruned() {
    let w = world().await;
    let (_, result_ref) = w.removed_and_aged().await;
    let refs_before = w.src(&["for-each-ref", "refs/qmt"]).await;
    assert!(refs_before.contains(&result_ref), "{refs_before}");

    // A dry run reports and deletes nothing.
    let report = w.gc(true).await;
    let entry = World::entry(&report, &w.record);
    assert_eq!(entry.action, WorktreeGcAction::RefsPruned, "{entry:?}");
    assert_eq!(w.src(&["for-each-ref", "refs/qmt"]).await, refs_before);

    let report = w.gc(false).await;
    let entry = World::entry(&report, &w.record);
    assert_eq!(entry.action, WorktreeGcAction::RefsPruned, "{entry:?}");
    assert!(entry.pruned_refs.contains(&result_ref), "{entry:?}");
    assert_eq!(w.src(&["for-each-ref", "refs/qmt"]).await, "");
    let branch = w.src(&["branch", "--list", w.record.branch.as_str()]).await;
    assert_eq!(branch, "");
    // Nothing is left to expire at the next collection.
    assert!(w.gc(false).await.entries.is_empty());
}

#[tokio::test]
async fn refs_of_unintegrated_results_are_kept() {
    let w = world().await;
    w.commit_wt("file.txt", "unmerged").await;
    w.publish().await;
    w.force_removed_and_aged().await;
    let before = w.src(&["for-each-ref"]).await;
    let report = w.gc(false).await;
    assert!(report.entries.is_empty(), "{report:?}");
    assert_eq!(w.src(&["for-each-ref"]).await, before);
}

#[tokio::test]
async fn branch_commits_beyond_results_keep_the_refs() {
    let w = world().await;
    w.commit_wt("file.txt", "merged").await;
    w.publish().await;
    w.hand_merge(&w.record).await;
    // A commit no retained result and the source branch contain.
    w.commit_wt("beyond.txt", "beyond").await;
    w.force_removed_and_aged().await;
    let before = w.src(&["for-each-ref"]).await;
    let report = w.gc(false).await;
    assert!(report.entries.is_empty(), "{report:?}");
    assert_eq!(w.src(&["for-each-ref"]).await, before);
}

#[tokio::test]
async fn failed_integration_check_keeps_the_workspace() {
    let w = world().await;
    let second = w.extra().await;
    w.commit_wt("one.txt", "one").await;
    w.publish().await;
    fs::write(second.checkout_path.join("two.txt"), "two").unwrap();
    git(&second.checkout_path, &["add", "two.txt"]).await;
    git(&second.checkout_path, &["commit", "-q", "-m", "two"]).await;
    w.ops
        .publish(&WorkspaceTarget::Workspace(second.id.to_string()))
        .await
        .unwrap();
    w.hand_merge(&w.record).await;
    w.hand_merge(&second).await;

    let refs_before = w.src(&["for-each-ref"]).await;
    w.faults
        .fail_next(crate::worktree::FailurePoint::ContainsResult, 1, "boom");
    let report = w.gc(false).await;
    assert_eq!(report.entries.len(), 2, "{report:?}");
    let failed: Vec<_> = report
        .entries
        .iter()
        .filter(|e| e.action == WorktreeGcAction::Kept)
        .collect();
    assert_eq!(failed.len(), 1, "{report:?}");
    assert_eq!(failed[0].reason, Some(WorktreeGcReason::CheckFailed));
    assert!(!failed[0].detail.as_deref().unwrap_or("").is_empty());
    let removed: Vec<_> = report
        .entries
        .iter()
        .filter(|e| e.action == WorktreeGcAction::Removed)
        .collect();
    assert_eq!(removed.len(), 1, "{report:?}");
    // The failed one is untouched: record, checkout, refs and branch.
    let (failed_record, removed_record) = if failed[0].workspace_id == w.record.id.as_str() {
        (&w.record, &second)
    } else {
        (&second, &w.record)
    };
    assert_eq!(removed[0].workspace_id, removed_record.id.as_str());
    let current = w.record_of(failed_record).await;
    assert_eq!(current.lifecycle, WorkspaceLifecycle::Ready);
    assert!(current.checkout_path.is_dir());
    let own = |refs: &str| -> Vec<String> {
        refs.lines()
            .filter(|line| line.contains(failed_record.id.as_str()))
            .map(str::to_owned)
            .collect()
    };
    assert_eq!(own(&w.src(&["for-each-ref"]).await), own(&refs_before));
    // The other one is really gone.
    let other = w.record_of(removed_record).await;
    assert_eq!(other.lifecycle, WorkspaceLifecycle::Removed);
    assert!(!other.checkout_path.exists());
}

#[tokio::test]
async fn checked_out_branch_keeps_the_refs() {
    let w = world().await;
    w.removed_and_aged().await;
    let other = TempDir::new().unwrap();
    let checkout = other.path().join("taken-over");
    git(
        w.repo.path(),
        &[
            "worktree",
            "add",
            "-q",
            checkout.to_str().unwrap(),
            w.record.branch.as_str(),
        ],
    )
    .await;
    let before = w.src(&["for-each-ref"]).await;
    let report = w.gc(false).await;
    assert!(report.entries.is_empty(), "{report:?}");
    assert_eq!(w.src(&["for-each-ref"]).await, before);
    let branch = w.src(&["branch", "--list", w.record.branch.as_str()]).await;
    assert!(branch.contains(w.record.branch.as_str()), "{branch}");
}

#[tokio::test]
async fn orphan_result_ref_is_not_pruned() {
    let w = world().await;
    let (commit, _) = w.removed_and_aged().await;
    // A ref no `workspace_results` row names: a crash between
    // `create_ref_if_absent` and `record_result`.
    let orphan = format!("refs/qmt/results/{}/orphan", w.record.id);
    w.src(&["update-ref", &orphan, &commit]).await;
    let report = w.gc(false).await;
    let entry = World::entry(&report, &w.record);
    assert_eq!(entry.action, WorktreeGcAction::RefsPruned, "{entry:?}");
    assert!(!entry.pruned_refs.contains(&orphan), "{entry:?}");
    let left = w.src(&["for-each-ref", "refs/qmt"]).await;
    assert!(left.contains(&orphan), "{left}");
    assert_eq!(left.lines().count(), 1, "{left}");
}

#[tokio::test]
async fn moved_result_ref_is_check_failed() {
    let w = world().await;
    let (_, result_ref) = w.removed_and_aged().await;
    // The result ref now points at another commit than the recorded one.
    w.src(&["commit", "-q", "--allow-empty", "-m", "elsewhere"])
        .await;
    let head = w.src(&["rev-parse", "HEAD"]).await;
    w.src(&["update-ref", &result_ref, &head]).await;
    let before = w.src(&["for-each-ref"]).await;
    let report = w.gc(false).await;
    let entry = World::entry(&report, &w.record);
    assert_eq!(entry.action, WorktreeGcAction::Kept, "{entry:?}");
    assert_eq!(entry.reason, Some(WorktreeGcReason::CheckFailed));
    assert!(!entry.detail.as_deref().unwrap_or("").is_empty());
    assert_eq!(w.src(&["for-each-ref"]).await, before);
}

// ── Routing across storage roots (DEV-16) ───────────────────────────────────

/// A second workspace service on its own storage root, sharing the registry
/// and the repository operations of `w`: a profile with its own
/// `storage_root`.
fn service_on_another_root(w: &World) -> (WorktreeOps, TempDir) {
    let root = TempDir::new().unwrap();
    let service = Arc::new(
        WorkspaceService::new(
            w.faults.clone(),
            w.ops.service().registry().clone(),
            root.path(),
        )
        .with_gc_settings(w.ops.service().gc_settings()),
    );
    (WorktreeOps::new(service), root)
}

/// A workspace allocated through `ops` (another root), with a committed,
/// published result that was merged into the source branch by hand.
async fn integrated_under(w: &World, ops: &WorktreeOps) -> WorkspaceRecord {
    let record = ops
        .service()
        .allocate_for_new_session(
            w.repo.path(),
            &SessionCreationOptions::isolated_worktree(BaselineMode::Commit)
                .with_source_session("sess-src"),
        )
        .await
        .unwrap()
        .expect("isolation allocates")
        .record;
    fs::write(record.checkout_path.join("other.txt"), "other").unwrap();
    git(&record.checkout_path, &["add", "other.txt"]).await;
    git(&record.checkout_path, &["commit", "-q", "-m", "other"]).await;
    ops.publish(&WorkspaceTarget::Workspace(record.id.to_string()))
        .await
        .unwrap();
    w.hand_merge(&record).await;
    record
}

#[tokio::test]
async fn checkout_under_another_storage_root_is_kept() {
    let w = world().await;
    let (other, _root) = service_on_another_root(&w);
    w.commit_wt("file.txt", "merged").await;
    w.publish().await;
    w.hand_merge(&w.record).await;
    let foreign = integrated_under(&w, &other).await;
    assert!(
        !foreign
            .checkout_path
            .starts_with(w.ops.service().storage_root())
    );

    let updated_before = w.record_of(&foreign).await.updated_at;
    let report = w.gc(false).await;
    let own = World::entry(&report, &w.record);
    assert_eq!(own.action, WorktreeGcAction::Removed, "{own:?}");
    let kept = World::entry(&report, &foreign);
    assert_eq!(kept.action, WorktreeGcAction::Kept, "{kept:?}");
    assert_eq!(kept.reason, Some(WorktreeGcReason::CheckFailed));
    assert!(
        kept.detail
            .as_deref()
            .unwrap_or("")
            .contains("is not under the storage root of any workspace service"),
        "{kept:?}"
    );
    assert_eq!(
        w.record_of(&foreign).await.lifecycle,
        WorkspaceLifecycle::Ready
    );
    assert!(foreign.checkout_path.is_dir());
    // Nothing about the foreign workspace changed.
    assert_eq!(w.record_of(&foreign).await.updated_at, updated_before);
}

#[tokio::test]
async fn collection_takes_the_lease_of_the_root_holding_the_checkout() {
    let w = world().await;
    let (other, root_b) = service_on_another_root(&w);
    let foreign = integrated_under(&w, &other).await;
    let common_dir = &w.record.repository.common_dir;
    let others = [other];

    // A shared lease under root B on B's checkout: a delegate is working.
    let lease = crate::worktree::gate::CheckoutActivityLease::acquire(
        root_b.path(),
        &foreign.checkout_path,
        false,
    )
    .unwrap();
    let report = w
        .ops
        .gc_routed(&w.host, common_dir, false, &others)
        .await
        .unwrap();
    let held = World::entry(&report, &foreign);
    assert_eq!(held.action, WorktreeGcAction::Kept, "{held:?}");
    assert_eq!(held.reason, Some(WorktreeGcReason::OwnerActive), "{held:?}");
    assert!(foreign.checkout_path.is_dir());

    drop(lease);
    let report = w
        .ops
        .gc_routed(&w.host, common_dir, false, &others)
        .await
        .unwrap();
    let done = World::entry(&report, &foreign);
    assert_eq!(done.action, WorktreeGcAction::Removed, "{done:?}");
    assert!(!foreign.checkout_path.exists());
}

/// A storage root nested inside another one is a longer prefix of the
/// outer root's checkouts, but did not create them: the lease is taken
/// under the root that did.
#[tokio::test]
async fn nested_storage_root_does_not_take_the_outer_roots_checkouts() {
    let w = world().await;
    w.commit_wt("file.txt", "merged").await;
    w.publish().await;
    w.hand_merge(&w.record).await;
    // `<root A>/<repo slug>`: every checkout of A in this repository is
    // under it.
    let nested_root = w.record.checkout_path.parent().unwrap().to_path_buf();
    let nested = WorktreeOps::new(Arc::new(
        WorkspaceService::new(
            w.faults.clone(),
            w.ops.service().registry().clone(),
            &nested_root,
        )
        .with_gc_settings(w.ops.service().gc_settings()),
    ));
    let common_dir = &w.record.repository.common_dir;

    // A delegate works in A's checkout: a shared lease under root A.
    let _lease = crate::worktree::gate::CheckoutActivityLease::acquire(
        w.ops.service().storage_root(),
        &w.record.checkout_path,
        false,
    )
    .unwrap();
    let report = w
        .ops
        .gc_routed(&w.host, common_dir, false, &[nested])
        .await
        .unwrap();
    let held = World::entry(&report, &w.record);
    assert_eq!(held.action, WorktreeGcAction::Kept, "{held:?}");
    assert_eq!(held.reason, Some(WorktreeGcReason::OwnerActive), "{held:?}");
    assert!(w.record.checkout_path.is_dir());
}

/// DEV-19: with only the nested root available, the outer root's checkout
/// is not routed to it (it would check the wrong lease): it is left alone
/// as `check_failed`.
#[tokio::test]
async fn nested_storage_root_alone_leaves_the_outer_roots_checkouts() {
    let w = world().await;
    w.commit_wt("file.txt", "merged").await;
    w.publish().await;
    w.hand_merge(&w.record).await;
    let nested_root = w.record.checkout_path.parent().unwrap().to_path_buf();
    let nested = WorktreeOps::new(Arc::new(
        WorkspaceService::new(
            w.faults.clone(),
            w.ops.service().registry().clone(),
            &nested_root,
        )
        .with_gc_settings(w.ops.service().gc_settings()),
    ));
    let common_dir = &w.record.repository.common_dir;

    let _lease = crate::worktree::gate::CheckoutActivityLease::acquire(
        w.ops.service().storage_root(),
        &w.record.checkout_path,
        false,
    )
    .unwrap();
    let report = nested.gc(&w.host, common_dir, false).await.unwrap();
    let held = World::entry(&report, &w.record);
    assert_eq!(held.action, WorktreeGcAction::Kept, "{held:?}");
    assert_eq!(held.reason, Some(WorktreeGcReason::CheckFailed), "{held:?}");
    assert!(w.record.checkout_path.is_dir());
}

/// DEV-40: a checkout created by a root nested under the collecting root
/// (`<A>/profile`) is not routed to the outer root A: A cannot see the lease
/// held under the nested root. It is left alone as `check_failed`; with the
/// nested service available it is routed there.
#[tokio::test]
async fn outer_storage_root_alone_leaves_the_nested_roots_checkouts() {
    let w = world().await;
    let nested_root = w.ops.service().storage_root().join("profile");
    let nested = WorktreeOps::new(Arc::new(
        WorkspaceService::new(
            w.faults.clone(),
            w.ops.service().registry().clone(),
            &nested_root,
        )
        .with_gc_settings(w.ops.service().gc_settings()),
    ));
    let foreign = integrated_under(&w, &nested).await;
    assert!(foreign.checkout_path.starts_with(&nested_root));
    let common_dir = &w.record.repository.common_dir;
    let updated_before = w.record_of(&foreign).await.updated_at;

    // A delegate works in the checkout: a shared lease under the nested root.
    let _lease = crate::worktree::gate::CheckoutActivityLease::acquire(
        &nested_root,
        &foreign.checkout_path,
        false,
    )
    .unwrap();
    let report = w.ops.gc(&w.host, common_dir, false).await.unwrap();
    let kept = World::entry(&report, &foreign);
    assert_eq!(kept.action, WorktreeGcAction::Kept, "{kept:?}");
    assert_eq!(kept.reason, Some(WorktreeGcReason::CheckFailed), "{kept:?}");
    assert!(
        kept.detail
            .as_deref()
            .unwrap_or("")
            .contains("is not under the storage root of any workspace service"),
        "{kept:?}"
    );
    assert_eq!(
        w.record_of(&foreign).await.lifecycle,
        WorkspaceLifecycle::Ready
    );
    assert!(foreign.checkout_path.is_dir());
    assert_eq!(w.record_of(&foreign).await.updated_at, updated_before);

    let others = [nested];
    let report = w
        .ops
        .gc_routed(&w.host, common_dir, false, &others)
        .await
        .unwrap();
    let held = World::entry(&report, &foreign);
    assert_eq!(held.action, WorktreeGcAction::Kept, "{held:?}");
    assert_eq!(held.reason, Some(WorktreeGcReason::OwnerActive), "{held:?}");
    assert!(foreign.checkout_path.is_dir());
}

/// A collection after an integration does not expire the refs of a removed
/// workspace another profile's root created: that profile may keep them
/// longer. A requested collection does.
#[tokio::test]
async fn collection_after_an_integration_leaves_foreign_refs() {
    let w = world().await;
    let (other, _root) = service_on_another_root(&w);
    let foreign = integrated_under(&w, &other).await;
    let target = WorkspaceTarget::Workspace(foreign.id.to_string());
    other.remove(&w.host, &target, true).await.unwrap();
    w.age(&foreign, 40).await;
    let automatic = WorktreeOps::new(Arc::new(
        WorkspaceService::new(
            w.faults.clone(),
            w.ops.service().registry().clone(),
            w.ops.service().storage_root(),
        )
        .with_gc_settings(WorkspaceGcSettings {
            after_integration: true,
            retain_refs_days: 30,
        }),
    ));
    let common_dir = &w.record.repository.common_dir;
    let refs = format!("refs/qmt/results/{}", foreign.id);
    let before = w.src(&["for-each-ref", &refs]).await;
    assert!(!before.is_empty());

    automatic
        .collect_after_integration(&w.host, common_dir, None)
        .await
        .expect("the collection runs");
    assert_eq!(w.src(&["for-each-ref", &refs]).await, before);

    let report = w.gc(false).await;
    let entry = World::entry(&report, &foreign);
    assert_eq!(entry.action, WorktreeGcAction::RefsPruned, "{entry:?}");
    assert_eq!(w.src(&["for-each-ref", &refs]).await, "");
}

/// Removal by id through a service on another root would check the wrong
/// activity lease: an unowned checkout in use under its own root stays.
#[tokio::test]
async fn removal_through_another_root_is_refused() {
    let w = world().await;
    let nested_root = w.ops.service().storage_root().join("profile");
    let nested = WorktreeOps::new(Arc::new(WorkspaceService::new(
        w.faults.clone(),
        w.ops.service().registry().clone(),
        &nested_root,
    )));
    let foreign = integrated_under(&w, &nested).await;
    let target = WorkspaceTarget::Workspace(foreign.id.to_string());
    let lease = crate::worktree::gate::CheckoutActivityLease::acquire(
        &nested_root,
        &foreign.checkout_path,
        false,
    )
    .unwrap();

    let refused = w.ops.remove(&w.host, &target, true).await.unwrap_err();
    assert_eq!(refused.code(), "storage_root_mismatch", "{refused}");
    assert!(foreign.checkout_path.is_dir());
    assert_eq!(
        w.record_of(&foreign).await.lifecycle,
        WorkspaceLifecycle::Ready
    );

    drop(lease);
    nested.remove(&w.host, &target, true).await.unwrap();
    assert!(!foreign.checkout_path.exists());
}

#[tokio::test]
async fn missing_checkout_under_another_root_is_reconciled() {
    let w = world().await;
    let (other, _root) = service_on_another_root(&w);
    let foreign = other
        .service()
        .allocate_for_new_session(
            w.repo.path(),
            &SessionCreationOptions::isolated_worktree(BaselineMode::Commit)
                .with_source_session("sess-src"),
        )
        .await
        .unwrap()
        .expect("isolation allocates")
        .record;
    fs::remove_dir_all(&foreign.checkout_path).unwrap();

    let report = w.gc(false).await;
    let entry = World::entry(&report, &foreign);
    assert_eq!(entry.action, WorktreeGcAction::Reconciled, "{entry:?}");
    assert_eq!(
        w.record_of(&foreign).await.lifecycle,
        WorkspaceLifecycle::Removed
    );
}
