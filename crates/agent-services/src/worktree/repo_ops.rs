//! Typed repository operations for worktree administration and capture.
//!
//! This is the native replacement for the former argv/stdout-shaped
//! [`GitRunner`](crate::worktree::git) boundary: every built-in repository
//! operation is a named, typed method implemented directly against `gix`
//! primitives (references, worktrees, index, objects). No production path
//! in this module spawns a Git executable, and no caller parses command
//! output.
//!
//! All methods are async but every blocking gix call runs on the blocking
//! thread pool via [`tokio::task::spawn_blocking`], never on an async
//! executor thread.
//!
//! Tests never fabricate command output: fault injection happens at the
//! operation level through [`FaultInjectingRepoOps`].

use crate::worktree::domain::{ChangeKind, ChangedPath, ManagedBranch};
use crate::worktree::error::{WorktreeError, WorktreeResult};
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gix::bstr::ByteSlice;
use gix::objs::tree::EntryKind;
use gix::refs::Target;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};

use crate::worktree::capture_scan::{
    ConversionDetector, blob_size_matches, changed_during_capture, disk_kind, hash_file_stream,
    index_kind, mark_uptodate, open_real_index, read_err, reuse_predicate,
    walk_untracked_and_ignored,
};

/// A linked-worktree registration observed in the shared repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredWorktree {
    /// Canonical checkout root (working-tree path).
    pub path: PathBuf,
    /// Attached branch short name (`foo` for `refs/heads/foo`), or `None`
    /// when the checkout is detached.
    pub branch: Option<String>,
    /// Whether this registration is the repository's main checkout.
    pub is_main: bool,
}

/// How `remove_worktree` treats uncommitted files in the checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveCheckout {
    /// Refuse a dirty checkout.
    RefuseDirty,
    /// Delete uncommitted files too. Only valid after the caller proved a
    /// retained ref preserves exactly the checkout's working state.
    DiscardPreserved,
}

/// Live working-tree state of one checkout.
///
/// Typed replacement for `status --porcelain` parsing: the lists hold
/// checkout-relative paths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckoutStatus {
    /// Tracked files whose contents or staging differ from HEAD.
    pub uncommitted: Vec<String>,
    /// Untracked, non-ignored files.
    pub untracked: Vec<String>,
    /// Ignored (untracked) files.
    pub ignored: Vec<String>,
}

/// Result of a working-state capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedWorkingState {
    /// Full object id of the source HEAD at capture time.
    pub source_head: String,
    /// Tree object id of the captured working state.
    pub tree: String,
    /// Baseline commit id (the source HEAD when the tree matched it).
    pub commit: String,
    /// Whether a private commit object was created (`false` means HEAD was
    /// reused because the working tree matched it).
    pub created_commit: bool,
    /// Ignored untracked paths observed during capture (disclosure only).
    pub ignored_files: Vec<String>,
}

/// Typed repository operations (native gix implementation; no Git executable).
#[async_trait]
pub trait RepositoryOps: Send + Sync {
    /// Resolve a revision expression (e.g. `HEAD`, `HEAD^{commit}`, a ref
    /// name) to a full commit object id; `None` when it does not resolve.
    ///
    /// `common_dir` is the repository administration handle: the canonical
    /// Git common directory shared by every checkout of the project. It is
    /// never a working directory guessed from a checkout (see
    /// [`crate::worktree::identity`]).
    async fn resolve_commit(&self, common_dir: &Path, expr: &str)
    -> WorktreeResult<Option<String>>;

    /// Full object id at the branch tip, or `None` when the branch is absent.
    async fn branch_tip(
        &self,
        common_dir: &Path,
        branch: &ManagedBranch,
    ) -> WorktreeResult<Option<String>>;

    /// Create a local branch at `target` (commit id). Fails when the branch
    /// already exists.
    async fn create_branch(
        &self,
        common_dir: &Path,
        branch: &ManagedBranch,
        target: &str,
    ) -> WorktreeResult<()>;

    /// Delete a local branch unconditionally (safety policy lives in the
    /// lifecycle layer; conditional deletion is a later remediation).
    async fn delete_branch(&self, common_dir: &Path, branch: &ManagedBranch) -> WorktreeResult<()>;

    /// Delete a local branch only while it still points at
    /// `expected_target` (an expected-target reference transaction).
    ///
    /// Returns `Ok(true)` when the branch was deleted, including when it had
    /// already been deleted concurrently. Returns `Ok(false)` when an
    /// external writer moved the branch between observation and deletion —
    /// the branch and its new history are retained and the caller must
    /// disclose the race. The branch is never deleted unconditionally.
    async fn delete_branch_if_unchanged(
        &self,
        common_dir: &Path,
        branch: &ManagedBranch,
        expected_target: &str,
    ) -> WorktreeResult<bool>;

    /// Create or move a ref to `commit` (plain `update-ref` semantics).
    async fn set_ref(&self, common_dir: &Path, ref_name: &str, commit: &str) -> WorktreeResult<()>;

    /// Create a ref only when it does not already exist.
    async fn create_ref_if_absent(
        &self,
        common_dir: &Path,
        ref_name: &str,
        commit: &str,
    ) -> WorktreeResult<()>;

    /// Linked worktrees registered in the repository, including a main
    /// checkout that has a working tree. The main registration of a bare
    /// common repository has no working tree and is not a usable checkout;
    /// it is skipped rather than reported.
    async fn list_worktrees(&self, common_dir: &Path) -> WorktreeResult<Vec<RegisteredWorktree>>;

    /// Create a linked worktree at `path` checking out `branch`.
    async fn add_worktree(
        &self,
        common_dir: &Path,
        path: &Path,
        branch: &ManagedBranch,
    ) -> WorktreeResult<()>;

    /// Remove a linked worktree (checkout directory plus registration
    /// metadata). `RemoveCheckout::RefuseDirty` refuses dirty checkouts;
    /// `RemoveCheckout::DiscardPreserved` deletes uncommitted files too and
    /// is only selected after the lifecycle layer proved a retained result
    /// ref preserves exactly that working state. Locked worktrees are kept
    /// in both modes.
    async fn remove_worktree(
        &self,
        common_dir: &Path,
        path: &Path,
        mode: RemoveCheckout,
    ) -> WorktreeResult<()>;

    /// Tree id of a commit (peeled), or `None` when the commit is missing
    /// or unreadable.
    async fn commit_tree(&self, common_dir: &Path, commit: &str) -> Option<String>;

    /// Prune the registration metadata of `checkout`, whose directory no
    /// longer exists. Ok when Git has no registration of it afterwards; an
    /// error when Git keeps one (it is locked, or the checkout is there).
    async fn prune_worktrees(&self, common_dir: &Path, checkout: &Path) -> WorktreeResult<()>;

    /// Whether Git holds a locked registration of `checkout` (`git worktree
    /// lock`), which neither a removal nor a prune takes away. The checkout
    /// itself may be missing.
    async fn registration_locked(&self, common_dir: &Path, checkout: &Path)
    -> WorktreeResult<bool>;

    /// Working-tree state (uncommitted/untracked/ignored) for a checkout.
    async fn checkout_status(&self, checkout: &Path) -> WorktreeResult<CheckoutStatus>;

    /// HEAD commit of a checkout; `None` when HEAD is unborn.
    async fn head_commit(&self, checkout: &Path) -> WorktreeResult<Option<String>>;

    /// Attached branch (short name) of a checkout; `None` when detached.
    async fn current_branch(&self, checkout: &Path) -> WorktreeResult<Option<String>>;

    /// Count of commits reachable from `tip` but not `base`.
    async fn commits_between_count(
        &self,
        common_dir: &Path,
        base: &str,
        tip: &str,
    ) -> WorktreeResult<usize>;

    /// Commits reachable from `tip` but not `base`, newest first.
    async fn commits_between(
        &self,
        common_dir: &Path,
        base: &str,
        tip: &str,
    ) -> WorktreeResult<Vec<String>>;

    /// Whether `ancestor` is reachable from `descendant`.
    async fn is_ancestor(
        &self,
        common_dir: &Path,
        ancestor: &str,
        descendant: &str,
    ) -> WorktreeResult<bool>;

    /// Paths changed between two immutable commits (or trees), sorted by
    /// path, with their change kinds. Operates purely on repository objects
    /// through the canonical common directory — live working-tree state is
    /// never consulted, so results stay stable across later edits.
    async fn changed_paths_between(
        &self,
        common_dir: &Path,
        base: &str,
        tip: &str,
    ) -> WorktreeResult<Vec<ChangedPath>>;

    // -- working-state capture primitives (private index/tree/commit) ----

    /// Captured source HEAD and tree; reuses HEAD when the working state is
    /// identical to it. `ignored_files` lists ignored untracked paths for
    /// disclosure.
    async fn capture_working_state(
        &self,
        checkout: &Path,
        commit_message: &str,
    ) -> WorktreeResult<CapturedWorkingState>;

    /// Like [`capture_working_state`](Self::capture_working_state), also
    /// returning what the capture did. The default delegates and reports
    /// zero counters, so implementors that do not measure keep working.
    async fn capture_working_state_with_stats(
        &self,
        checkout: &Path,
        commit_message: &str,
    ) -> WorktreeResult<(CapturedWorkingState, CaptureStats)> {
        let state = self.capture_working_state(checkout, commit_message).await?;
        Ok((state, CaptureStats::default()))
    }

    /// Deterministic manifest of the real index entries (path, stage, mode,
    /// object id) for before/after equality checks.
    async fn index_manifest(&self, checkout: &Path) -> WorktreeResult<Vec<u8>>;

    /// Whether the real index contains unmerged (stage > 0) entries.
    async fn has_unmerged_entries(&self, checkout: &Path) -> WorktreeResult<bool>;

    /// Paths whose staged (real index) content is retained by neither the
    /// checkout's HEAD tree nor `tree`. Capture builds its tree from HEAD plus
    /// the files on disk and ignores the index, so staged content that was
    /// later changed or deleted on disk is absent from it; discarding the
    /// checkout would lose that content. Empty means every index entry is
    /// recoverable from HEAD or `tree`.
    async fn unpreserved_staged_paths(
        &self,
        checkout: &Path,
        tree: &str,
    ) -> WorktreeResult<Vec<String>>;

    /// Whether `core.sparseCheckout` is enabled for the checkout.
    async fn sparse_checkout_enabled(&self, checkout: &Path) -> WorktreeResult<bool>;

    /// Steps 1-3 of explicit result acceptance, read-only: preflight the
    /// target checkout, compute the typed baseline-to-result delta and
    /// three-way merge it with the checkout's HEAD. Native gix; see
    /// [`crate::worktree::prepare`].
    async fn prepare_integration(
        &self,
        request: crate::worktree::integrate::PrepareRequest,
    ) -> WorktreeResult<crate::worktree::integrate::PrepareOutcome>;

    /// Whether the checkout's `HEAD` already holds the change
    /// `baseline -> result`: the three-way merge of `result` onto `HEAD`
    /// (base `baseline`, no rename detection) is clean and yields `HEAD`'s own
    /// tree. Read-only: no index lock, no local-work protection, no object
    /// written, and configured merge drivers are not run. An unborn `HEAD`,
    /// an unknown object or a conflict is `false`. See
    /// [`crate::worktree::prepare`].
    async fn contains_result(
        &self,
        checkout: &Path,
        baseline: &str,
        result: &str,
    ) -> WorktreeResult<bool>;

    /// Delete, in one reference transaction, every ref whose name starts with
    /// one of `prefixes` and every ref named in `exact` that exists. A prefix
    /// must be `refs/` plus at least two more components and end in `/`, so
    /// `refs/qmt/results/w1/` never reaches `refs/qmt/results/w10/`. An
    /// `exact` entry is `(full name, expected object id)`: with an id, a ref
    /// that points elsewhere fails the call. Every deletion is a
    /// compare-and-swap against the value read here, so a ref that moves
    /// before the commit fails the transaction. Returns the names deleted,
    /// sorted. Nothing is deleted when the call fails.
    async fn delete_refs(
        &self,
        common_dir: &Path,
        prefixes: &[String],
        exact: &[(String, Option<String>)],
    ) -> WorktreeResult<Vec<String>>;

    /// Step 5 of explicit result acceptance: persist the integration intent
    /// in the checkout's per-worktree Git directory, then write exactly the
    /// touched entries to the working tree through gix's checkout (filters,
    /// executable bits, symlinks; deletions remove files). A failure restores
    /// the touched paths to `HEAD` and removes the intent. The branch and the
    /// real index contents are untouched; the index lock stays held by the
    /// returned value. See [`crate::worktree::apply`].
    async fn apply_integration(
        &self,
        prepared: crate::worktree::integrate::PreparedIntegration,
    ) -> WorktreeResult<crate::worktree::integrate::ApplyOutcome>;

    /// Step 6 of explicit result acceptance: run `pre-commit`,
    /// `prepare-commit-msg` and `commit-msg` natively against a private
    /// index built from the merged tree, after the files were applied. No
    /// bypass. A non-zero exit is a [`HookOutcome::Rejected`]; the caller
    /// then rolls the applied files back. See [`crate::worktree::hooks`].
    async fn run_integration_hooks(
        &self,
        request: crate::worktree::hooks::HookRequest,
    ) -> WorktreeResult<crate::worktree::hooks::HookOutcome>;

    /// Steps 7-10 of explicit result acceptance: re-read the hooked private
    /// index, clean the message, write the commit, advance the branch and
    /// create the integration record in one reference transaction, update the
    /// real index, release the lock and remove the intent; then run
    /// `post-commit`, whose failure is only logged. Every outcome other than
    /// `Integrated` leaves the branch unchanged and the touched paths
    /// restored. See [`crate::worktree::finalize`].
    async fn finalize_integration(
        &self,
        request: crate::worktree::integrate::FinalizeRequest,
    ) -> WorktreeResult<crate::worktree::integrate::FinalizeOutcome>;

    /// Resolve an integration intent left in the checkout by an acceptance
    /// that did not finish: roll the touched paths back when the branch is
    /// still at the recorded `HEAD`, finish the index update when it points
    /// at the recorded commit. A foreign `index.lock` is never removed. Run
    /// under the checkout's mutation gate. See [`crate::worktree::recover`].
    async fn recover_integration(
        &self,
        checkout: &Path,
    ) -> WorktreeResult<crate::worktree::integrate::RecoveryOutcome>;
}

/// What one baseline capture did, for tracing and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureStats {
    /// Files and symlinks whose content was read (a large file the
    /// repository did not hold is counted once although it is read twice).
    pub files_read: u64,
    /// Bytes of content read, including the second read of a large file
    /// the repository did not hold.
    pub bytes_read: u64,
    /// Objects (blobs, trees, the commit) the repository did not hold and
    /// the capture wrote.
    pub objects_written: u64,
    /// Tracked files whose real-index object id was taken without reading.
    pub reused_index_entries: u64,
}

impl CaptureStats {
    pub(crate) fn add(&mut self, other: &CaptureStats) {
        self.files_read += other.files_read;
        self.bytes_read += other.bytes_read;
        self.objects_written += other.objects_written;
        self.reused_index_entries += other.reused_index_entries;
    }
}

/// Files of at least this many bytes are hashed by streaming first and read
/// again for writing only when the repository does not hold them. Matches
/// the snapshot store's `Limits::stream_bytes` (`snapshot/git/mod.rs`).
pub(crate) const LARGE_FILE_THRESHOLD: u64 = 16 * 1024 * 1024;

/// Native repository operations backed entirely by `gix`.
///
/// Every method runs its blocking work via [`tokio::task::spawn_blocking`].
#[derive(Debug, Clone, Default)]
pub struct GixRepoOps;

impl GixRepoOps {
    pub fn new() -> Self {
        Self
    }
}

/// Map a `gix` error to the worktree error taxonomy.
pub(crate) fn native_err(err: impl std::fmt::Display) -> WorktreeError {
    WorktreeError::GitDiscovery(err.to_string())
}

/// True when the erased error means "not found" (unknown revision/ref or
/// unborn HEAD). gix reports missing revisions as validation-class spec
/// parse failures ("couldn't parse revision"), so both classes count.
pub(crate) fn is_not_found(err: &gix::Error) -> bool {
    matches!(
        err.classify().dominant_class(),
        Some(gix_error::Class::NotFound | gix_error::Class::Validation)
    )
}

