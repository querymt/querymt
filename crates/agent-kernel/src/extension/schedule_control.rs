use super::turn_principal::TurnPrincipal;
use crate::error::AgentError;
use crate::session::domain_schedule::Schedule;
use async_trait::async_trait;
use std::sync::Arc;

/// A change to one stored schedule that is not its creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleAction {
    /// Stop firing until resumed.
    Pause,
    /// Fire again on the schedule's trigger.
    Resume,
    /// Fire now.
    Trigger,
    /// Remove the schedule. A schedule that is running is removed when
    /// its run ends.
    Delete,
}

/// Changes to the schedules of this runtime, for a requester that is not a
/// local client (design D14). Single port, provided by the scheduler
/// extension and asked by the mesh when a peer changes a schedule. The
/// provider starts the scheduler on first use, so the caller holds none. A
/// call that names an origin changes only that origin's schedules, and asks
/// its principal again first. After the provider stopped the port answers at
/// once (D2): `available` false, `list` empty, `add`/`apply` refused, and no
/// scheduler is started.
#[async_trait]
pub trait ScheduleControl: Send + Sync + 'static {
    /// Whether a scheduler can be reached now, starting one when none is
    /// running. `false` when scheduling is not enabled or another process
    /// holds the scheduler lease.
    async fn available(&self) -> bool;

    /// The schedules, optionally of one session. Empty when no scheduler
    /// can be reached.
    ///
    /// # Errors
    ///
    /// An internal error when the scheduler cannot answer.
    async fn list(&self, session_public_id: Option<&str>) -> Result<Vec<Schedule>, AgentError>;

    /// Adds a schedule for `origin`. The schedule must carry that origin.
    ///
    /// # Errors
    ///
    /// `MeshAccessDenied` when the schedule is not the origin's or the
    /// origin may no longer change schedules, and an internal error when
    /// no scheduler can be reached or the schedule cannot be stored.
    async fn add(
        &self,
        origin: Arc<dyn TurnPrincipal>,
        schedule: Schedule,
    ) -> Result<(), AgentError>;

    /// Applies `action` to schedule `id`. With an origin, only a schedule
    /// of that origin is changed; without one the change is a local
    /// client's and is not checked.
    ///
    /// # Errors
    ///
    /// `MeshAccessDenied` for a schedule that is not the origin's, and an
    /// internal error when no scheduler can be reached or it fails.
    async fn apply(
        &self,
        origin: Option<Arc<dyn TurnPrincipal>>,
        action: ScheduleAction,
        id: &str,
    ) -> Result<(), AgentError>;

    /// Pauses schedule `id`.
    ///
    /// # Errors
    ///
    /// As [`apply`](ScheduleControl::apply).
    async fn pause(
        &self,
        origin: Option<Arc<dyn TurnPrincipal>>,
        id: &str,
    ) -> Result<(), AgentError> {
        self.apply(origin, ScheduleAction::Pause, id).await
    }

    /// Resumes schedule `id`.
    ///
    /// # Errors
    ///
    /// As [`apply`](ScheduleControl::apply).
    async fn resume(
        &self,
        origin: Option<Arc<dyn TurnPrincipal>>,
        id: &str,
    ) -> Result<(), AgentError> {
        self.apply(origin, ScheduleAction::Resume, id).await
    }

    /// Fires schedule `id` now.
    ///
    /// # Errors
    ///
    /// As [`apply`](ScheduleControl::apply).
    async fn trigger(
        &self,
        origin: Option<Arc<dyn TurnPrincipal>>,
        id: &str,
    ) -> Result<(), AgentError> {
        self.apply(origin, ScheduleAction::Trigger, id).await
    }

    /// Deletes schedule `id`.
    ///
    /// # Errors
    ///
    /// As [`apply`](ScheduleControl::apply).
    async fn delete(
        &self,
        origin: Option<Arc<dyn TurnPrincipal>>,
        id: &str,
    ) -> Result<(), AgentError> {
        self.apply(origin, ScheduleAction::Delete, id).await
    }
}
