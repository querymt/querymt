//! Worktree garbage collection (`/worktree gc`).
//!
//! One operation per repository, classifying every workspace record of it
//! (design D3), and expiring the retained refs of removed workspaces (D5).
//! It only calls the removal rules that exist; it never decides on its own
//! that work may be discarded.

use crate::worktree::integrate::{IntegrationRecord, Stop, integration_target};
use crate::worktree::lock::with_admin_lock;
use crate::worktree::ops::{
    FollowUpOutcome, OwnerHost, WorktreeOpError, WorktreeOps, WorktreeRemoveResponse,
};
use crate::worktree::repo_ops::registration_locked_error;
use crate::worktree::{
    WorkspaceLifecycle, WorkspaceRecord, WorktreeError, baseline_ref_for, resolve_repository,
    validate_ref_name,
};
use querymt_agent_core::events::ArchiveMerge;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use typeshare::typeshare;

/// What collection did, or would do, with one workspace.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeGcAction {
    /// Archived (when owned) and removed under the removal rules.
    Removed,
    /// The checkout directory was gone: its registration was pruned and the
    /// record marked `removed`. The branch and the retained refs stay.
    Reconciled,
    /// The retained refs and the branch of a removed workspace expired.
    RefsPruned,
    /// Left as it is; see the reason.
    Kept,
}

/// Why a workspace was kept.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeGcReason {
    /// Interrupted provisioning or removal: `/worktree recover` completes it.
    RecoveryNeeded,
    /// The owner session is not hosted on this node.
    OwnerNotLocal,
    /// The owner session has a running turn or queued input.
    OwnerActive,
    /// Ownership changed while the workspace was being collected.
    NotOwner,
    /// The latest retained result is not on the source branch, or there is
    /// no result and the workspace holds changes beyond its baseline.
    NotIntegrated,
    /// An owned workspace is not archived.
    WorkspaceNotArchived,
    /// The checkout holds content no retained result preserves.
    UnpreservedContent,
    /// The branch holds commits no retained result preserves.
    UnpreservedCommits,
    /// The integration check, or the expiry of refs, could not be completed;
    /// `detail` has the error. Nothing was changed.
    CheckFailed,
    /// Another refusal of the archive or removal; `detail` has its code.
    Refused,
}

impl WorktreeGcReason {
    /// Wire value, the same as the serialized form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RecoveryNeeded => "recovery_needed",
            Self::OwnerNotLocal => "owner_not_local",
            Self::OwnerActive => "owner_active",
            Self::NotOwner => "not_owner",
            Self::NotIntegrated => "not_integrated",
            Self::WorkspaceNotArchived => "workspace_not_archived",
            Self::UnpreservedContent => "unpreserved_content",
            Self::UnpreservedCommits => "unpreserved_commits",
            Self::CheckFailed => "check_failed",
            Self::Refused => "refused",
        }
    }

    /// The reason a refusal `code` becomes. Codes this does not know map to
    /// [`Self::Refused`], and the caller keeps the code in the detail.
    fn from_code(code: &str) -> Self {
        match code {
            "recovery_needed" => Self::RecoveryNeeded,
            "owner_not_local" => Self::OwnerNotLocal,
            "owner_active" => Self::OwnerActive,
            "not_owner" => Self::NotOwner,
            "not_integrated" => Self::NotIntegrated,
            "workspace_not_archived" => Self::WorkspaceNotArchived,
            "unpreserved_content" => Self::UnpreservedContent,
            "unpreserved_commits" => Self::UnpreservedCommits,
            "check_failed" => Self::CheckFailed,
            _ => Self::Refused,
        }
    }
}

/// One workspace of a collection.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeGcEntry {
    pub workspace_id: String,
    pub branch: String,
    /// Lifecycle when collection looked at the workspace.
    pub lifecycle_before: String,
    /// Lifecycle after the action (what it would be, for a dry run).
    pub lifecycle_after: String,
    pub action: WorktreeGcAction,
    /// Set for `kept`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<WorktreeGcReason>,
    /// More about the reason: the refusal text, or the error of a failed
    /// check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Refs that stay after a removal or reconciliation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retained_refs: Vec<String>,
    /// Refs that expired (or would, for a dry run).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pruned_refs: Vec<String>,
}

