//! Typed worktree management operations.
//!
//! Every management operation (create, list, status, result, publish,
//! archive, remove, recover) is implemented exactly once, here, as typed
//! requests/responses plus [`WorktreeOpError`]. The ACP `querymt/worktree/*`
//! extensions, the native `/worktree` command, the simple-API facade and the
//! Python bindings are thin adapters: they parse their own input, call
//! [`WorktreeOps`], and render the result. Ownership, lease and owner-binding
//! rules therefore cannot drift between surfaces.

use crate::worktree::{
    BaselineMode, BaselineSource, ResultProvenance, ResultVerificationStatus, WorkspaceId,
    WorkspaceLifecycle, WorkspaceRecord, WorkspaceService, WorktreeError,
};
use querymt_agent_core::events::{ArchiveMerge, ArchiveRemoval, SlashCommandRecord};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

/// The session that issued a native command, and the record of the command
/// it typed. The record rides on the owner-stream announcement only when the
/// announcement is the issuer's own reply (see
/// [`WorktreeOps::archive_announced`]).
#[derive(Debug, Clone, Copy)]
pub struct Issuer<'a> {
    pub session_id: &'a str,
    pub slash_command: Option<&'a SlashCommandRecord>,
}

impl<'a> Issuer<'a> {
    /// An issuer whose command has no record to carry.
    pub fn unrecorded(session_id: &'a str) -> Self {
        Self {
            session_id,
            slash_command: None,
        }
    }
}

// ── Errors ───────────────────────────────────────────────────────────────────

/// Failure of a management operation.
///
/// [`WorktreeOpError::code`] is stable across every surface; the `Display`
/// text is the human-readable diagnostic and may be reworded.
#[derive(Debug, thiserror::Error)]
pub enum WorktreeOpError {
    /// No workspace service is configured on this agent.
    #[error(
        "no workspace service is configured; worktree operations are unavailable \
         (enable isolation on the agent builder)"
    )]
    ServiceUnavailable,
    /// The request itself is malformed or self-contradictory.
    #[error("{0}")]
    InvalidOptions(String),
    /// The workspace id is unknown.
    #[error("unknown workspace: {0}")]
    UnknownWorkspace(String),
    /// Removal was refused or only partially performed; nothing was force-deleted.
    /// `archived` is set when the same request had already archived the
    /// workspace (`remove --archive`): the archive is never rolled back.
    #[error("workspace {workspace_id} {}: {source}", removal_state(.archived))]
    RemovalRefused {
        workspace_id: String,
        archived: bool,
        #[source]
        source: Box<WorktreeError>,
    },
    /// The session that should hold the new workspace could not be started.
    #[error("{0}")]
    SessionStart(String),
    /// Session creation was rejected with a stable code by the session layer
    /// (for example `workspace_service_unavailable` or `isolation_unsupported_layout`).
    #[error("{message}")]
    Rejected { code: String, message: String },
    /// An integration (merge) was refused or conflicted without changing the
    /// target checkout. `paths` names the offending paths when there are any;
    /// the readable text lists them too, so a replayed reply keeps them.
    #[error("{}", refused_text(.message, .paths))]
    Refused {
        code: String,
        message: String,
        paths: Vec<String>,
    },
    /// A workspace-level failure.
    #[error(transparent)]
    Worktree(#[from] WorktreeError),
    /// An invariant of the operation was violated.
    #[error("{0}")]
    Internal(String),
}

/// Readable text of a refusal: its message, then the offending paths (the
/// first few, with a count of the rest).
fn refused_text(message: &str, paths: &[String]) -> String {
    const SHOWN: usize = 10;
    if paths.is_empty() {
        return message.to_owned();
    }
    let listed = paths
        .iter()
        .take(SHOWN)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    match paths.len().saturating_sub(SHOWN) {
        0 => format!("{message}: {listed}"),
        more => format!("{message}: {listed} and {more} more"),
    }
}

fn removal_state(archived: &bool) -> &'static str {
    if *archived {
        "was archived but not removed"
    } else {
        "was not removed"
    }
}

impl WorktreeOpError {
    /// A refusal carrying a stable `code` chosen by the operation itself.
    pub fn rejected(code: &str, message: impl Into<String>) -> Self {
        Self::Rejected {
            code: code.to_owned(),
            message: message.into(),
        }
    }

    /// Stable machine-readable error code.
    pub fn code(&self) -> &str {
        match self {
            Self::Rejected { code, .. } | Self::Refused { code, .. } => code,
            Self::ServiceUnavailable => "workspace_service_unavailable",
            Self::InvalidOptions(_) => "invalid_options",
            Self::UnknownWorkspace(_) => "workspace_not_found",
            // A specific refusal (unpreserved content, owner still active, ...)
            // keeps its own actionable code; anything else is generic.
            Self::RemovalRefused { source, .. } if source.is_typed_refusal() => source.code(),
            Self::RemovalRefused { .. } => "removal_refused",
            Self::SessionStart(_) => "session_start_failed",
            Self::Worktree(err) => err.code(),
            Self::Internal(_) => "internal_error",
        }
    }

    /// A refusal from the integration pipeline, keeping its stable code and
    /// offending paths.
    pub(crate) fn refused(refusal: crate::worktree::integrate::Refusal) -> Self {
        Self::Refused {
            code: refusal.code.to_owned(),
            message: refusal.message,
            paths: refusal.paths,
        }
    }

    /// The machine-readable error body shared by ACP error data and native
    /// command responses: `{ code, message }`, plus `archived: true` when a
    /// refused removal followed a successful archive and `paths` when a
    /// refusal names offending paths.
    pub fn error_data(&self) -> serde_json::Value {
        let mut data = serde_json::json!({ "code": self.code(), "message": self.to_string() });
        if matches!(self, Self::RemovalRefused { archived: true, .. }) {
            data["archived"] = true.into();
        }
        if let Self::Refused { paths, .. } = self
            && !paths.is_empty()
        {
            data["paths"] = serde_json::json!(paths);
        }
        data
    }
}

#[expect(
    clippy::multiple_inherent_impl,
    reason = "baseline debt; split, do not copy"
)]
impl WorktreeOpError {
    /// Interpret an ACP session-creation error: the session layer attaches a
    /// stable `code` to isolation failures, which is preserved here.
    pub fn from_acp(err: &agent_client_protocol::Error) -> Self {
        let data = err.data.as_ref();
        let field = |key: &str| {
            data.and_then(|d| d.get(key))
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        };
        match field("code") {
            Some(code) => Self::Rejected {
                code,
                message: field("message").unwrap_or_else(|| err.to_string()),
            },
            None => Self::SessionStart(field("message").unwrap_or_else(|| err.to_string())),
        }
    }
}

impl From<crate::session::error::SessionError> for WorktreeOpError {
    fn from(err: crate::session::error::SessionError) -> Self {
        Self::Worktree(err.into())
    }
}

// ── Requests ─────────────────────────────────────────────────────────────────

/// Create a new isolated session. Never moves the caller's own workspace.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct WorktreeCreateRequest {
    /// Source repository cwd to isolate from.
    pub cwd: String,
    /// `Some(true)` captures the source's uncommitted working state,
    /// `Some(false)` pins a commit baseline, `None` leaves the choice to the
    /// service's configured default baseline.
    #[serde(default)]
    pub include_local_changes: Option<bool>,
    /// Explicit base ref (commit-mode isolation).
    #[serde(default, alias = "baseRef")]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// Session the new worktree session descends from (lineage only: no
    /// history is copied). When set, an empty `cwd` defaults to the source's
    /// effective cwd and a `cwd` outside the source's repository is rejected.
    #[serde(default, alias = "sourceSessionId")]
    pub source_session_id: Option<String>,
}

/// Which workspace an operation targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceTarget {
    Workspace(String),
    Session(String),
}

impl WorkspaceTarget {
    /// Exactly one of the two identifiers must be supplied.
    pub fn from_parts(
        workspace_id: Option<String>,
        session_id: Option<String>,
    ) -> Result<Self, WorktreeOpError> {
        match (workspace_id, session_id) {
            (Some(_), Some(_)) => Err(WorktreeOpError::InvalidOptions(
                "provide either workspace_id or session_id, not both".into(),
            )),
            (Some(id), None) => Ok(Self::Workspace(id)),
            (None, Some(id)) => Ok(Self::Session(id)),
            (None, None) => Err(WorktreeOpError::InvalidOptions(
                "provide workspace_id or session_id".into(),
            )),
        }
    }

    /// The workspace or session id the target names.
    pub fn id(&self) -> &str {
        match self {
            Self::Workspace(id) | Self::Session(id) => id,
        }
    }
}