/// Open a repository for administration at `path`.
///
/// Callers pass the canonical common directory (the administration handle
/// resolved by [`crate::worktree::identity`]) — a `.git` directory, an
/// external Git directory, or a bare repository — never a working directory
/// reconstructed from a checkout.
fn open_repo(path: &Path) -> Result<gix::Repository, WorktreeError> {
    gix::open_opts(path, base_open_options()).map_err(native_err)
}

/// Base open options shared by every repository handle in this module.
///
/// - `isolated()` ignores inherited GIT_DIR / GIT_WORK_TREE / GIT_INDEX_FILE
///   overrides so an ambient environment cannot redirect operations to a
///   different repository, worktree, or index (repository-local config is
///   still honored).
/// - `core.useReplaceRefs=false`: replacement refs (`refs/replace/*`, grafts)
///   are enabled by default in gix and cannot be disabled through the
///   environment under `isolated()`. A replacement could make unpreserved
///   commits look reachable from a kept ref, so preservation and ancestry
///   checks must always see the real objects.
/// - `committer.*`: `isolated()` also ignores the user's global Git config, so
///   a user whose identity lives only there would otherwise fail every ref
///   update that writes a reflog entry ("Could not update reflog"). Reflogs of
///   QueryMT-managed refs are attributed to the internal identity, exactly like
///   the private baseline/result commits. This is only a fallback source for
///   the committer: it never touches `user.*` or any commit's author.
fn base_open_options() -> gix::open::Options {
    gix::open::Options::isolated().config_overrides([
        "core.useReplaceRefs=false".to_string(),
        format!("committer.name={INTERNAL_COMMIT_NAME}"),
        format!("committer.email={INTERNAL_COMMIT_EMAIL}"),
    ])
}

/// Open options for the target of an explicit result acceptance.
///
/// Acceptance behaves like a user-run `git commit`, so unlike
/// [`base_open_options`] it reads system, global (`~/.gitconfig`,
/// `$XDG_CONFIG_HOME/git/config`) and user configuration plus the global
/// attributes: author/committer identity, `core.hooksPath`,
/// `commit.gpgSign`, filters and merge drivers must take effect.
///
/// What stays blocked is *redirection*. gix gates `GIT_WORK_TREE`,
/// `GIT_INDEX_FILE` and every other `GIT_*` variable (including
/// `GIT_CONFIG_*`) behind the `git_prefix` permission, and `GIT_DIR` is only
/// consulted by the environment-aware discovery entry points, which are never
/// used here. Denying `git_prefix`, `objects`, `identity` and the transport
/// permissions therefore keeps an ambient environment from pointing the
/// operation at another repository, worktree or index, or from injecting
/// identity or configuration. `HOME` and `XDG_CONFIG_HOME` stay readable so
/// the global files are found. Config-level environment injection
/// (`GIT_CONFIG_COUNT`, ...) is switched off as well.
///
/// No committer fallback is supplied: a missing identity must surface as a
/// refusal instead of silently attributing the commit to QueryMT.
fn acceptance_open_options() -> gix::open::Options {
    use gix::open::{Permissions, permissions};
    use gix::sec::Permission::{Allow, Deny};

    let permissions = Permissions {
        env: permissions::Environment {
            xdg_config_home: Allow,
            home: Allow,
            http_transport: Deny,
            identity: Deny,
            objects: Deny,
            git_prefix: Deny,
            other: Deny,
            ssh_prefix: Deny,
        },
        config: permissions::Config {
            env: false,
            ..permissions::Config::all()
        },
        attributes: permissions::Attributes::all(),
    };
    gix::open::Options::isolated()
        .permissions(permissions)
        // Same reasoning as `base_open_options`: preservation and ancestry
        // checks must always see the real objects. `status.showUntrackedFiles`
        // is forced on because local-work protection must see untracked
        // files even when the user's config hides them from `git status`.
        .config_overrides(["core.useReplaceRefs=false", "status.showUntrackedFiles=all"])
}

/// Open the acceptance target containing `path` (checkout root or any
/// directory below it) with the configuration scope of
/// [`acceptance_open_options`].
pub(crate) fn open_acceptance_checkout(path: &Path) -> Result<gix::Repository, WorktreeError> {
    open_checkout_with(path, acceptance_open_options())
}

/// Directory the repository's hooks are read from, as Git resolves it:
/// `core.hooksPath` when set (absolute as written, relative to the checkout
/// root because hooks run with the checkout as their working directory),
/// otherwise `<common_dir>/hooks`.
pub(crate) fn hooks_dir(repo: &gix::Repository) -> WorktreeResult<PathBuf> {
    let configured = repo
        .config_snapshot()
        .trusted_path("core.hooksPath")
        .map_err(native_err)?;
    match configured {
        Some(path) if path.is_absolute() => Ok(path),
        Some(path) => {
            let root = repo.workdir().ok_or_else(|| {
                WorktreeError::InvalidOperation(
                    "a relative core.hooksPath needs a working tree".into(),
                )
            })?;
            Ok(root.join(path))
        }
        None => Ok(repo.common_dir().join("hooks")),
    }
}

/// Open a checkout for status enumeration.
///
/// `status.showUntrackedFiles=no` in repository config disables gix's
/// directory walk entirely, which would silently hide untracked and ignored
/// content from removal-safety checks. The override guarantees the walk
/// stays available; the explicit builder in [`RepositoryOps::checkout_status`]
/// then selects per-file emission.
fn open_repo_for_status(path: &Path) -> Result<gix::Repository, WorktreeError> {
    open_checkout_with(
        path,
        base_open_options().config_overrides(["status.showUntrackedFiles=all"]),
    )
}

/// Open the repository that contains `path`, which may be the checkout root
/// or any directory below it (sessions routinely run in a subdirectory of
/// their checkout). Unlike [`open_repo`], which takes an exact Git
/// directory, this searches upwards. Environment overrides are ignored for
/// the same reason as in [`open_repo`].
pub(crate) fn open_checkout(path: &Path) -> Result<gix::Repository, WorktreeError> {
    open_checkout_with(path, base_open_options())
}

pub(crate) fn open_checkout_with(
    path: &Path,
    options: gix::open::Options,
) -> Result<gix::Repository, WorktreeError> {
    gix::discover_opts(path, gix::discover::upwards::Options::default(), options)
        .map_err(native_err)
}

fn full_branch_name(branch: &ManagedBranch) -> gix::refs::FullName {
    gix::refs::FullName::try_from(format!("refs/heads/{}", branch.as_str()).as_str())
        .expect("validated managed branch name")
}

fn full_name(name: &str) -> WorktreeResult<gix::refs::FullName> {
    gix::refs::FullName::try_from(name)
        .map_err(|_| WorktreeError::InvalidOperation(format!("invalid ref name: {name}")))
}

/// A [`RepositoryOps::delete_refs`] prefix: `refs/` plus at least two more
/// non-empty components, ending in `/`, with no `.` or `..` component.
fn is_scoped_ref_prefix(prefix: &str) -> bool {
    let Some(inner) = prefix
        .strip_prefix("refs/")
        .and_then(|rest| rest.strip_suffix('/'))
    else {
        return false;
    };
    let parts: Vec<&str> = inner.split('/').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|part| !part.is_empty() && *part != "." && *part != "..")
}

pub(crate) fn parse_oid(expr: &str) -> WorktreeResult<gix::hash::ObjectId> {
    gix::hash::ObjectId::from_hex(expr.as_bytes())
        .map_err(|_| WorktreeError::InvalidOperation(format!("not a valid object id: {expr}")))
}

fn ref_edit_update(
    name: gix::refs::FullName,
    target: gix::hash::ObjectId,
    message: &str,
) -> RefEdit {
    RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: message.into(),
            },
            new: gix::refs::Target::Object(target),
            expected: PreviousValue::Any,
        },
        name,
        deref: false,
    }
}

/// Working-tree state of one checkout, computed on the calling thread.
pub(crate) fn checkout_status_sync(checkout: &Path) -> WorktreeResult<CheckoutStatus> {
    let repo = open_repo_for_status(checkout)?;
    let mut status = CheckoutStatus::default();

    // Index-vs-worktree changes plus untracked/ignored discovery.
    // `into_index_worktree_iter` deliberately deactivates the
    // HEAD-tree comparison thread so no object access happens off
    // this thread; staged changes are computed below, synchronously.
    let platform = repo
        .status(gix::progress::Discard)
        .map_err(native_err)?
        .untracked_files(gix::status::UntrackedFiles::Files)
        .dirwalk_options(|mut opts| {
            opts.set_emit_ignored(Some(gix::dir::walk::EmissionMode::Matching));
            opts
        });
    for item in platform
        .into_index_worktree_iter(Vec::new())
        .map_err(native_err)?
    {
        let item = item.map_err(native_err)?;
        match item {
            gix::status::index_worktree::Item::Modification { rela_path, .. } => {
                status.uncommitted.push(rela_path.to_string());
            }
            gix::status::index_worktree::Item::DirectoryContents { entry, .. } => {
                match classify_dirwalk_entry(&entry) {
                    Some(DirwalkDisposition::Ignored(path)) => {
                        status.ignored.push(path);
                    }
                    Some(DirwalkDisposition::Untracked(path)) => {
                        status.untracked.push(path);
                    }
                    None => {}
                }
            }
            gix::status::index_worktree::Item::Rewrite { dirwalk_entry, .. } => {
                match classify_dirwalk_entry(&dirwalk_entry) {
                    Some(DirwalkDisposition::Ignored(path)) => {
                        status.ignored.push(path);
                    }
                    Some(DirwalkDisposition::Untracked(path)) => {
                        status.untracked.push(path);
                    }
                    None => {}
                }
            }
        }
    }

    // Staged changes: HEAD-tree vs real index, compared on this
    // thread (matches `status --porcelain` staged reporting, which
    // feeds the removal-safety dirty check).
    if let Some(head_tree) = head_tree_id(&repo)? {
        let mut head_entries = std::collections::HashMap::new();
        flatten_tree(&repo, head_tree, &mut head_entries, "")?;
        if repo.index_path().exists() {
            let index = repo.open_index().map_err(native_err)?;
            for entry in index.entries() {
                if entry.stage() != gix::index::entry::Stage::Unconflicted {
                    continue;
                }
                let path: gix::bstr::BString = entry.path(&index).to_vec().into();
                match head_entries.remove(&path) {
                    Some((mode, oid)) if mode == entry.mode && oid == entry.id => {}
                    _ => status.uncommitted.push(path.to_string()),
                }
            }
        }
        for path in head_entries.keys() {
            status.uncommitted.push(path.to_string());
        }
    }
    Ok(status)
}