/// The reply of `gc`.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeGcReport {
    /// The repository's common Git directory.
    pub repository: String,
    pub dry_run: bool,
    pub entries: Vec<WorktreeGcEntry>,
    /// Caveat of the reply (a dry run reads "owner idle" without a lease).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl WorktreeGcReport {
    /// How many entries have `action`.
    pub fn count(&self, action: WorktreeGcAction) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.action == action)
            .count()
    }

    /// One line: counts per action, then the kept workspaces with their
    /// reason codes.
    pub fn summary(&self) -> String {
        let verb = if self.dry_run { "would be " } else { "" };
        let mut line = format!(
            "Collection: {} {verb}removed, {} {verb}reconciled, {} {verb}refs pruned, {} kept",
            self.count(WorktreeGcAction::Removed),
            self.count(WorktreeGcAction::Reconciled),
            self.count(WorktreeGcAction::RefsPruned),
            self.count(WorktreeGcAction::Kept),
        );
        let kept: Vec<String> = self
            .entries
            .iter()
            .filter(|entry| entry.action == WorktreeGcAction::Kept)
            .map(|entry| {
                format!(
                    "{} ({})",
                    entry.workspace_id,
                    entry.reason.map(WorktreeGcReason::as_str).unwrap_or("kept")
                )
            })
            .collect();
        if !kept.is_empty() {
            line.push_str(": ");
            line.push_str(&kept.join(", "));
        }
        line.push('.');
        line
    }
}

/// What the integration check found for a workspace that is not removed.
enum Verdict {
    /// The latest retained result, `latest`, is on the source branch.
    Integrated {
        merged: ArchiveMerge,
        latest: String,
    },
    /// No result, and nothing beyond the baseline.
    Untouched,
    NotIntegrated(String),
}

const DRY_RUN_NOTE: &str = "dry run: nothing was changed. \"Owner idle\" was read from the \
                            sessions of this process, without taking the activity lease, so a \
                            later collection keeps as owner_active a workspace that a session \
                            in another process holds, or whose owner starts working in between";

fn entry(
    record: &WorkspaceRecord,
    after: WorkspaceLifecycle,
    action: WorktreeGcAction,
) -> WorktreeGcEntry {
    WorktreeGcEntry {
        workspace_id: record.id.to_string(),
        branch: record.branch.as_str().to_owned(),
        lifecycle_before: record.lifecycle.to_string(),
        lifecycle_after: after.to_string(),
        action,
        reason: None,
        detail: None,
        retained_refs: Vec::new(),
        pruned_refs: Vec::new(),
    }
}

fn kept(
    record: &WorkspaceRecord,
    after: WorkspaceLifecycle,
    reason: WorktreeGcReason,
    detail: Option<String>,
) -> WorktreeGcEntry {
    WorktreeGcEntry {
        reason: Some(reason),
        detail,
        ..entry(record, after, WorktreeGcAction::Kept)
    }
}

/// A `kept` entry for a refusal with `code` and `message`.
fn refusal_entry(
    record: &WorkspaceRecord,
    after: WorkspaceLifecycle,
    code: &str,
    message: String,
) -> WorktreeGcEntry {
    let reason = WorktreeGcReason::from_code(code);
    let detail = if reason == WorktreeGcReason::Refused {
        format!("{code}: {message}")
    } else {
        message
    };
    kept(record, after, reason, Some(detail))
}

fn check_failed(record: &WorkspaceRecord, detail: impl Into<String>) -> WorktreeGcEntry {
    kept(
        record,
        record.lifecycle,
        WorktreeGcReason::CheckFailed,
        Some(detail.into()),
    )
}

/// The refusal text of a removal error: the underlying error for a refused
/// removal, the error itself otherwise.
fn refusal_message(err: &WorktreeOpError) -> String {
    match err {
        WorktreeOpError::RemovalRefused { source, .. } => source.to_string(),
        other => other.to_string(),
    }
}

/// What started a collection.
#[derive(Clone, Copy)]
enum Trigger<'a> {
    /// Someone asked for it.
    Request,
    /// It follows an integration. The workspace just integrated (its id) is
    /// neither listed nor counted (DEV-17), and the refs of a removed
    /// workspace no service here created are left to a requested collection.
    Integration(Option<&'a str>),
}

impl WorktreeOps {
    /// [`Self::gc`] for the repository that contains `cwd`.
    ///
    /// # Errors
    /// `cwd` is not inside a Git repository, or the registry cannot be read.
    pub async fn gc_for_cwd(
        &self,
        host: &dyn OwnerHost,
        cwd: &Path,
        dry_run: bool,
        others: &[WorktreeOps],
    ) -> Result<WorktreeGcReport, WorktreeOpError> {
        let repository = resolve_repository(cwd)?;
        self.gc_routed(host, &repository.identity.common_dir, dry_run, others)
            .await
    }