// ── Responses (JSON shapes are part of the ACP extension contract) ───────────

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeCreateResponse {
    pub session_id: String,
    pub workspace_id: String,
    pub checkout_path: String,
    /// The cwd the new session executes in.
    pub session_cwd: String,
    pub branch: String,
    /// The resolved baseline mode (request value, else the configured default).
    pub baseline_mode: String,
    pub baseline_commit: Option<String>,
    /// Ignored untracked files that were not copied (current-working-tree only).
    pub ignored_files: Vec<String>,
    pub local_changes_excluded: bool,
    pub ignored_untracked_files_excluded: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeSummary {
    pub workspace_id: String,
    pub project: String,
    pub checkout_path: String,
    pub branch: String,
    pub lifecycle: String,
    pub baseline_mode: Option<String>,
    pub baseline_commit: Option<String>,
    pub owner_session_id: Option<String>,
    pub parent_session_id: Option<String>,
    pub parent_workspace_id: Option<String>,
    pub delegation_id: Option<String>,
    pub delegation_batch_id: Option<String>,
}

impl From<&WorkspaceRecord> for WorktreeSummary {
    fn from(record: &WorkspaceRecord) -> Self {
        Self {
            workspace_id: record.id.to_string(),
            project: record.repository.project_name.clone(),
            checkout_path: record.checkout_path.display().to_string(),
            branch: record.branch.as_str().to_string(),
            lifecycle: record.lifecycle.to_string(),
            baseline_mode: record.baseline.as_ref().map(|b| b.mode.to_string()),
            baseline_commit: record.baseline.as_ref().map(|b| b.baseline_commit.clone()),
            owner_session_id: record.ownership.owner_session_id.clone(),
            parent_session_id: record.ownership.parent_session_id.clone(),
            parent_workspace_id: record
                .ownership
                .parent_workspace_id
                .as_ref()
                .map(ToString::to_string),
            delegation_id: record.ownership.delegation_id.clone(),
            delegation_batch_id: record.ownership.delegation_batch_id.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeListResponse {
    pub workspaces: Vec<WorktreeSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "baseline debt; split, do not copy"
)]
pub struct WorktreeStatusResponse {
    #[serde(flatten)]
    pub summary: WorktreeSummary,
    pub checkout_exists: bool,
    pub registered: bool,
    pub branch_head: Option<String>,
    pub uncommitted: Vec<String>,
    pub untracked: Vec<String>,
    pub ignored: Vec<String>,
    pub unique_commit_count: u64,
    pub dirty: bool,
    pub clean_for_removal: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeChangedPath {
    pub path: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeResultEntry {
    pub baseline_commit: String,
    pub result_commit: Option<String>,
    pub result_ref: Option<String>,
    /// HEAD of the checkout at capture time, distinct from live `branch_head`.
    pub captured_head: Option<String>,
    pub verification: Option<String>,
    pub captured_at: String,
    /// Baseline-relative changes from the immutable result.
    pub changed_paths: Vec<WorktreeChangedPath>,
    /// Present when the immutable diff could not be computed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeResultResponse {
    pub workspace_id: String,
    pub checkout_path: String,
    pub branch: String,
    pub results: Vec<WorktreeResultEntry>,
    /// Whether the baseline captured uncommitted parent edits; merging the
    /// private branch directly would import them.
    pub baseline_includes_uncommitted_edits: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integration_warning: Option<String>,
    // Live state, reported separately from immutable review data.
    pub live_head: Option<String>,
    pub dirty: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreePublishResponse {
    pub workspace_id: String,
    pub checkout_path: String,
    pub branch: String,
    pub baseline_includes_uncommitted_edits: bool,
    pub integration_warning: Option<String>,
    pub result: WorktreeResultEntry,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeRemoveResponse {
    pub workspace_id: String,
    pub checkout_removed: bool,
    pub removed_branch: Option<String>,
    /// Set when an external writer moved the branch between the safety checks
    /// and deletion: the branch was retained, never deleted unconditionally.
    pub branch_moved_during_removal: Option<String>,
    pub retained_refs: Vec<String>,
    /// The published result ref that preserves the discarded uncommitted
    /// working state; absent when the checkout was clean.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preserved_by: Option<String>,
}

/// Outcome of recovering an interrupted workspace.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum WorktreeRecoverResponse {
    /// Interrupted provisioning completed.
    Provisioned {
        summary: WorktreeSummary,
        #[serde(rename = "baselineSource")]
        baseline_source: &'static str,
    },
    /// Interrupted removal completed.
    Removed(WorktreeRemoveResponse),
}

/// Result of an ownership handoff.
#[derive(Debug, Clone, Serialize)]
pub struct WorktreeHandoffResponse {
    /// The new owner session, started in the same checkout.
    pub session_id: String,
    pub previous_session_id: String,
    pub workspace_id: String,
    pub checkout_path: String,
    pub session_cwd: String,
    pub branch: String,
    /// Whether the successor was seeded with a summary of the previous conversation.
    pub summary_seeded: bool,
}

/// A durable announcement recorded on a session's event stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    /// The session whose stream carries the event.
    pub session_id: String,
    /// Its `session_seq`, so a prompt response can wait for delivery.
    pub seq: i64,
}

/// Result of [`WorktreeOps::remove_announced`].
#[derive(Debug)]
pub struct RemoveOutcome {
    pub result: Result<WorktreeRemoveResponse, WorktreeOpError>,
    /// The owner-stream archived update recorded by `remove --archive`, on
    /// success and on a refusal after the archive alike.
    pub announcement: Option<Announcement>,
}

/// What a removal requires of the workspace beyond what removal itself
/// preserves.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RemovalGuard {
    /// Removal's own checks: content a retained result preserves may go.
    None,
    /// A `Ready` workspace owned by exactly `owner` (`None`: by nobody) that
    /// holds nothing, checked under the exclusive lease and before archiving.
    /// Stopping the owner, taking the lease and reading the content wait at
    /// most until `deadline`; once the workspace starts to change, the removal
    /// runs to its end
    /// ([`WorktreeOps::remove_if_unchanged`]).
    Unchanged {
        owner: Option<String>,
        deadline: tokio::time::Instant,
    },
    /// Collection (`gc`): removal's own checks, and under the exclusive
    /// lease, before archiving, the verdict gc reached without it still
    /// holds: the latest retained result is still `latest_result`, and with
    /// no result the workspace still holds nothing beyond its baseline.
    Collected { latest_result: Option<String> },
}

/// Result of [`WorktreeOps::archive_announced`].
#[derive(Debug, Clone)]
pub struct ArchiveOutcome {
    pub summary: WorktreeSummary,
    /// `None` for an already-archived workspace, an unowned one, or when the
    /// announcement could not be recorded.
    pub announcement: Option<Announcement>,
}

/// What happens to a worktree after its result was merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowUp {
    /// Archive the workspace (the checkout stays).
    Archive,
    /// Archive, then remove the workspace under the usual safety rules.
    Remove,
}

/// Inputs of [`WorktreeOps::merge`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeOptions {
    /// Merge this version instead of snapshotting the working state: a
    /// retained result (full id or at least 7 hex digits) or a commit on the
    /// worktree branch after its baseline.
    pub commit: Option<String>,
    pub follow_up: Option<FollowUp>,
    /// Keep the worktree's commits on the source branch instead of one
    /// squashed commit (`history = "commits"`).
    pub keep_commits: bool,
}

/// A refusal of the follow-up step, reported next to a successful merge.
#[derive(Debug, Clone, Serialize)]
pub struct WorktreeFollowUpError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

/// Result of the `--archive` / `--remove` step of a merge.
#[derive(Debug, Clone, Serialize)]
pub struct FollowUpOutcome {
    pub archived: bool,
    pub removed: bool,
    /// The removal report (retained refs and so on) when the workspace was
    /// removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removal: Option<WorktreeRemoveResponse>,
    /// Why the follow-up did not complete; the merge itself still happened.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<WorktreeFollowUpError>,
}

/// What [`WorktreeOps::retire_accepted`] did with an accepted delegate's
/// worktree.
#[derive(Debug, Clone)]
pub enum RetireOutcome {
    /// `after_accept = "keep"`: nothing was done.
    Kept,
    /// The worktree was already retired as configured, for example by an
    /// earlier acceptance of the same result: nothing was done.
    AlreadyRetired,
    /// The worktree was archived and stays on disk.
    Archived,
    /// The worktree was archived and its checkout removed.
    Removed(WorktreeRemoveResponse),
    /// Retirement was refused; the worktree stays (archived when
    /// `archived`). `reason` says why.
    Refused { archived: bool, reason: String },
}

impl std::fmt::Display for RetireOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Kept => f.write_str("The worktree was kept."),
            Self::AlreadyRetired => f.write_str("The worktree was already retired."),
            Self::Archived => f.write_str("The worktree was archived."),
            Self::Removed(removal) => {
                f.write_str("The worktree was removed")?;
                if !removal.retained_refs.is_empty() {
                    write!(f, " (retained refs: {})", removal.retained_refs.join(", "))?;
                }
                f.write_str(".")
            }
            Self::Refused {
                archived: true,
                reason,
            } => write!(
                f,
                "The worktree was archived but not removed: {reason}. Remove it with \
                 /worktree remove when it is no longer needed."
            ),
            Self::Refused {
                archived: false,
                reason,
            } => write!(f, "The worktree was kept: {reason}."),
        }
    }
}

/// Result of merging a worktree into its source checkout.
#[derive(Debug, Clone, Serialize)]
pub struct WorktreeMergeResponse {
    pub workspace_id: String,
    /// The worktree's own branch.
    pub workspace_branch: String,
    /// `merged`, `already_merged` or `no_changes`.
    pub outcome: String,
    /// The commit on the source branch: the new merge commit, or the one that
    /// already contained the result. Absent for `no_changes`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// With keep-commits, every commit this merge put on the source branch,
    /// oldest first (the last is `commit`). Empty otherwise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<String>,
    /// The source branch that received the commit, when it was created now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Paths the merged version changes relative to the baseline.
    pub changed_paths: Vec<WorktreeChangedPath>,
    /// The merged version.
    pub result: WorktreeResultEntry,
    /// Whether this merge published `result` (a default merge snapshots the
    /// working state; `--commit` merges an existing version).
    pub published: bool,
    /// Ignored files the snapshot did not capture.
    pub ignored_files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow_up: Option<FollowUpOutcome>,
    /// The summary of the collection that ran after this merge
    /// (`[agent.workspace.gc] after_integration`); absent when it is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
}

/// [`WorktreeOps::merge_announced`]'s response plus the owner-stream
/// announcement of a self-archive, when the follow-up made one.
#[derive(Debug, Clone)]
pub struct MergeOutcome {
    pub response: WorktreeMergeResponse,
    pub announcement: Option<Announcement>,
}

fn removal_response(report: crate::worktree::RemovalReport) -> WorktreeRemoveResponse {
    WorktreeRemoveResponse {
        workspace_id: report.workspace_id.to_string(),
        checkout_removed: report.checkout_removed,
        removed_branch: report.removed_branch.map(|b| b.as_str().to_string()),
        branch_moved_during_removal: report
            .branch_moved_during_removal
            .map(|b| b.as_str().to_string()),
        retained_refs: report.retained_refs,
        preserved_by: report.preserved_by,
    }
}

/// Optional inputs of [`WorktreeOps::handoff`]. The default is a clean,
/// unnamed handoff with no history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct HandoffOptions {
    /// Display name for the successor session.
    #[serde(default)]
    pub name: Option<String>,
    /// Seed the successor with a summary of the previous conversation.
    #[serde(default)]
    pub summary: bool,
}

/// The session-layer steps every operation that must stop a workspace's
/// owner shares: handoff, archive and removal.
#[async_trait::async_trait]
pub trait OwnerHost: Send + Sync {
    /// Whether `session_id` is hosted on this node's filesystem.
    async fn is_local(&self, session_id: &str) -> Result<bool, WorktreeOpError>;

    /// Unload `session_id`'s actor if it is loaded and idle, releasing its
    /// shared activity lease. A running turn, queued or steered input is
    /// refused with `owner_active` and the actor is left untouched.
    async fn quiesce_owner(&self, session_id: &str) -> Result<(), WorktreeOpError>;

    /// Refuse with `owner_active` when `session_id` has a running turn,
    /// queued input or steering, without unloading it (unlike
    /// [`Self::quiesce_owner`]). A session that is unknown or not loaded is
    /// idle. Used before a merge snapshots a worktree and before it
    /// integrates into the source checkout of a running session.
    ///
    /// Only observes: it does not reserve the session, so a turn can start
    /// right after it returns.
    async fn ensure_idle(&self, session_id: &str) -> Result<(), WorktreeOpError>;

    /// The persisted cwd of `session_id`, `None` when the session is unknown
    /// or not hosted here. Merge uses it as the source checkout when the
    /// session is not bound to a managed workspace.
    async fn session_cwd(&self, _session_id: &str) -> Result<Option<PathBuf>, WorktreeOpError> {
        Ok(None)
    }