#[async_trait]
impl RepositoryOps for GixRepoOps {
    async fn resolve_commit(
        &self,
        common_dir: &Path,
        expr: &str,
    ) -> WorktreeResult<Option<String>> {
        let common_dir = common_dir.to_path_buf();
        let expr = expr.to_string();
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            match repo.rev_parse_single(expr.as_bytes()) {
                Ok(id) => Ok(Some(id.detach().to_string())),
                Err(err) if is_not_found(&err) => Ok(None),
                Err(err) => Err(native_err(err)),
            }
        })
        .await
        .map_err(native_err)?
    }

    async fn branch_tip(
        &self,
        common_dir: &Path,
        branch: &ManagedBranch,
    ) -> WorktreeResult<Option<String>> {
        let common_dir = common_dir.to_path_buf();
        let full = full_branch_name(branch);
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            match repo.try_find_reference(full.as_bstr()) {
                Ok(Some(mut reference)) => {
                    let id = reference.peel_to_id().map_err(native_err)?;
                    Ok(Some(id.detach().to_string()))
                }
                Ok(None) => Ok(None),
                Err(err) => Err(native_err(err)),
            }
        })
        .await
        .map_err(native_err)?
    }

    async fn create_branch(
        &self,
        common_dir: &Path,
        branch: &ManagedBranch,
        target: &str,
    ) -> WorktreeResult<()> {
        let common_dir = common_dir.to_path_buf();
        let full = full_branch_name(branch);
        let target = parse_oid(target)?;
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            let edit = RefEdit {
                change: Change::Update {
                    log: LogChange {
                        mode: RefLog::AndReference,
                        force_create_reflog: false,
                        message: "QueryMT managed branch".into(),
                    },
                    new: gix::refs::Target::Object(target),
                    expected: PreviousValue::MustNotExist,
                },
                name: full,
                deref: false,
            };
            repo.edit_reference(edit).map_err(native_err)?;
            Ok(())
        })
        .await
        .map_err(native_err)?
    }

    async fn delete_branch(&self, common_dir: &Path, branch: &ManagedBranch) -> WorktreeResult<()> {
        let common_dir = common_dir.to_path_buf();
        let full = full_branch_name(branch);
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            let edit = RefEdit {
                change: Change::Delete {
                    log: RefLog::AndReference,
                    expected: PreviousValue::Any,
                },
                name: full,
                deref: false,
            };
            repo.edit_reference(edit).map_err(native_err)?;
            Ok(())
        })
        .await
        .map_err(native_err)?
    }

    async fn delete_branch_if_unchanged(
        &self,
        common_dir: &Path,
        branch: &ManagedBranch,
        expected_target: &str,
    ) -> WorktreeResult<bool> {
        let common_dir = common_dir.to_path_buf();
        let full = full_branch_name(branch);
        let expected = parse_oid(expected_target)?;
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            let edit = RefEdit {
                change: Change::Delete {
                    log: RefLog::AndReference,
                    // Expected-target transaction: the deletion applies only
                    // while the branch still points at the observed commit.
                    expected: PreviousValue::MustExistAndMatch(Target::Object(expected)),
                },
                name: full.clone(),
                deref: false,
            };
            match repo.edit_reference(edit) {
                Ok(_) => Ok(true),
                Err(_) => {
                    // Classify by current state instead of matching gix
                    // error variants: an absent reference means the goal was
                    // achieved concurrently; a moved target means an
                    // external writer won the race and the branch (with its
                    // new history) must be retained.
                    match repo.find_reference(&full) {
                        Err(_) => Ok(true),
                        Ok(mut reference) => {
                            let current = reference.peel_to_id().map_err(native_err)?;
                            if current == expected {
                                Err(native_err(format!(
                                    "conditional deletion of {full} failed unexpectedly"
                                )))
                            } else {
                                Ok(false)
                            }
                        }
                    }
                }
            }
        })
        .await
        .map_err(native_err)?
    }

    async fn set_ref(&self, common_dir: &Path, ref_name: &str, commit: &str) -> WorktreeResult<()> {
        let common_dir = common_dir.to_path_buf();
        let full = full_name(ref_name)?;
        let target = parse_oid(commit)?;
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            repo.edit_reference(ref_edit_update(full, target, "QueryMT retained ref"))
                .map_err(native_err)?;
            Ok(())
        })
        .await
        .map_err(native_err)?
    }

    async fn create_ref_if_absent(
        &self,
        common_dir: &Path,
        ref_name: &str,
        commit: &str,
    ) -> WorktreeResult<()> {
        let common_dir = common_dir.to_path_buf();
        let full = full_name(ref_name)?;
        let target = parse_oid(commit)?;
        let exists_msg = format!("ref {ref_name} already exists");
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            if repo
                .try_find_reference(full.as_bstr())
                .map_err(native_err)?
                .is_some()
            {
                return Err(WorktreeError::InvalidOperation(exists_msg));
            }
            let edit = RefEdit {
                change: Change::Update {
                    log: LogChange {
                        mode: RefLog::AndReference,
                        force_create_reflog: false,
                        message: "QueryMT retained result".into(),
                    },
                    new: gix::refs::Target::Object(target),
                    expected: PreviousValue::MustNotExist,
                },
                name: full,
                deref: false,
            };
            repo.edit_reference(edit).map_err(native_err)?;
            Ok(())
        })
        .await
        .map_err(native_err)?
    }

    async fn list_worktrees(&self, common_dir: &Path) -> WorktreeResult<Vec<RegisteredWorktree>> {
        let common_dir_param = common_dir.to_path_buf();
        tokio::task::spawn_blocking(move || {
            // Opened at the canonical common directory itself: this is the
            // shared administration handle that works for ordinary `.git`
            // directories, separate Git directories, and bare common
            // repositories alike. No working directory is guessed.
            let repo = open_repo(&common_dir_param)?;
            let repo_common_dir = repo.common_dir().to_path_buf();
            let mut out = Vec::new();
            for checkout in repo.worktrees_including_main().map_err(native_err)? {
                let checkout = checkout.map_err(native_err)?;
                // The main registration of a bare common repository has no
                // working tree: it is repository administration, not a
                // usable checkout, so it is skipped instead of failing the
                // enumeration for bare-backed linked checkouts.
                let Some(path) = checkout.workdir() else {
                    continue;
                };
                let path = path.to_path_buf();
                let is_main = checkout.git_dir() == repo_common_dir;
                let branch = repo_branch_of(&checkout);
                out.push(RegisteredWorktree {
                    path: std::fs::canonicalize(&path).unwrap_or(path),
                    branch,
                    is_main,
                });
            }
            Ok(out)
        })
        .await
        .map_err(native_err)?
    }

    async fn add_worktree(
        &self,
        common_dir: &Path,
        path: &Path,
        branch: &ManagedBranch,
    ) -> WorktreeResult<()> {
        let common_dir = common_dir.to_path_buf();
        let path = path.to_path_buf();
        let full = full_branch_name(branch);
        // Spans do not follow `spawn_blocking`; the closure gets a clone so
        // `files` can be recorded from the blocking thread.
        let span = tracing::info_span!("worktree.checkout", files = tracing::field::Empty);
        let checkout_span = span.clone();
        let work = tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;

            // gix 0.90 copies the source worktree's active sparse-checkout
            // patterns into new linked worktrees. The source here is the
            // main worktree (we administer through the common directory),
            // so a sparse main checkout would silently yield sparse
            // children whose absent paths later look like deletions.
            // Fail closed before anything is created.
            if repo_is_sparse(&repo) {
                return Err(sparse_unsupported_error("the repository"));
            }

            // `worktree.useRelativePaths` makes gix permanently upgrade the
            // shared config to `extensions.relativeWorktrees` (Git >= 2.48
            // only), even when creation then fails. Refuse to be the one
            // that performs that irreversible repository-format change.
            let snapshot = repo.config_snapshot();
            if snapshot
                .boolean("worktree.useRelativePaths")
                .unwrap_or(false)
                && !snapshot
                    .boolean("extensions.relativeWorktrees")
                    .unwrap_or(false)
            {
                return Err(WorktreeError::InvalidOperation(
                    "worktree.useRelativePaths is enabled but the repository does not yet \
                     use extensions.relativeWorktrees; creating a worktree would upgrade the \
                     shared repository format (Git 2.48+ only). Run `git worktree add` once \
                     yourself or disable the setting"
                        .to_string(),
                ));
            }

            let head = gix::worktree::add::Head::Attached(full);
            let interrupt = std::sync::atomic::AtomicBool::new(false);
            let (child, outcome) = repo
                .add_worktree(&path, head, gix::progress::Discard, &interrupt)
                .map_err(native_err)?;
            checkout_span.record("files", outcome.files_updated as i64);

            // Post-check on the actual child, independent of which source
            // gix copied from or which config file carries the setting.
            if repo_is_sparse(&child) {
                drop(child);
                // Roll back; `Force::Never` still refuses anything unexpected.
                let rollback = repo
                    .remove_worktree(
                        &path,
                        gix::worktree::remove::Force::Never,
                        gix::progress::Discard,
                    )
                    .map_err(native_err);
                let mut err = sparse_unsupported_error("the new worktree");
                if let Err(rollback_err) = rollback {
                    err = WorktreeError::InvalidOperation(format!(
                        "{err}; rollback of the new worktree also failed: {rollback_err}"
                    ));
                }
                return Err(err);
            }
            Ok(())
        });
        tracing::Instrument::instrument(async { work.await.map_err(native_err)? }, span).await
    }

    async fn remove_worktree(
        &self,
        common_dir: &Path,
        path: &Path,
        mode: RemoveCheckout,
    ) -> WorktreeResult<()> {
        let common_dir = common_dir.to_path_buf();
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            let force = match mode {
                RemoveCheckout::RefuseDirty => gix::worktree::remove::Force::Never,
                RemoveCheckout::DiscardPreserved => gix::worktree::remove::Force::DiscardChanges,
            };
            repo.remove_worktree(&path, force, gix::progress::Discard)
                .map_err(native_err)?;
            Ok(())
        })
        .await
        .map_err(native_err)?
    }

    async fn commit_tree(&self, common_dir: &Path, commit: &str) -> Option<String> {
        let common_dir = common_dir.to_path_buf();
        let commit = commit.to_string();
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir).ok()?;
            let id = parse_oid(&commit).ok()?;
            peel_to_tree(&repo, id).ok().map(|tree| tree.to_string())
        })
        .await
        .ok()?
    }

    async fn prune_worktrees(&self, common_dir: &Path, checkout: &Path) -> WorktreeResult<()> {
        let common_dir = common_dir.to_path_buf();
        let target = checkout.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            let common_dir = repo.common_dir().to_path_buf();
            for proxy in repo.worktrees().map_err(native_err)? {
                // Only the registration of the checkout being removed may
                // be swept; unrelated registrations (even stale ones) are
                // never touched by a targeted removal.
                let base = match proxy.base() {
                    Ok(base) => base,
                    // Unreadable, so not known to be the target. A locked
                    // one is Git's to keep and was never looked at.
                    Err(_) if proxy.is_locked() => continue,
                    Err(err) => return Err(native_err(err)),
                };
                if !same_checkout_path(&base, &target) {
                    continue;
                }
                // Locked registrations (e.g. worktrees on removable media)
                // are kept, matching `git worktree prune`, and so is one
                // whose checkout is there. The caller must not go on as if
                // Git had let go of the checkout.
                if proxy.is_locked() {
                    return Err(registration_locked_error(&target));
                }
                if base.exists() {
                    return Err(WorktreeError::InvalidOperation(format!(
                        "Git keeps the registration of {}: the checkout exists",
                        target.display()
                    )));
                }
                // Registration metadata of a vanished checkout: remove the
                // administrative directory under the common Git directory.
                if let Ok(id) = proxy.id() {
                    let admin = common_dir
                        .join("worktrees")
                        .join(id.to_str_lossy().into_owned());
                    if admin.is_dir() {
                        std::fs::remove_dir_all(&admin).map_err(native_err)?;
                    }
                }
            }
            Ok(())
        })
        .await
        .map_err(native_err)?
    }

    async fn registration_locked(
        &self,
        common_dir: &Path,
        checkout: &Path,
    ) -> WorktreeResult<bool> {
        let common_dir = common_dir.to_path_buf();
        let target = checkout.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            Ok(repo.worktrees().map_err(native_err)?.iter().any(|proxy| {
                proxy.is_locked()
                    && proxy
                        .base()
                        .is_ok_and(|base| same_checkout_path(&base, &target))
            }))
        })
        .await
        .map_err(native_err)?
    }

    async fn checkout_status(&self, checkout: &Path) -> WorktreeResult<CheckoutStatus> {
        let checkout = checkout.to_path_buf();
        tokio::task::spawn_blocking(move || checkout_status_sync(&checkout))
            .await
            .map_err(native_err)?
    }

    async fn head_commit(&self, checkout: &Path) -> WorktreeResult<Option<String>> {
        let checkout = checkout.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let repo = open_checkout(&checkout)?;
            match repo.head_id() {
                Ok(id) => Ok(Some(id.detach().to_string())),
                Err(err) if is_not_found(&err) => Ok(None),
                Err(err) => Err(native_err(err)),
            }
        })
        .await
        .map_err(native_err)?
    }

    async fn current_branch(&self, checkout: &Path) -> WorktreeResult<Option<String>> {
        let checkout = checkout.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let repo = open_checkout(&checkout)?;
            let branch = repo.head_name().map_err(native_err)?.and_then(|full| {
                String::from_utf8(full.as_bstr().to_vec())
                    .ok()
                    .and_then(|name| name.strip_prefix("refs/heads/").map(str::to_string))
            });
            Ok(branch)
        })
        .await
        .map_err(native_err)?
    }

    async fn commits_between_count(
        &self,
        common_dir: &Path,
        base: &str,
        tip: &str,
    ) -> WorktreeResult<usize> {
        Ok(self.commits_between(common_dir, base, tip).await?.len())
    }

    async fn commits_between(
        &self,
        common_dir: &Path,
        base: &str,
        tip: &str,
    ) -> WorktreeResult<Vec<String>> {
        let common_dir = common_dir.to_path_buf();
        let base = base.to_string();
        let tip = tip.to_string();
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            let base = repo
                .rev_parse_single(base.as_bytes())
                .map_err(native_err)?
                .detach();
            let tip = repo
                .rev_parse_single(tip.as_bytes())
                .map_err(native_err)?
                .detach();
            // `tip ^base`: everything reachable from the tip but not from
            // the base, including across merges.
            let walk = repo
                .rev_walk([tip])
                .with_hidden([base])
                .all()
                .map_err(native_err)?;
            let mut commits: Vec<(gix::date::Time, String)> = Vec::new();
            for info in walk {
                let info = info.map_err(native_err)?;
                let commit = info.object().map_err(native_err)?;
                let time = commit.time().map_err(native_err)?;
                commits.push((time, info.id.to_string()));
            }
            // Newest first.
            commits.sort_by(|a, b| b.0.seconds.cmp(&a.0.seconds).then_with(|| b.1.cmp(&a.1)));
            Ok(commits.into_iter().map(|(_, oid)| oid).collect())
        })
        .await
        .map_err(native_err)?
    }

    async fn is_ancestor(
        &self,
        common_dir: &Path,
        ancestor: &str,
        descendant: &str,
    ) -> WorktreeResult<bool> {
        let common_dir = common_dir.to_path_buf();
        let ancestor = ancestor.to_string();
        let descendant = descendant.to_string();
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            let ancestor = repo
                .rev_parse_single(ancestor.as_bytes())
                .map_err(native_err)?
                .detach();
            let descendant = repo
                .rev_parse_single(descendant.as_bytes())
                .map_err(native_err)?
                .detach();
            if ancestor == descendant {
                return Ok(true);
            }
            let mut seen = std::collections::HashSet::new();
            let mut stack = vec![descendant];
            while let Some(id) = stack.pop() {
                if id == ancestor {
                    return Ok(true);
                }
                if !seen.insert(id) {
                    continue;
                }
                let commit = repo.find_commit(id).map_err(native_err)?;
                stack.extend(commit.parent_ids().map(|p| p.detach()));
            }
            Ok(false)
        })
        .await
        .map_err(native_err)?
    }

    async fn changed_paths_between(
        &self,
        common_dir: &Path,
        base: &str,
        tip: &str,
    ) -> WorktreeResult<Vec<ChangedPath>> {
        let common_dir = common_dir.to_path_buf();
        let base = base.to_string();
        let tip = tip.to_string();
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&common_dir)?;
            let base = repo
                .rev_parse_single(base.as_bytes())
                .map_err(native_err)?
                .detach();
            let tip = repo
                .rev_parse_single(tip.as_bytes())
                .map_err(native_err)?
                .detach();
            let base_tree = peel_to_tree(&repo, base)?;
            let tip_tree = peel_to_tree(&repo, tip)?;
            changed_paths_between_trees(&repo, base_tree, tip_tree)
        })
        .await
        .map_err(native_err)?
    }

    async fn capture_working_state(
        &self,
        checkout: &Path,
        commit_message: &str,
    ) -> WorktreeResult<CapturedWorkingState> {
        self.capture_working_state_with_stats(checkout, commit_message)
            .await
            .map(|(state, _stats)| state)
    }

    async fn capture_working_state_with_stats(
        &self,
        checkout: &Path,
        commit_message: &str,
    ) -> WorktreeResult<(CapturedWorkingState, CaptureStats)> {
        capture_with_threshold(checkout, commit_message, LARGE_FILE_THRESHOLD).await
    }

    async fn index_manifest(&self, checkout: &Path) -> WorktreeResult<Vec<u8>> {
        let checkout = checkout.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let repo = open_checkout(&checkout)?;
            if !repo.index_path().exists() {
                return Ok(Vec::new());
            }
            let index = repo.open_index().map_err(native_err)?;
            let mut manifest = Vec::new();
            for entry in index.entries() {
                manifest.extend_from_slice(entry.path(&index));
                manifest.push(b' ');
                manifest.extend_from_slice((entry.stage() as u8).to_string().as_bytes());
                manifest.push(b' ');
                manifest.extend_from_slice(format!("{:o}", entry.mode).as_bytes());
                manifest.push(b' ');
                manifest.extend_from_slice(entry.id.to_string().as_bytes());
                manifest.push(b'\n');
            }
            Ok(manifest)
        })
        .await
        .map_err(native_err)?
    }

    async fn unpreserved_staged_paths(
        &self,
        checkout: &Path,
        tree: &str,
    ) -> WorktreeResult<Vec<String>> {
        let checkout = checkout.to_path_buf();
        let tree = parse_oid(tree)?;
        tokio::task::spawn_blocking(move || {
            let repo = open_checkout(&checkout)?;
            if !repo.index_path().exists() {
                return Ok(Vec::new());
            }
            let mut head_entries = std::collections::HashMap::new();
            if let Some(head_tree) = head_tree_id(&repo)? {
                flatten_tree(&repo, head_tree, &mut head_entries, "")?;
            }
            let mut captured_entries = std::collections::HashMap::new();
            flatten_tree(&repo, tree, &mut captured_entries, "")?;

            let index = repo.open_index().map_err(native_err)?;
            let mut unpreserved = Vec::new();
            for entry in index.entries() {
                let path: gix::bstr::BString = entry.path(&index).to_vec().into();
                let retained = entry.stage() == gix::index::entry::Stage::Unconflicted
                    && [&head_entries, &captured_entries].iter().any(|entries| {
                        entries
                            .get(&path)
                            .is_some_and(|(mode, oid)| *mode == entry.mode && *oid == entry.id)
                    });
                if !retained {
                    unpreserved.push(path.to_string());
                }
            }
            Ok(unpreserved)
        })
        .await
        .map_err(native_err)?
    }

    async fn has_unmerged_entries(&self, checkout: &Path) -> WorktreeResult<bool> {
        let checkout = checkout.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let repo = open_checkout(&checkout)?;
            if !repo.index_path().exists() {
                return Ok(false);
            }
            let index = repo.open_index().map_err(native_err)?;
            Ok(index
                .entries()
                .iter()
                .any(|entry| entry.stage() != gix::index::entry::Stage::Unconflicted))
        })
        .await
        .map_err(native_err)?
    }

    async fn sparse_checkout_enabled(&self, checkout: &Path) -> WorktreeResult<bool> {
        let checkout = checkout.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let repo = open_checkout(&checkout)?;
            // Typed accessor: accepts every Git boolean spelling
            // (`true`/`yes`/`on`/`1`, any case).
            Ok(repo
                .config_snapshot()
                .boolean("core.sparseCheckout")
                .unwrap_or(false))
        })
        .await
        .map_err(native_err)?
    }

    async fn prepare_integration(
        &self,
        request: crate::worktree::integrate::PrepareRequest,
    ) -> WorktreeResult<crate::worktree::integrate::PrepareOutcome> {
        tokio::task::spawn_blocking(move || crate::worktree::prepare::prepare_blocking(&request))
            .await
            .map_err(native_err)?
    }

    async fn contains_result(
        &self,
        checkout: &Path,
        baseline: &str,
        result: &str,
    ) -> WorktreeResult<bool> {
        let (checkout, baseline, result) = (
            checkout.to_path_buf(),
            baseline.to_string(),
            result.to_string(),
        );
        tokio::task::spawn_blocking(move || {
            crate::worktree::prepare::contains_result_blocking(&checkout, &baseline, &result)
        })
        .await
        .map_err(native_err)?
    }

    async fn delete_refs(
        &self,
        common_dir: &Path,
        prefixes: &[String],
        exact: &[(String, Option<String>)],
    ) -> WorktreeResult<Vec<String>> {
        let common_dir = common_dir.to_path_buf();
        let (prefixes, exact) = (prefixes.to_vec(), exact.to_vec());
        tokio::task::spawn_blocking(move || {
            if let Some(bad) = prefixes.iter().find(|prefix| !is_scoped_ref_prefix(prefix)) {
                return Err(WorktreeError::InvalidOperation(format!(
                    "ref prefix `{bad}` must be `refs/` plus at least two components and end in `/`"
                )));
            }
            let repo = open_repo(&common_dir)?;
            // Name -> the value read now; the deletion must still find it.
            let mut found = std::collections::BTreeMap::new();
            for prefix in &prefixes {
                let platform = repo.references().map_err(native_err)?;
                for reference in platform.prefixed(prefix.as_str()).map_err(native_err)? {
                    let reference = reference.map_err(native_err)?;
                    found.insert(
                        reference.name().as_bstr().to_string(),
                        reference.target().into_owned(),
                    );
                }
            }
            for (name, expected) in &exact {
                let Some(reference) = repo
                    .try_find_reference(name.as_str())
                    .map_err(native_err)?
                    .filter(|reference| reference.name().as_bstr() == name.as_str())
                else {
                    continue;
                };
                let target = reference.target().into_owned();
                if let Some(expected) = expected {
                    let expected = Target::Object(parse_oid(expected)?);
                    if target != expected {
                        return Err(WorktreeError::InvalidOperation(format!(
                            "ref `{name}` moved since it was inspected; nothing was deleted"
                        )));
                    }
                }
                found.insert(name.clone(), target);
            }
            let edits = found
                .iter()
                .map(|(name, target)| {
                    Ok(RefEdit {
                        change: Change::Delete {
                            expected: PreviousValue::MustExistAndMatch(target.clone()),
                            log: RefLog::AndReference,
                        },
                        name: full_name(name)?,
                        deref: false,
                    })
                })
                .collect::<WorktreeResult<Vec<_>>>()?;
            if !edits.is_empty() {
                repo.edit_references(edits).map_err(native_err)?;
            }
            Ok(found.into_keys().collect())
        })
        .await
        .map_err(native_err)?
    }

    async fn apply_integration(
        &self,
        prepared: crate::worktree::integrate::PreparedIntegration,
    ) -> WorktreeResult<crate::worktree::integrate::ApplyOutcome> {
        tokio::task::spawn_blocking(move || crate::worktree::apply::apply_blocking(prepared))
            .await
            .map_err(native_err)?
    }

    async fn run_integration_hooks(
        &self,
        request: crate::worktree::hooks::HookRequest,
    ) -> WorktreeResult<crate::worktree::hooks::HookOutcome> {
        crate::worktree::hooks::run_hooks(request, crate::worktree::hooks::HOOK_TIMEOUT).await
    }

    async fn finalize_integration(
        &self,
        request: crate::worktree::integrate::FinalizeRequest,
    ) -> WorktreeResult<crate::worktree::integrate::FinalizeOutcome> {
        let checkout = request.applied.prepared.checkout.clone();
        let operation_id = request.applied.operation_id.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            crate::worktree::finalize::finalize_blocking(request)
        })
        .await
        .map_err(native_err)??;
        if matches!(
            outcome,
            crate::worktree::integrate::FinalizeOutcome::Integrated(_)
        ) && let Some(problem) = crate::worktree::hooks::run_post_commit(
            checkout,
            operation_id,
            crate::worktree::hooks::HOOK_TIMEOUT,
        )
        .await
        {
            tracing::warn!(problem, "post-commit hook failed; the integration stands");
        }
        Ok(outcome)
    }

    async fn recover_integration(
        &self,
        checkout: &Path,
    ) -> WorktreeResult<crate::worktree::integrate::RecoveryOutcome> {
        let checkout = checkout.to_path_buf();
        tokio::task::spawn_blocking(move || crate::worktree::recover::recover_blocking(&checkout))
            .await
            .map_err(native_err)?
    }
}

