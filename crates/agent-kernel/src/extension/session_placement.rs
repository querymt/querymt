use crate::acp::protocol::Error;
use crate::session::projection::SessionWorkspaceView;
use crate::session::store::PendingForkIsolation;
use async_trait::async_trait;
use querymt_agent_core::worktree::domain::ExecutionMode;
use querymt_agent_services::worktree::PlacedWorkspace;
use querymt_agent_services::worktree::gate::{CheckoutActivityLease, CheckoutMutationGate};
use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where a session lives and what it runs under.
#[derive(Clone)]
#[non_exhaustive]
pub struct Placement {
    /// The working directory the session executes in. `None`: the directory
    /// the session was asked for.
    pub(crate) working_directory: Option<PathBuf>,
    /// Where the session executes.
    pub(crate) execution: ExecutionMode,
    /// The mutation gate of the checkout the session runs in, if it has one.
    pub gate: Option<Arc<CheckoutMutationGate>>,
    /// The activity lease the session runs under, if it has one.
    pub lease: Option<Arc<CheckoutActivityLease>>,
    /// Metadata the response of the request carries: the entries of the
    /// `querymt` namespace of the response's `_meta`.
    pub meta: Option<serde_json::Map<String, serde_json::Value>>,
    /// The durable non-runnable startup barrier the kernel writes with the
    /// session row, so an interrupted creation can never run as a local
    /// session.
    pub pending_intent: Option<PendingForkIsolation>,
    /// The workspace the session is bound to, for `SessionWorkspaceBound`
    /// after `SessionCreated`.
    pub(crate) workspace_view: Option<SessionWorkspaceView>,
    /// What the provider needs to see again in later calls (`bind_new`,
    /// `release`).
    pub provider_state: Option<Arc<dyn Any + Send + Sync>>,
}

impl Placement {
    /// A session that lives in the directory it was asked for.
    #[must_use]
    pub fn local() -> Self {
        Self {
            working_directory: None,
            execution: ExecutionMode::Local,
            gate: None,
            lease: None,
            meta: None,
            pending_intent: None,
            workspace_view: None,
            provider_state: None,
        }
    }

    /// The placement of a managed workspace: the one way a workspace becomes
    /// a placement, for a binding the provider allocated and for a binding a
    /// delegation allocated before its session exists. The provider state is
    /// the [`PlacedWorkspace`]. `requested_cwd` is the directory the client
    /// asked for, which the startup barrier names as the source.
    #[must_use]
    pub fn of_workspace(placed: PlacedWorkspace, requested_cwd: Option<&Path>) -> Self {
        let binding = &placed.binding;
        let previous = placed.previous_owner();
        let pending_intent = PendingForkIsolation {
            source_session_id: previous.clone().unwrap_or_default(),
            source_cwd: requested_cwd.map_or_else(
                || binding.record.repository.origin_path.clone(),
                Path::to_path_buf,
            ),
            options: crate::worktree::WorkspaceCreationOptions {
                execution: ExecutionMode::Worktree,
                baseline: binding.record.requested_baseline_mode,
                base_ref: binding.record.requested_base_ref.clone(),
            },
            // A delegation handoff names the workspace to adopt, so `recover`
            // can finish or roll back an interrupted one exactly like a
            // `/worktree handoff` successor.
            handoff_workspace_id: previous.map(|_| binding.record.id.to_string()),
        };
        let mut meta = serde_json::Map::new();
        meta.insert(
            crate::worktree::SESSION_WORKSPACE_META_KEY.to_string(),
            binding.disclosure(),
        );
        Self {
            working_directory: Some(binding.effective_cwd.clone()),
            execution: ExecutionMode::Worktree,
            gate: Some(binding.mutation_gate.clone()),
            lease: None,
            meta: Some(meta),
            pending_intent: Some(pending_intent),
            workspace_view: Some(workspace_view(&binding.record)),
            provider_state: Some(Arc::new(placed)),
        }
    }
}

/// Disclosure view of a managed workspace record.
pub(crate) fn workspace_view(record: &crate::worktree::WorkspaceRecord) -> SessionWorkspaceView {
    SessionWorkspaceView {
        workspace_id: record.id.to_string(),
        repository_id: record.repository.common_dir.display().to_string(),
        source_cwd: record.source_cwd.clone(),
        project_name: record.repository.project_name.clone(),
        checkout_path: record.checkout_path.display().to_string(),
        branch: record.branch.as_str().to_string(),
        baseline_mode: record
            .baseline
            .as_ref()
            .map(|b| b.mode.to_string())
            .unwrap_or_else(|| "commit".to_string()),
        baseline_commit: record.baseline.as_ref().map(|b| b.baseline_commit.clone()),
        lifecycle: record.lifecycle.to_string(),
        last_error: record.last_error.clone(),
        owner_session_id: record.ownership.owner_session_id.clone(),
        handed_off_to: record.ownership.handed_off_to.clone(),
    }
}

impl std::fmt::Debug for Placement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Placement")
            .field("working_directory", &self.working_directory)
            .field("execution", &self.execution)
            .finish_non_exhaustive()
    }
}

/// A fork's placement, planned before the store copies the session and
/// committed after. Only the provider reads what is inside, except the
/// startup barrier the kernel writes with the copy.
pub struct ForkPlan {
    plan: Box<dyn Any + Send + Sync>,
    intent: PendingForkIsolation,
}