    /// Collect the worktrees of the repository with common directory
    /// `common_dir` (design D3 and D5).
    ///
    /// Every workspace record that is not `removed` is classified and listed.
    /// A workspace is removed only through the removal rules (archive, then
    /// conservative removal), never by gc's own decision. A removed workspace
    /// is listed when its retained refs expire, or when that check fails.
    /// With `dry_run` nothing is changed.
    ///
    /// # Errors
    /// The registry cannot list the repository's workspaces. Failures of one
    /// workspace never fail the collection: they are listed as `kept`.
    pub async fn gc(
        &self,
        host: &dyn OwnerHost,
        common_dir: &Path,
        dry_run: bool,
    ) -> Result<WorktreeGcReport, WorktreeOpError> {
        self.gc_routed(host, common_dir, dry_run, &[]).await
    }

    /// Collection after a successful integration (design D6). `None` when
    /// `after_integration` is off; otherwise the summary line of a real
    /// collection of the repository with common directory `common_dir`, or a
    /// line naming the failure. It never fails: the integration it follows
    /// stands either way. No other services are used (DEV-16): a workspace
    /// under another storage root is counted as `kept` (`check_failed`).
    ///
    /// The workspace with id `integrated` (the one just accepted or merged)
    /// is skipped, neither listed nor counted (DEV-17): `after_accept` or the
    /// merge follow-up alone decide what happens to it, and a later
    /// `/worktree gc` collects it.
    pub async fn collect_after_integration(
        &self,
        host: &dyn OwnerHost,
        common_dir: &Path,
        integrated: Option<&str>,
    ) -> Option<String> {
        if !self.service().gc_settings().after_integration {
            return None;
        }
        Some(
            match self
                .gc_records(
                    host,
                    common_dir,
                    false,
                    &[],
                    Trigger::Integration(integrated),
                )
                .await
            {
                Ok(report) => report.summary(),
                Err(err) => format!("Collection failed: {err}."),
            },
        )
    }

    /// [`Self::gc`] that can reach the workspace services of other storage
    /// roots (DEV-16). Each record is collected through the one, among
    /// `self` and `others`, whose storage root is the root that created the
    /// checkout (its grandparent; `self` wins ties), because only that root
    /// has the activity lease that protects a delegate working in the checkout.
    ///
    /// Records that need no lease (`provisioning`/`removing`, a missing
    /// checkout, `removed`) go through the matching service, or `self` when
    /// none matches (a `removed` one then expires by `self`'s settings). Any other record with no matching root is `kept` with
    /// `check_failed` and nothing is changed.
    ///
    /// # Errors
    /// As [`Self::gc`].
    #[doc(hidden)]
    pub async fn gc_routed(
        &self,
        host: &dyn OwnerHost,
        common_dir: &Path,
        dry_run: bool,
        others: &[WorktreeOps],
    ) -> Result<WorktreeGcReport, WorktreeOpError> {
        self.gc_records(host, common_dir, dry_run, others, Trigger::Request)
            .await
    }

    /// [`Self::gc_routed`] for `trigger`.
    async fn gc_records(
        &self,
        host: &dyn OwnerHost,
        common_dir: &Path,
        dry_run: bool,
        others: &[WorktreeOps],
        trigger: Trigger<'_>,
    ) -> Result<WorktreeGcReport, WorktreeOpError> {
        let mut records = self
            .service()
            .registry()
            .list_workspaces_by_repository(common_dir)
            .await
            .map_err(crate::worktree::WorktreeError::from)?;
        records.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
        if let Trigger::Integration(Some(integrated)) = trigger {
            records.retain(|record| record.id.as_str() != integrated);
        }
        let candidates: Vec<&WorktreeOps> = std::iter::once(self).chain(others).collect();
        let mut entries = Vec::new();
        for record in &records {
            let routed = route_by_creating_root(
                &candidates,
                |ops| ops.service().storage_root(),
                &record.checkout_path,
            )
            .copied();
            let listed = if record.lifecycle == WorkspaceLifecycle::Removed {
                // Its refs expire by the settings of the profile that created
                // it, which nobody asked this service to stand in for.
                if routed.is_none() && matches!(trigger, Trigger::Integration(_)) {
                    continue;
                }
                routed
                    .unwrap_or(self)
                    .gc_removed(host, record, dry_run)
                    .await
            } else if let Some(target) = routed {
                Some(target.gc_active(host, record, dry_run).await)
            } else {
                Some(self.gc_unrouted(host, record, dry_run).await)
            };
            entries.extend(listed);
        }
        Ok(WorktreeGcReport {
            repository: common_dir.display().to_string(),
            dry_run,
            entries,
            note: dry_run.then(|| DRY_RUN_NOTE.to_owned()),
        })
    }