/// Whether sparse checkout is active for this repository handle: either
/// `core.sparseCheckout` is enabled (any Git boolean spelling) or the
/// handle's private Git directory carries `info/sparse-checkout` patterns
/// (gix only copies those into a new worktree when they are active).
pub(crate) fn repo_is_sparse(repo: &gix::Repository) -> bool {
    repo.config_snapshot()
        .boolean("core.sparseCheckout")
        .unwrap_or(false)
        || repo
            .git_dir()
            .join("info")
            .join("sparse-checkout")
            .is_file()
}

fn sparse_unsupported_error(what: &str) -> WorktreeError {
    WorktreeError::InvalidOperation(format!(
        "cannot create an isolated worktree: sparse checkout is enabled for {what}; \
         sparse checkouts are unsupported in this version (new worktrees would inherit \
         the sparse patterns and absent paths would be mistaken for deletions)"
    ))
}

/// Attached branch (short name) of a checkout repository, if any.
fn repo_branch_of(checkout: &gix::Repository) -> Option<String> {
    checkout.head_name().ok()?.and_then(|full| {
        String::from_utf8(full.as_bstr().to_vec())
            .ok()
            .and_then(|name| name.strip_prefix("refs/heads/").map(str::to_string))
    })
}

pub(crate) fn internal_signature() -> gix::actor::Signature {
    gix::actor::Signature {
        name: INTERNAL_COMMIT_NAME.into(),
        email: INTERNAL_COMMIT_EMAIL.into(),
        time: gix::date::Time::now_local_or_utc(),
    }
}

/// How a directory-walk entry should be counted for status and capture.
pub(crate) enum DirwalkDisposition {
    Ignored(String),
    Untracked(String),
}

pub(crate) fn classify_dirwalk_entry(entry: &gix::dir::Entry) -> Option<DirwalkDisposition> {
    if !matches!(
        entry.disk_kind,
        Some(gix::dir::entry::Kind::File | gix::dir::entry::Kind::Symlink)
    ) {
        return None;
    }
    let path = entry.rela_path.to_string();
    match entry.status {
        gix::dir::entry::Status::Ignored(_) => Some(DirwalkDisposition::Ignored(path)),
        gix::dir::entry::Status::Untracked => Some(DirwalkDisposition::Untracked(path)),
        _ => None,
    }
}

/// The trackable kinds of working-tree files, with the executable bit
/// resolved from filesystem metadata (gix's own `Kind` does not carry it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Symlink,
    Executable,
    Regular,
}

fn file_kind_from_metadata(md: &std::fs::Metadata) -> FileKind {
    if md.file_type().is_symlink() {
        FileKind::Symlink
    } else if is_executable(md) {
        FileKind::Executable
    } else {
        FileKind::Regular
    }
}

/// Checkout-relative path of a HEAD-tree vs index change.
/// HEAD's root tree id, or `None` when HEAD is unborn.
pub(crate) fn head_tree_id(repo: &gix::Repository) -> WorktreeResult<Option<gix::hash::ObjectId>> {
    match repo.head_id() {
        Ok(id) => {
            let commit = repo.find_commit(id).map_err(native_err)?;
            Ok(Some(commit.tree_id().map_err(native_err)?.detach()))
        }
        Err(err) if is_not_found(&err) => Ok(None),
        Err(err) => Err(native_err(err)),
    }
}

/// Flatten a tree into `path -> (index mode, object id)`, recursing into
/// subtrees. Runs on the calling thread only.
pub(crate) fn flatten_tree(
    repo: &gix::Repository,
    tree_id: gix::hash::ObjectId,
    out: &mut FlatTree,
    prefix: &str,
) -> WorktreeResult<()> {
    let tree = repo.find_tree(tree_id).map_err(native_err)?;
    for entry in tree.iter() {
        let entry = entry.map_err(native_err)?;
        let path: gix::bstr::BString = if prefix.is_empty() {
            entry.filename().to_owned()
        } else {
            format!("{}/{}", prefix, entry.filename()).into()
        };
        if entry.mode().kind() == gix::objs::tree::EntryKind::Tree {
            flatten_tree(repo, entry.oid().into(), out, &path.to_string())?;
        } else {
            let mode = match entry.mode().kind() {
                gix::objs::tree::EntryKind::Link => gix::index::entry::Mode::SYMLINK,
                gix::objs::tree::EntryKind::BlobExecutable => {
                    gix::index::entry::Mode::FILE_EXECUTABLE
                }
                gix::objs::tree::EntryKind::Commit => gix::index::entry::Mode::COMMIT,
                _ => gix::index::entry::Mode::FILE,
            };
            out.insert(path, (mode, entry.oid().into()));
        }
    }
    Ok(())
}

/// Peel a resolved revision to its tree, accepting commits and trees.
pub(crate) fn peel_to_tree(
    repo: &gix::Repository,
    id: gix::hash::ObjectId,
) -> WorktreeResult<gix::hash::ObjectId> {
    Ok(repo
        .find_object(id)
        .map_err(native_err)?
        .peel_to_kind(gix::object::Kind::Tree)
        .map_err(native_err)?
        .id()
        .detach())
}

/// Diff two immutable trees into sorted path/kind pairs by flattening both
/// trees and comparing path → (mode, object) maps. A path present only in
/// `tip_tree` is added, only in `base_tree` is deleted, and otherwise
/// modified when either its object id or its mode differs. Runs on the
/// calling thread only.
pub(crate) fn changed_paths_between_trees(
    repo: &gix::Repository,
    base_tree: gix::hash::ObjectId,
    tip_tree: gix::hash::ObjectId,
) -> WorktreeResult<Vec<ChangedPath>> {
    let mut base = FlatTree::new();
    flatten_tree(repo, base_tree, &mut base, "")?;
    let mut tip = FlatTree::new();
    flatten_tree(repo, tip_tree, &mut tip, "")?;
    Ok(diff_flattened(&base, &tip))
}

/// A tree flattened to `path -> (index mode, object id)`.
pub(crate) type FlatTree =
    std::collections::HashMap<gix::bstr::BString, (gix::index::entry::Mode, gix::hash::ObjectId)>;

/// Diff two flattened trees without rename detection; sorted by path.
pub(crate) fn diff_flattened(base: &FlatTree, tip: &FlatTree) -> Vec<ChangedPath> {
    let mut changes: Vec<ChangedPath> = Vec::with_capacity(base.len().max(tip.len()));
    for (path, (tip_mode, tip_oid)) in tip {
        match base.get(path) {
            None => changes.push(ChangedPath {
                path: path.to_string(),
                kind: ChangeKind::Added,
            }),
            Some((base_mode, base_oid)) => {
                if base_oid != tip_oid || base_mode != tip_mode {
                    changes.push(ChangedPath {
                        path: path.to_string(),
                        kind: ChangeKind::Modified,
                    });
                }
            }
        }
    }
    for path in base.keys() {
        if !tip.contains_key(path) {
            changes.push(ChangedPath {
                path: path.to_string(),
                kind: ChangeKind::Deleted,
            });
        }
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    changes
}

/// [`GixRepoOps`]'s capture, with the large-file threshold as a parameter so
/// tests can lower it without a field on the public unit struct.
pub(crate) async fn capture_with_threshold(
    checkout: &Path,
    commit_message: &str,
    threshold: u64,
) -> WorktreeResult<(CapturedWorkingState, CaptureStats)> {
    let checkout = checkout.to_path_buf();
    let commit_message = commit_message.to_string();
    let mut ctx = CaptureCtx {
        threshold,
        stats: CaptureStats::default(),
    };
    tokio::task::spawn_blocking(move || {
        // The directory walk emits untracked files explicitly, so the
        // repository's `status.showUntrackedFiles` cannot hide content.
        let repo = open_checkout(&checkout)?;
        let head = repo.head_id().map_err(|err| {
            if is_not_found(&err) {
                WorktreeError::InvalidOperation(
                    "cannot capture baseline: checkout has no commits (unborn HEAD)".into(),
                )
            } else {
                native_err(err)
            }
        })?;
        let source_head = head.detach();
        let head_commit = repo.find_commit(head).map_err(native_err)?;
        let head_tree = head_commit.tree_id().map_err(native_err)?.detach();

        // Seed a private index from HEAD and reconcile it with actual
        // working contents (deletions, modifications, untracked
        // non-ignored files), never touching the real index.
        let mut private_index =
            gix::index::State::from_tree(&head_tree, &repo.objects, Default::default())
                .map_err(native_err)?;

        // Reject active submodules before touching the working tree: a
        // gitlink checkout is a directory and cannot be read as blob
        // content.
        reject_gitlinks(&repo, head_tree)?;

        let (ignored_files, kept) = classify_and_reconcile(&repo, &mut private_index, &mut ctx)?;

        // Reject candidate paths whose effective attributes select an
        // external filter (Git LFS or any custom clean/smudge process);
        // resolution covers nested `.gitattributes`, Git-directory
        // attributes, and macros.
        reject_external_filter_paths(&repo, &private_index, &kept)?;

        let tree = write_tree_from_index_counted(&repo, &private_index, &kept, &mut ctx.stats)?;

        let (commit, created_commit) = if tree == head_tree {
            (source_head, false)
        } else {
            let signature = internal_signature();
            let commit = gix::objs::Commit {
                tree,
                parents: vec![source_head].into(),
                author: signature.clone(),
                committer: signature,
                encoding: None,
                message: commit_message.as_bytes().into(),
                extra_headers: Default::default(),
            };
            let commit = write_object_counted(&repo, &commit, &mut ctx.stats)?;
            (commit, true)
        };

        Ok((
            CapturedWorkingState {
                source_head: source_head.to_string(),
                tree: tree.to_string(),
                commit: commit.to_string(),
                created_commit,
                ignored_files,
            },
            ctx.stats,
        ))
    })
    .await
    .map_err(native_err)?
}

/// Counters and tuning of one capture.
struct CaptureCtx {
    /// Files of at least this many bytes are hashed before they are written.
    threshold: u64,
    stats: CaptureStats,
}

/// Classify the working tree and reconcile the private index with actual
/// working contents.
///
/// Equivalent to `git add -A` against the private index, reading each file
/// raw: tracked files use their working contents (deletions applied),
/// non-ignored untracked files are added, ignored untracked files stay
/// excluded and are reported. A tracked file is only read when its
/// real-index entry cannot vouch for it (see [`reuse_predicate`]); otherwise
/// the entry's object id is taken and only the mode comes from the disk.
fn classify_and_reconcile(
    repo: &gix::Repository,
    private_index: &mut gix::index::State,
    ctx: &mut CaptureCtx,
) -> WorktreeResult<(Vec<String>, std::collections::HashSet<gix::bstr::BString>)> {
    let worktree = repo
        .workdir()
        .ok_or_else(|| native_err("bare repository has no working tree"))?
        .to_path_buf();

    // Union tracked membership: HEAD-seeded private index plus the real
    // index's paths (staged files absent from HEAD stay capture candidates;
    // the real index itself is never modified). Unmerged entries are
    // rejected before capture, so only stage-0 entries are considered. A
    // missing index file (fresh checkout without a staging write) means an
    // empty union source.
    let mut real_index = open_real_index(repo)?;
    let mut kept: std::collections::HashSet<gix::bstr::BString> = Default::default();
    let mut additional: Vec<(gix::bstr::BString, gix::index::entry::Stat)> = Vec::new();
    if let Some(real_index) = &real_index {
        for entry in real_index.entries() {
            if entry.stage() != gix::index::entry::Stage::Unconflicted {
                continue;
            }
            let path = entry.path(real_index);
            if private_index.entry_index_by_path(path).is_err() {
                additional.push((path.to_vec().into(), entry.stat));
            }
        }
    }
    for (path, stat) in additional {
        private_index.dangerously_push_entry(
            stat,
            gix::hash::ObjectId::null(private_index.object_hash()),
            gix::index::entry::Flags::empty(),
            gix::index::entry::Mode::FILE,
            path.as_bstr(),
        );
        // Deliberately not added to `kept` here: a staged addition is only
        // captured once its working contents are read below. A file that
        // was staged (or marked intent-to-add) and then deleted from disk
        // stays out of `kept`, so the placeholder null object id is never
        // serialized into the tree.
    }
    private_index.sort_entries();

    // Refresh tracked entries against actual disk contents; drop deletions.
    let tracked_paths: Vec<gix::bstr::BString> = private_index
        .entries()
        .iter()
        .map(|entry| entry.path(private_index).to_vec().into())
        .collect();
    let stat_opts = repo.stat_options().map_err(native_err)?;
    let empty_index = gix::index::State::new(repo.object_hash());
    // Real-index positions whose recorded kind matches the disk: the
    // directory walk below may take those at face value.
    let mut uptodate: Vec<usize> = Vec::new();
    {
        let real_state: &gix::index::State = real_index.as_deref().unwrap_or(&empty_index);
        let index_timestamp = real_state.timestamp();
        let mut conversions: Option<ConversionDetector<'_>> = None;
        let entries = private_index.entries_mut();
        for (entry, path) in entries.iter_mut().zip(&tracked_paths) {
            let abs = worktree.join(gix_pathbuf(path.as_bstr()));
            // Deleted from the working tree: excluded from the baseline.
            // Directories (e.g. an uncaught gitlink checkout) are never
            // read as blob content.
            let md = match gix::index::fs::Metadata::from_path_no_follow(&abs) {
                Ok(md) if !md.is_dir() => md,
                _ => continue,
            };
            let real_position = real_state.entry_index_by_path(path.as_bstr()).ok();
            let real_entry = real_position.map(|position| &real_state.entries()[position]);
            if let (Some(position), Some(real_entry)) = (real_position, real_entry) {
                let recorded = index_kind(real_entry.mode);
                if recorded.is_some() && recorded == disk_kind(&md) {
                    uptodate.push(position);
                }
            }
            // Cheap stat rules first; resolve attributes, then the blob's
            // header size, only for entries that would otherwise be reused.
            let reused =
                if reuse_predicate(real_entry, &md, index_timestamp, stat_opts, false, true) {
                    if conversions.is_none() {
                        conversions = Some(ConversionDetector::new(repo, real_state)?);
                    }
                    let converts = conversions
                        .as_mut()
                        .expect("initialized above")
                        .has_conversion(path.as_bstr())?;
                    // Header lookup only: no blob content is read.
                    let size_matches = !converts
                        && real_entry.is_some_and(|real_entry| {
                            blob_size_matches(repo, real_entry.id, md.len())
                        });
                    reuse_predicate(
                        real_entry,
                        &md,
                        index_timestamp,
                        stat_opts,
                        converts,
                        size_matches,
                    )
                    .then(|| real_entry.map(|real_entry| real_entry.id))
                    .flatten()
                } else {
                    None
                };
            let kind = file_kind_on_disk(&abs)?;
            entry.id = match reused {
                Some(id) => {
                    ctx.stats.reused_index_entries += 1;
                    id
                }
                None => write_blob_from_disk(repo, &abs, &md, ctx)?,
            };
            entry.mode = index_mode_for(kind);
            kept.insert(path.clone());
        }
    }
    if let Some(index) = real_index.as_mut() {
        mark_uptodate(index, &uptodate);
    }

    // Untracked and ignored files, with the ignore-aware directory walk
    // over the real index.
    let walk = walk_untracked_and_ignored(repo, real_index.as_deref().unwrap_or(&empty_index))?;

    // Add non-ignored untracked files.
    for path in walk.untracked {
        if private_index.entry_index_by_path(path.as_bstr()).is_ok() {
            continue;
        }
        let abs = worktree.join(gix_pathbuf(path.as_bstr()));
        let md = gix::index::fs::Metadata::from_path_no_follow(&abs)
            .map_err(|err| read_err(err, &abs))?;
        let kind = file_kind_on_disk(&abs)?;
        let oid = write_blob_from_disk(repo, &abs, &md, ctx)?;
        let stat = gix::index::entry::Stat::default();
        kept.insert(path.clone());
        private_index.dangerously_push_entry(
            stat,
            oid,
            gix::index::entry::Flags::empty(),
            index_mode_for(kind),
            path.as_bstr(),
        );
    }
    private_index.sort_entries();

    let mut ignored = walk.ignored;
    ignored.sort();
    Ok((ignored, kept))
}

/// The refusal of a removal or prune of a checkout Git keeps locked.
pub(crate) fn registration_locked_error(checkout: &Path) -> WorktreeError {
    WorktreeError::InvalidOperation(format!(
        "Git keeps the registration of {}: it is locked (`git worktree unlock` releases it)",
        checkout.display()
    ))
}

/// Whether a registered worktree base path names `target`. A vanished
/// checkout cannot be canonicalized, so compare its canonical parent plus
/// file name, falling back to the literal spelling.
fn same_checkout_path(base: &Path, target: &Path) -> bool {
    if base == target {
        return true;
    }
    let normalize = |path: &Path| -> PathBuf {
        match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => std::fs::canonicalize(parent)
                .map(|parent| parent.join(name))
                .unwrap_or_else(|_| path.to_path_buf()),
            _ => path.to_path_buf(),
        }
    };
    normalize(base) == normalize(target)
}

