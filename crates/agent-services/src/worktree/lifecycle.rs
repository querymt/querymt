//! Live status, missing-workspace reconciliation, and conservative removal
//! for managed worktree workspaces.
//!
//! Complements [`crate::worktree::allocate`] (creation/recovery) with the
//! operations the management surface needs on *existing* workspaces:
//!
//! - [`WorkspaceManager::status`]: pure observation of live Git state
//!   (registration, working-tree cleanliness, branch, commits beyond the
//!   baseline). Dirty/clean is never persisted as lifecycle state.
//! - [`WorkspaceManager::reconcile`]: marks a workspace `Missing` when its
//!   checkout directory vanished; never resurrects or falls back.
//! - [`WorkspaceManager::remove`]: explicit, conservative removal. Refuses
//!   active owners, uncommitted/untracked/ignored content, and commits
//!   lacking a retained recovery reference; never deletes directories Git
//!   does not know as the managed checkout. Successful removal reports
//!   exactly which refs (if any) were retained.
//!
//! All Git administration runs under the cross-process repository lock, and
//! all removal decisions are re-validated from durable state inside that
//! lock, so concurrent processes cannot interleave or double-remove.

use crate::worktree::WorkspaceRepository;
use crate::worktree::allocate::worktree_registered;
use crate::worktree::domain::{
    ManagedBranch, WorkspaceId, WorkspaceLifecycle, WorkspaceRecord, baseline_ref_for,
};
use crate::worktree::error::{PathSample, WorktreeError, WorktreeResult};
use crate::worktree::repo_ops::{RemoveCheckout, RepositoryOps, validate_ref_name};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Message of the unreferenced private commit written by the removal check.
const REMOVAL_CHECK_COMMIT_MESSAGE: &str = "QueryMT removal check";

/// Live, observed state of a managed workspace.
///
/// Ownership reflects the supplied [`WorkspaceRecord`]; enforcement always
/// re-reads durable state (see [`WorkspaceManager::remove`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceStatus {
    /// Durable lifecycle state of the record.
    pub lifecycle: WorkspaceLifecycle,
    /// Whether the checkout directory exists on disk.
    pub checkout_exists: bool,
    /// Whether Git registers the checkout as a linked worktree on the
    /// managed branch (only meaningful when the directory exists).
    pub registered: bool,
    /// Owning session, when the record has one (active workspace).
    pub active_owner: Option<String>,
    /// Branch checked out in the worktree (`None` when detached or absent).
    pub branch: Option<String>,
    /// HEAD commit of the checkout, when present.
    pub head_commit: Option<String>,
    /// Tracked files with uncommitted modifications (porcelain lines).
    pub uncommitted: Vec<String>,
    /// Untracked, non-ignored files.
    pub untracked: Vec<String>,
    /// Ignored files (excluded from baselines, still block removal).
    pub ignored: Vec<String>,
    /// Commits on the managed branch beyond the recorded baseline.
    pub unique_commit_count: u64,
    /// Whether the managed branch tip and the checkout's HEAD were both read
    /// and are exactly the recorded baseline commit. `false` when any of
    /// them is missing: a count of zero commits is not proof of this.
    pub at_baseline: bool,
}

impl WorkspaceStatus {
    /// Whether the checkout has uncommitted or untracked (non-ignored) work.
    pub fn is_dirty(&self) -> bool {
        !self.uncommitted.is_empty() || !self.untracked.is_empty()
    }

    /// Whether nothing in the checkout would be lost by removal.
    pub fn is_clean_for_removal(&self) -> bool {
        self.uncommitted.is_empty() && self.untracked.is_empty() && self.ignored.is_empty()
    }

    /// Whether the checkout holds nothing beyond its baseline: it exists, is
    /// registered on its managed branch, is positively at the recorded
    /// baseline commit, and has no uncommitted, untracked or ignored file.
    /// Anything that could not be observed (a missing checkout, branch or
    /// baseline) is not "unchanged".
    pub fn is_unchanged(&self) -> bool {
        self.change().is_none()
    }

    /// Why the checkout is not [unchanged](Self::is_unchanged), phrased to
    /// follow "the workspace …"; `None` when it is unchanged.
    pub fn change(&self) -> Option<String> {
        if !self.checkout_exists {
            return Some("has no checkout directory".to_string());
        }
        // A checkout off its managed branch (another branch, a detached HEAD)
        // is not one removal may delete, whatever it holds.
        if !self.registered {
            return Some("is not checked out on its managed branch".to_string());
        }
        if self.unique_commit_count > 0 || !self.is_clean_for_removal() {
            return Some(format!(
                "has changes ({} uncommitted, {} untracked, {} ignored paths, {} commits beyond \
                 its baseline)",
                self.uncommitted.len(),
                self.untracked.len(),
                self.ignored.len(),
                self.unique_commit_count,
            ));
        }
        if !self.at_baseline {
            return Some("is not checked out at its recorded baseline commit".to_string());
        }
        None
    }
}

/// What a removal of a workspace may do, decided by
/// [`WorkspaceManager::removal_preflight`] before anything changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemovalPlan {
    /// The retained published result whose tree is the checkout's full
    /// working state, when the checkout is not clean: removal may discard it.
    preserved_by: Option<String>,
    /// The managed branch tip the preservation checks saw (`None`: absent).
    branch_tip: Option<String>,
    /// Whether the branch has commits beyond the baseline that a retained
    /// result contains: the branch is then retained.
    commits_preserved: bool,
    /// Refs that stay after the removal.
    pub(crate) retained_refs: Vec<String>,
}

/// Outcome of a successful [`WorkspaceManager::remove`].
///
/// Nothing in a removal report implies integration: retained refs are
/// reported so callers can disclose exactly what remains for recovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalReport {
    pub workspace_id: WorkspaceId,
    /// Whether the checkout directory was removed on disk (`false` when it
    /// was already absent and only Git metadata was pruned).
    pub checkout_removed: bool,
    /// The managed branch, when it was deleted (only branches with no
    /// commits beyond the baseline are deleted).
    pub removed_branch: Option<ManagedBranch>,
    /// The managed branch, when an external writer moved it between the
    /// preservation check and deletion: the branch (with its new history)
    /// was retained instead of deleted, and the race is disclosed here and
    /// in `retained_refs`.
    pub branch_moved_during_removal: Option<ManagedBranch>,
    /// Refs intentionally retained for recovery (managed branch and/or
    /// recorded result refs).
    pub retained_refs: Vec<String>,
    /// The published result ref whose tree equals the working state that
    /// was discarded with the checkout; `None` when the checkout was clean
    /// or already absent.
    pub preserved_by: Option<String>,
}

impl fmt::Display for RemovalReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "workspace {} removed", self.workspace_id)?;
        if !self.checkout_removed {
            write!(f, " (checkout was already absent)")?;
        }
        if let Some(branch) = &self.removed_branch {
            write!(f, "; deleted branch {branch}")?;
        }
        if let Some(branch) = &self.branch_moved_during_removal {
            write!(
                f,
                "; branch {branch} was moved externally during removal and was retained, not deleted"
            )?;
        }
        if let Some(result_ref) = &self.preserved_by {
            write!(f, "; working state preserved by {result_ref}")?;
        }
        if !self.retained_refs.is_empty() {
            write!(f, "; retained refs: {}", self.retained_refs.join(", "))?;
        }
        Ok(())
    }
}

/// Live-status, reconciliation, and removal operations for managed
/// workspaces recorded in a [`WorkspaceRepository`].
pub struct WorkspaceManager {
    git: Arc<dyn RepositoryOps>,
    registry: Arc<dyn WorkspaceRepository>,
    storage_root: PathBuf,
}