    /// A record whose checkout is under no usable storage root. Records that
    /// need no lease are handled here; anything else is left untouched.
    async fn gc_unrouted(
        &self,
        host: &dyn OwnerHost,
        record: &WorkspaceRecord,
        dry_run: bool,
    ) -> WorktreeGcEntry {
        use WorkspaceLifecycle as L;
        let needs_no_lease = matches!(record.lifecycle, L::Provisioning | L::Removing)
            || matches!(checkout_gone(&record.checkout_path), Ok(true));
        if needs_no_lease {
            return self.gc_active(host, record, dry_run).await;
        }
        check_failed(
            record,
            format!(
                "checkout {} is not under the storage root of any workspace service this \
                 collection can use; its activity lease cannot be checked",
                record.checkout_path.display()
            ),
        )
    }

    async fn gc_active(
        &self,
        host: &dyn OwnerHost,
        record: &WorkspaceRecord,
        dry_run: bool,
    ) -> WorktreeGcEntry {
        use WorkspaceLifecycle as L;
        if matches!(record.lifecycle, L::Provisioning | L::Removing) {
            return kept(
                record,
                record.lifecycle,
                WorktreeGcReason::RecoveryNeeded,
                Some(format!(
                    "interrupted {}; run /worktree recover {}",
                    record.lifecycle, record.id
                )),
            );
        }
        match checkout_gone(&record.checkout_path) {
            Ok(true) => return self.reconcile_missing(record, dry_run).await,
            Ok(false) => {}
            Err(detail) => return check_failed(record, detail),
        }

        // The owner of a workspace that is not archived must be local and
        // idle (an archived workspace's execution is retired already).
        if let Some(owner) = record.ownership.owner_session_id.as_deref()
            && record.lifecycle != L::Archived
        {
            match host.is_local(owner).await {
                Ok(true) => {}
                Ok(false) => {
                    return kept(
                        record,
                        record.lifecycle,
                        WorktreeGcReason::OwnerNotLocal,
                        Some(format!("owner session {owner} is not hosted on this node")),
                    );
                }
                Err(err) => return check_failed(record, err.to_string()),
            }
            if let Err(err) = host.ensure_idle(owner).await {
                return refusal_entry(record, record.lifecycle, err.code(), err.to_string());
            }
        }

        let (merged, latest) = match self.integration_verdict(host, record).await {
            Ok(Verdict::Integrated { merged, latest }) => (merged, Some(latest)),
            Ok(Verdict::Untouched) => (
                ArchiveMerge {
                    outcome: "no_changes".to_owned(),
                    commit: None,
                    branch: None,
                },
                None,
            ),
            Ok(Verdict::NotIntegrated(detail)) => {
                return kept(
                    record,
                    record.lifecycle,
                    WorktreeGcReason::NotIntegrated,
                    Some(detail),
                );
            }
            Err(detail) => return check_failed(record, detail),
        };

        if dry_run {
            return self.predict_removal(record).await;
        }
        // The verdict was reached without the lease: the removal checks it
        // again under the lease before it archives anything.
        let done = self.collect_follow_up(host, record, merged, latest).await;
        self.follow_up_entry(record, done)
    }

    /// The entry for the outcome of archiving and removing `record`.
    fn follow_up_entry(&self, record: &WorkspaceRecord, done: FollowUpOutcome) -> WorktreeGcEntry {
        use WorkspaceLifecycle as L;
        match (done.error, done.removal) {
            (None, removal) => removed_entry(record, removal),
            (Some(error), _) => {
                let after = if done.archived {
                    L::Archived
                } else {
                    record.lifecycle
                };
                refusal_entry(record, after, &error.code, error.message)
            }
        }
    }