pub(crate) fn gix_pathbuf(path: &gix::bstr::BStr) -> PathBuf {
    // Platform-aware conversion (raw bytes on Unix, UTF-8 + separator
    // normalization elsewhere); compiles on every target.
    match gix::path::from_bstr(path) {
        Ok(path) => path.into_owned(),
        // Only reachable on non-Unix targets for ill-formed UTF-8; the
        // lossy spelling then simply fails the later filesystem access.
        Err(_) => PathBuf::from(path.to_string()),
    }
}

/// Index mode spelling of a submodule gitlink (`160000`).
const GITLINK_MODE: &str = "160000";

/// Find the first submodule gitlink in `tree_id`, by tree entry kind —
/// active submodules are rejected whether or not `.gitmodules` exists.
fn find_gitlink_in_tree(
    repo: &gix::Repository,
    tree_id: gix::hash::ObjectId,
    prefix: &str,
) -> WorktreeResult<Option<String>> {
    let tree = repo.find_tree(tree_id).map_err(native_err)?;
    for entry in tree.iter() {
        let entry = entry.map_err(native_err)?;
        let path = if prefix.is_empty() {
            entry.filename().to_string()
        } else {
            format!("{prefix}/{}", entry.filename())
        };
        if entry.mode().kind() == gix::objs::tree::EntryKind::Commit {
            return Ok(Some(path));
        }
        if entry.mode().kind() == gix::objs::tree::EntryKind::Tree
            && let Some(found) = find_gitlink_in_tree(repo, entry.oid().into(), &path)?
        {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Reject active submodules: a gitlink in the HEAD tree or in the real
/// index (regardless of a `.gitmodules` file) cannot be materialized into a
/// private baseline in this version.
fn reject_gitlinks(repo: &gix::Repository, head_tree: gix::hash::ObjectId) -> WorktreeResult<()> {
    let submodule_error = |path: String| {
        WorktreeError::InvalidOperation(format!(
            "cannot capture baseline: submodules are unsupported in this version (gitlink at `{path}`)"
        ))
    };
    if let Some(path) = find_gitlink_in_tree(repo, head_tree, "")? {
        return Err(submodule_error(path));
    }
    if repo.index_path().exists() {
        let index = repo.open_index().map_err(native_err)?;
        for entry in index.entries() {
            if entry.stage() != gix::index::entry::Stage::Unconflicted {
                continue;
            }
            if format!("{:o}", entry.mode) == GITLINK_MODE {
                return Err(submodule_error(
                    entry.path(&index).to_str_lossy().into_owned(),
                ));
            }
        }
    }
    Ok(())
}

/// Reject candidate paths whose effective attributes select an external
/// filter process, e.g. Git LFS (`filter=lfs`) or a custom clean/smudge
/// filter. Resolution uses gix's attribute stack — in-tree `.gitattributes`
/// files at any depth, `$GIT_DIR/info/attributes`, global attribute files,
/// and `[attr]` macros — never a root-file text scan, so support decisions
/// match Git's own attribute semantics.
fn reject_external_filter_paths(
    repo: &gix::Repository,
    private_index: &gix::index::State,
    kept: &std::collections::HashSet<gix::bstr::BString>,
) -> WorktreeResult<()> {
    let Some(found) = find_external_filter(
        repo,
        private_index,
        kept.iter().map(|p| p.as_bstr()),
        AttributeSource::WorktreeThenIdMapping,
    )?
    else {
        return Ok(());
    };
    let path = found.path.to_str_lossy();
    Err(WorktreeError::InvalidOperation(
        if found.filter.as_bytes() == b"lfs" {
            format!(
                "cannot capture baseline: Git LFS content is unsupported in this version \
                 (path `{path}` resolves to filter=lfs)"
            )
        } else {
            format!(
                "cannot capture baseline: external filter processes are unsupported in \
                 this version (path `{path}` resolves to filter={})",
                found.filter.to_str_lossy()
            )
        },
    ))
}

/// A path whose effective attributes select an external filter process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExternalFilter {
    pub path: gix::bstr::BString,
    pub filter: gix::bstr::BString,
}

pub(crate) use gix::worktree::stack::state::attributes::Source as AttributeSource;

/// First of `paths` whose effective `filter` attribute names an external
/// process, resolved through the attribute stack over `index`. `source`
/// selects where `.gitattributes` files come from: capture reads the
/// worktree first, result acceptance reads the objects of the tree `index`
/// was built from. Shared so both apply the same support rules.
pub(crate) fn find_external_filter<'a>(
    repo: &gix::Repository,
    index: &gix::index::State,
    paths: impl IntoIterator<Item = &'a gix::bstr::BStr>,
    source: AttributeSource,
) -> WorktreeResult<Option<ExternalFilter>> {
    let mut stack = repo.attributes_only(index, source).map_err(native_err)?;
    let collection = stack.attributes_collection();
    let mut outcome = gix::attrs::search::Outcome::default();
    outcome.initialize_with_selection(collection, ["filter"]);
    for path in paths {
        let platform = stack.at_path(gix_pathbuf(path), None).map_err(native_err)?;
        if !platform.matching_attributes(&mut outcome) {
            continue;
        }
        for matched in outcome.iter_selected() {
            let assignment = &matched.assignment;
            if assignment.name.as_str() != "filter" {
                continue;
            }
            if let gix::attrs::StateRef::Value(value) = &assignment.state {
                return Ok(Some(ExternalFilter {
                    path: path.to_owned(),
                    filter: value.as_bstr().to_owned(),
                }));
            }
        }
    }
    Ok(None)
}

#[cfg(unix)]
fn is_executable(md: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    md.permissions().mode() & 0o111 != 0
}

/// Platforms without an executable permission bit never record one.
#[cfg(not(unix))]
fn is_executable(_md: &std::fs::Metadata) -> bool {
    false
}

/// Whether the object database holds `id`. Unlike `Repository::has_object`
/// this does not treat the empty tree as always present, so a baseline of an
/// all-deleted checkout still stores its (empty) root tree, as before.
fn odb_has(repo: &gix::Repository, id: gix::hash::ObjectId) -> bool {
    gix::objs::Exists::exists(&repo.objects, &id)
}

/// Store a blob of `bytes` unless the repository already holds it. The id
/// is computed and checked first so nothing known is written, and a write
/// is counted.
fn write_blob_counted(
    repo: &gix::Repository,
    bytes: &[u8],
    stats: &mut CaptureStats,
) -> WorktreeResult<gix::hash::ObjectId> {
    let id = gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, bytes)
        .map_err(native_err)?;
    if !odb_has(repo, id) {
        gix::objs::Write::write_buf_with_known_id(&repo.objects, gix::objs::Kind::Blob, bytes, id)
            .map_err(native_err)?;
        stats.objects_written += 1;
    }
    Ok(id)
}

/// Hash-first write of any object (trees, the baseline commit).
fn write_object_counted(
    repo: &gix::Repository,
    object: &impl gix::objs::WriteTo,
    stats: &mut CaptureStats,
) -> WorktreeResult<gix::hash::ObjectId> {
    let mut buf = Vec::new();
    object.write_to(&mut buf).map_err(native_err)?;
    let id =
        gix::objs::compute_hash(repo.object_hash(), object.kind(), &buf).map_err(native_err)?;
    if !odb_has(repo, id) {
        gix::objs::Write::write_buf_with_known_id(&repo.objects, object.kind(), &buf, id)
            .map_err(native_err)?;
        stats.objects_written += 1;
    }
    Ok(id)
}

/// Store the raw working bytes of the file or symlink at `abs` as a blob,
/// hash-first. Files below the threshold are read into memory once. Larger
/// files are hashed by streaming, and only read a second time to be written
/// when the repository does not hold the blob; a file that changed between
/// the two reads fails the attempt.
fn write_blob_from_disk(
    repo: &gix::Repository,
    abs: &Path,
    md: &gix::index::fs::Metadata,
    ctx: &mut CaptureCtx,
) -> WorktreeResult<gix::hash::ObjectId> {
    if md.is_symlink() {
        let target = std::fs::read_link(abs).map_err(|err| read_err(err, abs))?;
        // Symlink targets are stored as raw path bytes (Git's convention).
        let target = gix::path::into_bstr(target.as_path()).map_err(native_err)?;
        let bytes: &[u8] = &target;
        ctx.stats.files_read += 1;
        ctx.stats.bytes_read += bytes.len() as u64;
        return write_blob_counted(repo, bytes, &mut ctx.stats);
    }
    if md.len() < ctx.threshold {
        let bytes = std::fs::read(abs).map_err(|err| read_err(err, abs))?;
        ctx.stats.files_read += 1;
        ctx.stats.bytes_read += bytes.len() as u64;
        return write_blob_counted(repo, &bytes, &mut ctx.stats);
    }

    let (hashed, size) = hash_file_stream(repo, abs)?;
    ctx.stats.files_read += 1;
    ctx.stats.bytes_read += size;
    if odb_has(repo, hashed) {
        return Ok(hashed);
    }
    let file = std::fs::File::open(abs).map_err(|err| read_err(err, abs))?;
    let mut reader = std::io::Read::take(std::io::BufReader::new(file), size);
    let written =
        gix::objs::Write::write_stream(&repo.objects, gix::objs::Kind::Blob, size, &mut reader)
            .map_err(|err| {
                // A shrunken file cannot supply the declared length.
                match std::fs::metadata(abs) {
                    Ok(now) if now.len() == size => native_err(err),
                    _ => changed_during_capture(format!(
                        "{} changed while it was written",
                        abs.display()
                    )),
                }
            })?;
    ctx.stats.bytes_read += size;
    if written != hashed {
        return Err(changed_during_capture(format!(
            "{} changed between its hash and its write",
            abs.display()
        )));
    }
    ctx.stats.objects_written += 1;
    Ok(written)
}

/// The recorded kind of the file at `abs`, from its own metadata: the
/// executable bit is any execute permission, as capture always took it.
fn file_kind_on_disk(abs: &Path) -> WorktreeResult<FileKind> {
    std::fs::symlink_metadata(abs)
        .map(|md| file_kind_from_metadata(&md))
        .map_err(|err| read_err(err, abs))
}

fn index_mode_for(kind: FileKind) -> gix::index::entry::Mode {
    match kind {
        FileKind::Symlink => gix::index::entry::Mode::SYMLINK,
        FileKind::Executable => gix::index::entry::Mode::FILE_EXECUTABLE,
        FileKind::Regular => gix::index::entry::Mode::FILE,
    }
}

/// Write a tree object from the private index (staged snapshot semantics).
///
/// Only paths in `kept` are included: tracked files that still exist on
/// disk plus every unioned/untracked addition made during reconciliation.
pub(crate) fn write_tree_from_index(
    repo: &gix::Repository,
    index: &gix::index::State,
    kept: &std::collections::HashSet<gix::bstr::BString>,
) -> WorktreeResult<gix::hash::ObjectId> {
    write_tree_from_index_counted(repo, index, kept, &mut CaptureStats::default())
}

