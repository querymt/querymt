//! The worktree extension's provider of `SessionPlacement` (design D6, task
//! 8.11): where a session lives, over the workspace service. The kernel keeps
//! the order of the steps and every write to the session store; this provider
//! allocates, binds and gives back checkouts.

use async_trait::async_trait;
use querymt_agent_core::protocol::Error;
use querymt_agent_kernel::extension::{
    ForkPlan, ForkSource, LoadedSession, NewSession, Placement, SessionPlacement,
};
use querymt_agent_kernel::session::SessionProvider;
use querymt_agent_kernel::session::store::PendingForkIsolation;
use querymt_agent_services::snapshot::SnapshotBackend;
use querymt_agent_services::worktree::gate::CheckoutActivityLease;
use querymt_agent_services::worktree::identity::resolve_repository;
use querymt_agent_services::worktree::{
    BaselineMode, CheckoutMutationGate, PlacedWorkspace, SESSION_WORKSPACE_META_KEY,
    SessionCreationOptions, WorkspaceBinding, WorkspaceLifecycle, WorkspaceRecord,
    WorkspaceService, WorktreeError, WorktreeOps,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Provides placement over a workspace service. One value per runtime: the
/// root's and a member's are built by the same constructor, and exist if and
/// only if the runtime holds a service.
pub(crate) struct WorktreePlacement {
    service: Arc<WorkspaceService>,
    sessions: Arc<SessionProvider>,
    snapshots: Option<Arc<dyn SnapshotBackend>>,
}

/// A validated fork isolation plan.
struct ForkWorkspacePlan {
    source_cwd: PathBuf,
    options: SessionCreationOptions,
    source_gate: Option<Arc<CheckoutMutationGate>>,
}

fn invalid_workspace_request(message: &str) -> Error {
    Error::invalid_params().data(serde_json::json!({ "message": message }))
}

/// Map worktree failures to ACP errors. A conflicting cwd request is the
/// caller's mistake (invalid params); missing or failed workspaces and
/// allocation failures are server-side diagnostics.
fn worktree_error_to_acp(err: &WorktreeError) -> Error {
    let message = err.to_string();
    let code = err.code();
    match &err {
        WorktreeError::SessionCwdConflict { .. } => {
            Error::invalid_params().data(serde_json::json!({
                "code": code,
                "message": message,
            }))
        }
        _ => Error::internal_error().data(serde_json::json!({
            "code": code,
            "message": message,
        })),
    }
}

fn internal(err: impl std::fmt::Display) -> Error {
    Error::internal_error().data(err.to_string())
}

impl WorktreePlacement {
    /// The provider of a runtime that holds `service`, over the runtime's
    /// configuration. The one constructor: the extension of a root and of a
    /// member, and the tests, build it here.
    pub(crate) fn new(
        service: Arc<WorkspaceService>,
        config: &querymt_agent_kernel::agent::agent_config::KernelContext,
    ) -> Arc<Self> {
        Arc::new(Self {
            service,
            sessions: config.provider.clone(),
            snapshots: config.snapshot_backend.clone(),
        })
    }

    /// Let the snapshot store of a managed workspace read the baseline
    /// objects of its source repository, so the first snapshot does not copy
    /// them. Skipped when the record has no baseline; best effort: a store
    /// that cannot be linked stays self-contained, which only costs disk and
    /// time.
    async fn link_workspace_store(&self, record: &WorkspaceRecord) {
        let Some(backend) = self.snapshots.as_ref() else {
            return;
        };
        let Some(baseline) = record.baseline.as_ref() else {
            return;
        };
        let objects_dir = record.repository.common_dir.join("objects");
        if let Err(err) = backend
            .link_object_source(
                &record.session_cwd(),
                &objects_dir,
                &baseline.baseline_commit,
            )
            .await
        {
            tracing::warn!(
                workspace = %record.id,
                error = %err,
                "failed to link the workspace snapshot store to its source objects"
            );
        }
    }

    /// A lineage source must live in the same repository as the requested
    /// cwd, so direct `session/new` cannot nest a session under an unrelated
    /// project (the `WorktreeOps` surfaces enforce the same rule).
    async fn ensure_lineage_same_repository(
        &self,
        source_session_id: &str,
        requested_cwd: Option<&Path>,
    ) -> Result<(), Error> {
        let Some(requested) = requested_cwd else {
            return Ok(());
        };
        let persisted = self
            .sessions
            .history_store()
            .get_session(source_session_id)
            .await
            .map_err(internal)?
            .and_then(|session| session.cwd);
        let Some(source_cwd) = self
            .service
            .resolve_session_cwd(source_session_id, persisted)
            .await
            .map_err(|e| worktree_error_to_acp(&e))?
        else {
            return Ok(());
        };
        let requested = requested.to_path_buf();
        let same = tokio::task::spawn_blocking(move || {
            match (
                resolve_repository(&source_cwd),
                resolve_repository(&requested),
            ) {
                (Ok(a), Ok(b)) => a.identity.common_dir == b.identity.common_dir,
                _ => false,
            }
        })
        .await
        .map_err(internal)?;
        if same {
            Ok(())
        } else {
            Err(invalid_workspace_request(&format!(
                "cwd is outside the repository of source session {source_session_id}"
            )))
        }
    }

    /// Whether `start_session_id` may run in the managed checkout of
    /// `record`: it is the workspace owner, or a (possibly nested) shared
    /// descendant of the owner whose ancestors all execute inside that
    /// checkout. Walks the parent chain (bounded) and fails closed on any
    /// missing link or an ancestor outside the checkout.
    async fn session_shares_managed_checkout(
        &self,
        record: &WorkspaceRecord,
        start_session_id: &str,
    ) -> Result<bool, Error> {
        let store = self.sessions.history_store();
        let mut candidate = start_session_id.to_string();
        for _ in 0..32 {
            if record.ownership.owner_session_id.as_deref() == Some(candidate.as_str()) {
                return Ok(true);
            }
            let Some(session) = store.get_session(&candidate).await.map_err(internal)? else {
                return Ok(false);
            };
            let Some(parent) = session.parent_session_id else {
                return Ok(false);
            };
            let Some((public_id, parent_cwd)) = store
                .get_session_ref_by_internal_id(parent)
                .await
                .map_err(internal)?
            else {
                return Ok(false);
            };
            if parent_cwd
                .as_deref()
                .is_none_or(|cwd| !cwd.starts_with(&record.checkout_path))
            {
                return Ok(false);
            }
            candidate = public_id;
        }
        Ok(false)
    }

    /// The placement of a stored session's binding: its working directory,
    /// the disclosure, the gate of the binding and the workspace it is in.
    fn bound_placement(binding: &WorkspaceBinding) -> Placement {
        let mut placement = Placement::of_workspace(PlacedWorkspace::fresh(binding.clone()), None);
        // A stored session's binding has no startup barrier to write.
        placement.pending_intent = None;
        placement
    }

    fn placed(placement: &Placement) -> Result<&PlacedWorkspace, Error> {
        placement
            .provider_state
            .as_ref()
            .and_then(|state| state.downcast_ref::<PlacedWorkspace>())
            .ok_or_else(|| {
                Error::internal_error().data(serde_json::json!({
                    "message": "the placement does not belong to the worktree provider",
                }))
            })
    }

    /// Resolve and validate the fork's isolation policy before the
    /// conversation copy (F2).
    async fn plan_fork_workspace(
        &self,
        source: ForkSource<'_>,
    ) -> Result<Option<ForkWorkspacePlan>, Error> {
        let requested =
            match querymt_agent_services::worktree::fork_creation_options_from_meta(source.meta)
                .map_err(|message| invalid_workspace_request(&message))?
            {
                Some(options) => {
                    options
                        .validate()
                        .map_err(|message| invalid_workspace_request(&message))?;
                    Some(options)
                }
                None => None,
            };
        let source_binding = self
            .service
            .resolve_existing_session(source.source_session_id, None)
            .await
            .map_err(|e| worktree_error_to_acp(&e))?;

        let options = match requested {
            Some(options) => options,
            None if source_binding.is_some() => {
                // A managed source's fork stays isolated by default; there
                // is no legacy local checkout to fall back to.
                SessionCreationOptions::isolated_worktree(BaselineMode::CurrentWorkingTree)
            }
            None => return Ok(None),
        };
        if !options.requests_isolation() {
            if source_binding.is_some() {
                return Err(invalid_workspace_request(
                    "forking a managed session requires an independent worktree",
                ));
            }
            return Ok(None);
        }

        // The source's execution cwd is its bound checkout when the source
        // itself is workspace-bound, otherwise its stored session cwd.
        let source_cwd = match &source_binding {
            Some(binding) => binding.effective_cwd.clone(),
            None => source.source_cwd.map(Path::to_path_buf).ok_or_else(|| {
                invalid_workspace_request(
                    "isolated fork requires the source session to have a working \
                     directory inside a Git repository",
                )
            })?,
        };
        // Isolated execution is local-filesystem-only in this version; fail
        // before copying any conversation state.
        querymt_agent_services::worktree::placement::ensure_local_filesystem_execution(&source_cwd)
            .map_err(|e| worktree_error_to_acp(&e))?;
        resolve_repository(&source_cwd).map_err(|e| worktree_error_to_acp(&e))?;

        Ok(Some(ForkWorkspacePlan {
            source_cwd,
            // Records the forked-from session so `worktree merge` targets its
            // checkout (a nested fork of a managed checkout included).
            options: options.with_source_session(source.source_session_id),
            source_gate: source_binding.as_ref().map(|b| b.mutation_gate.clone()),
        }))
    }

    /// Allocate the fork's own workspace through the same create path as
    /// fresh sessions and bind the fork session as the single writable owner;
    /// a failed owner binding is compensated.
    async fn execute_fork_isolation(
        &self,
        plan: ForkWorkspacePlan,
        fork_session_id: &str,
    ) -> Result<WorkspaceBinding, Error> {
        // The allocation lease is held until the owner is bound (DEV-18).
        let (binding, _allocation_lease) = self
            .service
            .allocate_for_fork_leased(&plan.source_cwd, &plan.options, plan.source_gate.as_deref())
            .await
            .map_err(|e| worktree_error_to_acp(&e))?;
        // The message fork point was recorded by the session store and
        // remains independent of this association.
        if let Err(err) = self
            .service
            .bind_owner(&binding.record.id, fork_session_id)
            .await
        {
            let _ = self
                .service
                .mark_owner_binding_failed(
                    &binding.record.id,
                    &format!("fork owner binding failed; workspace retained unused: {err}"),
                )
                .await;
            return Err(worktree_error_to_acp(&err));
        }
        Ok(binding)
    }
}

#[async_trait]
impl SessionPlacement for WorktreePlacement {
    async fn place_new(&self, session: NewSession<'_>) -> Result<Option<Placement>, Error> {
        let options =
            querymt_agent_services::worktree::session_creation_options_from_meta(session.meta)
                .map_err(|message| invalid_workspace_request(&message))?;
        if let Some(options) = options.filter(SessionCreationOptions::requests_isolation) {
            // Lineage is validated before anything is allocated (the kernel
            // checked that the source exists).
            if let Some(source) = options.source_session_id.as_deref() {
                self.ensure_lineage_same_repository(source, session.requested_cwd)
                    .await?;
            }
            let Some(source_cwd) = session.requested_cwd else {
                return Err(Error::invalid_params().data(serde_json::json!({
                    "message": "worktree isolation requires an absolute source cwd \
                                inside the target repository",
                })));
            };
            // The configured default baseline only fills in a choice the
            // request left open; the resolved mode is disclosed by the
            // binding's baseline.
            let options = querymt_agent_services::worktree::apply_default_baseline(
                options,
                session.meta,
                self.service.default_baseline(),
            );
            // Allocation provisions the checkout and records the ready
            // binding durably; the owner association follows (`bind_new`).
            if let Some((binding, lease)) = self
                .service
                .allocate_for_new_session_leased(source_cwd, &options)
                .await
                .map_err(|e| worktree_error_to_acp(&e))?
            {
                let mut placement =
                    Placement::of_workspace(PlacedWorkspace::fresh(binding), session.requested_cwd);
                // The allocation lease keeps a collection away from the
                // unowned checkout until the session's actor holds its own
                // lease (the kernel drops the placement after creating the
                // session, DEV-18).
                placement.lease = Some(Arc::new(lease));
                return Ok(Some(placement));
            }
        }

        // A local session inside a managed checkout: a shared child of the
        // owner may attach, anything else fails closed.
        let Some(cwd) = session.requested_cwd else {
            return Ok(None);
        };
        let Ok(repo) = resolve_repository(cwd) else {
            return Ok(None);
        };
        let Some(record) = self
            .service
            .registry()
            .get_workspace_by_checkout(&repo.checkout.root)
            .await
            .map_err(internal)?
        else {
            return Ok(None);
        };
        let parent_session_id = session
            .meta
            .and_then(|m| m.get("parent_session_id"))
            .and_then(|v| v.as_str());
        // A shared child may attach when its parent is the owner or itself a
        // shared descendant of the owner (nested shared delegation P -> C -> D).
        let permitted = match parent_session_id {
            Some(parent) => {
                self.session_shares_managed_checkout(&record, parent)
                    .await?
            }
            None => false,
        };
        if !permitted {
            return Err(invalid_workspace_request(
                "managed checkout cannot be attached to another writable session; create a fresh worktree",
            ));
        }
        let mut placement = Placement::local();
        placement.gate = Some(Arc::new(
            CheckoutMutationGate::new(self.service.storage_root(), &record.checkout_path)
                .map_err(|e| worktree_error_to_acp(&e))?,
        ));
        Ok(Some(placement))
    }

    async fn place_loaded(
        &self,
        session: LoadedSession<'_>,
        placed: Option<&Placement>,
    ) -> Result<Option<Placement>, Error> {
        let session_id = session.session_id;
        let cwd = session.requested_cwd;
        // Before the actor can take its first pre-turn snapshot.
        if let Ok(Some(record)) = self
            .service
            .registry()
            .get_workspace_by_session(session_id)
            .await
        {
            self.link_workspace_store(&record).await;
        }

        let mut mutation_gate = placed.and_then(|p| p.gate.clone());
        let mut activity = None;
        if let Some(cwd) = cwd
            && let Ok(repo) = resolve_repository(cwd)
            && let Some(record) = self
                .service
                .registry()
                .get_workspace_by_checkout(&repo.checkout.root)
                .await
                .map_err(internal)?
        {
            let lease = CheckoutActivityLease::acquire(
                self.service.storage_root(),
                &repo.checkout.root,
                false,
            )
            .map_err(|e| worktree_error_to_acp(&e))?;
            let record = self
                .service
                .registry()
                .get_workspace(&record.id)
                .await
                .map_err(internal)?
                .ok_or_else(|| invalid_workspace_request("workspace disappeared"))?;
            if record.lifecycle != WorkspaceLifecycle::Ready {
                return Err(invalid_workspace_request(
                    "managed workspace is no longer ready; refusing actor startup",
                ));
            }
            let permitted = self
                .session_shares_managed_checkout(&record, session_id)
                .await?;
            if !permitted {
                return Err(invalid_workspace_request(
                    "managed checkout is owned by another session; create a fresh worktree",
                ));
            }
            if mutation_gate.is_none() {
                mutation_gate = Some(Arc::new(
                    CheckoutMutationGate::new(self.service.storage_root(), &record.checkout_path)
                        .map_err(|e| worktree_error_to_acp(&e))?,
                ));
            }
            activity = Some(lease);
        }
        if mutation_gate.is_some() && activity.is_none() {
            return Err(invalid_workspace_request(
                "managed checkout identity is unavailable; refusing actor startup",
            ));
        }
        if mutation_gate.is_none()
            && let Some(cwd) = cwd
            && let Ok(repo) = resolve_repository(cwd)
        {
            mutation_gate = Some(Arc::new(
                CheckoutMutationGate::new(self.service.storage_root(), &repo.checkout.root)
                    .map_err(|e| worktree_error_to_acp(&e))?,
            ));
        }
        if mutation_gate.is_none() && activity.is_none() {
            return Ok(None);
        }
        let mut placement = Placement::local();
        placement.gate = mutation_gate;
        placement.lease = activity.map(Arc::new);
        Ok(Some(placement))
    }

    async fn bind_new(&self, placement: &Placement, session_id: &str) -> Result<(), Error> {
        let placed = Self::placed(placement)?;
        if let Some(pending) = placed.take_pending() {
            // Delegation handoff: the compare-and-swap transfer replaces
            // `bind_owner`. A refused transfer leaves the previous owner in
            // place, so the workspace is never marked failed.
            let ops = WorktreeOps::new(self.service.clone());
            return pending
                .commit(&ops, session_id)
                .await
                .map(|_| ())
                .map_err(|err| {
                    Error::invalid_params().data(serde_json::json!({
                        "message": err.to_string(),
                        "code": err.code(),
                    }))
                });
        }
        // The registry enforces a single writable owner atomically, so a
        // duplicate owner attempt fails closed instead of sharing the
        // checkout. A failed binding is compensated: the never-owned
        // workspace is marked `Failed` (resources retained for explicit
        // recovery/removal).
        let binding = &placed.binding;
        if let Err(err) = self
            .service
            .bind_owner(&binding.record.id, session_id)
            .await
        {
            let _ = self
                .service
                .mark_owner_binding_failed(
                    &binding.record.id,
                    &format!("owner binding failed; workspace retained unused: {err}"),
                )
                .await;
            return Err(worktree_error_to_acp(&err));
        }
        Ok(())
    }

    async fn in_managed_checkout(
        &self,
        session_id: &str,
        cwd: Option<&Path>,
    ) -> Result<bool, Error> {
        // Decide from checkout identity, not ownership: an explicitly shared
        // child (at any nesting depth) executes in a managed checkout without
        // owning a workspace binding, and its MCP integrations must be
        // validated against that checkout too.
        let owns_workspace = self
            .service
            .registry()
            .get_workspace_by_session(session_id)
            .await
            .map_err(internal)?
            .is_some();
        if owns_workspace {
            return Ok(true);
        }
        if let Some(cwd) = cwd
            && let Ok(repo) = resolve_repository(cwd)
        {
            return Ok(self
                .service
                .registry()
                .get_workspace_by_checkout(&repo.checkout.root)
                .await
                .map_err(internal)?
                .is_some());
        }
        Ok(false)
    }

    async fn resolve_bound(
        &self,
        session_id: &str,
        requested_cwd: Option<&Path>,
    ) -> Result<Option<Placement>, Error> {
        let binding = self
            .service
            .resolve_existing_session(session_id, requested_cwd)
            .await
            .map_err(|e| worktree_error_to_acp(&e))?;
        Ok(binding.as_ref().map(Self::bound_placement))
    }

    async fn plan_fork(&self, source: ForkSource<'_>) -> Result<Option<ForkPlan>, Error> {
        let source_session_id = source.source_session_id.to_owned();
        let Some(plan) = self.plan_fork_workspace(source).await? else {
            return Ok(None);
        };
        // The startup barrier the kernel persists atomically with the
        // conversation copy, before allocation can fail or the process can be
        // interrupted.
        let intent = PendingForkIsolation {
            source_session_id,
            source_cwd: plan.source_cwd.clone(),
            options: plan.options.to_workspace_options(),
            handoff_workspace_id: None,
        };
        Ok(Some(ForkPlan::new(plan, intent)))
    }

    async fn commit_fork(&self, plan: ForkPlan, fork_session_id: &str) -> Result<Placement, Error> {
        let binding = match plan.downcast::<ForkWorkspacePlan>() {
            Ok(plan) => self.execute_fork_isolation(*plan, fork_session_id).await?,
            // The pending intent itself is the plan of the retry path: a
            // pending fork or handoff successor is completed, reusing its
            // bound workspace when a previous attempt already attached it.
            Err(plan) => self
                .service
                .recover_fork_isolation(fork_session_id, plan.intent())
                .await
                .map_err(|e| worktree_error_to_acp(&e))?,
        };
        self.link_workspace_store(&binding.record).await;
        // Disclose the fresh working state: files reflect the source's
        // current contents, not the historical filesystem state at the
        // message fork point.
        let mut placement = Self::bound_placement(&binding);
        let mut meta = serde_json::Map::new();
        meta.insert(
            SESSION_WORKSPACE_META_KEY.to_string(),
            serde_json::json!({
                "execution": "worktree",
                "workspaceId": binding.record.id.as_str(),
                "sessionCwd": binding.effective_cwd.display().to_string(),
                "baseline": binding.record.baseline.as_ref().map(|b| b.mode.to_string()),
                "disclosure": "fresh-working-state",
                "message": "This fork runs in a fresh isolated worktree whose files \
                           reflect the source repository's current contents, not the \
                           historical filesystem state at the fork point.",
            }),
        );
        placement.meta = Some(meta);
        Ok(placement)
    }

    async fn release(
        &self,
        placement: &Placement,
        session_id: &str,
        cause: &Error,
    ) -> Result<(), Error> {
        let Ok(placed) = Self::placed(placement) else {
            return Ok(());
        };
        let binding = &placed.binding;
        if let Some(previous) = placed.previous_owner() {
            // A delegation-handoff successor that failed to start after
            // ownership moved to it. The workspace is not failed: ownership
            // goes back to the previous owner, which is writable again. When
            // the revert is refused the successor row stays, so the workspace
            // keeps exactly one owner and `recover` can resolve it.
            return match self
                .service
                .registry()
                .revert_transfer(&binding.record.id, &previous, session_id)
                .await
            {
                Ok(_) => Ok(()),
                Err(err) => Err(Error::internal_error().data(serde_json::json!({
                    "message": format!(
                        "handoff_incomplete: session {session_id} owns workspace {} but failed to start ({}) \
                         and ownership could not be returned to {previous} ({err}); \
                         run recover for session {session_id}",
                        binding.record.id, cause.message,
                    ),
                    "code": "handoff_incomplete",
                }))),
            };
        }
        // Compensate a workspace whose session failed to start after the
        // owner was bound: detach the dead owner and mark the workspace
        // `Failed` with a diagnostic. Checkout and branch are retained;
        // nothing is deleted.
        let _ = self
            .service
            .registry()
            .detach_owner(&binding.record.id)
            .await;
        let _ = self
            .service
            .mark_owner_binding_failed(
                &binding.record.id,
                &format!(
                    "session startup failed after workspace binding; workspace retained unused: {}",
                    cause.message
                ),
            )
            .await;
        Ok(())
    }
}