impl ForkPlan {
    /// Wraps the provider's plan with the startup barrier the kernel persists
    /// atomically with the copy.
    #[must_use]
    pub fn new<T: Send + Sync + 'static>(plan: T, intent: PendingForkIsolation) -> Self {
        Self {
            plan: Box::new(plan),
            intent,
        }
    }

    /// The startup barrier written with the copy.
    #[must_use]
    pub fn intent(&self) -> &PendingForkIsolation {
        &self.intent
    }

    /// The plan as the type the provider wrapped, or the plan back.
    ///
    /// # Errors
    ///
    /// Returns `self` when the plan is of another type.
    pub fn downcast<T: 'static>(self) -> Result<Box<T>, Self> {
        let Self { plan, intent } = self;
        plan.downcast::<T>().map_err(|plan| Self { plan, intent })
    }
}

/// A session that is being created.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct NewSession<'a> {
    /// The working directory the client asked for.
    pub requested_cwd: Option<&'a Path>,
    /// The request's `_meta`.
    pub meta: Option<&'a serde_json::Map<String, serde_json::Value>>,
}

/// A stored session whose actor is being built.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct LoadedSession<'a> {
    /// The session id.
    pub session_id: &'a str,
    /// The working directory the client asked for.
    pub requested_cwd: Option<&'a Path>,
}

/// A session that is about to be forked.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct ForkSource<'a> {
    /// The session that is forked.
    pub source_session_id: &'a str,
    /// The source's working directory.
    pub source_cwd: Option<&'a Path>,
    /// The request's `_meta`.
    pub meta: Option<&'a serde_json::Map<String, serde_json::Value>>,
}

macro_rules! request_new {
    ($($ty:ident { $($field:ident : $fty:ty),* $(,)? }),* $(,)?) => {
        $(impl<'a> $ty<'a> {
            /// A request with the given fields.
            #[must_use]
            pub fn new($($field: $fty),*) -> Self { Self { $($field),* } }
        })*
    };
}

request_new!(
    NewSession {
        requested_cwd: Option<&'a Path>,
        meta: Option<&'a serde_json::Map<String, serde_json::Value>>,
    },
    LoadedSession {
        session_id: &'a str,
        requested_cwd: Option<&'a Path>,
    },
    ForkSource {
        source_session_id: &'a str,
        source_cwd: Option<&'a Path>,
        meta: Option<&'a serde_json::Map<String, serde_json::Value>>,
    },
);

/// Decides where a session lives (design D6). A single port: the worktree
/// extension is the case. Without a provider a session lives in the directory
/// it was asked for.
///
/// Placing a fork takes two calls, with a write to the session store in
/// between that the kernel keeps. A refusal fails the request with the error.
///
/// **After its provider stopped**, a placement call refuses with an error
/// that says the placement is unavailable, and `release` does nothing. No
/// call waits for the provider.
#[async_trait]
pub trait SessionPlacement: Send + Sync {
    /// Called when a session is created. `Ok(None)`: the session lives in the
    /// directory it was asked for.
    ///
    /// # Errors
    ///
    /// The error the request fails with.
    async fn place_new(&self, session: NewSession<'_>) -> Result<Option<Placement>, Error>;

    /// Called when a session's actor is built, for a new, a loaded, a resumed
    /// or a forked session: readiness, ownership, the activity lease and the
    /// mutation gate. `placed` is what `place_new` answered for a session
    /// that was just created. `Ok(None)`: the session runs under no gate.
    ///
    /// # Errors
    ///
    /// The error the request fails with.
    async fn place_loaded(
        &self,
        session: LoadedSession<'_>,
        placed: Option<&Placement>,
    ) -> Result<Option<Placement>, Error>;

    /// Called once the session row exists: the placement's durable owner
    /// binding, with its compensation when the binding fails (for a
    /// delegation handoff, the compare-and-swap that moves ownership).
    ///
    /// # Errors
    ///
    /// The error the request fails with; the provider has compensated.
    async fn bind_new(&self, placement: &Placement, session_id: &str) -> Result<(), Error>;

    /// Whether the session, or the directory it runs in, is in a managed
    /// checkout, for the validation of MCP roots.
    ///
    /// # Errors
    ///
    /// The error the request fails with.
    async fn in_managed_checkout(
        &self,
        session_id: &str,
        cwd: Option<&Path>,
    ) -> Result<bool, Error>;

    /// A read-only query: where a stored session is bound now (the working
    /// directory and the disclosure in `meta`), read from the registry at
    /// this moment, with the checks of a load (a workspace that is no longer
    /// ready, a checkout that has vanished). Takes no lease or gate and links
    /// no store. `Ok(None)`: the session is not bound.
    ///
    /// # Errors
    ///
    /// The error a load fails with.
    async fn resolve_bound(
        &self,
        session_id: &str,
        requested_cwd: Option<&Path>,
    ) -> Result<Option<Placement>, Error>;

    /// Called before the store copies a session for a fork. `Ok(None)`: a
    /// plain copy, no placement.
    ///
    /// # Errors
    ///
    /// The error the request fails with; nothing has been copied yet.
    async fn plan_fork(&self, source: ForkSource<'_>) -> Result<Option<ForkPlan>, Error>;

    /// Called after the copy, with the plan and the id of the fork.
    ///
    /// # Errors
    ///
    /// The error the request fails with; the kernel keeps its pending intent.
    async fn commit_fork(&self, plan: ForkPlan, fork_session_id: &str) -> Result<Placement, Error>;

    /// Called when a later step of the preparation failed, so the provider
    /// can give back what the placement took: a fresh workspace is marked
    /// failed, a handoff returns ownership to the previous owner.
    ///
    /// # Errors
    ///
    /// The error the request fails with instead of `cause`, when what the
    /// placement took could not be given back.
    async fn release(
        &self,
        placement: &Placement,
        session_id: &str,
        cause: &Error,
    ) -> Result<(), Error>;
}