/// [`write_tree_from_index`] that writes only trees the repository lacks and
/// counts those writes.
fn write_tree_from_index_counted(
    repo: &gix::Repository,
    index: &gix::index::State,
    kept: &std::collections::HashSet<gix::bstr::BString>,
    stats: &mut CaptureStats,
) -> WorktreeResult<gix::hash::ObjectId> {
    #[derive(Default)]
    struct Dir {
        entries: std::collections::BTreeMap<gix::bstr::BString, TreeItem>,
    }
    enum TreeItem {
        File {
            oid: gix::hash::ObjectId,
            mode: gix::index::entry::Mode,
        },
        Dir(Dir),
    }

    let mut root = Dir::default();
    for entry in index.entries() {
        let path: gix::bstr::BString = entry.path(index).to_vec().into();
        if !kept.contains(&path) {
            continue;
        }
        let mut components: Vec<&gix::bstr::BStr> = path
            .as_bstr()
            .split(|byte| *byte == b'/')
            .map(gix::bstr::BStr::new)
            .collect();
        let file_name = components
            .pop()
            .ok_or_else(|| WorktreeError::InvalidOperation("empty index entry path".into()))?;
        let mut dir = &mut root;
        for component in components {
            let next = dir
                .entries
                .entry(component.to_owned())
                .or_insert_with(|| TreeItem::Dir(Dir::default()));
            match next {
                TreeItem::Dir(d) => dir = d,
                TreeItem::File { .. } => {
                    return Err(WorktreeError::InvalidOperation(
                        "index contains a file where a directory is required".into(),
                    ));
                }
            }
        }
        dir.entries.insert(
            file_name.to_owned(),
            TreeItem::File {
                oid: entry.id,
                mode: entry.mode,
            },
        );
    }

    fn write_dir(
        repo: &gix::Repository,
        dir: &Dir,
        stats: &mut CaptureStats,
    ) -> WorktreeResult<gix::hash::ObjectId> {
        let mut entries: Vec<gix::objs::tree::Entry> = Vec::new();
        for (name, item) in &dir.entries {
            let (mode, oid) = match item {
                TreeItem::Dir(d) => (EntryKind::Tree, write_dir(repo, d, stats)?),
                TreeItem::File { oid, mode } => {
                    let kind = if *mode == gix::index::entry::Mode::DIR {
                        EntryKind::Tree
                    } else if *mode == gix::index::entry::Mode::COMMIT {
                        EntryKind::Commit
                    } else if *mode == gix::index::entry::Mode::SYMLINK {
                        EntryKind::Link
                    } else if *mode == gix::index::entry::Mode::FILE_EXECUTABLE {
                        EntryKind::BlobExecutable
                    } else {
                        EntryKind::Blob
                    };
                    (kind, *oid)
                }
            };
            entries.push(gix::objs::tree::Entry {
                mode: mode.into(),
                filename: name.clone(),
                oid,
            });
        }
        // Git orders tree entries with directories compared as `name/`
        // (so `foo.c` precedes the directory `foo`); a plain filename
        // `BTreeMap` order is not canonical. `Entry`'s `Ord` implements
        // Git's rule and the serializer does not sort for us.
        entries.sort();
        let tree = gix::objs::Tree { entries };
        write_object_counted(repo, &tree, stats)
    }

    write_dir(repo, &root, stats)
}

/// Commit message of baseline captures.
pub const BASELINE_COMMIT_MESSAGE: &str = "QueryMT private baseline";
const INTERNAL_COMMIT_NAME: &str = "QueryMT";
const INTERNAL_COMMIT_EMAIL: &str = "querymt@localhost";

/// Validate a Git ref name without any command execution: no option-like
/// prefixes, no metacharacters, no ASCII control characters.
///
/// Managed refs never reach a shell; names are validated at the typed
/// boundary so malformed identifiers fail before any repository access.
/// The [`WorktreeError::GitCommand`] carrier is kept for message
/// compatibility: `argv` holds the rejected name, not a real command.
pub fn validate_ref_name(name: &str) -> WorktreeResult<()> {
    let invalid = |reason: &str| WorktreeError::GitCommand {
        argv: name.to_string(),
        status: "validation rejected".to_string(),
        stderr: format!("invalid ref name ({reason})"),
    };

    if name.is_empty() {
        return Err(invalid("empty"));
    }
    // Option injection: `-rf`, `--upload-pack=…`, …
    if name.starts_with('-') {
        return Err(invalid("must not start with '-'"));
    }
    if name.starts_with('/') || name.ends_with('/') {
        return Err(invalid("must not start or end with '/'"));
    }
    if name.ends_with('.') {
        return Err(invalid("must not end with '.'"));
    }
    if name.ends_with(".lock") {
        return Err(invalid("must not end with '.lock'"));
    }
    if name.contains("..") {
        return Err(invalid("must not contain '..'"));
    }
    if name.contains("@{") {
        return Err(invalid("must not contain '@{'"));
    }
    if name.contains("//") {
        return Err(invalid("must not contain '//'"));
    }
    if name.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(invalid("must not contain control characters"));
    }
    if let Some(bad) = name
        .chars()
        .find(|c| matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
    {
        return Err(invalid(&format!("must not contain '{bad}'")));
    }
    Ok(())
}

/// Fault-injectable wrapper around any [`RepositoryOps`] implementation.
///
/// Tests arm deterministic failures at named operation boundaries so
/// allocation/capture/lifecycle error handling is exercised without
/// constructing argv, fabricating porcelain output, or depending on a Git
/// executable.
pub struct FaultInjectingRepoOps {
    inner: Arc<dyn RepositoryOps>,
    failures: std::sync::Mutex<std::collections::HashMap<FailurePoint, (usize, String)>>,
    removal_modes: std::sync::Mutex<Vec<RemoveCheckout>>,
}

/// Named operation boundaries at which failures can be injected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailurePoint {
    ResolveCommit,
    BranchTip,
    CreateBranch,
    DeleteBranch,
    DeleteBranchIfUnchanged,
    SetRef,
    CreateRefIfAbsent,
    ListWorktrees,
    AddWorktree,
    RemoveWorktree,
    PruneWorktrees,
    CheckoutStatus,
    HeadCommit,
    CurrentBranch,
    CommitsBetween,
    IsAncestor,
    ChangedPaths,
    CaptureWorkingState,
    IndexManifest,
    HasUnmergedEntries,
    SparseCheckoutEnabled,
    PrepareIntegration,
    ApplyIntegration,
    RunHooks,
    FinalizeIntegration,
    /// Simulated process death inside finalization, after the hooks and
    /// before the commit object is written.
    FinalizeCommit,
    /// ... after the commit is recorded in the intent, before the
    /// reference transaction.
    FinalizeRefTransaction,
    /// ... after the reference transaction, before the real index update.
    FinalizeIndexUpdate,
    RecoverIntegration,
    ContainsResult,
    DeleteRefs,
}