    /// Announce a committed archive on the owner's event stream.
    ///
    /// Best effort: a failure is logged by the host and never fails the
    /// archive, which is already committed. Returns the event's `session_seq`.
    ///
    /// `removal` is the outcome of the removal attempted with the archive
    /// (`remove --archive`); `None` for a plain archive. `merged` is the
    /// merge into the source checkout that preceded it (`merge --archive`).
    ///
    /// `slash_command` is the record of the command the announcement answers;
    /// the caller passes it only when `owner` issued the command.
    async fn announce_archived(
        &self,
        owner: &str,
        workspace_id: &str,
        by_session_id: Option<&str>,
        slash_command: Option<&SlashCommandRecord>,
        removal: Option<ArchiveRemoval>,
        merged: Option<ArchiveMerge>,
    ) -> Option<i64>;
}

/// What summarizing the previous owner for a handoff produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffSummary {
    /// The previous owner has no history to summarize.
    Empty,
    /// The summary the successor is seeded with.
    Summary(String),
    /// A `pre_compaction` hook blocked the summary, with its reason. The
    /// handoff is refused with `summary_blocked`.
    Blocked(String),
}

/// The session-layer steps of an ownership handoff. Implemented by the agent
/// handle; the ordering and the ownership transfer itself live in
/// [`WorktreeOps::handoff`] so every surface shares them.
#[async_trait::async_trait]
pub trait HandoffHost: OwnerHost {
    /// Summarize `previous`'s conversation through the compaction pipeline
    /// (the compaction hooks included, with trigger `handoff`).
    /// [`HandoffSummary::Empty`] when there is no history to summarize and
    /// [`HandoffSummary::Blocked`] when a `pre_compaction` hook refused it.
    /// Any failure is `summary_failed`, and a cancel of the owner session
    /// `summary_cancelled`; those and a block abort the handoff before
    /// anything is created.
    async fn summarize(&self, previous: &str) -> Result<HandoffSummary, WorktreeOpError>;

    /// Seed `successor` (still behind its startup barrier) with `summary` as
    /// its initial context.
    async fn seed_summary(&self, successor: &str, summary: &str) -> Result<(), WorktreeOpError>;

    /// Persist the successor session (cwd = the workspace's session cwd,
    /// parent = `previous`, origin `worktree`) behind a durable startup
    /// barrier that records the handoff, so it cannot run before it owns the
    /// workspace. Returns its id.
    async fn create_pending_successor(
        &self,
        previous: &str,
        record: &WorkspaceRecord,
        name: Option<String>,
    ) -> Result<String, WorktreeOpError>;

    /// Release the successor's startup barrier once it owns the workspace.
    async fn publish_successor(&self, successor: &str) -> Result<(), WorktreeOpError>;

    /// Announce the committed handoff on the previous owner's event stream.
    ///
    /// Best effort: a failure is logged by the host and never fails the
    /// handoff, which is already committed. Returns the announcement's
    /// `session_seq` so a prompt response can wait for its delivery.
    ///
    /// `slash_command` is the record of the command the announcement answers:
    /// the previous owner is always the session that issued it.
    async fn announce_handoff(
        &self,
        previous: &str,
        workspace_id: &str,
        successor: &str,
        summary_seeded: bool,
        slash_command: Option<&SlashCommandRecord>,
    ) -> Option<i64>;

    /// Delete a successor that never became the owner.
    async fn discard_successor(&self, successor: &str);
}

/// A handoff that has stopped the owner and holds the checkout's exclusive
/// activity lease, waiting for its successor session.
///
/// Created by [`WorktreeOps::begin_handoff`]. Dropping it without
/// [`Self::commit`] releases the lease and leaves ownership unchanged.
#[must_use = "dropping a pending handoff abandons it"]
pub struct PendingHandoff {
    record: WorkspaceRecord,
    previous: String,
    lease: crate::worktree::gate::CheckoutActivityLease,
}

impl PendingHandoff {
    /// The workspace record read under the lease.
    pub fn record(&self) -> &WorkspaceRecord {
        &self.record
    }

    /// The session that owns the workspace until the handoff commits.
    pub fn previous(&self) -> &str {
        &self.previous
    }

    /// Transfer ownership to `successor` with one compare-and-swap and release
    /// the lease. The successor must already exist behind its startup barrier.
    ///
    /// # Errors
    /// `not_owner` when the owner changed, `workspace_not_ready` when the
    /// workspace left the ready state; ownership is unchanged and the lease is
    /// released.
    pub async fn commit(
        self,
        ops: &WorktreeOps,
        successor: &str,
    ) -> Result<WorkspaceRecord, WorktreeOpError> {
        let moved = ops
            .service
            .registry()
            .transfer_owner(&self.record.id, &self.previous, successor)
            .await
            .map_err(handoff_transfer_error)?;
        drop(self.lease);
        Ok(moved)
    }
}

/// Map a failed ownership compare-and-swap to the documented handoff codes.
fn handoff_transfer_error(err: crate::session::error::SessionError) -> WorktreeOpError {
    use crate::session::error::SessionError;
    match err {
        SessionError::WorkspaceAlreadyOwned { workspace, owner } => WorktreeOpError::rejected(
            "not_owner",
            format!("workspace {workspace} is owned by {owner}; the handoff owner changed"),
        ),
        SessionError::InvalidOperation(message) if message.contains("cannot change owner") => {
            WorktreeOpError::rejected("workspace_not_ready", message)
        }
        other => other.into(),
    }
}

// ── Session spawning (the one operation that needs the session layer) ────────

/// Starts the isolated session for [`WorktreeOps::create`]. Implemented by the
/// agent handle so creation goes through the same materialization path as
/// ACP `session/new`.
#[async_trait::async_trait]
pub trait IsolatedSessionSpawner: Send + Sync {
    /// Create a session at `cwd` carrying `session_workspace`
    /// (`_meta.querymt.sessionWorkspace`), optionally named. Returns its id.
    async fn spawn(
        &self,
        cwd: PathBuf,
        session_workspace: serde_json::Value,
        name: Option<String>,
    ) -> Result<String, WorktreeOpError>;

    /// Effective execution cwd of `session_id` (its bound checkout cwd when
    /// managed), or `None` when the session is unknown or not local.
    async fn source_session_cwd(
        &self,
        session_id: &str,
    ) -> Result<Option<PathBuf>, WorktreeOpError>;
}

// ── Operations ───────────────────────────────────────────────────────────────

/// The management operations over one [`WorkspaceService`].
#[derive(Clone)]
pub struct WorktreeOps {
    service: Arc<WorkspaceService>,
}