impl WorkspaceManager {
    pub fn new(
        git: Arc<dyn RepositoryOps>,
        registry: Arc<dyn WorkspaceRepository>,
        storage_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            git,
            registry,
            storage_root: storage_root.into(),
        }
    }

    /// Observe live state of a workspace. Pure: never mutates Git or the
    /// registry. Missing checkouts are reported (`checkout_exists == false`)
    /// without changing lifecycle; persist that with [`Self::reconcile`].
    pub async fn status(&self, record: &WorkspaceRecord) -> WorktreeResult<WorkspaceStatus> {
        self.observe(record).await
    }

    /// Reconcile a workspace whose checkout directory disappeared: the
    /// durable lifecycle moves `Ready` -> `Missing` with a diagnostic.
    /// Idempotent for already-`Missing` records and a no-op when the
    /// checkout is present. Provisioning records must go through
    /// [`crate::worktree::allocate::WorkspaceAllocator::recover`] instead.
    pub async fn reconcile(&self, record: &WorkspaceRecord) -> WorktreeResult<WorkspaceRecord> {
        if record.lifecycle == WorkspaceLifecycle::Provisioning {
            return Err(WorktreeError::InvalidOperation(format!(
                "workspace {} is provisioning; use workspace allocation recovery for interrupted provisioning",
                record.id
            )));
        }
        if record.lifecycle != WorkspaceLifecycle::Ready || record.checkout_path.is_dir() {
            return Ok(record.clone());
        }

        let diagnostic = format!(
            "checkout directory {} is missing; the workspace must be re-created or manually recovered",
            record.checkout_path.display()
        );
        let moved = self
            .registry
            .transition_lifecycle(
                &record.id,
                WorkspaceLifecycle::Ready,
                WorkspaceLifecycle::Missing,
            )
            .await?;
        if !moved {
            return Err(WorktreeError::InvalidOperation(format!(
                "workspace {} left ready state during missing-workspace reconciliation",
                record.id
            )));
        }
        let mut updated = self
            .registry
            .get_workspace(&record.id)
            .await?
            .ok_or_else(|| {
                WorktreeError::InvalidOperation(format!(
                    "workspace {} disappeared during reconciliation",
                    record.id
                ))
            })?;
        updated.last_error = Some(diagnostic);
        self.registry.update_workspace(updated.clone()).await?;
        Ok(updated)
    }

    /// Take the checkout's exclusive activity lease without waiting.
    ///
    /// Callers that must quiesce an owner first (see `WorktreeOps`) acquire
    /// the lease themselves and use the `*_held` operations.
    fn try_exclusive_lease(
        &self,
        record: &WorkspaceRecord,
    ) -> WorktreeResult<crate::worktree::gate::CheckoutActivityLease> {
        crate::worktree::gate::CheckoutActivityLease::acquire(
            &self.storage_root,
            &record.checkout_path,
            true,
        )
        .map_err(|err| match err {
            WorktreeError::InvalidOperation(message) => WorktreeError::OwnerActive(message),
            other => other,
        })
    }

    /// [`Self::archive_held`] with a non-waiting exclusive lease.
    pub async fn archive(&self, record: &WorkspaceRecord) -> WorktreeResult<WorkspaceRecord> {
        let lease = self.try_exclusive_lease(record)?;
        self.archive_held(record, &lease).await
    }

    /// [`Self::remove_held`] with a non-waiting exclusive lease.
    pub async fn remove(&self, record: &WorkspaceRecord) -> WorktreeResult<RemovalReport> {
        let lease = self.try_exclusive_lease(record)?;
        self.remove_held(record, &lease).await
    }

    /// Retire execution without dropping ownership or conversation history.
    ///
    /// `lease` proves the caller holds the checkout's exclusive activity
    /// lease, so no actor, shared delegate or other process is executing in it.
    pub(crate) async fn archive_held(
        &self,
        record: &WorkspaceRecord,
        lease: &crate::worktree::gate::CheckoutActivityLease,
    ) -> WorktreeResult<WorkspaceRecord> {
        debug_assert!(lease.is_exclusive(), "archive requires the exclusive lease");
        crate::worktree::lock::with_admin_lock(
            &self.storage_root,
            &record.repository.common_dir,
            async {
                let current = self
                    .registry
                    .get_workspace(&record.id)
                    .await?
                    .ok_or_else(|| {
                        WorktreeError::InvalidOperation("workspace disappeared".into())
                    })?;
                if current.lifecycle == WorkspaceLifecycle::Archived {
                    return Ok(current);
                }
                if !matches!(
                    current.lifecycle,
                    WorkspaceLifecycle::Ready
                        | WorkspaceLifecycle::Missing
                        | WorkspaceLifecycle::Failed
                ) {
                    return Err(WorktreeError::InvalidOperation(
                        "only ready, missing or failed workspaces can be archived".into(),
                    ));
                }
                if !self
                    .registry
                    .transition_lifecycle(
                        &current.id,
                        current.lifecycle,
                        WorkspaceLifecycle::Archived,
                    )
                    .await?
                {
                    return Err(WorktreeError::InvalidOperation(
                        "workspace changed during archival".into(),
                    ));
                }
                self.registry
                    .get_workspace(&record.id)
                    .await?
                    .ok_or_else(|| WorktreeError::InvalidOperation("workspace disappeared".into()))
            },
        )
        .await
    }

    /// Explicitly and conservatively remove a managed workspace.
    ///
    /// Refuses (without deleting anything):
    /// - records still provisioning or already removed;
    /// - workspaces with an active session owner (`workspace_not_archived`);
    /// - checkouts containing uncommitted, untracked, or ignored files
    ///   (`unpreserved_content`);
    /// - directories Git does not know as the managed checkout (externally
    ///   owned or unknown pre-existing content);
    /// - commits beyond the baseline with no retained recovery reference
    ///   (`unpreserved_commits`).
    ///
    /// On success the checkout is removed through Git administration, the
    /// managed branch is deleted only when it adds nothing beyond the
    /// baseline, and the report discloses every retained ref. `lease` is the
    /// caller's already-held exclusive activity lease.
    pub(crate) async fn remove_held(
        &self,
        record: &WorkspaceRecord,
        lease: &crate::worktree::gate::CheckoutActivityLease,
    ) -> WorktreeResult<RemovalReport> {
        debug_assert!(lease.is_exclusive(), "removal requires the exclusive lease");
        Self::ensure_removable(record)?;

        // Authoritative durable state: the caller's copy may be stale.
        let current = self
            .registry
            .get_workspace(&record.id)
            .await?
            .ok_or_else(|| {
                WorktreeError::InvalidOperation(format!(
                    "workspace {} is no longer registered",
                    record.id
                ))
            })?;
        Self::ensure_removable(&current)?;

        if let Some(owner) = &current.ownership.owner_session_id
            && !matches!(
                current.lifecycle,
                WorkspaceLifecycle::Archived | WorkspaceLifecycle::Removing
            )
        {
            return Err(WorktreeError::WorkspaceNotArchived {
                workspace_id: record.id.to_string(),
                owner: owner.clone(),
            });
        }

        let common_dir = current.repository.common_dir.clone();
        let report =
            crate::worktree::lock::with_admin_lock(&self.storage_root, &common_dir, async {
                let current = self
                    .registry
                    .get_workspace(&current.id)
                    .await?
                    .ok_or_else(|| {
                        WorktreeError::InvalidOperation(
                            "workspace disappeared during removal".into(),
                        )
                    })?;
                Self::ensure_removable(&current)?;
                if current.ownership.owner_session_id.is_some()
                    && !matches!(
                        current.lifecycle,
                        WorkspaceLifecycle::Archived | WorkspaceLifecycle::Removing
                    )
                {
                    return Err(WorktreeError::InvalidOperation(
                        "workspace acquired an owner during removal".into(),
                    ));
                }
                self.remove_locked(&current).await
            })
            .await;

        match report {
            Ok(report) => Ok(report),
            Err(err) => {
                self.record_removal_failure(&record.id, &err).await;
                Err(err)
            }
        }
    }

    fn ensure_removable(record: &WorkspaceRecord) -> WorktreeResult<()> {
        match record.lifecycle {
            WorkspaceLifecycle::Ready
            | WorkspaceLifecycle::Archived
            | WorkspaceLifecycle::Failed
            | WorkspaceLifecycle::Missing => Ok(()),
            WorkspaceLifecycle::Provisioning => Err(WorktreeError::InvalidOperation(format!(
                "workspace {} is still provisioning; run recovery before removal",
                record.id
            ))),
            WorkspaceLifecycle::Removing => Ok(()),
            WorkspaceLifecycle::Removed => Err(WorktreeError::InvalidOperation(format!(
                "workspace {} is already removed",
                record.id
            ))),
        }
    }

    /// Removal steps, run under the repository administration lock with the
    /// freshly loaded record.
    async fn remove_locked(&self, record: &WorkspaceRecord) -> WorktreeResult<RemovalReport> {
        // Administration handle: the canonical common directory from the
        // durable record — never a working directory guessed from it.
        let common_dir = &record.repository.common_dir;
        let checkout = record.checkout_path.clone();

        // Git never runs in a directory that is not a linked worktree.
        Self::ensure_linked_worktree(record)?;
        let live = self.observe(record).await?;
        let checkout_exists = live.checkout_exists;
        let RemovalPlan {
            mut preserved_by,
            branch_tip,
            commits_preserved,
            mut retained_refs,
        } = self.removal_preflight(record, &live).await?;

        // Re-verify preservation immediately before claiming removal: the
        // checks above (ancestry, branch tip) take time, and a discarding
        // removal must act on the freshest content observation. Ordinary
        // editors ignore QueryMT's locks, so this narrows but cannot close
        // the window between the last check and the delete; it never relaxes
        // the content check.
        if checkout_exists && preserved_by.is_some() {
            let live = self.observe(record).await?;
            if !live.is_clean_for_removal() {
                preserved_by = Some(self.preserving_result(record, &live).await?);
            } else {
                preserved_by = None;
            }
        }

        // Claim removal before any destructive Git operation. Attaching an
        // owner uses a ready-only CAS, so it cannot race this transition.
        if record.lifecycle != WorkspaceLifecycle::Removing
            && !self
                .registry
                .transition_lifecycle(&record.id, record.lifecycle, WorkspaceLifecycle::Removing)
                .await?
        {
            return Err(WorktreeError::InvalidOperation(
                "workspace acquired an owner or changed lifecycle during removal".into(),
            ));
        }

        // 4. Remove the checkout through Git administration, or prune the
        //    metadata of a checkout that already vanished.
        let mut checkout_removed = false;
        if checkout_exists {
            // Discarding is selected only by the content check above.
            let mode = if preserved_by.is_some() {
                RemoveCheckout::DiscardPreserved
            } else {
                RemoveCheckout::RefuseDirty
            };
            self.git
                .remove_worktree(common_dir, &checkout, mode)
                .await?;
            checkout_removed = true;
        }
        self.git.prune_worktrees(common_dir, &checkout).await?;

        // 5. Branch disposition: delete an empty managed branch — but only
        //    while it still points at the tip observed during the
        //    preservation checks. Ordinary Git processes do not honor
        //    QueryMT's administration lock, so an external writer may move
        //    the branch between check and deletion; a moved branch is
        //    retained together with its new history and the race is
        //    disclosed, never deleted unconditionally.
        let mut removed_branch = None;
        let mut branch_moved_during_removal = None;
        if let (Some(observed_tip), false) = (branch_tip.as_deref(), commits_preserved) {
            match self
                .git
                .delete_branch_if_unchanged(common_dir, &record.branch, observed_tip)
                .await?
            {
                true => removed_branch = Some(record.branch.clone()),
                false => {
                    branch_moved_during_removal = Some(record.branch.clone());
                    retained_refs.push(record.branch.as_str().to_string());
                }
            }
        }

        // 6. Completing an interrupted removal is idempotent under the admin lock.
        if !self
            .registry
            .transition_lifecycle(
                &record.id,
                WorkspaceLifecycle::Removing,
                WorkspaceLifecycle::Removed,
            )
            .await?
        {
            return Err(WorktreeError::InvalidOperation(format!(
                "workspace {} left removing state during removal",
                record.id
            )));
        }

        Ok(RemovalReport {
            workspace_id: record.id.clone(),
            checkout_removed,
            removed_branch,
            branch_moved_during_removal,
            retained_refs,
            preserved_by,
        })
    }

    /// Refuses a checkout directory that is not a Git linked worktree: it is
    /// not ours to delete, and externally owned content is always preserved.
    fn ensure_linked_worktree(record: &WorkspaceRecord) -> WorktreeResult<()> {
        let checkout = &record.checkout_path;
        if checkout.is_dir() && !checkout.join(".git").is_file() {
            return Err(WorktreeError::InvalidOperation(format!(
                "preserving {}: it exists but is not a Git linked worktree (externally owned content is never deleted)",
                checkout.display()
            )));
        }
        Ok(())
    }

    /// Everything removal requires of a workspace before it changes anything,
    /// decided on `live`, an observation of its checkout. Read-only: a refusal
    /// here leaves the workspace exactly as it was, so callers that must not
    /// change a workspace removal would refuse (archiving it first, say) ask
    /// this before they change anything.
    ///
    /// 1. Registration safety: a directory that is not a linked worktree, or
    ///    is not registered at the managed branch, is not ours to delete, and
    ///    a locked registration is Git's to keep.
    /// 2. Content safety: any uncommitted, untracked or ignored file blocks
    ///    removal, unless the full working state is exactly the tree of a
    ///    retained published result.
    /// 3. Result safety: commits beyond the baseline must be contained in a
    ///    retained recovery reference before the checkout may go away.
    pub(crate) async fn removal_preflight(
        &self,
        record: &WorkspaceRecord,
        live: &WorkspaceStatus,
    ) -> WorktreeResult<RemovalPlan> {
        let common_dir = &record.repository.common_dir;

        // 1. Registration safety.
        if live.checkout_exists {
            Self::ensure_linked_worktree(record)?;
            if !live.registered {
                return Err(WorktreeError::InvalidOperation(format!(
                    "preserving {}: it is not a registered checkout of managed branch {}",
                    record.checkout_path.display(),
                    record.branch
                )));
            }
        }
        // Git keeps a locked registration whatever is asked of it, so the
        // removal could not be finished.
        if self
            .git
            .registration_locked(common_dir, &record.checkout_path)
            .await?
        {
            return Err(crate::worktree::repo_ops::registration_locked_error(
                &record.checkout_path,
            ));
        }

        // 2. Content safety.
        let mut preserved_by = None;
        if live.checkout_exists && !live.is_clean_for_removal() {
            preserved_by = Some(self.preserving_result(record, live).await?);
        }

        // 3. Result safety.
        let result_refs: Vec<String> = self
            .registry
            .list_results(&record.id)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|result| result.result_ref)
            .filter(|r| validate_ref_name(r).is_ok())
            .collect();
        let baseline_commit = record.baseline.as_ref().map(|b| b.baseline_commit.clone());
        let branch_tip = self.branch_tip(common_dir, &record.branch).await?;

        let mut commits_preserved = false;
        let mut retained_refs = result_refs.clone();
        // Baseline refs stay reachable while records reference them; they
        // are retained (never deleted) and disclosed.
        if record.baseline.is_some() {
            retained_refs.push(baseline_ref_for(&record.id));
        }
        match (&baseline_commit, &branch_tip) {
            (Some(base), Some(tip)) if tip == base => {
                // Baseline-only checkout: the branch adds nothing.
            }
            (Some(base), Some(tip)) => {
                let commits = self.commits_between(common_dir, base, tip).await?;
                let mut preserved = false;
                for r in &result_refs {
                    if self.is_ancestor(common_dir, tip, r).await? {
                        preserved = true;
                        break;
                    }
                }
                if !preserved {
                    return Err(WorktreeError::UnpreservedCommits {
                        workspace_id: record.id.to_string(),
                        commits: PathSample::new(&commits),
                    });
                }
                commits_preserved = true;
                retained_refs.push(record.branch.as_str().to_string());
            }
            (None, Some(_)) => {
                return Err(WorktreeError::InvalidOperation(format!(
                    "workspace {} has a managed branch but no recorded baseline; refusing removal",
                    record.id
                )));
            }
            (_, None) => {
                // Branch already absent: nothing more to preserve.
            }
        }

        Ok(RemovalPlan {
            preserved_by,
            branch_tip,
            commits_preserved,
            retained_refs,
        })
    }

    /// Find the retained published result whose tree equals the checkout's
    /// current full working state (newest first). Content identity, never
    /// timestamps, decides preservation. Refuses with
    /// [`WorktreeError::UnpreservedContent`] otherwise.
    async fn preserving_result(
        &self,
        record: &WorkspaceRecord,
        live: &WorkspaceStatus,
    ) -> WorktreeResult<String> {
        let refuse = |stale_result: Option<String>| WorktreeError::UnpreservedContent {
            workspace_id: record.id.to_string(),
            uncommitted: PathSample::new(&live.uncommitted),
            untracked: PathSample::new(&live.untracked),
            ignored: PathSample::new(&live.ignored),
            stale_result,
        };

        // Capture excludes ignored files, so no result can preserve them.
        if !live.ignored.is_empty() {
            return Err(refuse(None));
        }

        // `list_results` is newest first. A result only preserves content
        // while its ref is live and still pins the recorded commit: a deleted
        // or moved ref leaves the provenance row naming an object that git
        // may collect.
        let common_dir = &record.repository.common_dir;
        let mut results: Vec<(String, String)> = Vec::new();
        for result in self
            .registry
            .list_results(&record.id)
            .await
            .unwrap_or_default()
        {
            let (Some(commit), Some(result_ref)) = (result.result_commit, result.result_ref) else {
                continue;
            };
            if validate_ref_name(&result_ref).is_err() {
                continue;
            }
            let pinned = self
                .git
                .resolve_commit(common_dir, &result_ref)
                .await
                .ok()
                .flatten();
            if pinned.as_deref() == Some(commit.as_str()) {
                results.push((commit, result_ref));
            } else {
                tracing::warn!(
                    workspace = %record.id,
                    %result_ref,
                    "published result ref is missing or no longer pins its commit"
                );
            }
        }
        let Some((_, newest_ref)) = results.first() else {
            return Err(refuse(None));
        };
        let newest_ref = newest_ref.clone();

        let captured = match crate::worktree::capture::capture_working_state_validated(
            self.git.as_ref(),
            &record.checkout_path,
            crate::worktree::capture::CaptureRetryPolicy::default(),
            REMOVAL_CHECK_COMMIT_MESSAGE,
        )
        .await
        {
            Ok(captured) => captured,
            Err(error) => {
                tracing::warn!(
                    workspace = %record.id,
                    %error,
                    "could not capture the working state to compare with published results"
                );
                return Err(refuse(None));
            }
        };

        // Capture reads files from disk and ignores the real index, so a tree
        // match alone does not prove staged content survives: content staged
        // and then changed or deleted on disk is in no result. Refuse unless
        // every index entry is recoverable from HEAD or the captured tree.
        match self
            .git
            .unpreserved_staged_paths(&record.checkout_path, &captured.tree)
            .await
        {
            Ok(paths) if paths.is_empty() => {}
            Ok(paths) => {
                tracing::warn!(
                    workspace = %record.id,
                    staged = ?paths,
                    "staged content differs from the working files and is not preserved"
                );
                return Err(refuse(None));
            }
            Err(error) => {
                tracing::warn!(
                    workspace = %record.id,
                    %error,
                    "could not compare the index with the captured working state"
                );
                return Err(refuse(None));
            }
        }

        for (commit, result_ref) in &results {
            if self.git.commit_tree(common_dir, commit).await.as_deref()
                == Some(captured.tree.as_str())
            {
                return Ok(result_ref.clone());
            }
        }
        Err(refuse(Some(newest_ref)))
    }

    /// Best-effort diagnostic recording for refused or failed removals.
    async fn record_removal_failure(&self, id: &WorkspaceId, error: &WorktreeError) {
        if let Ok(Some(mut record)) = self.registry.get_workspace(id).await
            && matches!(
                record.lifecycle,
                WorkspaceLifecycle::Ready
                    | WorkspaceLifecycle::Failed
                    | WorkspaceLifecycle::Missing
                    | WorkspaceLifecycle::Archived
            )
        {
            record.last_error = Some(format!("removal refused: {error}"));
            let _ = self.registry.update_workspace(record).await;
        }
    }

    /// Live observation used by both [`Self::status`] and removal.
    async fn observe(&self, record: &WorkspaceRecord) -> WorktreeResult<WorkspaceStatus> {
        let checkout = &record.checkout_path;
        let mut status = WorkspaceStatus {
            lifecycle: record.lifecycle,
            checkout_exists: checkout.is_dir(),
            registered: false,
            active_owner: record.ownership.owner_session_id.clone(),
            branch: None,
            head_commit: None,
            uncommitted: Vec::new(),
            untracked: Vec::new(),
            ignored: Vec::new(),
            unique_commit_count: 0,
            at_baseline: false,
        };
        if !status.checkout_exists {
            return Ok(status);
        }

        let common_dir = &record.repository.common_dir;

        // Registration of the checkout at the managed branch.
        status.registered =
            worktree_registered(self.git.as_ref(), common_dir, checkout, &record.branch).await?;
        // Live working-tree state across the whole checkout.
        let live = self.git.checkout_status(checkout).await?;
        status.uncommitted = live.uncommitted;
        status.untracked = live.untracked;
        status.ignored = live.ignored;

        // HEAD and branch probes (lenient: failed records may lack them).
        status.head_commit = self.git.head_commit(checkout).await.unwrap_or(None);
        status.branch = self.git.current_branch(checkout).await.unwrap_or(None);

        // Commits on the managed branch beyond the recorded baseline.
        if let Some(baseline) = &record.baseline
            && let Some(tip) = self.branch_tip(common_dir, &record.branch).await?
        {
            if tip == baseline.baseline_commit {
                status.at_baseline =
                    status.head_commit.as_deref() == Some(baseline.baseline_commit.as_str());
            } else {
                status.unique_commit_count = u64::try_from(
                    self.git
                        .commits_between_count(common_dir, &baseline.baseline_commit, &tip)
                        .await?,
                )
                .unwrap_or(0);
            }
        }

        Ok(status)
    }

    /// Full object id at the branch tip, or `None` when the branch is absent.
    async fn branch_tip(
        &self,
        common_dir: &Path,
        branch: &ManagedBranch,
    ) -> WorktreeResult<Option<String>> {
        self.git.branch_tip(common_dir, branch).await
    }

    /// Commits reachable from `tip` but not `base` (newest first).
    async fn commits_between(
        &self,
        common_dir: &Path,
        base: &str,
        tip: &str,
    ) -> WorktreeResult<Vec<String>> {
        self.git.commits_between(common_dir, base, tip).await
    }

    /// Whether `ancestor` is contained in `descendant`.
    async fn is_ancestor(
        &self,
        common_dir: &Path,
        ancestor: &str,
        descendant: &str,
    ) -> WorktreeResult<bool> {
        self.git.is_ancestor(common_dir, ancestor, descendant).await
    }

    /// Access the registry (used by tests to cross-check durable state).
    #[cfg(test)]
    pub(crate) fn registry(&self) -> &Arc<dyn WorkspaceRepository> {
        &self.registry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::FaultInjectingRepoOps;
    use crate::worktree::GitRunner as _;
    use crate::worktree::GixRepoOps;
    use crate::worktree::allocate::WorkspaceAllocator;
    use crate::worktree::allocate::checkout_path_for;
    use crate::worktree::domain::{
        Baseline, BaselineMode, ExecutionMode, ResultProvenance, ResultVerificationStatus,
        WorkspaceOwnership,
    };
    use crate::worktree::git::CliGit;
    use crate::worktree::identity::resolve_repository;
    use crate::worktree::test_support::{commit_files, init_repo, materialize};
    use querymt_agent_sqlite::repo_workspace::SqliteWorkspaceRepository;
    use querymt_agent_sqlite::session::schema;
    use std::fs;
    use tempfile::TempDir;

    fn shared_db() -> (
        Arc<parking_lot::Mutex<rusqlite::Connection>>,
        SqliteWorkspaceRepository,
    ) {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute("PRAGMA foreign_keys = ON;", []).unwrap();
        schema::init_schema(&mut conn).unwrap();
        // A dormant session row so owner foreign keys can be satisfied.
        conn.execute(
            "INSERT INTO sessions (public_id, name, created_at, updated_at) \
             VALUES ('sess-owner', 'owner', '2026-01-15T00:00:00Z', '2026-01-15T00:00:00Z')",
            [],
        )
        .unwrap();
        let conn = Arc::new(parking_lot::Mutex::new(conn));
        let repo = SqliteWorkspaceRepository::new(conn.clone());
        (conn, repo)
    }

    /// Provision a real managed workspace from a fresh repository with
    /// `files` committed, plus a manager sharing the same registry.
    async fn provision(
        files: &[(&str, &str)],
    ) -> (TempDir, TempDir, WorkspaceRecord, WorkspaceManager) {
        let repo = init_repo();
        commit_files(repo.path(), "init", files);
        materialize(repo.path(), files);
        let storage = TempDir::new().unwrap();
        let (_conn, store) = shared_db();
        let store = Arc::new(store);
        let alloc =
            WorkspaceAllocator::new(Arc::new(GixRepoOps::new()), store.clone(), storage.path());
        let resolved = resolve_repository(repo.path()).unwrap();
        let record = alloc
            .allocate(&resolved, Path::new(""), None)
            .await
            .unwrap();
        let manager = WorkspaceManager::new(Arc::new(GixRepoOps::new()), store, storage.path());
        (repo, storage, record, manager)
    }

    /// Commit additional work inside the workspace checkout (gix, no CLI
    /// identity needed), materialize the files, and sync the worktree index
    /// (gix commits never write an index, so `git status` would otherwise
    /// report phantom staged deletions and untracked files).
    async fn commit_in_checkout(checkout: &Path, message: &str, files: &[(&str, &str)]) {
        commit_files(checkout, message, files);
        materialize(checkout, files);
        let args = ["add", "-A"];
        CliGit::new()
            .run(checkout, &args)
            .await
            .unwrap()
            .into_checked(&args)
            .unwrap();
    }

    async fn branch_exists(common_dir: &Path, branch: &ManagedBranch) -> bool {
        CliGit::new()
            .run(common_dir, &["rev-parse", "--verify", branch.as_str()])
            .await
            .unwrap()
            .success
    }

    #[tokio::test]
    async fn archive_requires_inactivity_and_retains_binding_through_removal() {
        let (_repo, storage, record, manager) = provision(&[("file.txt", "one")]).await;
        manager
            .registry()
            .attach_owner(&record.id, "sess-owner")
            .await
            .unwrap();
        let active = crate::worktree::gate::CheckoutActivityLease::acquire(
            storage.path(),
            &record.checkout_path,
            false,
        )
        .unwrap();
        assert!(manager.archive(&record).await.is_err());
        drop(active);
        let archived = manager.archive(&record).await.unwrap();
        assert_eq!(archived.lifecycle, WorkspaceLifecycle::Archived);
        assert_eq!(
            archived.ownership.owner_session_id.as_deref(),
            Some("sess-owner")
        );
        assert!(
            manager
                .registry()
                .attach_owner(&record.id, "sess-owner")
                .await
                .is_err()
        );
        manager.remove(&archived).await.unwrap();
        let retained = manager
            .registry()
            .get_workspace_by_session("sess-owner")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.lifecycle, WorkspaceLifecycle::Removed);
        assert!(!retained.checkout_path.exists());
    }

    #[tokio::test]
    async fn interrupted_removal_blocks_owners_and_can_be_recovered() {
        let (repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        assert!(
            manager
                .registry()
                .transition_lifecycle(
                    &record.id,
                    WorkspaceLifecycle::Ready,
                    WorkspaceLifecycle::Removing
                )
                .await
                .unwrap()
        );
        assert!(
            manager
                .registry()
                .attach_owner(&record.id, "sess-owner")
                .await
                .is_err()
        );
        CliGit::new()
            .run(
                repo.path(),
                &["worktree", "remove", record.checkout_path.to_str().unwrap()],
            )
            .await
            .unwrap()
            .into_checked(&["worktree", "remove"])
            .unwrap();
        // Recovery accepts even a stale Ready record, reloads under the lock,
        // and completes the durable Removing intent after checkout deletion.
        let report = manager.remove(&record).await.unwrap();
        assert!(!report.checkout_removed);
        assert!(!branch_exists(repo.path(), &record.branch).await);
        assert_eq!(
            manager
                .registry()
                .get_workspace(&record.id)
                .await
                .unwrap()
                .unwrap()
                .lifecycle,
            WorkspaceLifecycle::Removed
        );
    }

    // -- Status -------------------------------------------------------------

    #[tokio::test]
    async fn status_reports_clean_registered_checkout() {
        let (_repo, _storage, record, manager) =
            provision(&[(".gitignore", "ign*\n"), ("file.txt", "one")]).await;

        let status = manager.status(&record).await.unwrap();

        assert_eq!(status.lifecycle, WorkspaceLifecycle::Ready);
        assert!(status.checkout_exists);
        assert!(status.registered);
        assert_eq!(status.branch.as_deref(), Some(record.branch.as_str()));
        assert!(status.head_commit.is_some());
        assert!(status.uncommitted.is_empty());
        assert!(status.untracked.is_empty());
        assert!(status.ignored.is_empty());
        assert_eq!(status.unique_commit_count, 0);
        assert_eq!(status.active_owner, None);
        assert!(!status.is_dirty());
        assert!(status.is_clean_for_removal());
        // Positively at the baseline: eligible for removal as "unchanged".
        assert!(status.at_baseline);
        assert!(status.is_unchanged());
    }

    /// A count of zero commits is not proof that nothing changed: a checkout
    /// that could not be observed, or a branch that is not at the baseline,
    /// is never "unchanged".
    #[tokio::test]
    async fn unchanged_needs_positive_proof_of_the_baseline() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        assert!(manager.status(&record).await.unwrap().is_unchanged());

        // Work beyond the baseline.
        commit_in_checkout(&record.checkout_path, "delegate work", &[("out.txt", "x")]).await;
        let status = manager.status(&record).await.unwrap();
        assert!(!status.at_baseline && !status.is_unchanged());

        // No recorded baseline: nothing to compare with.
        let (_repo, _storage, mut record, manager) = provision(&[("file.txt", "one")]).await;
        record.baseline = None;
        let status = manager.status(&record).await.unwrap();
        assert_eq!(status.unique_commit_count, 0);
        assert!(!status.at_baseline && !status.is_unchanged());

        // A checkout that is gone has no clean content to speak of.
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        fs::remove_dir_all(&record.checkout_path).unwrap();
        let status = manager.status(&record).await.unwrap();
        assert!(!status.checkout_exists && !status.is_unchanged());

        // At the baseline commit but off the managed branch: removal would
        // refuse it, so it is not "unchanged" either.
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        let args = ["checkout", "--detach"];
        CliGit::new()
            .run(&record.checkout_path, &args)
            .await
            .unwrap()
            .into_checked(&args)
            .unwrap();
        let status = manager.status(&record).await.unwrap();
        assert!(status.at_baseline && status.is_clean_for_removal());
        assert!(!status.registered && !status.is_unchanged());
        assert_eq!(
            status.change().as_deref(),
            Some("is not checked out on its managed branch")
        );
        assert!(manager.remove(&record).await.is_err(), "removal refuses it");
    }

    #[tokio::test]
    async fn status_reports_uncommitted_untracked_and_ignored_files() {
        let (_repo, _storage, record, manager) =
            provision(&[(".gitignore", "ign*\n"), ("file.txt", "one")]).await;
        fs::write(record.checkout_path.join("file.txt"), "edited").unwrap();
        fs::write(record.checkout_path.join("new.txt"), "untracked").unwrap();
        fs::write(record.checkout_path.join("ign.env"), "ignored").unwrap();

        let status = manager.status(&record).await.unwrap();

        assert!(status.is_dirty());
        assert!(!status.is_clean_for_removal());
        assert!(
            status.uncommitted.iter().any(|p| p.contains("file.txt")),
            "uncommitted: {:?}",
            status.uncommitted
        );
        assert!(status.untracked.iter().any(|p| p == "new.txt"));
        assert!(status.ignored.iter().any(|p| p.contains("ign.env")));
        assert_eq!(status.unique_commit_count, 0);
    }

    #[tokio::test]
    async fn status_counts_commits_beyond_the_baseline() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        assert_eq!(
            manager.status(&record).await.unwrap().unique_commit_count,
            0
        );

        commit_in_checkout(
            &record.checkout_path,
            "delegate work",
            &[("file.txt", "one"), ("out.txt", "result")],
        )
        .await;

        let status = manager.status(&record).await.unwrap();
        assert_eq!(status.unique_commit_count, 1);
        let baseline = record.baseline.as_ref().unwrap().baseline_commit.clone();
        assert_ne!(status.head_commit.as_deref(), Some(baseline.as_str()));
    }

    #[tokio::test]
    async fn status_reports_missing_checkout_without_mutating_lifecycle() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        fs::remove_dir_all(&record.checkout_path).unwrap();

        let status = manager.status(&record).await.unwrap();

        assert!(!status.checkout_exists);
        assert!(!status.registered);
        assert!(!status.is_dirty());
        // Status is pure observation; lifecycle changes via `reconcile`.
        let stored = manager
            .registry()
            .get_workspace(&record.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.lifecycle, WorkspaceLifecycle::Ready);
    }

    // -- Missing-workspace reconciliation -----------------------------------

    #[tokio::test]
    async fn reconcile_persists_missing_lifecycle_with_diagnostic() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        fs::remove_dir_all(&record.checkout_path).unwrap();

        let reconciled = manager.reconcile(&record).await.unwrap();

        assert_eq!(reconciled.lifecycle, WorkspaceLifecycle::Missing);
        let diagnostic = reconciled.last_error.as_deref().unwrap();
        assert!(diagnostic.contains("missing"), "diagnostic: {diagnostic}");
        let stored = manager
            .registry()
            .get_workspace(&record.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.lifecycle, WorkspaceLifecycle::Missing);

        // Idempotent for already-missing records.
        let again = manager.reconcile(&reconciled).await.unwrap();
        assert_eq!(again.lifecycle, WorkspaceLifecycle::Missing);
    }

    #[tokio::test]
    async fn reconcile_keeps_present_ready_checkout() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;

        let reconciled = manager.reconcile(&record).await.unwrap();

        assert_eq!(reconciled.lifecycle, WorkspaceLifecycle::Ready);
        assert_eq!(reconciled.last_error, None);
    }

    // -- Conservative removal -----------------------------------------------

    #[tokio::test]
    async fn remove_refuses_active_owner() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        manager
            .registry()
            .attach_owner(&record.id, "sess-owner")
            .await
            .unwrap();
        let mut owned = record.clone();
        owned.ownership.owner_session_id = Some("sess-owner".into());

        let err = manager.remove(&owned).await.unwrap_err();

        assert!(err.to_string().contains("sess-owner"), "error: {err}");
        assert!(
            record.checkout_path.is_dir(),
            "checkout must not be touched"
        );
        assert_eq!(
            fs::read_to_string(record.checkout_path.join("file.txt")).unwrap(),
            "one"
        );
        let stored = manager
            .registry()
            .get_workspace(&record.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.lifecycle, WorkspaceLifecycle::Ready);
    }

    #[tokio::test]
    async fn remove_refuses_dirty_checkout() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        fs::write(record.checkout_path.join("file.txt"), "edited").unwrap();

        let err = manager.remove(&record).await.unwrap_err();

        assert!(err.to_string().contains("uncommitted"), "error: {err}");
        assert!(record.checkout_path.is_dir());
        assert_eq!(
            fs::read_to_string(record.checkout_path.join("file.txt")).unwrap(),
            "edited"
        );
        assert!(
            branch_exists(_repo.path(), &record.branch).await,
            "branch must be retained on refusal"
        );
    }

    #[tokio::test]
    async fn remove_refuses_untracked_files() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        fs::write(record.checkout_path.join("new.txt"), "untracked").unwrap();

        let err = manager.remove(&record).await.unwrap_err();

        assert!(err.to_string().contains("untracked"), "error: {err}");
        assert!(record.checkout_path.join("new.txt").exists());
        assert!(record.checkout_path.is_dir());
    }

    #[tokio::test]
    async fn remove_refuses_ignored_files() {
        let (_repo, _storage, record, manager) =
            provision(&[(".gitignore", "ign*\n"), ("file.txt", "one")]).await;
        fs::write(record.checkout_path.join("ign.env"), "ignored").unwrap();

        let err = manager.remove(&record).await.unwrap_err();

        assert!(err.to_string().contains("ignored"), "error: {err}");
        assert!(record.checkout_path.join("ign.env").exists());
        assert!(record.checkout_path.is_dir());
    }

    /// Provision a workspace whose manager and publisher share a recording
    /// repository double.
    async fn provision_publishable(
        files: &[(&str, &str)],
    ) -> (
        TempDir,
        TempDir,
        WorkspaceRecord,
        WorkspaceManager,
        crate::worktree::WorkspaceService,
        Arc<FaultInjectingRepoOps>,
    ) {
        let repo = init_repo();
        commit_files(repo.path(), "init", files);
        materialize(repo.path(), files);
        let storage = TempDir::new().unwrap();
        let (_conn, store) = shared_db();
        let store = Arc::new(store);
        let ops = Arc::new(FaultInjectingRepoOps::new(Arc::new(GixRepoOps::new())));
        let alloc = WorkspaceAllocator::new(
            ops.clone() as Arc<dyn RepositoryOps>,
            store.clone(),
            storage.path(),
        );
        let resolved = resolve_repository(repo.path()).unwrap();
        let record = alloc
            .allocate(&resolved, Path::new(""), None)
            .await
            .unwrap();
        let manager = WorkspaceManager::new(
            ops.clone() as Arc<dyn RepositoryOps>,
            store.clone(),
            storage.path(),
        );
        let service = crate::worktree::WorkspaceService::new(
            ops.clone() as Arc<dyn RepositoryOps>,
            store,
            storage.path(),
        );
        (repo, storage, record, manager, service, ops)
    }

    #[tokio::test]
    async fn remove_after_publishing_uncommitted_work() {
        let (_repo, _storage, record, manager, service, ops) =
            provision_publishable(&[("file.txt", "one")]).await;
        fs::write(record.checkout_path.join("file.txt"), "edited").unwrap();
        fs::write(record.checkout_path.join("new.txt"), "untracked").unwrap();
        let published = service
            .publish_result(&record, &record.checkout_path, None, None)
            .await
            .unwrap();
        let result_ref = published.result_ref.clone().unwrap();

        let report = manager.remove(&record).await.unwrap();

        assert!(report.checkout_removed);
        assert!(!record.checkout_path.exists(), "checkout deleted");
        assert_eq!(report.preserved_by.as_deref(), Some(result_ref.as_str()));
        assert!(report.retained_refs.contains(&result_ref));
        assert!(report.to_string().contains("working state preserved by"));
        assert_eq!(
            ops.removal_modes(),
            vec![RemoveCheckout::DiscardPreserved],
            "discard selected only because a result preserved the state"
        );
        let review = service.review_result(&record, &published).await.unwrap();
        let paths: Vec<&str> = review
            .changed_paths
            .iter()
            .map(|p| p.path.as_str())
            .collect();
        assert!(
            paths.contains(&"file.txt") && paths.contains(&"new.txt"),
            "the result still presents the removed edits: {paths:?}"
        );
    }

    #[tokio::test]
    async fn edited_after_publishing() {
        let (_repo, _storage, record, manager, service, ops) =
            provision_publishable(&[("file.txt", "one")]).await;
        fs::write(record.checkout_path.join("file.txt"), "edited").unwrap();
        let published = service
            .publish_result(&record, &record.checkout_path, None, None)
            .await
            .unwrap();
        fs::write(record.checkout_path.join("file.txt"), "edited again").unwrap();

        let err = manager.remove(&record).await.unwrap_err();

        match &err {
            WorktreeError::UnpreservedContent { stale_result, .. } => {
                assert_eq!(stale_result, &published.result_ref);
            }
            other => panic!("expected unpreserved content, got {other}"),
        }
        let message = err.to_string();
        assert!(message.contains("file.txt"), "{message}");
        assert!(
            message.contains(published.result_ref.as_deref().unwrap()),
            "{message}"
        );
        assert_eq!(
            fs::read_to_string(record.checkout_path.join("file.txt")).unwrap(),
            "edited again"
        );
        assert!(
            !ops.removal_modes()
                .contains(&RemoveCheckout::DiscardPreserved),
            "no discarding removal on refusal"
        );
    }

    #[tokio::test]
    async fn unpublished_dirty_checkout_names_no_stale_result() {
        let (_repo, _storage, record, manager, _service, ops) =
            provision_publishable(&[("file.txt", "one")]).await;
        fs::write(record.checkout_path.join("file.txt"), "edited").unwrap();

        let err = manager.remove(&record).await.unwrap_err();

        assert!(matches!(
            err,
            WorktreeError::UnpreservedContent {
                stale_result: None,
                ..
            }
        ));
        assert!(ops.removal_modes().is_empty());
    }

    #[tokio::test]
    async fn ignored_files_with_a_matching_publication() {
        let (_repo, _storage, record, manager, service, ops) =
            provision_publishable(&[(".gitignore", "ign*\n"), ("file.txt", "one")]).await;
        fs::write(record.checkout_path.join("file.txt"), "edited").unwrap();
        service
            .publish_result(&record, &record.checkout_path, None, None)
            .await
            .unwrap();
        fs::write(record.checkout_path.join("ign.env"), "ignored").unwrap();

        let err = manager.remove(&record).await.unwrap_err();

        assert!(
            matches!(&err, WorktreeError::UnpreservedContent { ignored, .. } if ignored.total == 1)
        );
        assert!(err.to_string().contains("ign.env"), "{err}");
        assert!(record.checkout_path.join("ign.env").exists());
        assert!(record.checkout_path.join("file.txt").exists());
        assert!(
            !ops.removal_modes()
                .contains(&RemoveCheckout::DiscardPreserved),
            "no discarding removal on refusal"
        );
    }

    /// A result whose ref was deleted preserves nothing, even though its
    /// provenance row still names a commit whose tree matches.
    #[tokio::test]
    async fn deleted_result_ref_does_not_preserve_working_state() {
        let (repo, _storage, record, manager, service, ops) =
            provision_publishable(&[("file.txt", "one")]).await;
        fs::write(record.checkout_path.join("file.txt"), "edited").unwrap();
        let published = service
            .publish_result(&record, &record.checkout_path, None, None)
            .await
            .unwrap();
        let result_ref = published.result_ref.clone().unwrap();
        CliGit::new()
            .run(repo.path(), &["update-ref", "-d", result_ref.as_str()])
            .await
            .unwrap()
            .into_checked(&["update-ref"])
            .unwrap();

        let err = manager.remove(&record).await.unwrap_err();

        assert!(
            matches!(
                err,
                WorktreeError::UnpreservedContent {
                    stale_result: None,
                    ..
                }
            ),
            "{err}"
        );
        assert!(record.checkout_path.join("file.txt").exists());
        assert!(ops.removal_modes().is_empty());
    }

    /// Staged content that differs from the published working files is in no
    /// result; a tree match alone must not authorize discarding it.
    #[tokio::test]
    async fn staged_content_missing_from_the_result_blocks_removal() {
        let (_repo, _storage, record, manager, service, ops) =
            provision_publishable(&[("file.txt", "one")]).await;
        fs::write(record.checkout_path.join("file.txt"), "staged").unwrap();
        CliGit::new()
            .run(&record.checkout_path, &["add", "file.txt"])
            .await
            .unwrap()
            .into_checked(&["add"])
            .unwrap();
        fs::write(record.checkout_path.join("file.txt"), "on disk").unwrap();
        service
            .publish_result(&record, &record.checkout_path, None, None)
            .await
            .unwrap();

        let err = manager.remove(&record).await.unwrap_err();

        assert!(
            matches!(err, WorktreeError::UnpreservedContent { .. }),
            "{err}"
        );
        assert_eq!(
            fs::read_to_string(record.checkout_path.join("file.txt")).unwrap(),
            "on disk"
        );
        assert!(
            !ops.removal_modes()
                .contains(&RemoveCheckout::DiscardPreserved),
            "no discarding removal on refusal"
        );
    }

    /// Staging exactly what the result captured loses nothing.
    #[tokio::test]
    async fn staged_content_equal_to_the_result_allows_removal() {
        let (_repo, _storage, record, manager, service, ops) =
            provision_publishable(&[("file.txt", "one")]).await;
        fs::write(record.checkout_path.join("file.txt"), "edited").unwrap();
        CliGit::new()
            .run(&record.checkout_path, &["add", "file.txt"])
            .await
            .unwrap()
            .into_checked(&["add"])
            .unwrap();
        service
            .publish_result(&record, &record.checkout_path, None, None)
            .await
            .unwrap();

        let report = manager.remove(&record).await.unwrap();

        assert!(report.checkout_removed && report.preserved_by.is_some());
        assert_eq!(ops.removal_modes(), vec![RemoveCheckout::DiscardPreserved]);
    }

    #[tokio::test]
    async fn recovery_of_an_interrupted_removal_of_published_work() {
        let (_repo, _storage, record, manager, service, ops) =
            provision_publishable(&[("file.txt", "one")]).await;
        fs::write(record.checkout_path.join("file.txt"), "edited").unwrap();
        let published = service
            .publish_result(&record, &record.checkout_path, None, None)
            .await
            .unwrap();

        // Removal claims the Removing intent, then dies before deleting.
        ops.fail_next(
            crate::worktree::repo_ops::FailurePoint::RemoveWorktree,
            1,
            "injected removal failure",
        );
        let err = manager.remove(&record).await.unwrap_err();
        assert!(err.to_string().contains("injected removal failure"));
        let interrupted = manager
            .registry()
            .get_workspace(&record.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(interrupted.lifecycle, WorkspaceLifecycle::Removing);
        assert!(record.checkout_path.is_dir());

        // An edit while interrupted: recovery refuses and keeps the files.
        fs::write(record.checkout_path.join("file.txt"), "edited later").unwrap();
        let err = manager.remove(&interrupted).await.unwrap_err();
        assert!(
            matches!(&err, WorktreeError::UnpreservedContent { stale_result, .. }
                if stale_result == &published.result_ref),
            "recovery must refuse an edit after publishing: {err}"
        );
        assert_eq!(
            fs::read_to_string(record.checkout_path.join("file.txt")).unwrap(),
            "edited later"
        );

        // Back to the published content: recovery re-checks and completes.
        fs::write(record.checkout_path.join("file.txt"), "edited").unwrap();
        let report = manager.remove(&interrupted).await.unwrap();
        assert!(report.checkout_removed);
        assert_eq!(report.preserved_by, published.result_ref);
        assert!(!record.checkout_path.exists());
        assert_eq!(
            manager
                .registry()
                .get_workspace(&record.id)
                .await
                .unwrap()
                .unwrap()
                .lifecycle,
            WorkspaceLifecycle::Removed
        );
    }

    #[tokio::test]
    async fn remove_refuses_externally_owned_directory() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        // Replace the managed checkout with a plain directory.
        fs::remove_dir_all(&record.checkout_path).unwrap();
        fs::create_dir_all(&record.checkout_path).unwrap();
        fs::write(record.checkout_path.join("user-file.txt"), "precious").unwrap();

        let err = manager.remove(&record).await.unwrap_err();

        assert!(err.to_string().contains("externally owned"), "error: {err}");
        assert!(
            record.checkout_path.join("user-file.txt").exists(),
            "unknown content at the managed path must be preserved"
        );
    }

    #[tokio::test]
    async fn remove_refuses_unpreserved_commits() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        commit_in_checkout(
            &record.checkout_path,
            "delegate work",
            &[("file.txt", "one"), ("out.txt", "result")],
        )
        .await;

        let err = manager.remove(&record).await.unwrap_err();

        let message = err.to_string();
        assert!(
            message.contains("retained recovery reference"),
            "error: {message}"
        );
        assert!(record.checkout_path.is_dir());
        assert!(
            branch_exists(_repo.path(), &record.branch).await,
            "branch with unpreserved commits must be retained"
        );
        assert_eq!(
            fs::read_to_string(record.checkout_path.join("out.txt")).unwrap(),
            "result"
        );
    }

    #[tokio::test]
    async fn remove_allows_clean_checkout_and_reports_removal() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;

        let report = manager.remove(&record).await.unwrap();

        assert_eq!(report.workspace_id, record.id);
        assert!(report.checkout_removed);
        assert_eq!(report.removed_branch.as_ref(), Some(&record.branch));
        // The baseline ref is retained (never deleted) and disclosed.
        assert_eq!(
            report.retained_refs,
            vec![baseline_ref_for(&record.id)],
            "clean removal retains exactly the baseline ref"
        );
        assert!(!record.checkout_path.exists(), "checkout removed from disk");
        assert!(
            !branch_exists(_repo.path(), &record.branch).await,
            "baseline-only managed branch is deleted"
        );

        let stored = manager
            .registry()
            .get_workspace(&record.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.lifecycle, WorkspaceLifecycle::Removed);

        // Worktree metadata pruned, and a second removal is refused.
        let listing = CliGit::new()
            .run(_repo.path(), &["worktree", "list", "--porcelain"])
            .await
            .unwrap()
            .stdout_str();
        assert!(!listing.contains(&record.checkout_path.to_string_lossy().to_string()));
        let err = manager.remove(&record).await.unwrap_err();
        assert!(err.to_string().contains("removed"), "error: {err}");
    }

    #[tokio::test]
    async fn remove_keeps_branch_when_result_ref_preserves_commits() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        commit_in_checkout(
            &record.checkout_path,
            "delegate work",
            &[("file.txt", "one"), ("out.txt", "result")],
        )
        .await;
        let tip = CliGit::new()
            .run(_repo.path(), &["rev-parse", record.branch.as_str()])
            .await
            .unwrap()
            .stdout_str()
            .trim()
            .to_string();
        CliGit::new()
            .run(
                _repo.path(),
                &["update-ref", "refs/qmt/results/test", tip.as_str()],
            )
            .await
            .unwrap()
            .into_checked(&["update-ref"])
            .unwrap();
        manager
            .registry()
            .record_result(
                &record.id,
                &ResultProvenance {
                    baseline_commit: record.baseline.as_ref().unwrap().baseline_commit.clone(),
                    result_commit: Some(tip),
                    result_ref: Some("refs/qmt/results/test".into()),
                    verification: Some(ResultVerificationStatus::Passed),
                    captured_at: time::OffsetDateTime::now_utc(),
                    captured_head: None,
                    delegation_id: None,
                },
            )
            .await
            .unwrap();

        let report = manager.remove(&record).await.unwrap();

        assert!(report.checkout_removed);
        assert_eq!(
            report.removed_branch, None,
            "branch with preserved commits is retained"
        );
        assert!(
            report
                .retained_refs
                .contains(&"refs/qmt/results/test".to_string())
        );
        assert!(
            report
                .retained_refs
                .contains(&record.branch.as_str().to_string())
        );
        assert!(report.retained_refs.contains(&baseline_ref_for(&record.id)));
        assert!(!record.checkout_path.exists());
        assert!(
            branch_exists(_repo.path(), &record.branch).await,
            "retained branch survives removal"
        );
        let stored = manager
            .registry()
            .get_workspace(&record.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.lifecycle, WorkspaceLifecycle::Removed);
    }

    #[tokio::test]
    async fn remove_handles_missing_checkout_with_prune_and_branch_deletion() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        fs::remove_dir_all(&record.checkout_path).unwrap();
        let missing = manager.reconcile(&record).await.unwrap();
        assert_eq!(missing.lifecycle, WorkspaceLifecycle::Missing);

        let report = manager.remove(&missing).await.unwrap();

        assert!(!report.checkout_removed, "nothing on disk to remove");
        assert_eq!(report.removed_branch.as_ref(), Some(&record.branch));
        assert!(!record.checkout_path.exists());
        let stored = manager
            .registry()
            .get_workspace(&record.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.lifecycle, WorkspaceLifecycle::Removed);
        let listing = CliGit::new()
            .run(_repo.path(), &["worktree", "list", "--porcelain"])
            .await
            .unwrap()
            .stdout_str();
        assert!(
            !listing.contains(&record.checkout_path.to_string_lossy().to_string()),
            "vanished worktree metadata must be pruned: {listing}"
        );
    }

    #[tokio::test]
    async fn remove_refuses_provisioning_records() {
        let (_repo, _storage, mut record, manager) = provision(&[("file.txt", "one")]).await;
        record.lifecycle = WorkspaceLifecycle::Provisioning;
        manager
            .registry()
            .update_workspace(record.clone())
            .await
            .unwrap();

        let err = manager.remove(&record).await.unwrap_err();

        assert!(err.to_string().contains("provisioning"), "error: {err}");
        assert!(record.checkout_path.is_dir());
    }

    /// Test double that performs an external ref update on the managed
    /// branch exactly when the conditional branch deletion runs —
    /// deterministically placing an external ref update between QueryMT's
    /// preservation check and the deletion (F3). The checkout is already
    /// gone at that boundary, so the update is a pure ref move to a
    /// pre-created commit.
    struct ExternalMoveOnDelete {
        inner: Arc<GixRepoOps>,
        move_to: std::sync::Mutex<Option<String>>,
    }

    #[async_trait::async_trait]
    impl RepositoryOps for ExternalMoveOnDelete {
        async fn resolve_commit(
            &self,
            common_dir: &Path,
            expr: &str,
        ) -> WorktreeResult<Option<String>> {
            self.inner.resolve_commit(common_dir, expr).await
        }

        async fn branch_tip(
            &self,
            common_dir: &Path,
            branch: &ManagedBranch,
        ) -> WorktreeResult<Option<String>> {
            self.inner.branch_tip(common_dir, branch).await
        }

        async fn create_branch(
            &self,
            common_dir: &Path,
            branch: &ManagedBranch,
            target: &str,
        ) -> WorktreeResult<()> {
            self.inner.create_branch(common_dir, branch, target).await
        }

        async fn delete_branch(
            &self,
            common_dir: &Path,
            branch: &ManagedBranch,
        ) -> WorktreeResult<()> {
            self.inner.delete_branch(common_dir, branch).await
        }

        async fn delete_branch_if_unchanged(
            &self,
            common_dir: &Path,
            branch: &ManagedBranch,
            expected_target: &str,
        ) -> WorktreeResult<bool> {
            let pending = self.move_to.lock().expect("injector mutex").take();
            if let Some(target) = pending {
                // The external writer moves the branch between check and
                // deletion (an ordinary ref update; external writers do not
                // honor QueryMT's administration lock).
                self.inner
                    .set_ref(
                        common_dir,
                        format!("refs/heads/{}", branch.as_str()).as_str(),
                        &target,
                    )
                    .await?;
            }
            self.inner
                .delete_branch_if_unchanged(common_dir, branch, expected_target)
                .await
        }

        async fn set_ref(
            &self,
            common_dir: &Path,
            ref_name: &str,
            commit: &str,
        ) -> WorktreeResult<()> {
            self.inner.set_ref(common_dir, ref_name, commit).await
        }

        async fn create_ref_if_absent(
            &self,
            common_dir: &Path,
            ref_name: &str,
            commit: &str,
        ) -> WorktreeResult<()> {
            self.inner
                .create_ref_if_absent(common_dir, ref_name, commit)
                .await
        }

        async fn list_worktrees(
            &self,
            common_dir: &Path,
        ) -> WorktreeResult<Vec<crate::worktree::repo_ops::RegisteredWorktree>> {
            self.inner.list_worktrees(common_dir).await
        }

        async fn add_worktree(
            &self,
            common_dir: &Path,
            path: &Path,
            branch: &ManagedBranch,
        ) -> WorktreeResult<()> {
            self.inner.add_worktree(common_dir, path, branch).await
        }

        async fn remove_worktree(
            &self,
            common_dir: &Path,
            path: &Path,
            mode: crate::worktree::repo_ops::RemoveCheckout,
        ) -> WorktreeResult<()> {
            self.inner.remove_worktree(common_dir, path, mode).await
        }

        async fn commit_tree(&self, common_dir: &Path, commit: &str) -> Option<String> {
            self.inner.commit_tree(common_dir, commit).await
        }

        async fn prune_worktrees(&self, common_dir: &Path, checkout: &Path) -> WorktreeResult<()> {
            self.inner.prune_worktrees(common_dir, checkout).await
        }

        async fn registration_locked(
            &self,
            common_dir: &Path,
            checkout: &Path,
        ) -> WorktreeResult<bool> {
            self.inner.registration_locked(common_dir, checkout).await
        }

        async fn checkout_status(
            &self,
            checkout: &Path,
        ) -> WorktreeResult<crate::worktree::repo_ops::CheckoutStatus> {
            self.inner.checkout_status(checkout).await
        }

        async fn head_commit(&self, checkout: &Path) -> WorktreeResult<Option<String>> {
            self.inner.head_commit(checkout).await
        }

        async fn current_branch(&self, checkout: &Path) -> WorktreeResult<Option<String>> {
            self.inner.current_branch(checkout).await
        }

        async fn commits_between_count(
            &self,
            common_dir: &Path,
            base: &str,
            tip: &str,
        ) -> WorktreeResult<usize> {
            self.inner
                .commits_between_count(common_dir, base, tip)
                .await
        }

        async fn commits_between(
            &self,
            common_dir: &Path,
            base: &str,
            tip: &str,
        ) -> WorktreeResult<Vec<String>> {
            self.inner.commits_between(common_dir, base, tip).await
        }

        async fn is_ancestor(
            &self,
            common_dir: &Path,
            ancestor: &str,
            descendant: &str,
        ) -> WorktreeResult<bool> {
            self.inner
                .is_ancestor(common_dir, ancestor, descendant)
                .await
        }

        async fn changed_paths_between(
            &self,
            common_dir: &Path,
            base: &str,
            tip: &str,
        ) -> WorktreeResult<Vec<crate::worktree::ChangedPath>> {
            self.inner
                .changed_paths_between(common_dir, base, tip)
                .await
        }

        async fn capture_working_state(
            &self,
            checkout: &Path,
            commit_message: &str,
        ) -> WorktreeResult<crate::worktree::repo_ops::CapturedWorkingState> {
            self.inner
                .capture_working_state(checkout, commit_message)
                .await
        }

        async fn index_manifest(&self, checkout: &Path) -> WorktreeResult<Vec<u8>> {
            self.inner.index_manifest(checkout).await
        }

        async fn has_unmerged_entries(&self, checkout: &Path) -> WorktreeResult<bool> {
            self.inner.has_unmerged_entries(checkout).await
        }

        async fn unpreserved_staged_paths(
            &self,
            checkout: &Path,
            tree: &str,
        ) -> WorktreeResult<Vec<String>> {
            self.inner.unpreserved_staged_paths(checkout, tree).await
        }

        async fn sparse_checkout_enabled(&self, checkout: &Path) -> WorktreeResult<bool> {
            self.inner.sparse_checkout_enabled(checkout).await
        }

        async fn prepare_integration(
            &self,
            request: crate::worktree::integrate::PrepareRequest,
        ) -> WorktreeResult<crate::worktree::integrate::PrepareOutcome> {
            self.inner.prepare_integration(request).await
        }

        async fn contains_result(
            &self,
            checkout: &Path,
            baseline: &str,
            result: &str,
        ) -> WorktreeResult<bool> {
            self.inner.contains_result(checkout, baseline, result).await
        }

        async fn delete_refs(
            &self,
            common_dir: &Path,
            prefixes: &[String],
            exact: &[(String, Option<String>)],
        ) -> WorktreeResult<Vec<String>> {
            self.inner.delete_refs(common_dir, prefixes, exact).await
        }

        async fn apply_integration(
            &self,
            prepared: crate::worktree::integrate::PreparedIntegration,
        ) -> WorktreeResult<crate::worktree::integrate::ApplyOutcome> {
            self.inner.apply_integration(prepared).await
        }

        async fn run_integration_hooks(
            &self,
            request: crate::worktree::hooks::HookRequest,
        ) -> WorktreeResult<crate::worktree::hooks::HookOutcome> {
            self.inner.run_integration_hooks(request).await
        }

        async fn finalize_integration(
            &self,
            request: crate::worktree::integrate::FinalizeRequest,
        ) -> WorktreeResult<crate::worktree::integrate::FinalizeOutcome> {
            self.inner.finalize_integration(request).await
        }

        async fn recover_integration(
            &self,
            checkout: &Path,
        ) -> WorktreeResult<crate::worktree::integrate::RecoveryOutcome> {
            self.inner.recover_integration(checkout).await
        }
    }

    /// Removal is race-safe: an external writer that moves the managed
    /// branch between the preservation check and deletion wins, and the
    /// branch (with its new history) is retained and disclosed — never
    /// deleted unconditionally (12.1).
    #[tokio::test]
    async fn external_branch_move_between_check_and_delete_is_retained() {
        let repo = init_repo();
        commit_files(repo.path(), "init", &[("file.txt", "one")]);
        materialize(repo.path(), &[("file.txt", "one")]);
        let storage = TempDir::new().unwrap();
        let (_conn, store) = shared_db();
        let store = Arc::new(store);
        let injector = Arc::new(ExternalMoveOnDelete {
            inner: Arc::new(GixRepoOps::new()),
            move_to: std::sync::Mutex::new(None),
        });
        let ops: Arc<dyn RepositoryOps> = injector.clone();
        let alloc = WorkspaceAllocator::new(ops.clone(), store.clone(), storage.path());
        let resolved = resolve_repository(repo.path()).unwrap();
        let record = alloc
            .allocate(&resolved, Path::new(""), None)
            .await
            .unwrap();
        let manager = WorkspaceManager::new(ops, store, storage.path());

        // The externally created commit the branch will be moved to.
        commit_files(
            repo.path(),
            "external",
            &[("file.txt", "one"), ("external.txt", "moved")],
        );
        let external_tip = CliGit::new()
            .run(repo.path(), &["rev-parse", "HEAD"])
            .await
            .unwrap()
            .stdout_str()
            .trim()
            .to_string();

        // Arm the injection for the deletion inside remove_locked.
        *injector.move_to.lock().unwrap() = Some(external_tip.clone());
        let report = manager.remove(&record).await.unwrap();

        assert!(report.checkout_removed);
        assert_eq!(
            report.removed_branch, None,
            "the moved branch must not be reported as deleted"
        );
        assert_eq!(
            report
                .branch_moved_during_removal
                .as_ref()
                .map(|b| b.as_str()),
            Some(record.branch.as_str()),
            "the race is disclosed on the report"
        );
        assert!(
            report
                .retained_refs
                .contains(&record.branch.as_str().to_string()),
            "retained refs disclose the branch: {:?}",
            report.retained_refs
        );
        assert_eq!(
            manager
                .registry()
                .get_workspace(&record.id)
                .await
                .unwrap()
                .unwrap()
                .lifecycle,
            WorkspaceLifecycle::Removed
        );

        // The branch and its new history survive.
        assert!(branch_exists(repo.path(), &record.branch).await);
        let tip = CliGit::new()
            .run(repo.path(), &["rev-parse", record.branch.as_str()])
            .await
            .unwrap()
            .stdout_str()
            .trim()
            .to_string();
        assert_eq!(
            tip, external_tip,
            "the branch keeps the externally moved target"
        );
        let base = record.baseline.as_ref().unwrap().baseline_commit.clone();
        let count = CliGit::new()
            .run(
                repo.path(),
                &["rev-list", "--count", &format!("{base}..{tip}").to_string()],
            )
            .await
            .unwrap()
            .stdout_str()
            .trim()
            .to_string();
        assert_eq!(
            count, "1",
            "the externally added commit survives on the retained branch"
        );
        let display = report.to_string();
        assert!(
            display.contains("moved externally during removal"),
            "display discloses the race: {display}"
        );
    }

    /// Interrupted-removal recovery rechecks safety freshly: a branch an
    /// external writer moved beyond the baseline while removal was
    /// interrupted is refused (unpreserved commits) and retained; once the
    /// commits are preserved by a retained result ref, recovery completes
    /// and still keeps the branch (12.2).
    #[tokio::test]
    async fn recovery_after_interrupted_removal_rechecks_branch_safety() {
        let repo = init_repo();
        commit_files(repo.path(), "init", &[("file.txt", "one")]);
        materialize(repo.path(), &[("file.txt", "one")]);
        let storage = TempDir::new().unwrap();
        let (_conn, store) = shared_db();
        let store = Arc::new(store);
        let faulted = Arc::new(FaultInjectingRepoOps::new(Arc::new(GixRepoOps::new())));
        let alloc = WorkspaceAllocator::new(
            faulted.clone() as Arc<dyn RepositoryOps>,
            store.clone(),
            storage.path(),
        );
        let resolved = resolve_repository(repo.path()).unwrap();
        let record = alloc
            .allocate(&resolved, Path::new(""), None)
            .await
            .unwrap();
        let manager = WorkspaceManager::new(
            faulted.clone() as Arc<dyn RepositoryOps>,
            store,
            storage.path(),
        );

        // Interrupt exactly at the branch-deletion boundary (the checkout is
        // already gone; the branch is untouched).
        faulted.fail_next(
            crate::worktree::repo_ops::FailurePoint::DeleteBranchIfUnchanged,
            1,
            "injected deletion failure",
        );
        let err = manager.remove(&record).await.unwrap_err();
        assert!(err.to_string().contains("injected deletion failure"));
        let interrupted = manager
            .registry()
            .get_workspace(&record.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(interrupted.lifecycle, WorkspaceLifecycle::Removing);
        assert!(
            !record.checkout_path.exists(),
            "checkout removal happened first"
        );
        assert!(branch_exists(repo.path(), &record.branch).await);

        // An external writer moves the branch beyond the baseline.
        commit_files(
            repo.path(),
            "external",
            &[("file.txt", "one"), ("external.txt", "moved")],
        );
        let moved_tip = CliGit::new()
            .run(repo.path(), &["rev-parse", "HEAD"])
            .await
            .unwrap()
            .stdout_str()
            .trim()
            .to_string();
        CliGit::new()
            .run(
                repo.path(),
                &[
                    "update-ref",
                    format!("refs/heads/{}", record.branch.as_str()).as_str(),
                    moved_tip.as_str(),
                ],
            )
            .await
            .unwrap()
            .into_checked(&["update-ref"])
            .unwrap();

        // Recovery rechecks safety and refuses: the moved commits are not
        // preserved anywhere, so nothing is deleted unconditionally.
        let err = manager.remove(&interrupted).await.unwrap_err();
        assert!(
            err.to_string().contains("beyond its baseline"),
            "recovery must refuse moved commits: {err}"
        );
        assert!(branch_exists(repo.path(), &record.branch).await);

        // Once the new history is preserved by a retained result ref,
        // recovery completes; the moved branch is retained, not deleted.
        CliGit::new()
            .run(
                repo.path(),
                &["update-ref", "refs/qmt/results/test", moved_tip.as_str()],
            )
            .await
            .unwrap()
            .into_checked(&["update-ref"])
            .unwrap();
        manager
            .registry()
            .record_result(
                &record.id,
                &ResultProvenance {
                    baseline_commit: record.baseline.as_ref().unwrap().baseline_commit.clone(),
                    result_commit: Some(moved_tip.clone()),
                    result_ref: Some("refs/qmt/results/test".into()),
                    verification: Some(ResultVerificationStatus::Passed),
                    captured_at: time::OffsetDateTime::now_utc(),
                    captured_head: None,
                    delegation_id: None,
                },
            )
            .await
            .unwrap();
        let report = manager.remove(&interrupted).await.unwrap();
        assert!(!report.checkout_removed, "checkout already absent");
        assert_eq!(
            report.removed_branch, None,
            "moved commits stay preserved on the branch"
        );
        assert!(
            report
                .retained_refs
                .contains(&record.branch.as_str().to_string()),
            "retained refs disclose the branch: {:?}",
            report.retained_refs
        );
        assert_eq!(
            manager
                .registry()
                .get_workspace(&record.id)
                .await
                .unwrap()
                .unwrap()
                .lifecycle,
            WorkspaceLifecycle::Removed
        );
        assert!(branch_exists(repo.path(), &record.branch).await);
    }

    /// Interrupted-removal recovery is idempotent when the branch was
    /// already deleted externally and the checkout is gone: no unconditional
    /// branch deletion is attempted and the record completes (12.2).
    #[tokio::test]
    async fn recovery_is_idempotent_when_branch_and_checkout_already_gone() {
        let repo = init_repo();
        commit_files(repo.path(), "init", &[("file.txt", "one")]);
        materialize(repo.path(), &[("file.txt", "one")]);
        let storage = TempDir::new().unwrap();
        let (_conn, store) = shared_db();
        let store = Arc::new(store);
        let faulted = Arc::new(FaultInjectingRepoOps::new(Arc::new(GixRepoOps::new())));
        let alloc = WorkspaceAllocator::new(
            faulted.clone() as Arc<dyn RepositoryOps>,
            store.clone(),
            storage.path(),
        );
        let resolved = resolve_repository(repo.path()).unwrap();
        let record = alloc
            .allocate(&resolved, Path::new(""), None)
            .await
            .unwrap();
        let manager = WorkspaceManager::new(
            faulted.clone() as Arc<dyn RepositoryOps>,
            store,
            storage.path(),
        );

        faulted.fail_next(
            crate::worktree::repo_ops::FailurePoint::DeleteBranchIfUnchanged,
            1,
            "injected deletion failure",
        );
        assert!(manager.remove(&record).await.is_err());
        assert!(!record.checkout_path.exists());

        // An external writer deletes the branch outright.
        CliGit::new()
            .run(repo.path(), &["branch", "-D", record.branch.as_str()])
            .await
            .unwrap()
            .into_checked(&["branch", "-D"])
            .unwrap();

        // Recovery observes the absence and completes without error.
        let report = manager.remove(&record).await.unwrap();
        assert!(!report.checkout_removed);
        assert_eq!(report.removed_branch, None);
        assert_eq!(
            manager
                .registry()
                .get_workspace(&record.id)
                .await
                .unwrap()
                .unwrap()
                .lifecycle,
            WorkspaceLifecycle::Removed
        );
    }

    /// Removal safety is independent of `status.showUntrackedFiles`
    /// configuration: untracked and ignored content still refuses removal
    /// and no recoverable files or refs are lost (12.3).
    #[tokio::test]
    async fn removal_refuses_content_independent_of_show_untracked_files_config() {
        let (_repo, _storage, record, manager) = provision(&[("file.txt", "one")]).await;
        CliGit::new()
            .run(_repo.path(), &["config", "status.showUntrackedFiles", "no"])
            .await
            .unwrap()
            .into_checked(&["config"])
            .unwrap();

        // Untracked content blocks removal even with the config set to hide
        // untracked files.
        fs::write(record.checkout_path.join("untracked.txt"), "precious\n").unwrap();
        let status = manager.observe(&record).await.unwrap();
        assert!(
            status.untracked.iter().any(|p| p.contains("untracked.txt")),
            "untracked detection ignores showUntrackedFiles: {status:?}"
        );
        let err = manager.remove(&record).await.unwrap_err();
        assert!(
            err.to_string().contains("unpreserved working state"),
            "removal refuses: {err}"
        );
        assert!(record.checkout_path.join("untracked.txt").is_file());
        assert!(branch_exists(_repo.path(), &record.branch).await);
        assert!(
            CliGit::new()
                .run(
                    _repo.path(),
                    &[
                        "rev-parse",
                        "--verify",
                        baseline_ref_for(&record.id).as_str(),
                    ],
                )
                .await
                .unwrap()
                .stdout_str()
                .trim()
                .len()
                == 40,
            "baseline ref remains reachable"
        );

        // Ignored content blocks removal as well.
        commit_in_checkout(
            &record.checkout_path,
            "gitignore",
            &[("file.txt", "one"), (".gitignore", "ignored.txt")],
        )
        .await;
        fs::write(record.checkout_path.join("ignored.txt"), "secret\n").unwrap();
        let status = manager.observe(&record).await.unwrap();
        assert!(
            status.ignored.iter().any(|p| p.contains("ignored.txt")),
            "ignored detection is unaffected: {status:?}"
        );
        let err = manager.remove(&record).await.unwrap_err();
        assert!(
            err.to_string().contains("unpreserved working state"),
            "removal refuses ignored content: {err}"
        );
        assert!(record.checkout_path.join("ignored.txt").is_file());
        assert!(record.checkout_path.is_dir());
    }

    // -- Documented recovery runbook ------------------------------------------
    //
    // Verifies the runbook in docs/docs/agent/index.md ("Worktree Workspaces
    // — Lifecycle operations and recovery") against an interrupted
    // temp-repository fixture: crash during creation recovers to `ready`, an
    // externally deleted checkout reconciles to `missing`, an active owner
    // blocks removal, and successful removal discloses the deleted branch.
    #[tokio::test]
    async fn documented_lifecycle_and_recovery_runbook_holds() {
        let repo = init_repo();
        commit_files(repo.path(), "init", &[("file.txt", "one")]);
        materialize(repo.path(), &[("file.txt", "one")]);
        let storage = TempDir::new().unwrap();
        let (_conn, store) = shared_db();
        let store = Arc::new(store);
        let alloc =
            WorkspaceAllocator::new(Arc::new(GixRepoOps::new()), store.clone(), storage.path());
        let manager = WorkspaceManager::new(Arc::new(GixRepoOps::new()), store, storage.path());
        let resolved = resolve_repository(repo.path()).unwrap();

        // Step 1: crash during creation. The intent is persisted and the
        // branch is allocated, but the checkout never appears.
        let interrupted_id = WorkspaceId::generate();
        let interrupted_branch = ManagedBranch::for_workspace(&interrupted_id);
        let base = CliGit::new()
            .run(repo.path(), &["rev-parse", "HEAD"])
            .await
            .unwrap()
            .stdout_str()
            .trim()
            .to_string();
        let intent = WorkspaceRecord {
            id: interrupted_id.clone(),
            repository: resolved.identity.clone(),
            checkout_path: checkout_path_for(
                storage.path(),
                &resolved.identity.common_dir,
                &interrupted_id,
            ),
            branch: interrupted_branch.clone(),
            relative_cwd: PathBuf::new(),
            source_cwd: String::new(),
            execution: ExecutionMode::Worktree,
            baseline: Some(Baseline {
                mode: BaselineMode::Commit,
                source_head: base.clone(),
                baseline_commit: base.clone(),
            }),
            lifecycle: WorkspaceLifecycle::Provisioning,
            ownership: WorkspaceOwnership::default(),
            last_error: None,
            requested_baseline_mode: BaselineMode::Commit,
            requested_base_ref: None,
            operation_id: format!("op-{interrupted_id}"),
            provisioning_phase: Some(crate::worktree::ProvisioningPhase::BaselineBound),
            created_at: time::OffsetDateTime::now_utc(),
            updated_at: time::OffsetDateTime::now_utc(),
        };
        manager.registry().insert_workspace(intent).await.unwrap();
        CliGit::new()
            .run(
                repo.path(),
                &["branch", interrupted_branch.as_str(), base.as_str()],
            )
            .await
            .unwrap()
            .into_checked(&["branch"])
            .unwrap();

        // Recovery replays the idempotent provisioning steps to `ready`.
        let recovered = alloc
            .recover_pending(&resolved.identity.common_dir)
            .await
            .unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].id, interrupted_id);
        assert_eq!(recovered[0].lifecycle, WorkspaceLifecycle::Ready);
        assert!(recovered[0].checkout_path.is_dir());

        // Step 2: externally deleted checkout is observed, then reconciled.
        // A second, healthy allocation plays the deleted-checkout role.
        let healthy = alloc
            .allocate(&resolved, Path::new(""), None)
            .await
            .unwrap();
        manager
            .registry()
            .attach_owner(&healthy.id, "sess-owner")
            .await
            .unwrap();
        fs::remove_dir_all(&healthy.checkout_path).unwrap();
        assert!(!manager.status(&healthy).await.unwrap().checkout_exists);
        let missing = manager.reconcile(&healthy).await.unwrap();
        assert_eq!(missing.lifecycle, WorkspaceLifecycle::Missing);

        // Step 3: missing checkouts cannot acquire new owners; the existing
        // durable owner still blocks removal even with a stale record.
        assert!(
            manager
                .registry()
                .attach_owner(&healthy.id, "sess-owner")
                .await
                .is_err()
        );
        assert!(manager.remove(&missing).await.is_err());
        manager.registry().detach_owner(&healthy.id).await.unwrap();

        // After detaching, the missing workspace is removed safely; the
        // report discloses the deleted branch and pruned metadata.
        let report = manager.remove(&missing).await.unwrap();
        assert!(!report.checkout_removed);
        assert_eq!(report.removed_branch.as_ref(), Some(&healthy.branch));

        // The recovered workspace is inspectable and cleanly removable.
        let status = manager.status(&recovered[0]).await.unwrap();
        assert!(status.is_clean_for_removal());
        let report = manager.remove(&recovered[0]).await.unwrap();
        assert!(report.checkout_removed);
        assert_eq!(report.removed_branch.as_ref(), Some(&recovered[0].branch));
        assert!(!recovered[0].checkout_path.exists());
    }
}