impl FaultInjectingRepoOps {
    pub fn new(inner: Arc<dyn RepositoryOps>) -> Self {
        Self {
            inner,
            failures: std::sync::Mutex::new(Default::default()),
            removal_modes: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Modes of every `remove_worktree` call seen so far, in call order.
    pub fn removal_modes(&self) -> Vec<RemoveCheckout> {
        self.removal_modes
            .lock()
            .expect("removal-mode mutex")
            .clone()
    }

    /// Make the next `times` invocations of `point` fail with `message`.
    pub fn fail_next(&self, point: FailurePoint, times: usize, message: &str) {
        self.failures
            .lock()
            .expect("fault-injection mutex")
            .insert(point, (times.max(1), message.to_string()));
    }

    fn take_failure(&self, point: FailurePoint) -> Option<WorktreeError> {
        let mut failures = self.failures.lock().expect("fault-injection mutex");
        let (remaining, message) = failures.get(&point).cloned()?;
        if remaining <= 1 {
            failures.remove(&point);
        } else {
            failures.insert(point, (remaining - 1, message.clone()));
        }
        Some(WorktreeError::InvalidOperation(format!(
            "injected failure at {point:?}: {message}"
        )))
    }

    fn inner(&self) -> &Arc<dyn RepositoryOps> {
        &self.inner
    }
}

#[async_trait]
impl RepositoryOps for FaultInjectingRepoOps {
    async fn resolve_commit(
        &self,
        common_dir: &Path,
        expr: &str,
    ) -> WorktreeResult<Option<String>> {
        if let Some(err) = self.take_failure(FailurePoint::ResolveCommit) {
            return Err(err);
        }
        self.inner().resolve_commit(common_dir, expr).await
    }

    async fn branch_tip(
        &self,
        common_dir: &Path,
        branch: &ManagedBranch,
    ) -> WorktreeResult<Option<String>> {
        if let Some(err) = self.take_failure(FailurePoint::BranchTip) {
            return Err(err);
        }
        self.inner().branch_tip(common_dir, branch).await
    }

    async fn create_branch(
        &self,
        common_dir: &Path,
        branch: &ManagedBranch,
        target: &str,
    ) -> WorktreeResult<()> {
        if let Some(err) = self.take_failure(FailurePoint::CreateBranch) {
            return Err(err);
        }
        self.inner().create_branch(common_dir, branch, target).await
    }

    async fn delete_branch(&self, common_dir: &Path, branch: &ManagedBranch) -> WorktreeResult<()> {
        if let Some(err) = self.take_failure(FailurePoint::DeleteBranch) {
            return Err(err);
        }
        self.inner().delete_branch(common_dir, branch).await
    }

    async fn delete_branch_if_unchanged(
        &self,
        common_dir: &Path,
        branch: &ManagedBranch,
        expected_target: &str,
    ) -> WorktreeResult<bool> {
        if let Some(err) = self.take_failure(FailurePoint::DeleteBranchIfUnchanged) {
            return Err(err);
        }
        self.inner()
            .delete_branch_if_unchanged(common_dir, branch, expected_target)
            .await
    }

    async fn set_ref(&self, common_dir: &Path, ref_name: &str, commit: &str) -> WorktreeResult<()> {
        if let Some(err) = self.take_failure(FailurePoint::SetRef) {
            return Err(err);
        }
        self.inner().set_ref(common_dir, ref_name, commit).await
    }

    async fn create_ref_if_absent(
        &self,
        common_dir: &Path,
        ref_name: &str,
        commit: &str,
    ) -> WorktreeResult<()> {
        if let Some(err) = self.take_failure(FailurePoint::CreateRefIfAbsent) {
            return Err(err);
        }
        self.inner()
            .create_ref_if_absent(common_dir, ref_name, commit)
            .await
    }

    async fn list_worktrees(&self, common_dir: &Path) -> WorktreeResult<Vec<RegisteredWorktree>> {
        if let Some(err) = self.take_failure(FailurePoint::ListWorktrees) {
            return Err(err);
        }
        self.inner().list_worktrees(common_dir).await
    }

    async fn add_worktree(
        &self,
        common_dir: &Path,
        path: &Path,
        branch: &ManagedBranch,
    ) -> WorktreeResult<()> {
        if let Some(err) = self.take_failure(FailurePoint::AddWorktree) {
            return Err(err);
        }
        self.inner().add_worktree(common_dir, path, branch).await
    }

    async fn remove_worktree(
        &self,
        common_dir: &Path,
        path: &Path,
        mode: RemoveCheckout,
    ) -> WorktreeResult<()> {
        self.removal_modes
            .lock()
            .expect("removal-mode mutex")
            .push(mode);
        if let Some(err) = self.take_failure(FailurePoint::RemoveWorktree) {
            return Err(err);
        }
        self.inner().remove_worktree(common_dir, path, mode).await
    }

    async fn commit_tree(&self, common_dir: &Path, commit: &str) -> Option<String> {
        self.inner().commit_tree(common_dir, commit).await
    }

    async fn prune_worktrees(&self, common_dir: &Path, checkout: &Path) -> WorktreeResult<()> {
        if let Some(err) = self.take_failure(FailurePoint::PruneWorktrees) {
            return Err(err);
        }
        self.inner().prune_worktrees(common_dir, checkout).await
    }

    async fn registration_locked(
        &self,
        common_dir: &Path,
        checkout: &Path,
    ) -> WorktreeResult<bool> {
        self.inner().registration_locked(common_dir, checkout).await
    }

    async fn checkout_status(&self, checkout: &Path) -> WorktreeResult<CheckoutStatus> {
        if let Some(err) = self.take_failure(FailurePoint::CheckoutStatus) {
            return Err(err);
        }
        self.inner().checkout_status(checkout).await
    }

    async fn head_commit(&self, checkout: &Path) -> WorktreeResult<Option<String>> {
        if let Some(err) = self.take_failure(FailurePoint::HeadCommit) {
            return Err(err);
        }
        self.inner().head_commit(checkout).await
    }

    async fn current_branch(&self, checkout: &Path) -> WorktreeResult<Option<String>> {
        if let Some(err) = self.take_failure(FailurePoint::CurrentBranch) {
            return Err(err);
        }
        self.inner().current_branch(checkout).await
    }

    async fn commits_between_count(
        &self,
        common_dir: &Path,
        base: &str,
        tip: &str,
    ) -> WorktreeResult<usize> {
        if let Some(err) = self.take_failure(FailurePoint::CommitsBetween) {
            return Err(err);
        }
        self.inner()
            .commits_between_count(common_dir, base, tip)
            .await
    }

    async fn commits_between(
        &self,
        common_dir: &Path,
        base: &str,
        tip: &str,
    ) -> WorktreeResult<Vec<String>> {
        if let Some(err) = self.take_failure(FailurePoint::CommitsBetween) {
            return Err(err);
        }
        self.inner().commits_between(common_dir, base, tip).await
    }

    async fn is_ancestor(
        &self,
        common_dir: &Path,
        ancestor: &str,
        descendant: &str,
    ) -> WorktreeResult<bool> {
        if let Some(err) = self.take_failure(FailurePoint::IsAncestor) {
            return Err(err);
        }
        self.inner()
            .is_ancestor(common_dir, ancestor, descendant)
            .await
    }

    async fn changed_paths_between(
        &self,
        common_dir: &Path,
        base: &str,
        tip: &str,
    ) -> WorktreeResult<Vec<ChangedPath>> {
        if let Some(err) = self.take_failure(FailurePoint::ChangedPaths) {
            return Err(err);
        }
        self.inner()
            .changed_paths_between(common_dir, base, tip)
            .await
    }

    async fn capture_working_state(
        &self,
        checkout: &Path,
        commit_message: &str,
    ) -> WorktreeResult<CapturedWorkingState> {
        if let Some(err) = self.take_failure(FailurePoint::CaptureWorkingState) {
            return Err(err);
        }
        self.inner()
            .capture_working_state(checkout, commit_message)
            .await
    }

    async fn capture_working_state_with_stats(
        &self,
        checkout: &Path,
        commit_message: &str,
    ) -> WorktreeResult<(CapturedWorkingState, CaptureStats)> {
        if let Some(err) = self.take_failure(FailurePoint::CaptureWorkingState) {
            return Err(err);
        }
        self.inner()
            .capture_working_state_with_stats(checkout, commit_message)
            .await
    }

    async fn index_manifest(&self, checkout: &Path) -> WorktreeResult<Vec<u8>> {
        if let Some(err) = self.take_failure(FailurePoint::IndexManifest) {
            return Err(err);
        }
        self.inner().index_manifest(checkout).await
    }

    async fn has_unmerged_entries(&self, checkout: &Path) -> WorktreeResult<bool> {
        if let Some(err) = self.take_failure(FailurePoint::HasUnmergedEntries) {
            return Err(err);
        }
        self.inner().has_unmerged_entries(checkout).await
    }

    async fn unpreserved_staged_paths(
        &self,
        checkout: &Path,
        tree: &str,
    ) -> WorktreeResult<Vec<String>> {
        self.inner().unpreserved_staged_paths(checkout, tree).await
    }

    async fn sparse_checkout_enabled(&self, checkout: &Path) -> WorktreeResult<bool> {
        if let Some(err) = self.take_failure(FailurePoint::SparseCheckoutEnabled) {
            return Err(err);
        }
        self.inner().sparse_checkout_enabled(checkout).await
    }

    async fn prepare_integration(
        &self,
        request: crate::worktree::integrate::PrepareRequest,
    ) -> WorktreeResult<crate::worktree::integrate::PrepareOutcome> {
        if let Some(err) = self.take_failure(FailurePoint::PrepareIntegration) {
            return Err(err);
        }
        self.inner().prepare_integration(request).await
    }

    async fn contains_result(
        &self,
        checkout: &Path,
        baseline: &str,
        result: &str,
    ) -> WorktreeResult<bool> {
        if let Some(err) = self.take_failure(FailurePoint::ContainsResult) {
            return Err(err);
        }
        self.inner()
            .contains_result(checkout, baseline, result)
            .await
    }

    async fn delete_refs(
        &self,
        common_dir: &Path,
        prefixes: &[String],
        exact: &[(String, Option<String>)],
    ) -> WorktreeResult<Vec<String>> {
        if let Some(err) = self.take_failure(FailurePoint::DeleteRefs) {
            return Err(err);
        }
        self.inner().delete_refs(common_dir, prefixes, exact).await
    }

    async fn apply_integration(
        &self,
        prepared: crate::worktree::integrate::PreparedIntegration,
    ) -> WorktreeResult<crate::worktree::integrate::ApplyOutcome> {
        if let Some(err) = self.take_failure(FailurePoint::ApplyIntegration) {
            return Err(err);
        }
        self.inner().apply_integration(prepared).await
    }

    async fn run_integration_hooks(
        &self,
        request: crate::worktree::hooks::HookRequest,
    ) -> WorktreeResult<crate::worktree::hooks::HookOutcome> {
        if let Some(err) = self.take_failure(FailurePoint::RunHooks) {
            return Err(err);
        }
        self.inner().run_integration_hooks(request).await
    }

    async fn finalize_integration(
        &self,
        mut request: crate::worktree::integrate::FinalizeRequest,
    ) -> WorktreeResult<crate::worktree::integrate::FinalizeOutcome> {
        use crate::worktree::integrate::{FinalizeFault, FinalizeStage};
        if let Some(err) = self.take_failure(FailurePoint::FinalizeIntegration) {
            return Err(err);
        }
        // These stop inside the real finalization, like a killed process:
        // no rollback, and the `index.lock` file stays behind.
        for (point, stage) in [
            (FailurePoint::FinalizeCommit, FinalizeStage::Commit),
            (
                FailurePoint::FinalizeRefTransaction,
                FinalizeStage::RefTransaction,
            ),
            (
                FailurePoint::FinalizeIndexUpdate,
                FinalizeStage::IndexUpdate,
            ),
        ] {
            if let Some(error) = self.take_failure(point) {
                request.fault = Some(FinalizeFault { stage, error });
                break;
            }
        }
        self.inner().finalize_integration(request).await
    }

    async fn recover_integration(
        &self,
        checkout: &Path,
    ) -> WorktreeResult<crate::worktree::integrate::RecoveryOutcome> {
        if let Some(err) = self.take_failure(FailurePoint::RecoverIntegration) {
            return Err(err);
        }
        self.inner().recover_integration(checkout).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::test_support::{commit_files, in_child, init_repo, run_in_child};

    /// A repository on its first branch with the baseline `a.txt = 1`, and a
    /// result commit (baseline plus `b.txt = 2`) that is not yet on the branch.
    /// Returns the repository, the branch ref name, the baseline and the result.
    fn contains_fixture() -> (tempfile::TempDir, String, String, String) {
        use crate::worktree::test_support::git;
        let repo = init_repo();
        let baseline = commit_files(repo.path(), "baseline", &[("a.txt", "1\n")]).to_string();
        let result =
            commit_files(repo.path(), "result", &[("a.txt", "1\n"), ("b.txt", "2\n")]).to_string();
        let branch = git(repo.path(), &["symbolic-ref", "HEAD"]);
        git(repo.path(), &["update-ref", &branch, &baseline]);
        (repo, branch, baseline, result)
    }

    #[tokio::test]
    async fn contains_result_true_after_hand_fast_forward() {
        use crate::worktree::test_support::git;
        let (repo, branch, baseline, result) = contains_fixture();
        let ops = GixRepoOps::new();
        assert!(
            !ops.contains_result(repo.path(), &baseline, &result)
                .await
                .unwrap(),
            "not yet on the branch"
        );

        git(repo.path(), &["update-ref", &branch, &result]);
        assert!(
            ops.contains_result(repo.path(), &baseline, &result)
                .await
                .unwrap()
        );

        // Later unrelated commits on top keep it integrated.
        commit_files(
            repo.path(),
            "later",
            &[("a.txt", "1\n"), ("b.txt", "2\n"), ("c.txt", "3\n")],
        );
        assert!(
            ops.contains_result(repo.path(), &baseline, &result)
                .await
                .unwrap()
        );
        // A result with no change over its baseline is trivially contained.
        assert!(
            ops.contains_result(repo.path(), &baseline, &baseline)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn contains_result_false_for_unmerged_result() {
        let (repo, branch, baseline, result) = contains_fixture();
        let ops = GixRepoOps::new();
        // The branch moved on without the result's change.
        commit_files(
            repo.path(),
            "sibling",
            &[("a.txt", "1\n"), ("z.txt", "9\n")],
        );
        assert!(
            !ops.contains_result(repo.path(), &baseline, &result)
                .await
                .unwrap()
        );
        // A conflicting edit and an unknown object are `false`, not errors.
        let head = commit_files(repo.path(), "edit", &[("a.txt", "mine\n")]).to_string();
        let other = commit_files(repo.path(), "theirs", &[("a.txt", "theirs\n")]).to_string();
        crate::worktree::test_support::git(repo.path(), &["update-ref", &branch, &head]);
        assert!(
            !ops.contains_result(repo.path(), &baseline, &other)
                .await
                .unwrap()
        );
        assert!(
            !ops.contains_result(repo.path(), &baseline, &"0".repeat(40))
                .await
                .unwrap()
        );
        // Nothing was written to the checkout's index or refs.
        assert!(!repo.path().join(".git/index.lock").exists());
    }

    #[tokio::test]
    async fn contains_result_false_after_revert() {
        use crate::worktree::test_support::git;
        let (repo, branch, baseline, result) = contains_fixture();
        let ops = GixRepoOps::new();
        git(repo.path(), &["update-ref", &branch, &result]);
        assert!(
            ops.contains_result(repo.path(), &baseline, &result)
                .await
                .unwrap()
        );
        // The change was reverted on the branch: the content is gone.
        commit_files(repo.path(), "revert", &[("a.txt", "1\n")]);
        assert!(
            !ops.contains_result(repo.path(), &baseline, &result)
                .await
                .unwrap()
        );
    }

    /// A configured merge driver that keeps `HEAD`'s side (`merge=ours` with
    /// `driver = true`) must not make a missing change look contained.
    #[tokio::test]
    async fn contains_result_ignores_custom_merge_drivers() {
        use crate::worktree::test_support::git;
        let (repo, branch, baseline, _) = contains_fixture();
        git(repo.path(), &["config", "merge.ours.driver", "true"]);
        std::fs::create_dir_all(repo.path().join(".git/info")).unwrap();
        std::fs::write(
            repo.path().join(".git/info/attributes"),
            "a.txt merge=ours\n",
        )
        .unwrap();
        let result = commit_files(repo.path(), "theirs", &[("a.txt", "3\n")]).to_string();
        git(repo.path(), &["update-ref", &branch, &baseline]);
        commit_files(repo.path(), "mine", &[("a.txt", "2\n")]);
        let ops = GixRepoOps::new();
        assert!(
            !ops.contains_result(repo.path(), &baseline, &result)
                .await
                .unwrap(),
            "HEAD does not hold the result's `a.txt = 3`"
        );
    }

    /// `merge.renormalize` must not make a change of line endings that `HEAD`
    /// does not have look contained.
    #[tokio::test]
    async fn contains_result_ignores_renormalization() {
        use crate::worktree::test_support::git;
        let (repo, branch, _, _) = contains_fixture();
        git(repo.path(), &["config", "merge.renormalize", "true"]);
        std::fs::create_dir_all(repo.path().join(".git/info")).unwrap();
        std::fs::write(repo.path().join(".git/info/attributes"), "a.txt text\n").unwrap();
        let commit = |message: &str, content: &str| {
            commit_files(repo.path(), message, &[("a.txt", content)]).to_string()
        };
        let baseline = commit("base", "1\n2\n3\n4\n5\n");
        let result = commit("endings", "1\r\n2\n3\n4\n5\n");
        git(repo.path(), &["update-ref", &branch, &baseline]);
        commit("mine", "1\n2\n3\n4\nfive\n");
        assert!(
            !GixRepoOps::new()
                .contains_result(repo.path(), &baseline, &result)
                .await
                .unwrap(),
            "HEAD does not hold the result's line endings"
        );
    }

    /// Several refs go in one transaction: prefixes and exact names, and only
    /// the ones that exist.
    #[tokio::test]
    async fn delete_refs_removes_prefixes_and_names_together() {
        use crate::worktree::test_support::git;
        let (repo, _branch, baseline, result) = contains_fixture();
        let ops = GixRepoOps::new();
        let common = repo.path().join(".git");
        for name in [
            "refs/qmt/results/w1/a",
            "refs/qmt/results/w1/b",
            "refs/qmt/results/w10/a",
            "refs/qmt/baselines/w1",
        ] {
            git(repo.path(), &["update-ref", name, &result]);
        }
        git(
            repo.path(),
            &["update-ref", "refs/heads/qmt/workspace/w1", &baseline],
        );
        // Packed refs are deleted as well as loose ones.
        git(repo.path(), &["pack-refs", "--all"]);
        let qmt_refs = || {
            git(
                repo.path(),
                &[
                    "for-each-ref",
                    "--format=%(refname)",
                    "refs/qmt",
                    "refs/heads/qmt",
                ],
            )
        };
        let before = qmt_refs();

        // Unscoped prefixes are refused before anything is read.
        for bad in [
            "",
            "refs/",
            "refs/qmt/",
            "refs/qmt/results/w1",
            "refs/qmt//w1/",
        ] {
            assert!(
                ops.delete_refs(&common, &[bad.to_string()], &[])
                    .await
                    .is_err(),
                "{bad:?}"
            );
        }
        // A branch that moved since it was inspected fails the whole call.
        let moved = ops
            .delete_refs(
                &common,
                &["refs/qmt/results/w1/".to_string()],
                &[(
                    "refs/heads/qmt/workspace/w1".to_string(),
                    Some(result.clone()),
                )],
            )
            .await
            .unwrap_err();
        assert!(moved.to_string().contains("moved"), "{moved}");
        assert_eq!(qmt_refs(), before, "nothing was deleted");

        let deleted = ops
            .delete_refs(
                &common,
                &["refs/qmt/results/w1/".to_string()],
                &[
                    ("refs/qmt/baselines/w1".to_string(), None),
                    (
                        "refs/heads/qmt/workspace/w1".to_string(),
                        Some(baseline.clone()),
                    ),
                    ("refs/heads/qmt/workspace/absent".to_string(), None),
                ],
            )
            .await
            .unwrap();
        assert_eq!(
            deleted,
            [
                "refs/heads/qmt/workspace/w1",
                "refs/qmt/baselines/w1",
                "refs/qmt/results/w1/a",
                "refs/qmt/results/w1/b",
            ]
        );
        let left = git(
            repo.path(),
            &["for-each-ref", "--format=%(refname)", "refs/qmt"],
        );
        assert_eq!(left, "refs/qmt/results/w10/a");
    }

    /// Repository without any repository-local identity or hook settings.
    fn bare_config_repo() -> tempfile::TempDir {
        let tmp = tempfile::TempDir::new().unwrap();
        gix::init(tmp.path()).unwrap();
        tmp
    }

    fn canonical(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap()
    }

    /// Identity, an absolute `core.hooksPath` and `commit.gpgSign` that live
    /// only in the user's global configuration take effect for acceptance
    /// handles, from the checkout root and from a subdirectory.
    #[test]
    fn acceptance_handles_read_identity_hooks_path_and_signing_from_global_config() {
        let home = tempfile::TempDir::new().unwrap();
        let hooks = home.path().join("global-hooks");
        std::fs::write(
            home.path().join(".gitconfig"),
            format!(
                "[user]\n\tname = Global Person\n\temail = global@example.com\n\
                 [core]\n\thooksPath = {}\n[commit]\n\tgpgSign = true\n",
                hooks.display()
            ),
        )
        .unwrap();
        let repo = bare_config_repo();
        std::fs::create_dir(repo.path().join("sub")).unwrap();
        run_in_child(
            "worktree::repo_ops::tests::acceptance_global_config_child",
            &[
                ("HOME", home.path().as_os_str()),
                ("XDG_CONFIG_HOME", home.path().join("xdg").as_os_str()),
                ("QMT_TEST_REPO", repo.path().as_os_str()),
                ("QMT_TEST_HOOKS", hooks.as_os_str()),
            ],
        );
    }

    #[test]
    fn acceptance_global_config_child() {
        if !in_child() {
            return;
        }
        let repo_root = PathBuf::from(std::env::var_os("QMT_TEST_REPO").unwrap());
        let hooks = PathBuf::from(std::env::var_os("QMT_TEST_HOOKS").unwrap());
        for start in [repo_root.clone(), repo_root.join("sub")] {
            let repo = open_acceptance_checkout(&start).unwrap();
            let committer = repo.committer().expect("global identity").unwrap();
            assert_eq!(committer.name, "Global Person");
            assert_eq!(committer.email, "global@example.com");
            let author = repo.author().expect("global identity").unwrap();
            assert_eq!(author.name, "Global Person");
            assert!(
                repo.config_snapshot()
                    .boolean("commit.gpgSign")
                    .unwrap_or(false),
                "commit.gpgSign must be visible so acceptance can refuse it"
            );
            assert_eq!(hooks_dir(&repo).unwrap(), hooks);
            // Replacement refs stay disabled regardless of the wider scope.
            assert_eq!(
                repo.config_snapshot().boolean("core.useReplaceRefs"),
                Some(false)
            );
        }
        // The administrative handle must keep ignoring the same global file.
        let admin = open_checkout(&repo_root).unwrap();
        assert_eq!(admin.committer().unwrap().unwrap().name, "QueryMT");
        assert!(
            !admin
                .config_snapshot()
                .boolean("commit.gpgSign")
                .unwrap_or(false)
        );
    }

    /// A relative `core.hooksPath` resolves against the checkout root (where
    /// hooks run), also when the session started in a subdirectory.
    #[test]
    fn relative_hooks_path_resolves_against_the_checkout_root() {
        let repo = bare_config_repo();
        let config_path = repo.path().join(".git/config");
        let mut config = std::fs::read_to_string(&config_path).unwrap();
        config.push_str("\n[core]\n\thooksPath = .githooks\n");
        std::fs::write(&config_path, config).unwrap();
        std::fs::create_dir(repo.path().join("sub")).unwrap();
        let root = canonical(repo.path());

        for start in [repo.path().to_path_buf(), repo.path().join("sub")] {
            let handle = open_acceptance_checkout(&start).unwrap();
            assert_eq!(
                canonical(handle.workdir().unwrap()).join(".githooks"),
                root.join(".githooks")
            );
            assert_eq!(
                hooks_dir(&handle).unwrap(),
                handle.workdir().unwrap().join(".githooks")
            );
        }
    }

    /// Without `core.hooksPath` the hooks live in the common directory,
    /// which for a linked worktree is the shared one, not the per-worktree
    /// Git directory.
    #[test]
    fn default_hooks_dir_is_the_common_directory_hooks() {
        let repo = bare_config_repo();
        let handle = open_acceptance_checkout(repo.path()).unwrap();
        let hooks = hooks_dir(&handle).unwrap();
        assert!(hooks.ends_with("hooks"));
        assert_eq!(
            canonical(hooks.parent().unwrap()),
            canonical(&repo.path().join(".git"))
        );
    }

    /// Ambient `GIT_DIR` / `GIT_WORK_TREE` / `GIT_INDEX_FILE` redirection,
    /// environment identity and `GIT_CONFIG_*` injection cannot move the
    /// acceptance target, its index, its identity or its hook directory.
    #[test]
    fn acceptance_handles_ignore_environment_redirection() {
        let home = tempfile::TempDir::new().unwrap();
        let target = bare_config_repo();
        let decoy = bare_config_repo();
        let evil_config = home.path().join("evil.gitconfig");
        std::fs::write(
            &evil_config,
            "[user]\n\tname = Evil\n\temail = evil@example.com\n\
             [core]\n\thooksPath = /evil/hooks\n",
        )
        .unwrap();
        run_in_child(
            "worktree::repo_ops::tests::acceptance_environment_redirection_child",
            &[
                ("HOME", home.path().as_os_str()),
                ("QMT_TEST_REPO", target.path().as_os_str()),
                ("GIT_DIR", decoy.path().join(".git").as_os_str()),
                ("GIT_WORK_TREE", decoy.path().as_os_str()),
                (
                    "GIT_INDEX_FILE",
                    decoy.path().join("redirected-index").as_os_str(),
                ),
                ("GIT_COMMITTER_NAME", "Evil".as_ref()),
                ("GIT_COMMITTER_EMAIL", "evil@example.com".as_ref()),
                ("GIT_AUTHOR_NAME", "Evil".as_ref()),
                ("GIT_AUTHOR_EMAIL", "evil@example.com".as_ref()),
                ("EMAIL", "evil@example.com".as_ref()),
                ("GIT_CONFIG_GLOBAL", evil_config.as_os_str()),
                ("GIT_CONFIG_COUNT", "1".as_ref()),
                ("GIT_CONFIG_KEY_0", "core.hooksPath".as_ref()),
                ("GIT_CONFIG_VALUE_0", "/evil/hooks".as_ref()),
            ],
        );
    }

    #[test]
    fn acceptance_environment_redirection_child() {
        if !in_child() {
            return;
        }
        let target = PathBuf::from(std::env::var_os("QMT_TEST_REPO").unwrap());
        let repo = open_acceptance_checkout(&target).unwrap();
        assert_eq!(
            canonical(repo.workdir().unwrap()),
            canonical(&target),
            "GIT_DIR/GIT_WORK_TREE must not redirect the working tree"
        );
        assert_eq!(
            canonical(repo.git_dir()),
            canonical(&target.join(".git")),
            "GIT_DIR must not redirect the Git directory"
        );
        assert_eq!(
            repo.index_path().file_name().unwrap(),
            "index",
            "GIT_INDEX_FILE must not redirect the index: {:?}",
            repo.index_path()
        );
        assert_eq!(
            canonical(repo.index_path().parent().unwrap()),
            canonical(&target.join(".git")),
            "GIT_INDEX_FILE must not move the index out of the Git directory"
        );
        assert!(
            repo.committer().is_none(),
            "environment identity must be ignored, found {:?}",
            repo.committer().map(|c| c.map(|c| c.name.to_string()))
        );
        assert_eq!(
            hooks_dir(&repo).unwrap(),
            repo.common_dir().join("hooks"),
            "GIT_CONFIG_* injection must not change the hook directory"
        );
    }

    /// `commits_between(base, tip)` is `tip ^base`: with a merge tip whose
    /// parents are `base` and a sibling, only the merge and the sibling
    /// count. Commits reachable from `base` (here the shared root) must be
    /// excluded even though they are also reachable through the other
    /// parent.
    #[tokio::test]
    async fn commits_between_excludes_everything_reachable_from_base_across_merges() {
        let repo = init_repo();
        let root = commit_files(repo.path(), "root", &[("a.txt", "1")]);
        let g = gix::open(repo.path()).unwrap();
        let tree = g.find_commit(root).unwrap().tree_id().unwrap().detach();
        let mk = |parents: Vec<gix::ObjectId>, msg: &str| -> gix::ObjectId {
            g.write_object(&gix::objs::Commit {
                tree,
                parents: parents.into(),
                author: internal_signature(),
                committer: internal_signature(),
                encoding: None,
                message: msg.as_bytes().into(),
                extra_headers: Default::default(),
            })
            .unwrap()
            .detach()
        };
        let p1 = mk(vec![root], "p1");
        let p2 = mk(vec![root], "p2");
        let merge = mk(vec![p1, p2], "merge");

        let ops = GixRepoOps::new();
        let common = repo.path().join(".git");
        let mut got = ops
            .commits_between(&common, &p1.to_string(), &merge.to_string())
            .await
            .unwrap();
        got.sort();
        let mut want = vec![merge.to_string(), p2.to_string()];
        want.sort();
        assert_eq!(got, want, "root and base must not be listed");
        assert_eq!(
            ops.commits_between_count(&common, &p1.to_string(), &merge.to_string())
                .await
                .unwrap(),
            2
        );
    }

    /// Locked worktree registrations survive prune (as `git worktree
    /// prune` does) even when their checkout is missing, and the caller is
    /// told; unlocked ones are removed.
    #[tokio::test]
    async fn prune_keeps_locked_registrations_of_missing_checkouts() {
        use crate::worktree::domain::ManagedBranch;

        let repo = init_repo();
        let head = commit_files(repo.path(), "root", &[("a.txt", "1")]);
        let ops = GixRepoOps::new();
        let common = repo.path().join(".git");
        let wt_parent = tempfile::TempDir::new().unwrap();
        let checkout = wt_parent.path().join("wt");

        ops.create_branch(
            &common,
            &ManagedBranch::from_raw("locked-wt"),
            &head.to_string(),
        )
        .await
        .unwrap();
        gix::open(&common)
            .unwrap()
            .add_worktree(
                &checkout,
                gix::worktree::add::Head::Attached(
                    gix::refs::FullName::try_from("refs/heads/locked-wt").unwrap(),
                ),
                gix::progress::Discard,
                &std::sync::atomic::AtomicBool::new(false),
            )
            .unwrap();

        let admin_root = common.join("worktrees");
        let admin = std::fs::read_dir(&admin_root)
            .unwrap()
            .next()
            .expect("one registration")
            .unwrap()
            .path();
        std::fs::write(admin.join("locked"), "on removable media").unwrap();
        std::fs::remove_dir_all(&checkout).unwrap();

        let err = ops.prune_worktrees(&common, &checkout).await.unwrap_err();
        assert!(err.to_string().contains("locked"), "{err}");
        assert!(ops.registration_locked(&common, &checkout).await.unwrap());
        assert!(admin.is_dir(), "a locked registration must be kept");

        std::fs::remove_file(admin.join("locked")).unwrap();
        ops.prune_worktrees(&common, &checkout).await.unwrap();
        assert!(!admin.exists(), "an unlocked stale registration is pruned");
    }

    /// Removing one missing workspace must not sweep the registration of an
    /// unrelated (stale or offline) worktree.
    #[tokio::test]
    async fn prune_only_removes_the_target_registration() {
        use crate::worktree::domain::ManagedBranch;

        let repo = init_repo();
        let head = commit_files(repo.path(), "root", &[("a.txt", "1")]);
        let ops = GixRepoOps::new();
        let common = repo.path().join(".git");
        let parent = tempfile::TempDir::new().unwrap();
        let target = parent.path().join("target-wt");
        let sibling = parent.path().join("sibling-wt");

        for (name, path) in [("target-b", &target), ("sibling-b", &sibling)] {
            ops.create_branch(&common, &ManagedBranch::from_raw(name), &head.to_string())
                .await
                .unwrap();
            gix::open(&common)
                .unwrap()
                .add_worktree(
                    path,
                    gix::worktree::add::Head::Attached(
                        gix::refs::FullName::try_from(format!("refs/heads/{name}")).unwrap(),
                    ),
                    gix::progress::Discard,
                    &std::sync::atomic::AtomicBool::new(false),
                )
                .unwrap();
        }
        let admin_for = |branch: &str| {
            std::fs::read_dir(common.join("worktrees"))
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|admin| {
                    std::fs::read_to_string(admin.join("HEAD"))
                        .map(|head| head.contains(branch))
                        .unwrap_or(false)
                })
                .expect("registration")
        };
        let target_admin = admin_for("target-b");
        let sibling_admin = admin_for("sibling-b");

        // Both checkouts vanish (the sibling stands in for an offline
        // worktree on an unmounted volume).
        std::fs::remove_dir_all(&target).unwrap();
        std::fs::remove_dir_all(&sibling).unwrap();

        ops.prune_worktrees(&common, &target).await.unwrap();
        assert!(!target_admin.exists(), "the target registration is pruned");
        assert!(
            sibling_admin.join("HEAD").is_file(),
            "an unrelated registration must be left untouched"
        );
    }

    /// Inherited Git environment overrides must not redirect native
    /// operations: every op opens the explicit checkout path and derives
    /// the index from that repository rather than from GIT_DIR,
    /// GIT_WORK_TREE, or GIT_INDEX_FILE.
    ///
    /// The bogus variables are set only on a child process (a re-exec of
    /// this test binary running [`env_probe_child`]), so the parent test
    /// process environment is never mutated while other tests run in
    /// parallel threads.
    #[test]
    fn inherited_git_env_overrides_do_not_redirect_native_ops() {
        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "worktree::repo_ops::tests::env_probe_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("QMT_ENV_PROBE_CHILD", "1")
            .env("GIT_DIR", "/nonexistent/qmt-git-dir")
            .env("GIT_WORK_TREE", "/nonexistent/qmt-worktree")
            .env("GIT_INDEX_FILE", "/nonexistent/qmt-index")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "native ops must ignore inherited GIT_* overrides:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "the child probe must actually run: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    /// Child half of [`inherited_git_env_overrides_do_not_redirect_native_ops`];
    /// a no-op unless launched by it with the bogus overrides in its own
    /// environment.
    #[tokio::test]
    async fn env_probe_child() {
        if std::env::var_os("QMT_ENV_PROBE_CHILD").is_none() {
            return;
        }
        let repo = init_repo();
        commit_files(repo.path(), "initial", &[("README.md", "hello\n")]);
        std::fs::write(repo.path().join("untracked.txt"), "x").unwrap();

        let ops = GixRepoOps::new();
        let head = ops.head_commit(repo.path()).await.unwrap();
        let status = ops.checkout_status(repo.path()).await.unwrap();

        assert!(head.is_some(), "HEAD resolves despite bogus GIT_DIR");
        assert!(
            status.untracked.iter().any(|p| p == "untracked.txt"),
            "untracked seen despite overrides: {status:?}"
        );
        // Note: the gix-native fixture writes no index, so the staged
        // comparison legitimately reports HEAD files as index deletions;
        // asserting an empty `uncommitted` would test fixture semantics,
        // not env isolation.
    }

    fn append_config(repo: &Path, text: &str) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(repo.join(".git/config"))
            .unwrap();
        writeln!(f, "{text}").unwrap();
    }

    /// Prepare a repo with one commit and a managed branch at HEAD.
    async fn repo_with_branch(name: &str) -> (tempfile::TempDir, PathBuf, ManagedBranch) {
        let repo = init_repo();
        let head = commit_files(repo.path(), "root", &[("a.txt", "1")]);
        let common = repo.path().join(".git");
        let branch = ManagedBranch::from_raw(name);
        GixRepoOps::new()
            .create_branch(&common, &branch, &head.to_string())
            .await
            .unwrap();
        (repo, common, branch)
    }

    #[tokio::test]
    async fn commit_tree_resolves_the_commit_tree() {
        let repo = init_repo();
        let head = commit_files(repo.path(), "root", &[("a.txt", "1")]);
        let common = repo.path().join(".git");
        let expected = open_repo(&common)
            .unwrap()
            .find_commit(head)
            .unwrap()
            .tree_id()
            .unwrap()
            .to_string();
        let ops = GixRepoOps::new();

        assert_eq!(
            ops.commit_tree(&common, &head.to_string()).await,
            Some(expected)
        );
        assert_eq!(
            ops.commit_tree(&common, &"0".repeat(40)).await,
            None,
            "a missing commit has no tree"
        );
        assert_eq!(ops.commit_tree(&common, "not-an-id").await, None);
    }

    #[tokio::test]
    async fn remove_worktree_refuses_dirty_unless_discarding() {
        let ops = GixRepoOps::new();

        // Dirty checkout: refused with `RefuseDirty`, removed with
        // `DiscardPreserved`.
        let (_repo, common, branch) = repo_with_branch("rm-dirty").await;
        let parent = tempfile::TempDir::new().unwrap();
        let checkout = parent.path().join("wt");
        ops.add_worktree(&common, &checkout, &branch).await.unwrap();
        std::fs::write(checkout.join("a.txt"), "edited").unwrap();
        std::fs::write(checkout.join("new.txt"), "untracked").unwrap();

        ops.remove_worktree(&common, &checkout, RemoveCheckout::RefuseDirty)
            .await
            .expect_err("a dirty checkout is refused");
        assert_eq!(
            std::fs::read_to_string(checkout.join("a.txt")).unwrap(),
            "edited"
        );
        assert!(checkout.join("new.txt").exists());

        ops.remove_worktree(&common, &checkout, RemoveCheckout::DiscardPreserved)
            .await
            .unwrap();
        assert!(!checkout.exists());

        // Locked worktrees are kept in both modes.
        let (_repo2, common2, branch2) = repo_with_branch("rm-locked").await;
        let parent2 = tempfile::TempDir::new().unwrap();
        let locked = parent2.path().join("locked-wt");
        ops.add_worktree(&common2, &locked, &branch2).await.unwrap();
        std::fs::write(locked.join("a.txt"), "edited").unwrap();
        let admin = std::fs::read_dir(common2.join("worktrees"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::write(admin.join("locked"), "test lock").unwrap();

        for mode in [
            RemoveCheckout::RefuseDirty,
            RemoveCheckout::DiscardPreserved,
        ] {
            ops.remove_worktree(&common2, &locked, mode)
                .await
                .expect_err("a locked worktree is never removed");
            assert!(locked.join("a.txt").exists(), "{mode:?} kept the checkout");
        }
    }

    /// gix 0.90 copies sparse-checkout state into new worktrees; a sparse
    /// main checkout must be refused before anything is created.
    #[tokio::test]
    async fn add_worktree_refuses_sparse_source_via_config() {
        let (repo, common, branch) = repo_with_branch("sparse-cfg").await;
        append_config(repo.path(), "[core]\n\tsparseCheckout = yes");
        let parent = tempfile::TempDir::new().unwrap();
        let checkout = parent.path().join("wt");

        let err = GixRepoOps::new()
            .add_worktree(&common, &checkout, &branch)
            .await
            .unwrap_err();

        assert!(err.to_string().contains("sparse"), "{err}");
        assert!(!checkout.exists(), "nothing may be created");
        assert!(!common.join("worktrees").exists(), "no registration");
    }

    /// Active sparse patterns without `core.sparseCheckout` are detected too.
    #[tokio::test]
    async fn add_worktree_refuses_sparse_source_via_pattern_file() {
        let (repo, common, branch) = repo_with_branch("sparse-file").await;
        std::fs::create_dir_all(common.join("info")).unwrap();
        std::fs::write(common.join("info/sparse-checkout"), "/*\n!/a.txt\n").unwrap();
        let parent = tempfile::TempDir::new().unwrap();
        let checkout = parent.path().join("wt");

        let err = GixRepoOps::new()
            .add_worktree(&common, &checkout, &branch)
            .await
            .unwrap_err();

        assert!(err.to_string().contains("sparse"), "{err}");
        assert!(!checkout.exists());
        drop(repo);
    }

    /// A non-sparse repository still gets a full checkout.
    #[tokio::test]
    async fn add_worktree_succeeds_for_non_sparse_source() {
        let (_repo, common, branch) = repo_with_branch("full").await;
        let parent = tempfile::TempDir::new().unwrap();
        let checkout = parent.path().join("wt");

        GixRepoOps::new()
            .add_worktree(&common, &checkout, &branch)
            .await
            .unwrap();

        assert!(checkout.join("a.txt").is_file());
    }

    /// `worktree.useRelativePaths` would permanently upgrade the shared
    /// repository format; refuse instead of performing that change.
    #[tokio::test]
    async fn add_worktree_refuses_relative_paths_format_upgrade() {
        let (repo, common, branch) = repo_with_branch("relpaths").await;
        append_config(repo.path(), "[worktree]\n\tuseRelativePaths = true");
        let parent = tempfile::TempDir::new().unwrap();
        let checkout = parent.path().join("wt");

        let err = GixRepoOps::new()
            .add_worktree(&common, &checkout, &branch)
            .await
            .unwrap_err();

        assert!(err.to_string().contains("useRelativePaths"), "{err}");
        assert!(!checkout.exists());
        let config = std::fs::read_to_string(common.join("config")).unwrap();
        assert!(
            !config.contains("relativeWorktrees"),
            "shared config must not be upgraded: {config}"
        );
    }

    /// A replacement ref must not make an unrelated commit look like an
    /// ancestor: preservation checks have to see the real objects.
    #[tokio::test]
    async fn is_ancestor_ignores_replacement_refs() {
        let repo = init_repo();
        let root = commit_files(repo.path(), "root", &[("a.txt", "1")]);
        let tip = commit_files(repo.path(), "tip", &[("a.txt", "2")]);
        let g = gix::open(repo.path()).unwrap();
        let tree = g.find_commit(tip).unwrap().tree_id().unwrap().detach();
        // An unrelated root commit and a lookalike of `tip` built on top of it.
        let unrelated = g
            .commit(
                "refs/heads/unrelated",
                "unrelated",
                tree,
                Vec::<gix::ObjectId>::new(),
            )
            .unwrap()
            .detach();
        let fake_tip = g
            .commit("refs/heads/fake", "fake tip", tree, [unrelated])
            .unwrap()
            .detach();
        // refs/replace/<tip> -> fake_tip: with replacements honored, walking
        // from `tip` would reach `unrelated`.
        g.reference(
            format!("refs/replace/{tip}"),
            fake_tip,
            PreviousValue::Any,
            "test replace",
        )
        .unwrap();

        let ops = GixRepoOps::new();
        let common = repo.path().join(".git");
        assert!(
            !ops.is_ancestor(&common, &unrelated.to_string(), &tip.to_string())
                .await
                .unwrap(),
            "replacement must not create ancestry"
        );
        assert!(
            ops.is_ancestor(&common, &root.to_string(), &tip.to_string())
                .await
                .unwrap()
        );
    }
}