    /// What a removal would do, read-only: the entry the removal rules give.
    async fn predict_removal(&self, record: &WorkspaceRecord) -> WorktreeGcEntry {
        use WorkspaceLifecycle as L;
        let manager = self.service().manager();
        let status = match manager.status(record).await {
            Ok(status) => status,
            Err(err) => return check_failed(record, err.to_string()),
        };
        match manager.removal_preflight(record, &status).await {
            Ok(plan) => {
                let mut entry = entry(record, L::Removed, WorktreeGcAction::Removed);
                entry.retained_refs = plan.retained_refs;
                entry
            }
            Err(source) => {
                let err = WorktreeOpError::RemovalRefused {
                    workspace_id: record.id.to_string(),
                    archived: false,
                    source: Box::new(source),
                };
                let after = if record.ownership.owner_session_id.is_some()
                    && record.lifecycle != L::Archived
                {
                    // The real run archives before it asks removal.
                    L::Archived
                } else {
                    record.lifecycle
                };
                refusal_entry(record, after, err.code(), refusal_message(&err))
            }
        }
    }

    /// Prune the registration of a checkout that no longer exists and mark
    /// the record `removed`. The branch and the refs stay. A registration
    /// Git keeps (it is locked) keeps the record as it is: the checkout may
    /// come back, and its workspace with it.
    async fn reconcile_missing(&self, record: &WorkspaceRecord, dry_run: bool) -> WorktreeGcEntry {
        use WorkspaceLifecycle as L;
        let service = self.service();
        let ops = service.ops();
        let common_dir = &record.repository.common_dir;
        let checkout = &record.checkout_path;
        let refused = |detail: String| {
            kept(
                record,
                record.lifecycle,
                WorktreeGcReason::Refused,
                Some(detail),
            )
        };
        let mut reconciled = entry(record, L::Removed, WorktreeGcAction::Reconciled);
        reconciled.retained_refs = self.retained_refs(record).await;
        if dry_run {
            return match ops.registration_locked(common_dir, checkout).await {
                Ok(false) => reconciled,
                Ok(true) => refused(could_not_prune(&registration_locked_error(checkout))),
                Err(err) => check_failed(record, err.to_string()),
            };
        }
        let registry = service.registry();
        // Like every change of a repository's worktrees, under its
        // administration lock.
        let moved = with_admin_lock(service.storage_root(), common_dir, async {
            if let Err(err) = ops.prune_worktrees(common_dir, checkout).await {
                return Ok(Err(could_not_prune(&err)));
            }
            Ok(Ok(registry
                .transition_lifecycle(&record.id, record.lifecycle, L::Removed)
                .await?))
        })
        .await;
        match moved {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                return refused("the workspace changed while it was being reconciled".to_owned());
            }
            Ok(Err(detail)) => return refused(detail),
            Err(err) => return check_failed(record, err.to_string()),
        }
        // A diagnostic naming gc, best effort: the transition is done. The
        // re-read record keeps the transition's `updated_at` (design D5).
        if let Ok(Some(mut current)) = registry.get_workspace(&record.id).await
            && current.lifecycle == L::Removed
        {
            current.last_error = Some(format!(
                "checkout directory {} was missing; marked removed by worktree gc",
                record.checkout_path.display()
            ));
            if let Err(err) = registry.update_workspace(current).await {
                tracing::warn!(workspace = %record.id, %err, "gc could not record its diagnostic");
            }
        }
        reconciled
    }

    /// The refs and the branch a removed or reconciled workspace keeps.
    async fn retained_refs(&self, record: &WorkspaceRecord) -> Vec<String> {
        let service = self.service();
        let mut refs: Vec<String> = service
            .registry()
            .list_results(&record.id)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|result| result.result_ref)
            .filter(|name| validate_ref_name(name).is_ok())
            .collect();
        if record.baseline.is_some() {
            refs.push(baseline_ref_for(&record.id));
        }
        if matches!(
            service
                .ops()
                .branch_tip(&record.repository.common_dir, &record.branch)
                .await,
            Ok(Some(_))
        ) {
            refs.push(record.branch.as_str().to_owned());
        }
        refs
    }

    /// The root of the source checkout of `record`: as for merge, the
    /// creating session's effective cwd, else the recorded source cwd, and
    /// never the workspace's own checkout (merge refuses that target too).
    async fn source_checkout(
        &self,
        host: &dyn OwnerHost,
        record: &WorkspaceRecord,
    ) -> Result<PathBuf, String> {
        let mut session_cwd = None;
        if let Some(parent) = record.ownership.parent_session_id.as_deref()
            && host.is_local(parent).await.unwrap_or(false)
        {
            session_cwd = host.session_cwd(parent).await.map_err(|e| e.to_string())?;
        }
        let cwd = self
            .service()
            .merge_target_cwd(record, session_cwd)
            .await
            .ok_or_else(|| {
                "no source checkout found: neither the session this worktree was created from \
                 nor its recorded source directory is a checkout of the repository"
                    .to_owned()
            })?;
        integration_target(record, &cwd).map_err(|stop| match stop {
            Stop::Refused(refusal) => format!(
                "no usable source checkout ({}): {}",
                refusal.code, refusal.message
            ),
            Stop::Failed(err) => err.to_string(),
        })
    }

    /// Whether `result_commit` of `record` is integrated into the checkout
    /// `source`: its integration record is on the current branch, or merging
    /// it changes nothing. Returns the integration commit when the record
    /// names one.
    async fn result_integrated(
        &self,
        record: &WorkspaceRecord,
        source: &Path,
        result_commit: &str,
    ) -> Result<Option<Option<String>>, String> {
        let service = self.service();
        let Some(baseline) = record.baseline.as_ref() else {
            return Err("the workspace has no recorded baseline".to_owned());
        };
        let integration_ref = format!(
            "{}/{}/{result_commit}",
            crate::worktree::INTEGRATION_REF_PREFIX,
            record.id
        );
        match service
            .integration_record(&record.repository.common_dir, &integration_ref, source)
            .await
            .map_err(|e| e.to_string())?
        {
            IntegrationRecord::Reachable(commit) => return Ok(Some(Some(commit))),
            IntegrationRecord::Absent | IntegrationRecord::Unreachable(_) => {}
        }
        let contained = service
            .ops()
            .contains_result(source, &baseline.baseline_commit, result_commit)
            .await
            .map_err(|e| e.to_string())?;
        Ok(contained.then_some(None))
    }

    async fn integration_verdict(
        &self,
        host: &dyn OwnerHost,
        record: &WorkspaceRecord,
    ) -> Result<Verdict, String> {
        let service = self.service();
        let results = service
            .registry()
            .list_results(&record.id)
            .await
            .map_err(|e| e.to_string())?;
        // Newest first.
        let latest = results
            .iter()
            .find_map(|result| result.result_commit.as_deref());
        let Some(latest) = latest else {
            let status = service
                .manager()
                .status(record)
                .await
                .map_err(|e| e.to_string())?;
            return Ok(match status.change() {
                None => Verdict::Untouched,
                Some(change) => Verdict::NotIntegrated(format!(
                    "no result was retained and the workspace {change}"
                )),
            });
        };
        let source = self.source_checkout(host, record).await?;
        Ok(
            match self.result_integrated(record, &source, latest).await? {
                Some(commit) => Verdict::Integrated {
                    merged: ArchiveMerge {
                        outcome: "already_merged".to_owned(),
                        commit,
                        branch: None,
                    },
                    latest: latest.to_owned(),
                },
                None => Verdict::NotIntegrated(format!(
                    "the latest result {latest} is not on the source branch"
                )),
            },
        )
    }

    /// Expire the refs of a removed workspace (design D5, DEV-12): only when
    /// it was removed at least `retain_refs_days` ago, every retained result
    /// is integrated and the branch tip is held by a retained result or the
    /// source branch. `None` when there is nothing to expire, or the refs
    /// must stay; a failed check or a ref that moved is listed as `kept`.
    async fn gc_removed(
        &self,
        host: &dyn OwnerHost,
        record: &WorkspaceRecord,
        dry_run: bool,
    ) -> Option<WorktreeGcEntry> {
        let service = self.service();
        let retain = time::Duration::days(i64::from(service.gc_settings().retain_refs_days));
        if time::OffsetDateTime::now_utc() - record.updated_at < retain {
            return None;
        }
        let failed = |detail: String| Some(check_failed(record, detail));
        let ops = service.ops();
        let common_dir = &record.repository.common_dir;

        // What exists: cheap reads first, so a workspace whose refs are gone
        // costs nothing more.
        let tip = match ops.branch_tip(common_dir, &record.branch).await {
            Ok(tip) => tip,
            Err(err) => return failed(err.to_string()),
        };
        let baseline_ref = baseline_ref_for(&record.id);
        let baseline_oid = match ops.resolve_commit(common_dir, &baseline_ref).await {
            Ok(oid) => oid,
            Err(err) => return failed(err.to_string()),
        };
        let results = match service.registry().list_results(&record.id).await {
            Ok(results) => results,
            Err(err) => return failed(err.to_string()),
        };
        // Every ref that may expire, with the id it was checked at: the
        // deletion is a compare-and-swap on exactly these, so a ref nobody
        // checked (an orphan under the workspace's prefix, a ref that moved)
        // is never deleted.
        let mut result_refs = Vec::new();
        let mut integration_refs = Vec::new();
        for result in &results {
            if let Some(name) = result.result_ref.as_deref()
                && validate_ref_name(name).is_ok()
            {
                match ops.resolve_commit(common_dir, name).await {
                    Ok(None) => {}
                    // A retained ref whose commit the integration check below
                    // does not cover: keep everything.
                    Ok(Some(oid)) if result.result_commit.as_deref() != Some(oid.as_str()) => {
                        return failed(format!(
                            "{name} points at {oid}, not at the recorded result commit"
                        ));
                    }
                    Ok(Some(oid)) => result_refs.push((name.to_owned(), oid)),
                    Err(err) => return failed(err.to_string()),
                }
            }
            if let Some(commit) = result.result_commit.as_deref() {
                let name = format!(
                    "{}/{}/{commit}",
                    crate::worktree::INTEGRATION_REF_PREFIX,
                    record.id
                );
                match ops.resolve_commit(common_dir, &name).await {
                    Ok(None) => {}
                    Ok(Some(oid)) => integration_refs.push((name, oid)),
                    Err(err) => return failed(err.to_string()),
                }
            }
        }
        if tip.is_none()
            && baseline_oid.is_none()
            && result_refs.is_empty()
            && integration_refs.is_empty()
        {
            return None;
        }

        // A branch some checkout has checked out (someone took it over after
        // the removal) is that checkout's: it and every ref stay.
        match self.branch_checked_out(record).await {
            Ok(false) => {}
            Ok(true) => return None,
            Err(detail) => return failed(detail),
        }

        // The checks of the expiry, against the source HEAD read here; the
        // deletion below is skipped when that HEAD moved meanwhile.
        let source = match self.source_checkout(host, record).await {
            Ok(source) => source,
            Err(detail) => return failed(detail),
        };
        let source_head = match ops.head_commit(&source).await {
            Ok(head) => head,
            Err(err) => return failed(err.to_string()),
        };
        for result in &results {
            let Some(commit) = result.result_commit.as_deref() else {
                continue;
            };
            match self.result_integrated(record, &source, commit).await {
                Ok(Some(_)) => {}
                Ok(None) => return None,
                Err(detail) => return failed(detail),
            }
        }
        if let Some(tip) = tip.as_deref() {
            let held_by: Vec<&str> = result_refs.iter().map(|(_, oid)| oid.as_str()).collect();
            match self.branch_tip_held(record, &source, tip, &held_by).await {
                Ok(true) => {}
                Ok(false) => return None,
                Err(detail) => return failed(detail),
            }
        }

        // Only refs that existed when checked, each with its checked id: an
        // entry without an id would delete whatever appeared since.
        let exact: Vec<(String, Option<String>)> = result_refs
            .into_iter()
            .chain(integration_refs)
            .chain(baseline_oid.map(|oid| (baseline_ref, oid)))
            .chain(tip.map(|oid| (format!("refs/heads/{}", record.branch.as_str()), oid)))
            .map(|(name, oid)| (name, Some(oid)))
            .collect();
        let mut pruned: Vec<String> = exact.iter().map(|(name, _)| name.clone()).collect();
        pruned.sort();
        pruned.dedup();
        if !dry_run {
            match ops.head_commit(&source).await {
                Ok(head) if head == source_head => {}
                Ok(_) => {
                    return failed(
                        "the refs were kept: the source branch moved while they were checked"
                            .to_owned(),
                    );
                }
                Err(err) => return failed(err.to_string()),
            }
            // Again right before the deletion: checking a branch out does not
            // move it, so the compare-and-swap below cannot notice, and the
            // checks since the first look take time.
            match self.branch_checked_out(record).await {
                Ok(false) => {}
                Ok(true) => return None,
                Err(detail) => return failed(detail),
            }
            match ops.delete_refs(common_dir, &[], &exact).await {
                Ok(deleted) => pruned = deleted,
                // A ref moved since it was checked, or Git refused: nothing
                // was deleted, and the refs stay.
                Err(err) => return failed(format!("the refs were kept: {err}")),
            }
        }
        let mut done = entry(
            record,
            WorkspaceLifecycle::Removed,
            WorktreeGcAction::RefsPruned,
        );
        done.pruned_refs = pruned;
        Some(done)
    }

    /// Whether some checkout of the repository has the managed branch checked
    /// out.
    async fn branch_checked_out(&self, record: &WorkspaceRecord) -> Result<bool, String> {
        let checkouts = self
            .service()
            .ops()
            .list_worktrees(&record.repository.common_dir)
            .await
            .map_err(|e| e.to_string())?;
        Ok(checkouts
            .iter()
            .any(|checkout| checkout.branch.as_deref() == Some(record.branch.as_str())))
    }

    /// Whether the managed branch's tip `tip` is held: reachable from a
    /// retained result (`results`, the commits of the retained result refs)
    /// or from the source branch, or merging it onto the source branch
    /// changes nothing.
    async fn branch_tip_held(
        &self,
        record: &WorkspaceRecord,
        source: &Path,
        tip: &str,
        results: &[&str],
    ) -> Result<bool, String> {
        let ops = self.service().ops();
        let common_dir = &record.repository.common_dir;
        for result_ref in results {
            if ops
                .is_ancestor(common_dir, tip, result_ref)
                .await
                .map_err(|e| e.to_string())?
            {
                return Ok(true);
            }
        }
        if let Some(head) = ops.head_commit(source).await.map_err(|e| e.to_string())?
            && ops
                .is_ancestor(common_dir, tip, &head)
                .await
                .map_err(|e| e.to_string())?
        {
            return Ok(true);
        }
        let Some(baseline) = record.baseline.as_ref() else {
            return Err("the workspace has no recorded baseline".to_owned());
        };
        ops.contains_result(source, &baseline.baseline_commit, tip)
            .await
            .map_err(|e| e.to_string())
    }
}

