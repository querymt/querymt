//! What a turn's requester is, as plain values the turn loop and the tools
//! below the runtime can read (design D6).

use crate::session::domain_schedule::ScheduleOrigin;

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

    /// The stored form of this origin.
    #[must_use]
    pub fn stored(&self) -> ScheduleOrigin {
        self.0.clone()
    }

    /// Whether this is the host's own origin.
    #[must_use]
    pub fn is_local(&self) -> bool {
        matches!(self.0, ScheduleOrigin::Local)
    }
}

/// The rules of one turn that the turn loop reads on every step, computed
/// once when the turn starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TurnPolicy {
    /// The turn runs for a requester with less than full access: it is
    /// offered fewer tools and skips the owner's own hooks and delivery.
    pub restricted: bool,
    /// A file read on this turn is confined to the session's workspace.
    pub confined_read: bool,
}

impl TurnPolicy {
    /// The policy of a turn nobody restricted.
    pub const UNRESTRICTED: Self = Self {
        restricted: false,
        confined_read: false,
    };
}