fn rfc3339(at: time::OffsetDateTime) -> String {
    at.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

fn includes_uncommitted_edits(record: &WorkspaceRecord) -> bool {
    record
        .baseline
        .as_ref()
        .is_some_and(|b| b.mode == BaselineMode::CurrentWorkingTree)
}

/// Dirty-baseline guidance: a private branch based on uncommitted parent
/// edits must not be merged raw.
fn dirty_baseline_warning(record: &WorkspaceRecord) -> Option<String> {
    includes_uncommitted_edits(record).then(|| {
        "the baseline includes inherited uncommitted parent edits; merging the \
         private branch directly can import them — apply only the reviewed \
         baseline-relative delta"
            .to_string()
    })
}

impl WorktreeOps {
    pub fn new(service: Arc<WorkspaceService>) -> Self {
        Self { service }
    }

    /// The backing service.
    pub fn service(&self) -> &Arc<WorkspaceService> {
        &self.service
    }

    /// Look up a workspace by id.
    pub async fn lookup(&self, workspace_id: &str) -> Result<WorkspaceRecord, WorktreeOpError> {
        self.service
            .registry()
            .get_workspace(&WorkspaceId::from_raw(workspace_id))
            .await?
            .ok_or_else(|| WorktreeOpError::UnknownWorkspace(workspace_id.to_string()))
    }

    /// The workspace owned by `session_id`.
    pub async fn workspace_of_session(
        &self,
        session_id: &str,
    ) -> Result<WorkspaceRecord, WorktreeOpError> {
        self.service
            .registry()
            .get_workspace_by_session(session_id)
            .await?
            .ok_or_else(|| {
                WorktreeOpError::InvalidOptions(
                    "current session has no managed workspace; supply an id".into(),
                )
            })
    }

    async fn resolve(&self, target: &WorkspaceTarget) -> Result<WorkspaceRecord, WorktreeOpError> {
        match target {
            WorkspaceTarget::Workspace(id) => self.lookup(id).await,
            WorkspaceTarget::Session(id) => {
                let registry = self.service.registry();
                if let Some(record) = registry.get_workspace_by_session(id).await? {
                    return Ok(record);
                }
                // A previous owner is read-only: say so instead of "no workspace".
                Err(match registry.current_owner_after_handoff(id).await? {
                    Some(owner) => WorktreeOpError::rejected(
                        "owner_transferred",
                        format!("session {id} handed its workspace to {owner} and is read-only"),
                    ),
                    None => {
                        WorktreeOpError::InvalidOptions("session has no managed workspace".into())
                    }
                })
            }
        }
    }

    /// The cwd to isolate from. Without a source session it is the request's
    /// cwd verbatim. With one, an empty cwd defaults to the source's
    /// effective cwd, and any cwd must lie in the source's repository.
    async fn resolve_create_cwd(
        &self,
        spawner: &dyn IsolatedSessionSpawner,
        request: &WorktreeCreateRequest,
    ) -> Result<PathBuf, WorktreeOpError> {
        let Some(source) = request.source_session_id.as_deref() else {
            return Ok(PathBuf::from(&request.cwd));
        };
        let source_cwd = spawner.source_session_cwd(source).await?.ok_or_else(|| {
            WorktreeOpError::InvalidOptions(format!(
                "source session {source} does not exist or is not hosted locally"
            ))
        })?;
        if request.cwd.is_empty() || std::path::Path::new(&request.cwd) == source_cwd {
            return Ok(source_cwd);
        }
        let cwd = PathBuf::from(&request.cwd);
        // gix discovery blocks on the filesystem: keep it off the executor.
        let (source_for_check, cwd_for_check) = (source_cwd.clone(), cwd.clone());
        let same_repository = tokio::task::spawn_blocking(move || {
            match (
                crate::worktree::resolve_repository(&source_for_check),
                crate::worktree::resolve_repository(&cwd_for_check),
            ) {
                (Ok(a), Ok(b)) => a.identity.common_dir == b.identity.common_dir,
                _ => false,
            }
        })
        .await
        .map_err(|err| WorktreeOpError::Internal(err.to_string()))?;
        if same_repository {
            Ok(cwd)
        } else {
            Err(WorktreeOpError::InvalidOptions(format!(
                "cwd {} is outside the repository of source session {source}",
                cwd.display()
            )))
        }
    }

    /// Create a new isolated session with its own managed checkout.
    ///
    /// The baseline is the request's choice when it made one; otherwise the
    /// service's configured default. The response discloses the resolved mode.
    pub async fn create(
        &self,
        spawner: &dyn IsolatedSessionSpawner,
        request: WorktreeCreateRequest,
    ) -> Result<WorktreeCreateResponse, WorktreeOpError> {
        let cwd = self.resolve_create_cwd(spawner, &request).await?;
        let mut session_workspace = serde_json::json!({ "execution": "worktree" });
        match request.include_local_changes {
            Some(true) => session_workspace["baseline"] = "current_working_tree".into(),
            Some(false) => session_workspace["baseline"] = "commit".into(),
            None => {}
        }
        if let Some(base_ref) = &request.base_ref {
            session_workspace["baseRef"] = base_ref.clone().into();
        }
        if let Some(source) = &request.source_session_id {
            session_workspace["sourceSessionId"] = source.clone().into();
        }

        let session_id = spawner.spawn(cwd, session_workspace, request.name).await?;
        let record = self
            .service
            .registry()
            .get_workspace_by_session(&session_id)
            .await?
            .ok_or_else(|| {
                WorktreeOpError::Internal(
                    "session was created without a workspace binding; isolation failed \
                     closed before execution and the session must not be used"
                        .into(),
                )
            })?;

        // Report what the session actually got: the baseline the spawning
        // runtime resolved (its default fills an unpinned request), and the
        // ignored files a working-tree capture leaves behind in the source.
        let baseline_mode = record
            .baseline
            .as_ref()
            .map_or(BaselineMode::Commit, |b| b.mode);
        let ignored_files = if baseline_mode == BaselineMode::CurrentWorkingTree {
            self.service
                .ops()
                .checkout_status(&record.repository.origin_path)
                .await?
                .ignored
        } else {
            Vec::new()
        };
        Ok(WorktreeCreateResponse {
            session_id,
            workspace_id: record.id.to_string(),
            checkout_path: record.checkout_path.display().to_string(),
            session_cwd: record.session_cwd().display().to_string(),
            branch: record.branch.as_str().to_string(),
            baseline_mode: baseline_mode.to_string(),
            baseline_commit: record.baseline.as_ref().map(|b| b.baseline_commit.clone()),
            ignored_files,
            local_changes_excluded: baseline_mode == BaselineMode::Commit,
            ignored_untracked_files_excluded: true,
        })
    }

    /// Take the checkout's exclusive activity lease, tolerating the short
    /// window in which an just-unloaded actor is still dropping its shared
    /// lease. Anything still holding it after the grace period (a running
    /// turn, shared delegates, another process) is `owner_active`.
    ///
    /// The lease file lives under a storage root. An owned checkout's is that
    /// of the owner's service, which this service then is; one nobody owns is
    /// leased under the root that created it, so another root's lease would
    /// prove nothing: `storage_root_mismatch`, unless the checkout is gone.
    #[doc(hidden)]
    pub async fn acquire_exclusive_activity(
        &self,
        record: &WorkspaceRecord,
    ) -> Result<crate::worktree::gate::CheckoutActivityLease, WorktreeOpError> {
        const ATTEMPTS: u32 = 40;
        const PAUSE: std::time::Duration = std::time::Duration::from_millis(50);
        let created_here = || {
            crate::worktree::gc::route_by_creating_root(
                &[self.service.storage_root()],
                |root| root,
                &record.checkout_path,
            )
            .is_some()
        };
        if record.ownership.owner_session_id.is_none()
            && record.checkout_path.exists()
            && !created_here()
        {
            return Err(WorktreeOpError::rejected(
                "storage_root_mismatch",
                format!(
                    "checkout {} was not created under the storage root {}; its activity \
                     lease cannot be checked. Load the profile whose storage root created it, \
                     or restore that `storage_root`",
                    record.checkout_path.display(),
                    self.service.storage_root().display()
                ),
            ));
        }
        let mut attempt = 1;
        loop {
            match crate::worktree::gate::CheckoutActivityLease::acquire(
                self.service.storage_root(),
                &record.checkout_path,
                true,
            ) {
                Ok(lease) => return Ok(lease),
                Err(err) if attempt == ATTEMPTS => {
                    return Err(WorktreeOpError::rejected("owner_active", err.to_string()));
                }
                Err(_) => {
                    attempt += 1;
                    tokio::time::sleep(PAUSE).await;
                }
            }
        }
    }

    /// Stop a workspace's owner (when it has one) and take the checkout's
    /// exclusive activity lease: the owner must be local and idle, and nothing
    /// else (shared delegates, another process) may be executing in it.
    /// Returns the record re-read under the lease, which proves ownership did
    /// not move while the owner was being unloaded.
    ///
    /// # Errors
    /// `owner_not_local`, `owner_active` and `not_owner`; nothing is changed.
    async fn quiesce(
        &self,
        host: &dyn OwnerHost,
        record: WorkspaceRecord,
    ) -> Result<
        (
            WorkspaceRecord,
            crate::worktree::gate::CheckoutActivityLease,
        ),
        WorktreeOpError,
    > {
        let owner = record.ownership.owner_session_id.clone();
        if let Some(owner) = owner.as_deref() {
            if !host.is_local(owner).await? {
                return Err(WorktreeOpError::rejected(
                    "owner_not_local",
                    format!("owner session {owner} is not hosted on this node"),
                ));
            }
            host.quiesce_owner(owner).await?;
        }
        let lease = self.acquire_exclusive_activity(&record).await?;
        let fresh = self.lookup(record.id.as_str()).await?;
        if fresh.ownership.owner_session_id != owner {
            return Err(WorktreeOpError::rejected(
                "not_owner",
                "workspace ownership changed while the owner was being stopped",
            ));
        }
        Ok((fresh, lease))
    }

    /// The first half of every ownership handoff: resolve the workspace,
    /// require an owned local ready workspace, stop its idle owner and take the
    /// checkout's exclusive activity lease. Nothing is created or changed.
    ///
    /// The returned [`PendingHandoff`] owns the lease and the record read
    /// under it. Pass it to [`PendingHandoff::commit`] once the successor
    /// session exists behind its startup barrier; dropping it releases the
    /// lease and leaves the previous owner untouched.
    ///
    /// # Errors
    /// `not_owner`, `workspace_not_ready`, `owner_not_local`, `owner_transferred`
    /// and `owner_active`; nothing is changed.
    pub async fn begin_handoff(
        &self,
        host: &dyn OwnerHost,
        target: &WorkspaceTarget,
    ) -> Result<PendingHandoff, WorktreeOpError> {
        let record = self.resolve(target).await?;
        let previous = record.ownership.owner_session_id.clone().ok_or_else(|| {
            WorktreeOpError::rejected("not_owner", "workspace has no owner session to hand off")
        })?;
        if record.lifecycle != WorkspaceLifecycle::Ready {
            return Err(WorktreeOpError::rejected(
                "workspace_not_ready",
                format!("workspace {} is {}", record.id, record.lifecycle),
            ));
        }
        let (record, lease) = self.quiesce(host, record).await?;
        if record.lifecycle != WorkspaceLifecycle::Ready {
            return Err(WorktreeOpError::rejected(
                "workspace_not_ready",
                format!("workspace {} is {}", record.id, record.lifecycle),
            ));
        }
        Ok(PendingHandoff {
            record,
            previous,
            lease,
        })
    }

    /// Hand ownership of a ready workspace to a new session in the same
    /// checkout. Files, branch, index and baseline are untouched.
    ///
    /// Order: resolve the owner, require a local ready workspace, unload the
    /// idle owner actor, take the exclusive activity lease (else
    /// `owner_active`), persist the successor behind its startup barrier,
    /// transfer ownership with one compare-and-swap, then release the
    /// barrier. A crash before the transfer leaves the previous owner in
    /// place; a crash after it leaves a successor that owns the workspace but
    /// stays non-runnable until `recover` releases the barrier.
    ///
    /// # Errors
    /// `not_owner`, `workspace_not_ready`, `owner_not_local`, `owner_transferred`
    /// and `owner_active` refusals create nothing.
    pub async fn handoff(
        &self,
        host: &dyn HandoffHost,
        target: &WorkspaceTarget,
        options: HandoffOptions,
    ) -> Result<WorktreeHandoffResponse, WorktreeOpError> {
        self.handoff_announced(host, target, options, None)
            .await
            .map(|(response, _tip)| response)
    }

    /// [`Self::handoff`], additionally returning the `session_seq` of the
    /// durable announcement (`None` when it could not be recorded). The
    /// native command uses it as the response's event tip; it is deliberately
    /// not part of [`WorktreeHandoffResponse`]. `slash_command` is the record
    /// of the command that issued the handoff; the announcement carries it.
    ///
    /// # Errors
    /// Same as [`Self::handoff`].
    pub async fn handoff_announced(
        &self,
        host: &dyn HandoffHost,
        target: &WorkspaceTarget,
        options: HandoffOptions,
        slash_command: Option<&SlashCommandRecord>,
    ) -> Result<(WorktreeHandoffResponse, Option<i64>), WorktreeOpError> {
        let HandoffOptions { name, summary } = options;
        let pending = self.begin_handoff(host, target).await?;
        let record = pending.record().clone();
        let previous = pending.previous().to_string();

        // Summarize before creating anything: a failure here leaves no trace.
        let summary = if summary {
            match host.summarize(&previous).await? {
                HandoffSummary::Empty => None,
                HandoffSummary::Summary(summary) => Some(summary),
                HandoffSummary::Blocked(reason) => {
                    return Err(WorktreeOpError::rejected("summary_blocked", reason));
                }
            }
        } else {
            None
        };

        let successor = host
            .create_pending_successor(&previous, &record, name)
            .await?;
        if let Some(summary) = &summary
            && let Err(err) = host.seed_summary(&successor, summary).await
        {
            host.discard_successor(&successor).await;
            return Err(err);
        }
        let moved = match pending.commit(self, &successor).await {
            Ok(moved) => moved,
            Err(err) => {
                host.discard_successor(&successor).await;
                return Err(err);
            }
        };
        host.publish_successor(&successor).await.map_err(|err| {
            WorktreeOpError::rejected(
                "handoff_incomplete",
                format!(
                    "session {successor} owns workspace {} but is not yet runnable ({err}); \
                     run recover for session {successor}",
                    moved.id
                ),
            )
        })?;

        let summary_seeded = summary.is_some();
        let tip = host
            .announce_handoff(
                &previous,
                moved.id.as_str(),
                &successor,
                summary_seeded,
                slash_command,
            )
            .await;

        let response = WorktreeHandoffResponse {
            session_id: successor,
            previous_session_id: previous,
            workspace_id: moved.id.to_string(),
            checkout_path: moved.checkout_path.display().to_string(),
            session_cwd: moved.session_cwd().display().to_string(),
            branch: moved.branch.as_str().to_string(),
            summary_seeded,
        };
        Ok((response, tip))
    }

    /// All managed workspaces, newest first.
    pub async fn list(&self) -> Result<WorktreeListResponse, WorktreeOpError> {
        let records = self.service.registry().list_workspaces().await?;
        Ok(WorktreeListResponse {
            workspaces: records.iter().map(WorktreeSummary::from).collect(),
        })
    }

    /// Durable record plus live Git state.
    pub async fn status(
        &self,
        workspace_id: &str,
    ) -> Result<WorktreeStatusResponse, WorktreeOpError> {
        let record = self.lookup(workspace_id).await?;
        let status = self.service.manager().status(&record).await?;
        let dirty = status.is_dirty();
        let clean_for_removal = status.is_clean_for_removal();
        Ok(WorktreeStatusResponse {
            summary: WorktreeSummary::from(&record),
            checkout_exists: status.checkout_exists,
            registered: status.registered,
            branch_head: status.head_commit,
            dirty,
            clean_for_removal,
            uncommitted: status.uncommitted,
            untracked: status.untracked,
            ignored: status.ignored,
            unique_commit_count: status.unique_commit_count,
        })
    }

    /// One retained result: immutable provenance plus its baseline-relative
    /// delta. A failed diff is disclosed via `review_error`, never omitted or
    /// replaced by live state.
    async fn result_entry(
        &self,
        record: &WorkspaceRecord,
        provenance: &ResultProvenance,
    ) -> WorktreeResultEntry {
        let verification = |v: Option<ResultVerificationStatus>| v.map(|status| status.to_string());
        match self.service.review_result(record, provenance).await {
            Ok(review) => WorktreeResultEntry {
                baseline_commit: review.baseline_commit,
                result_commit: Some(review.result_commit),
                result_ref: review.result_ref,
                captured_head: Some(review.captured_head),
                verification: verification(review.verification),
                captured_at: rfc3339(review.captured_at),
                changed_paths: review
                    .changed_paths
                    .into_iter()
                    .map(|changed| WorktreeChangedPath {
                        path: changed.path,
                        kind: changed.kind.to_string(),
                    })
                    .collect(),
                review_error: None,
            },
            Err(err) => WorktreeResultEntry {
                baseline_commit: provenance.baseline_commit.clone(),
                result_commit: provenance.result_commit.clone(),
                result_ref: provenance.result_ref.clone(),
                captured_head: provenance.captured_head.clone(),
                verification: verification(provenance.verification),
                captured_at: rfc3339(provenance.captured_at),
                changed_paths: Vec::new(),
                review_error: Some(err.to_string()),
            },
        }
    }

    /// Retained baseline-relative review of published results. Read-only:
    /// inspection never republishes live state, and absence never implies
    /// integration.
    pub async fn result(
        &self,
        workspace_id: &str,
    ) -> Result<WorktreeResultResponse, WorktreeOpError> {
        let record = self.lookup(workspace_id).await?;
        let results = self.service.registry().list_results(&record.id).await?;
        let status = self.service.manager().status(&record).await.ok();
        let mut entries = Vec::with_capacity(results.len());
        for result in &results {
            entries.push(self.result_entry(&record, result).await);
        }
        Ok(WorktreeResultResponse {
            workspace_id: record.id.to_string(),
            checkout_path: record.checkout_path.display().to_string(),
            branch: record.branch.as_str().to_string(),
            baseline_includes_uncommitted_edits: includes_uncommitted_edits(&record),
            integration_warning: dirty_baseline_warning(&record),
            results: entries,
            live_head: status.as_ref().and_then(|s| s.head_commit.clone()),
            dirty: status.map(|s| s.is_dirty()).unwrap_or(true),
        })
    }

    /// Explicitly publish the current working state as an immutable result.
    ///
    /// Never stages, commits, resets or merges anything in the checkout.
    /// Verification is recorded as `skipped` because publication performs none.
    pub async fn publish(
        &self,
        target: &WorkspaceTarget,
    ) -> Result<WorktreePublishResponse, WorktreeOpError> {
        let record = self.resolve(target).await?;
        let provenance = self.publish_snapshot(&record).await?;
        Ok(WorktreePublishResponse {
            workspace_id: record.id.to_string(),
            checkout_path: record.checkout_path.display().to_string(),
            branch: record.branch.as_str().to_string(),
            baseline_includes_uncommitted_edits: includes_uncommitted_edits(&record),
            integration_warning: dirty_baseline_warning(&record),
            result: self.result_entry(&record, &provenance).await,
        })
    }

    /// Capture the checkout's working state under its mutation gate and
    /// retain it as a result (verification `skipped`).
    async fn publish_snapshot(
        &self,
        record: &WorkspaceRecord,
    ) -> Result<ResultProvenance, WorktreeOpError> {
        let gate = crate::worktree::CheckoutMutationGate::new(
            self.service.storage_root(),
            &record.checkout_path,
        )?;
        self.service
            .publish_result(
                record,
                &record.checkout_path,
                Some(&gate),
                Some(ResultVerificationStatus::Skipped),
            )
            .await
            .map_err(|err| {
                WorktreeOpError::Worktree(WorktreeError::InvalidOperation(format!(
                    "workspace {} result was not published: {err}. The checkout and its \
                     files are retained unchanged; nothing was integrated.",
                    record.id
                )))
            })
    }

    /// Retire a workspace's execution while preserving history and ownership.
    ///
    /// Works from any session: the owner is unloaded when idle (`owner_active`
    /// when it has a running turn, queued input or steering), then the
    /// exclusive activity lease is taken (`owner_active` when shared delegates
    /// or another process hold the checkout). An already-archived workspace
    /// succeeds unchanged.
    ///
    /// # Errors
    /// `owner_not_local`, `owner_active`, `not_owner`, or the workspace's
    /// lifecycle refusal; a refused archive changes nothing.
    pub async fn archive(
        &self,
        host: &dyn OwnerHost,
        target: &WorkspaceTarget,
    ) -> Result<WorktreeSummary, WorktreeOpError> {
        self.archive_announced(host, target, None)
            .await
            .map(|outcome| outcome.summary)
    }

    /// [`Self::archive`], additionally returning the owner-stream announcement
    /// (`issuer` is the session that issued the command and its record). Used
    /// by the native command to hold its response for the update.
    ///
    /// # Errors
    /// Same as [`Self::archive`].
    pub async fn archive_announced(
        &self,
        host: &dyn OwnerHost,
        target: &WorkspaceTarget,
        issuer: Option<Issuer<'_>>,
    ) -> Result<ArchiveOutcome, WorktreeOpError> {
        self.archive_after_merge(host, target, issuer, None).await
    }

    /// [`Self::archive_announced`] whose announcement also states the merge
    /// that preceded the archive.
    async fn archive_after_merge(
        &self,
        host: &dyn OwnerHost,
        target: &WorkspaceTarget,
        issuer: Option<Issuer<'_>>,
        merged: Option<ArchiveMerge>,
    ) -> Result<ArchiveOutcome, WorktreeOpError> {
        let record = self.resolve(target).await?;
        let unchanged = |record: &WorkspaceRecord| ArchiveOutcome {
            summary: WorktreeSummary::from(record),
            announcement: None,
        };
        if record.lifecycle == WorkspaceLifecycle::Archived {
            return Ok(unchanged(&record));
        }
        let (record, lease) = self.quiesce(host, record).await?;
        if record.lifecycle == WorkspaceLifecycle::Archived {
            return Ok(unchanged(&record));
        }
        let archived = self.service.manager().archive_held(&record, &lease).await?;
        drop(lease);
        let announcement = self
            .announce_archive(host, &archived, issuer, None, merged)
            .await;
        Ok(ArchiveOutcome {
            summary: WorktreeSummary::from(&archived),
            announcement,
        })
    }

    /// Announce an archive on the owner's stream. The record is passed on
    /// only when the owner is the issuing session: then the announcement is
    /// the command's reply. When the owner is another session its
    /// announcement states the archive without the record, and the issuer is
    /// answered separately.
    async fn announce_archive(
        &self,
        host: &dyn OwnerHost,
        archived: &WorkspaceRecord,
        issuer: Option<Issuer<'_>>,
        removal: Option<ArchiveRemoval>,
        merged: Option<ArchiveMerge>,
    ) -> Option<Announcement> {
        let owner = archived.ownership.owner_session_id.as_deref()?;
        let slash_command = issuer
            .filter(|issuer| issuer.session_id == owner)
            .and_then(|issuer| issuer.slash_command);
        let seq = host
            .announce_archived(
                owner,
                archived.id.as_str(),
                issuer.map(|issuer| issuer.session_id),
                slash_command,
                removal,
                merged,
            )
            .await?;
        Some(Announcement {
            session_id: owner.to_owned(),
            seq,
        })
    }

    /// Merge a worktree into its source checkout as one squashed commit on
    /// that checkout's current branch, containing exactly the
    /// baseline-relative delta of the merged version.
    ///
    /// By default the worktree's working state is published first (owner
    /// idle, `Ready` workspaces only) and that result is merged; with
    /// `options.commit` the named retained result, or a commit on the
    /// worktree branch after its baseline, is merged without a snapshot. The
    /// integration is the one delegate acceptance uses, so local state,
    /// conflicts, hooks and crash recovery behave identically.
    ///
    /// # Errors
    /// Lifecycle refusals (`workspace_archived`, `workspace_not_ready`),
    /// `owner_active`, `source_active`, `commit_not_on_workspace_branch`,
    /// `ambiguous_result_commit`, `source_missing`, and every integration
    /// refusal (`touches_local_changes`, `baseline_local_edits`,
    /// `merge_conflict`, `commit_rejected`, ...) with its paths; the source
    /// checkout is unchanged by any of them. A failed follow-up is *not* an
    /// error: it is reported in the response.
    pub async fn merge(
        &self,
        host: &dyn OwnerHost,
        target: &WorkspaceTarget,
        options: MergeOptions,
    ) -> Result<WorktreeMergeResponse, WorktreeOpError> {
        self.merge_announced(host, target, options, None)
            .await
            .map(|outcome| outcome.response)
    }

    /// [`Self::merge`], additionally returning the owner-stream announcement
    /// made when the follow-up archived the workspace (`issuer` is the session
    /// that issued the command and its record).
    ///
    /// # Errors
    /// Same as [`Self::merge`].
    pub async fn merge_announced(
        &self,
        host: &dyn OwnerHost,
        target: &WorkspaceTarget,
        options: MergeOptions,
        issuer: Option<Issuer<'_>>,
    ) -> Result<MergeOutcome, WorktreeOpError> {
        use crate::worktree::IntegrationOutcome;

        let MergeOptions {
            commit,
            follow_up,
            keep_commits,
        } = options;
        let record = self.resolve(target).await?;
        Self::ensure_mergeable(&record, commit.is_some())?;

        // The source session must not be mid-turn. Built-in write tools take
        // the checkout gate (a managed or checkout-keyed one) and so serialize
        // with the integration below, but shell and MCP tools do not. Checked
        // before anything is published so a refusal leaves no trace.
        //
        // This is a point-in-time check, not a reservation: nothing holds off
        // a turn that starts after it returns, so a shell/MCP write from such
        // a turn can still overlap the integration. The index lock and the
        // local-state checks in the integration are the remaining protection.
        let parent = record.ownership.parent_session_id.clone();
        let mut source_cwd = None;
        if let Some(parent) = parent.as_deref()
            && host.is_local(parent).await.unwrap_or(false)
        {
            host.ensure_idle(parent).await.map_err(|err| {
                if err.code() == "owner_active" {
                    WorktreeOpError::rejected(
                        "source_active",
                        format!(
                            "source session {parent} has a running turn or queued input; merge \
                             again when it is idle"
                        ),
                    )
                } else {
                    err
                }
            })?;
            source_cwd = host.session_cwd(parent).await?;
        }

        // Version selection.
        let (provenance, published) = match commit.as_deref() {
            Some(rev) => (self.select_commit(&record, rev).await?, false),
            None => {
                // A tool write mid-turn would land in a half-finished snapshot.
                // Point-in-time as well: capture itself runs under the
                // checkout gate and validates the tree before and after.
                if let Some(owner) = record.ownership.owner_session_id.as_deref() {
                    if !host.is_local(owner).await? {
                        return Err(WorktreeOpError::rejected(
                            "owner_not_local",
                            format!("owner session {owner} is not hosted on this node"),
                        ));
                    }
                    host.ensure_idle(owner).await?;
                }
                (self.publish_snapshot(&record).await?, true)
            }
        };
        let result_commit = provenance.result_commit.clone().ok_or_else(|| {
            WorktreeOpError::Internal("the merged result has no commit".to_string())
        })?;
        let ignored_files = if published {
            self.service
                .manager()
                .status(&record)
                .await
                .map(|status| status.ignored)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let entry = self.result_entry(&record, &provenance).await;

        let integrated = self
            .service
            .merge_workspace(&crate::worktree::MergeRequest {
                record: &record,
                result_commit: &result_commit,
                source_session_cwd: source_cwd,
                history: if keep_commits {
                    crate::worktree::History::Commits
                } else {
                    crate::worktree::History::Squash
                },
            })
            .await?;
        let mut kept = Vec::new();
        let (outcome, merged_commit, branch, changed_paths) = match integrated {
            IntegrationOutcome::Integrated(done) => {
                if keep_commits {
                    kept = done.commits;
                }
                (
                    "merged",
                    Some(done.commit),
                    Some(done.branch),
                    done.changed_paths
                        .into_iter()
                        .map(|changed| WorktreeChangedPath {
                            path: changed.path,
                            kind: changed.kind.to_string(),
                        })
                        .collect(),
                )
            }
            IntegrationOutcome::AlreadyIntegrated { commit } => (
                "already_merged",
                Some(commit),
                None,
                entry.changed_paths.clone(),
            ),
            IntegrationOutcome::NoChanges => ("no_changes", None, None, Vec::new()),
            IntegrationOutcome::Conflicted { paths } => {
                return Err(WorktreeOpError::Refused {
                    code: "merge_conflict".to_owned(),
                    message: format!(
                        "the worktree's changes conflict with the source branch in {} path(s); \
                         nothing was changed",
                        paths.len()
                    ),
                    paths,
                });
            }
            IntegrationOutcome::Refused(refusal) => return Err(WorktreeOpError::refused(refusal)),
        };

        // The source contains the result now: run the requested follow-up.
        // Its failure never undoes or hides the merge.
        let mut announcement = None;
        let follow_up = match follow_up {
            Some(step) => {
                let merged = ArchiveMerge {
                    outcome: outcome.to_owned(),
                    commit: merged_commit.clone(),
                    branch: branch.clone(),
                };
                let (done, announced) = self
                    .run_follow_up(host, &record, step, issuer, merged)
                    .await;
                announcement = announced;
                Some(done)
            }
            None => None,
        };
        // Collect the other integrated worktrees (DEV-17); failure is reported.
        let id = Some(record.id.as_str());
        let collection = self
            .collect_after_integration(host, &record.repository.common_dir, id)
            .await;

        Ok(MergeOutcome {
            response: WorktreeMergeResponse {
                workspace_id: record.id.to_string(),
                workspace_branch: record.branch.as_str().to_string(),
                outcome: outcome.to_owned(),
                commit: merged_commit,
                commits: kept,
                branch,
                changed_paths,
                result: entry,
                published,
                ignored_files,
                follow_up,
                collection,
            },
            announcement,
        })
    }

    /// A workspace can be merged while `Ready`, or while `Archived` when an
    /// explicit version is named (its live state is retired).
    fn ensure_mergeable(
        record: &WorkspaceRecord,
        explicit_version: bool,
    ) -> Result<(), WorktreeOpError> {
        match record.lifecycle {
            WorkspaceLifecycle::Ready => Ok(()),
            WorkspaceLifecycle::Archived if explicit_version => Ok(()),
            WorkspaceLifecycle::Archived => Err(WorktreeOpError::rejected(
                "workspace_archived",
                format!(
                    "workspace {} is archived and its working state is retired; name a \
                     published result or a branch commit with --commit",
                    record.id
                ),
            )),
            other => Err(WorktreeOpError::rejected(
                "workspace_not_ready",
                format!("workspace {} is {other}", record.id),
            )),
        }
    }

    /// Resolve `rev` to a retained result of the workspace: an existing one
    /// (full id or at least 7 hex digits), else a commit on the worktree
    /// branch strictly after its baseline, which is retained like a
    /// published result.
    async fn select_commit(
        &self,
        record: &WorkspaceRecord,
        rev: &str,
    ) -> Result<ResultProvenance, WorktreeOpError> {
        use crate::worktree::integrate::Stop;

        match self.service.match_result(record, rev).await {
            Ok(Some(commit)) => {
                let results = self.service.registry().list_results(&record.id).await?;
                return results
                    .into_iter()
                    .find(|r| r.result_commit.as_deref() == Some(commit.as_str()))
                    .ok_or_else(|| {
                        WorktreeOpError::Internal(format!("result {commit} vanished while merging"))
                    });
            }
            Ok(None) => {}
            Err(Stop::Refused(refusal)) => return Err(WorktreeOpError::refused(refusal)),
            Err(Stop::Failed(err)) => return Err(err.into()),
        }

        let not_on_branch = || {
            WorktreeOpError::rejected(
                "commit_not_on_workspace_branch",
                format!(
                    "{rev} is neither a retained result of workspace {} nor a commit on branch \
                     {} after its baseline",
                    record.id,
                    record.branch.as_str()
                ),
            )
        };
        let Some(baseline) = record.baseline.as_ref() else {
            return Err(WorktreeOpError::rejected(
                "no_baseline",
                "the workspace has no recorded baseline",
            ));
        };
        let common_dir = &record.repository.common_dir;
        let git = self.service.ops();
        let Some(resolved) = git.resolve_commit(common_dir, rev).await? else {
            return Err(not_on_branch());
        };
        let Some(tip) = git.branch_tip(common_dir, &record.branch).await? else {
            return Err(not_on_branch());
        };
        if resolved == baseline.baseline_commit
            || !git
                .is_ancestor(common_dir, &baseline.baseline_commit, &resolved)
                .await?
            || !git.is_ancestor(common_dir, &resolved, &tip).await?
        {
            return Err(not_on_branch());
        }
        Ok(self
            .service
            .retain_result(
                record,
                &resolved,
                &tip,
                Some(ResultVerificationStatus::Skipped),
            )
            .await?)
    }

    /// Retire the worktree of `delegation_id` after `commit` integrated its
    /// result, or, without a commit, after the branch turned out to hold the
    /// whole result, as the service's `after_accept` configures.
    ///
    /// Same path as the `--archive` / `--remove` step of a merge: the idle
    /// owner session is unloaded first, the archive is announced on its
    /// stream, and removal keeps anything no result preserves. Retirement
    /// never fails the acceptance: a refusal (for example `owner_active`)
    /// leaves the worktree in place and the outcome says why. A worktree
    /// already retired as configured (a repeated acceptance) is left alone.
    pub async fn retire_accepted(
        &self,
        host: &dyn OwnerHost,
        delegation_id: &str,
        commit: Option<&str>,
        by_session: Option<&str>,
    ) -> RetireOutcome {
        use querymt_agent_core::config::workspace::AfterAccept;
        let step = match self.service.after_accept() {
            AfterAccept::Keep => return RetireOutcome::Kept,
            AfterAccept::Archive => FollowUp::Archive,
            AfterAccept::Remove => FollowUp::Remove,
        };
        let record = match self
            .service
            .registry()
            .get_workspace_by_delegation(delegation_id)
            .await
        {
            Ok(Some(record)) => record,
            Ok(None) => {
                return RetireOutcome::Refused {
                    archived: false,
                    reason: format!("delegation {delegation_id} has no worktree"),
                };
            }
            Err(err) => {
                return RetireOutcome::Refused {
                    archived: false,
                    reason: err.to_string(),
                };
            }
        };
        // An archived worktree still needs removal under `remove`: an earlier
        // removal may have been refused and can succeed now.
        let done_already = match step {
            FollowUp::Archive => record.lifecycle.is_retired(),
            FollowUp::Remove => record.lifecycle == WorkspaceLifecycle::Removed,
        };
        if done_already {
            return RetireOutcome::AlreadyRetired;
        }
        let merged = ArchiveMerge {
            outcome: if commit.is_some() {
                "merged"
            } else {
                "no_changes"
            }
            .to_owned(),
            commit: commit.map(str::to_owned),
            branch: None,
        };
        // An acceptance is not a command the session typed: no record.
        let issuer = by_session.map(Issuer::unrecorded);
        let (done, _announcement) = self
            .run_follow_up(host, &record, step, issuer, merged)
            .await;
        match (done.error, done.removal) {
            (Some(error), _) => RetireOutcome::Refused {
                archived: done.archived,
                reason: error.message,
            },
            (None, Some(removal)) => RetireOutcome::Removed(removal),
            (None, None) => RetireOutcome::Archived,
        }
    }

    /// The `--archive` / `--remove` step of a merge.
    async fn run_follow_up(
        &self,
        host: &dyn OwnerHost,
        record: &WorkspaceRecord,
        step: FollowUp,
        issuer: Option<Issuer<'_>>,
        merged: ArchiveMerge,
    ) -> (FollowUpOutcome, Option<Announcement>) {
        self.follow_up_guarded(host, record, step, issuer, merged, RemovalGuard::None)
            .await
    }

    /// The archive and removal of a workspace that collection (`gc`) found
    /// integrated (`latest_result`, the latest retained result it checked)
    /// or untouched (`None`): [`Self::run_follow_up`]'s removal, which first
    /// checks again under the exclusive lease that the verdict still holds
    /// and otherwise refuses with `not_integrated`, changing nothing.
    pub(crate) async fn collect_follow_up(
        &self,
        host: &dyn OwnerHost,
        record: &WorkspaceRecord,
        merged: ArchiveMerge,
        latest_result: Option<String>,
    ) -> FollowUpOutcome {
        self.follow_up_guarded(
            host,
            record,
            FollowUp::Remove,
            None,
            merged,
            RemovalGuard::Collected { latest_result },
        )
        .await
        .0
    }

    async fn follow_up_guarded(
        &self,
        host: &dyn OwnerHost,
        record: &WorkspaceRecord,
        step: FollowUp,
        issuer: Option<Issuer<'_>>,
        merged: ArchiveMerge,
        guard: RemovalGuard,
    ) -> (FollowUpOutcome, Option<Announcement>) {
        let target = WorkspaceTarget::Workspace(record.id.to_string());
        let failure = |err: &WorktreeOpError| WorktreeFollowUpError {
            code: err.code().to_owned(),
            message: err.to_string(),
            paths: err
                .error_data()
                .get("paths")
                .and_then(|paths| serde_json::from_value(paths.clone()).ok())
                .unwrap_or_default(),
        };
        match step {
            FollowUp::Archive => match self
                .archive_after_merge(host, &target, issuer, Some(merged))
                .await
            {
                Ok(done) => (
                    FollowUpOutcome {
                        archived: true,
                        removed: false,
                        removal: None,
                        error: None,
                    },
                    done.announcement,
                ),
                Err(err) => (
                    FollowUpOutcome {
                        archived: false,
                        removed: false,
                        removal: None,
                        error: Some(failure(&err)),
                    },
                    None,
                ),
            },
            FollowUp::Remove => {
                let outcome = self
                    .remove_after_merge(host, &target, true, issuer, Some(merged), guard)
                    .await;
                let done = match outcome.result {
                    Ok(removal) => FollowUpOutcome {
                        archived: true,
                        removed: true,
                        removal: Some(removal),
                        error: None,
                    },
                    Err(err) => {
                        // A refused removal after the archive leaves the
                        // workspace archived.
                        let archived = match &err {
                            WorktreeOpError::RemovalRefused { archived, .. } => *archived,
                            _ => false,
                        } || self
                            .lookup(record.id.as_str())
                            .await
                            .is_ok_and(|now| now.lifecycle.is_retired());
                        FollowUpOutcome {
                            archived,
                            removed: false,
                            removal: None,
                            error: Some(failure(&err)),
                        }
                    }
                };
                (done, outcome.announcement)
            }
        }
    }

    /// Conservative removal. Refuses active ownership or any content that
    /// would be lost, and reports exactly which refs remain.
    ///
    /// With `archive`, an owned workspace is archived first (same quiesce path
    /// as [`Self::archive`]); a removal refused afterwards leaves the
    /// workspace archived and says so.
    ///
    /// # Errors
    /// `workspace_not_archived`, `unpreserved_content`, `unpreserved_commits`,
    /// `owner_active` and the archive refusals; nothing is force-deleted.
    pub async fn remove(
        &self,
        host: &dyn OwnerHost,
        target: &WorkspaceTarget,
        archive: bool,
    ) -> Result<WorktreeRemoveResponse, WorktreeOpError> {
        self.remove_announced(host, target, archive, None)
            .await
            .result
    }

    /// [`Self::remove`], additionally returning the archive announcement made
    /// by `archive`, if any. The announcement is recorded after the removal
    /// attempt and states its outcome, so it is returned on success and on a
    /// refusal that followed the archive alike.
    pub async fn remove_announced(
        &self,
        host: &dyn OwnerHost,
        target: &WorkspaceTarget,
        archive: bool,
        issuer: Option<Issuer<'_>>,
    ) -> RemoveOutcome {
        self.remove_after_merge(host, target, archive, issuer, None, RemovalGuard::None)
            .await
    }

    /// [`Self::remove_announced`] whose archive announcement also states the
    /// merge that preceded it.
    async fn remove_after_merge(
        &self,
        host: &dyn OwnerHost,
        target: &WorkspaceTarget,
        archive: bool,
        issuer: Option<Issuer<'_>>,
        merged: Option<ArchiveMerge>,
        guard: RemovalGuard,
    ) -> RemoveOutcome {
        let mut announcement = None;
        let result = self
            .remove_inner(
                host,
                target,
                archive,
                issuer,
                merged,
                guard,
                &mut announcement,
            )
            .await;
        RemoveOutcome {
            result,
            announcement,
        }
    }

    /// [`Self::remove`] with `archive`, of a `Ready` workspace that must be
    /// owned by `expected_owner` (`None`: by nobody) and hold nothing: it is
    /// checked out at its recorded baseline commit, and has no uncommitted,
    /// untracked or ignored file.
    ///
    /// The owner is checked before it is stopped, and the content after, under
    /// the exclusive activity lease and before anything changes: an owner that
    /// was still writing when a caller looked cannot have the workspace
    /// archived, and a workspace another session owns now is not touched.
    ///
    /// Removal's own requirements (registration, preserved content and
    /// commits) are checked on the same observation before the archive, so a
    /// workspace removal would refuse is never archived by this call.
    ///
    /// Everything before the workspace changes (reading its record, stopping
    /// the owner, taking the lease, inspecting the content) waits at most
    /// until `deadline`. Once the workspace starts to change (archive,
    /// removal) the operation runs to its end, so the deadline never leaves it
    /// half done.
    ///
    /// # Errors
    /// `not_owner` or `workspace_not_ready` before anything is stopped,
    /// `owner_active` when the deadline passed while waiting for the owner or
    /// the lease, `inspection_timeout` when it passed while the workspace was
    /// read, `workspace_changed` when the workspace holds anything or is off
    /// its managed branch (it is left as it was, `Ready` included), and the
    /// errors of [`Self::remove`].
    pub async fn remove_if_unchanged(
        &self,
        host: &dyn OwnerHost,
        target: &WorkspaceTarget,
        expected_owner: Option<&str>,
        deadline: tokio::time::Instant,
    ) -> Result<WorktreeRemoveResponse, WorktreeOpError> {
        let mut announcement = None;
        self.remove_inner(
            host,
            target,
            true,
            None,
            None,
            RemovalGuard::Unchanged {
                owner: expected_owner.map(str::to_owned),
                deadline,
            },
            &mut announcement,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "baseline debt; use a parameter struct"
    )]
    async fn remove_inner(
        &self,
        host: &dyn OwnerHost,
        target: &WorkspaceTarget,
        archive: bool,
        issuer: Option<Issuer<'_>>,
        merged: Option<ArchiveMerge>,
        guard: RemovalGuard,
        announcement_out: &mut Option<Announcement>,
    ) -> Result<WorktreeRemoveResponse, WorktreeOpError> {
        let Prepared {
            mut current,
            lease,
            needs_archive,
        } = match &guard {
            RemovalGuard::None | RemovalGuard::Collected { .. } => {
                let record = self.resolve(target).await?;
                let needs_archive = needs_archive(&record);
                if needs_archive && !archive {
                    return Err(not_archived(&record));
                }
                let (current, lease) = self
                    .acquire_for_removal(host, &record, needs_archive)
                    .await?;
                if let RemovalGuard::Collected { latest_result } = &guard {
                    self.ensure_collectable(&current, latest_result.as_deref())
                        .await?;
                }
                Prepared {
                    current,
                    lease,
                    needs_archive,
                }
            }
            RemovalGuard::Unchanged { owner, deadline } => {
                self.prepare_unchanged_removal(host, target, archive, owner.as_deref(), *deadline)
                    .await?
            }
        };
        let workspace_id = current.id.to_string();
        let refused = |archived: bool, source: WorktreeError| WorktreeOpError::RemovalRefused {
            workspace_id: workspace_id.clone(),
            archived,
            source: Box::new(source),
        };
        let mut archived = false;
        if needs_archive && current.lifecycle != WorkspaceLifecycle::Archived {
            current = self
                .service
                .manager()
                .archive_held(&current, &lease)
                .await?;
            archived = true;
        }
        let removed = self.service.manager().remove_held(&current, &lease).await;
        drop(lease);
        let result = removed
            .map(removal_response)
            .map_err(|source| refused(archived, source));
        // The owner's archived update is recorded after the removal attempt
        // and states its outcome.
        if archived {
            let removal = match &result {
                Ok(_) => ArchiveRemoval::Removed,
                Err(err) => ArchiveRemoval::Refused {
                    code: err.code().to_owned(),
                    message: match err {
                        WorktreeOpError::RemovalRefused { source, .. } => source.to_string(),
                        other => other.to_string(),
                    },
                },
            };
            *announcement_out = self
                .announce_archive(host, &current, issuer, Some(removal), merged)
                .await;
        }
        result
    }

    /// Stops the owner of `record` when it must be archived first, takes the
    /// exclusive activity lease, and returns the record as it is under it.
    async fn acquire_for_removal(
        &self,
        host: &dyn OwnerHost,
        record: &WorkspaceRecord,
        needs_archive: bool,
    ) -> Result<
        (
            WorkspaceRecord,
            crate::worktree::gate::CheckoutActivityLease,
        ),
        WorktreeOpError,
    > {
        if needs_archive {
            self.quiesce(host, record.clone()).await
        } else {
            let lease = self.acquire_exclusive_activity(record).await?;
            Ok((self.lookup(record.id.as_str()).await?, lease))
        }
    }

    /// Under the exclusive lease, before anything changes: the verdict of a
    /// collection still holds for `current` (see [`RemovalGuard::Collected`]).
    async fn ensure_collectable(
        &self,
        current: &WorkspaceRecord,
        latest_result: Option<&str>,
    ) -> Result<(), WorktreeOpError> {
        let results = self
            .service
            .registry()
            .list_results(&current.id)
            .await
            .map_err(WorktreeError::from)?;
        // Newest first, as collection read them.
        let latest_now = results.iter().find_map(|r| r.result_commit.as_deref());
        if latest_now != latest_result {
            return Err(WorktreeOpError::rejected(
                "not_integrated",
                format!(
                    "workspace {} retained a new result while it was being collected; it was \
                     left as it was",
                    current.id
                ),
            ));
        }
        if latest_result.is_none()
            && let Some(change) = self.service.manager().status(current).await?.change()
        {
            return Err(WorktreeOpError::rejected(
                "not_integrated",
                format!("no result was retained and the workspace {change}; it was left as it was"),
            ));
        }
        Ok(())
    }

    /// Everything [`Self::remove_if_unchanged`] does before the workspace
    /// changes, bounded as a whole by `deadline`: the record is read, the
    /// owner checked and stopped, the lease taken, the owner checked again,
    /// and the content and removal's own requirements read under the lease.
    /// None of it changes the workspace, so cutting it off leaves the
    /// workspace as it was; and a workspace that removal would refuse is
    /// refused here, before it is archived.
    async fn prepare_unchanged_removal(
        &self,
        host: &dyn OwnerHost,
        target: &WorkspaceTarget,
        archive: bool,
        owner: Option<&str>,
        deadline: tokio::time::Instant,
    ) -> Result<Prepared, WorktreeOpError> {
        use std::sync::atomic::{AtomicBool, Ordering};
        // Whether the deadline found the preparation waiting for the owner
        // or the lease (`owner_active`) rather than reading (`inspection_timeout`).
        let waiting_for_owner = AtomicBool::new(false);
        let prepare = async {
            let record = self.resolve(target).await?;
            // Before anything is stopped: this removal is of one attempt's
            // worktree, and a workspace that another session owns now (a
            // handoff since) is not that attempt's to remove.
            ensure_owned_and_ready(&record, owner)?;
            let needs_archive = needs_archive(&record);
            if needs_archive && !archive {
                return Err(not_archived(&record));
            }
            waiting_for_owner.store(true, Ordering::Relaxed);
            let (current, lease) = self
                .acquire_for_removal(host, &record, needs_archive)
                .await?;
            waiting_for_owner.store(false, Ordering::Relaxed);
            // The same again under the lease, on the record as it is now: an
            // owner bound or a lifecycle changed while the lease was awaited
            // is seen before anything changes.
            ensure_owned_and_ready(&current, owner)?;
            // Nothing can write in the checkout now: what is seen here is
            // what the removal would discard.
            let manager = self.service.manager();
            let status = manager.status(&current).await?;
            if let Some(change) = status.change() {
                return Err(WorktreeOpError::rejected(
                    "workspace_changed",
                    format!("workspace {} {change}; it is kept as it was", current.id),
                ));
            }
            // Removal's own requirements, on the same observation.
            manager
                .removal_preflight(&current, &status)
                .await
                .map_err(|source| WorktreeOpError::RemovalRefused {
                    workspace_id: current.id.to_string(),
                    archived: false,
                    source: Box::new(source),
                })?;
            Ok(Prepared {
                current,
                lease,
                needs_archive,
            })
        };
        match tokio::time::timeout_at(deadline, prepare).await {
            Ok(prepared) => prepared,
            Err(_) if waiting_for_owner.load(Ordering::Relaxed) => Err(WorktreeOpError::rejected(
                "owner_active",
                format!(
                    "workspace {} was still in use at the deadline",
                    target_label(target)
                ),
            )),
            Err(_) => Err(WorktreeOpError::rejected(
                "inspection_timeout",
                format!(
                    "workspace {} could not be inspected before the deadline; it is kept as it \
                     was",
                    target_label(target)
                ),
            )),
        }
    }

    async fn remove_record(
        &self,
        record: &WorkspaceRecord,
    ) -> Result<WorktreeRemoveResponse, WorktreeError> {
        self.service
            .manager()
            .remove(record)
            .await
            .map(removal_response)
    }

    /// Complete an interrupted provisioning or removal. Never launches an
    /// actor or binds a new owner.
    pub async fn recover(
        &self,
        workspace_id: &str,
    ) -> Result<WorktreeRecoverResponse, WorktreeOpError> {
        let record = self.lookup(workspace_id).await?;
        match record.lifecycle {
            WorkspaceLifecycle::Provisioning => {
                // Self-contained: administration and recovery-time capture use
                // the record's canonical common directory and recorded source.
                let recovered = self.service.allocator().recover(&record).await?;
                let baseline_source = match recovered.baseline_source {
                    BaselineSource::BoundBeforeInterruption => "bound-before-interruption",
                    BaselineSource::CapturedDuringRecovery => "captured-during-recovery",
                };
                Ok(WorktreeRecoverResponse::Provisioned {
                    summary: WorktreeSummary::from(&recovered.record),
                    baseline_source,
                })
            }
            WorkspaceLifecycle::Removing => Ok(WorktreeRecoverResponse::Removed(
                self.remove_record(&record).await?,
            )),
            _ => Err(WorktreeOpError::InvalidOptions(
                "workspace has no interrupted provisioning or removal to recover".into(),
            )),
        }
    }
}

/// A workspace ready for the changing part of a removal: the record as it is
/// under the exclusive activity lease, and whether it is archived first.
struct Prepared {
    current: WorkspaceRecord,
    lease: crate::worktree::gate::CheckoutActivityLease,
    needs_archive: bool,
}

/// Whether removing `record` archives it first: an owned workspace that is
/// not archived (or being removed) yet.
fn needs_archive(record: &WorkspaceRecord) -> bool {
    record.ownership.owner_session_id.is_some()
        && !matches!(
            record.lifecycle,
            WorkspaceLifecycle::Archived | WorkspaceLifecycle::Removing
        )
}

/// The refusal of a removal that may not archive an owned workspace.
fn not_archived(record: &WorkspaceRecord) -> WorktreeOpError {
    WorktreeOpError::RemovalRefused {
        workspace_id: record.id.to_string(),
        archived: false,
        source: Box::new(WorktreeError::WorkspaceNotArchived {
            workspace_id: record.id.to_string(),
            owner: record
                .ownership
                .owner_session_id
                .clone()
                .unwrap_or_default(),
        }),
    }
}

/// How a message names the workspace `target` resolves to.
fn target_label(target: &WorkspaceTarget) -> String {
    match target {
        WorkspaceTarget::Workspace(id) => id.clone(),
        WorkspaceTarget::Session(id) => format!("of session {id}"),
    }
}

/// The precondition of [`WorktreeOps::remove_if_unchanged`] on a workspace
/// record: `Ready` and owned by exactly `owner` (`None`: by nobody).
fn ensure_owned_and_ready(
    record: &WorkspaceRecord,
    owner: Option<&str>,
) -> Result<(), WorktreeOpError> {
    if record.ownership.owner_session_id.as_deref() != owner {
        return Err(WorktreeOpError::rejected(
            "not_owner",
            format!(
                "workspace {} is not owned by the session this removal is for",
                record.id
            ),
        ));
    }
    if record.lifecycle != WorkspaceLifecycle::Ready {
        return Err(WorktreeOpError::rejected(
            "workspace_not_ready",
            format!("workspace {} is {}", record.id, record.lifecycle),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "ops_merge_tests.rs"]
mod merge_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Review F8: a lost transfer race and a non-ready workspace map to the
    /// documented handoff codes.
    #[test]
    fn handoff_transfer_failures_use_documented_codes() {
        use crate::session::error::SessionError;
        let race = handoff_transfer_error(SessionError::WorkspaceAlreadyOwned {
            workspace: "ws".into(),
            owner: "other".into(),
        });
        assert_eq!(race.code(), "not_owner");
        let stale = handoff_transfer_error(SessionError::InvalidOperation(
            "workspace ws is removing and cannot change owner".into(),
        ));
        assert_eq!(stale.code(), "workspace_not_ready");
    }

    #[test]
    fn refused_error_data_carries_paths() {
        use crate::worktree::integrate::Refusal;
        let with_paths = WorktreeOpError::refused(
            Refusal::new("touches_local_changes", "local edits")
                .with_paths(vec!["a.txt".into(), "b/c.txt".into()]),
        );
        assert_eq!(with_paths.code(), "touches_local_changes");
        let data = with_paths.error_data();
        assert_eq!(data["code"], "touches_local_changes");
        assert_eq!(data["message"], "local edits: a.txt, b/c.txt");
        assert_eq!(with_paths.to_string(), "local edits: a.txt, b/c.txt");
        assert_eq!(data["paths"], serde_json::json!(["a.txt", "b/c.txt"]));

        let many = WorktreeOpError::refused(
            Refusal::new("touches_local_changes", "local edits")
                .with_paths((0..12).map(|i| format!("f{i}")).collect()),
        );
        assert!(many.to_string().ends_with("f9 and 2 more"), "{many}");
        assert_eq!(many.error_data()["paths"].as_array().unwrap().len(), 12);

        let without = WorktreeOpError::refused(Refusal::new("source_missing", "gone"));
        assert_eq!(without.code(), "source_missing");
        assert!(without.error_data().get("paths").is_none());
    }

    #[test]
    fn error_codes_are_stable() {
        assert_eq!(
            WorktreeOpError::ServiceUnavailable.code(),
            "workspace_service_unavailable"
        );
        assert_eq!(
            WorktreeOpError::InvalidOptions(String::new()).code(),
            "invalid_options"
        );
        assert_eq!(
            WorktreeOpError::UnknownWorkspace("w".into()).code(),
            "workspace_not_found"
        );
        let refused = WorktreeOpError::RemovalRefused {
            workspace_id: "w".into(),
            archived: false,
            source: Box::new(WorktreeError::InvalidOperation("dirty".into())),
        };
        assert_eq!(refused.code(), "removal_refused");
        assert!(refused.to_string().contains("dirty"));
        let typed = WorktreeOpError::RemovalRefused {
            workspace_id: "w".into(),
            archived: true,
            source: Box::new(WorktreeError::UnpreservedCommits {
                workspace_id: "w".into(),
                commits: crate::worktree::PathSample::new(&["abc".to_string()]),
            }),
        };
        assert_eq!(typed.code(), "unpreserved_commits");
        assert_eq!(typed.error_data()["archived"], true);
        assert!(typed.to_string().contains("archived but not removed"));
        for (err, code) in [
            (WorktreeError::OwnerActive("x".into()), "owner_active"),
            (
                WorktreeError::WorkspaceNotArchived {
                    workspace_id: "w".into(),
                    owner: "s".into(),
                },
                "workspace_not_archived",
            ),
            (
                WorktreeError::WorkspaceArchived {
                    workspace_id: "w".into(),
                },
                "workspace_archived",
            ),
        ] {
            assert_eq!(err.code(), code);
        }
        assert_eq!(
            WorktreeOpError::from(WorktreeError::NotGitRepository { path: "/x".into() }).code(),
            "isolation_unsupported_layout"
        );
        assert_eq!(
            WorktreeOpError::from(WorktreeError::SessionCwdConflict {
                session_id: "s".into(),
                workspace_id: "w".into(),
                bound: "/a".into(),
                requested: "/b".into(),
            })
            .code(),
            "conflicting_cwd"
        );
        assert_eq!(
            WorktreeOpError::from(crate::session::error::SessionError::WorkspaceAlreadyOwned {
                workspace: "w".into(),
                owner: "s".into(),
            })
            .code(),
            "owner_conflict"
        );
    }

    #[test]
    fn target_requires_exactly_one_identifier() {
        assert_eq!(
            WorkspaceTarget::from_parts(Some("w".into()), None).unwrap(),
            WorkspaceTarget::Workspace("w".into())
        );
        assert_eq!(
            WorkspaceTarget::from_parts(None, Some("s".into())).unwrap(),
            WorkspaceTarget::Session("s".into())
        );
        for (w, s) in [(Some("w".to_string()), Some("s".to_string())), (None, None)] {
            let err = WorkspaceTarget::from_parts(w, s).unwrap_err();
            assert_eq!(err.code(), "invalid_options");
        }
    }

    #[test]
    fn create_request_distinguishes_unset_from_explicit_false() {
        let unset: WorktreeCreateRequest = serde_json::from_str(r#"{"cwd":"/r"}"#).unwrap();
        assert_eq!(unset.include_local_changes, None);
        let off: WorktreeCreateRequest =
            serde_json::from_str(r#"{"cwd":"/r","include_local_changes":false}"#).unwrap();
        assert_eq!(off.include_local_changes, Some(false));
        let aliased: WorktreeCreateRequest =
            serde_json::from_str(r#"{"cwd":"/r","baseRef":"v1"}"#).unwrap();
        assert_eq!(aliased.base_ref.as_deref(), Some("v1"));
    }
}
