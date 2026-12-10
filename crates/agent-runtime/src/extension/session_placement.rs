use crate::acp::protocol::Error;
use async_trait::async_trait;
use querymt_agent_core::worktree::domain::ExecutionMode;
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
    pub working_directory: Option<PathBuf>,
    /// Where the session executes.
    pub execution: ExecutionMode,
    /// The mutation gate of the checkout the session runs in, if it has one.
    pub gate: Option<Arc<CheckoutMutationGate>>,
    /// The activity lease the session runs under, if it has one.
    pub lease: Option<Arc<CheckoutActivityLease>>,
    /// Metadata the response of the request carries.
    pub meta: Option<serde_json::Map<String, serde_json::Value>>,
    /// What the provider needs to see again in later calls (`release`).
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
            provider_state: None,
        }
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
/// committed after. Only the provider reads what is inside.
pub struct ForkPlan(Box<dyn Any + Send + Sync>);

impl ForkPlan {
    /// Wraps the provider's plan.
    #[must_use]
    pub fn new<T: Send + Sync + 'static>(plan: T) -> Self {
        Self(Box::new(plan))
    }

    /// The plan as the type the provider wrapped, or the plan back.
    ///
    /// # Errors
    ///
    /// Returns `self` when the plan is of another type.
    pub fn downcast<T: 'static>(self) -> Result<Box<T>, Self> {
        self.0.downcast::<T>().map_err(Self)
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

    /// Called when a stored session's actor is built.
    ///
    /// # Errors
    ///
    /// The error the request fails with.
    async fn place_loaded(&self, session: LoadedSession<'_>) -> Result<Option<Placement>, Error>;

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
    /// can give back what the placement took.
    async fn release(&self, placement: &Placement, cause: &Error);
}