fn could_not_prune(err: &WorktreeError) -> String {
    format!("could not prune the Git registration: {err}")
}

/// The candidate whose storage root is the root that created `checkout` (its
/// grandparent; the first candidate wins ties), or `None`. There is no
/// fallback to an ancestor root: only the creating root holds the checkout's
/// activity lease (`<root>/activity/<slug>.lock`), so another root would
/// check the wrong lease (DEV-40). The paths are compared as stored first and
/// then in canonical form (a symlinked root, `/tmp` against `/private/tmp`),
/// so a form difference does not hide every record.
pub fn route_by_creating_root<'a, T>(
    candidates: &'a [T],
    storage_root: impl Fn(&T) -> &Path,
    checkout: &Path,
) -> Option<&'a T> {
    // A checkout is created at `<root>/<repo slug>/<id>` (`checkout_path_for`).
    let creator = |form: fn(&Path) -> PathBuf| {
        let checkout = form(checkout);
        let created_under = checkout.parent().and_then(Path::parent)?;
        candidates
            .iter()
            .find(|candidate| form(storage_root(candidate)) == created_under)
    };
    creator(Path::to_path_buf).or_else(|| creator(canonical_lossy))
}

/// `path` with its deepest existing ancestor canonicalized.
fn canonical_lossy(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut head = path;
    loop {
        if let Ok(canonical) = head.canonicalize() {
            return rest
                .iter()
                .rev()
                .fold(canonical, |acc, part| acc.join(part));
        }
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                head = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Whether the checkout directory at `path` is really gone: `Ok(false)`
/// when it is a directory, `Ok(true)` when it does not exist but its parent
/// does. Anything else (an unreadable path, a file in its place, a parent
/// that is missing too, as on an unmounted volume) is not proof that the
/// checkout was deleted: `Err` with the reason.
fn checkout_gone(path: &Path) -> Result<bool, String> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(false),
        Ok(_) => Err(format!(
            "{} exists but is not a directory; it was left as it is",
            path.display()
        )),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let parent = path.parent().unwrap_or(path);
            match std::fs::metadata(parent) {
                Ok(meta) if meta.is_dir() => Ok(true),
                Ok(_) => Err(format!("{} is not a directory", parent.display())),
                Err(err) => Err(format!(
                    "the checkout directory {} and its parent cannot be read ({err}); is its \
                     volume mounted?",
                    path.display()
                )),
            }
        }
        Err(err) => Err(format!(
            "cannot tell whether the checkout directory {} exists: {err}",
            path.display()
        )),
    }
}

/// The entry of a completed removal.
fn removed_entry(
    record: &WorkspaceRecord,
    removal: Option<WorktreeRemoveResponse>,
) -> WorktreeGcEntry {
    let mut done = entry(
        record,
        WorkspaceLifecycle::Removed,
        WorktreeGcAction::Removed,
    );
    if let Some(removal) = removal {
        done.retained_refs = removal.retained_refs;
    }
    done
}

#[cfg(test)]
#[path = "gc_tests.rs"]
mod gc_tests;
