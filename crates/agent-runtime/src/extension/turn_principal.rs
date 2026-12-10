use crate::error::AgentError;
use crate::session::domain_schedule::ScheduleOrigin;
use async_trait::async_trait;

/// Who a stored fact came from, compared by value (design D6).
///
/// A schedule remembers the origin that created it; a principal says which
/// origin it acts for. Two origins are equal when they name the same
/// requester, so no principal is downcast to compare two of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginId(ScheduleOrigin);

impl OriginId {
    /// The origin a record carries.
    #[must_use]
    pub fn of(origin: &ScheduleOrigin) -> Self {
        Self(origin.clone())
    }
}

/// Who asked for a turn or a change, as far as the caller needs to know:
/// the origin it acts for, and whether it may still change things.
///
/// The rest of the trait of design D6 (`check(binding)`, `revoked`,
/// `policy`, `allows_tool`, `wrap_provider`, `interaction_scope`) arrives
/// with task 5.1.
#[async_trait]
pub trait TurnPrincipal: Send + Sync + 'static {
    /// The origin this principal acts for.
    fn origin(&self) -> OriginId;

    /// Checks that the principal may still change stored state (for
    /// example a schedule). Called again before a deferred change is
    /// applied, so a grant revoked in between is noticed.
    ///
    /// # Errors
    ///
    /// `AgentError::MeshAccessDenied` when the principal may not, and an
    /// internal error when that cannot be decided now.
    async fn check_mutation(&self) -> Result<(), AgentError>;
}
