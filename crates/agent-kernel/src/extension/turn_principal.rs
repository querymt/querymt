use crate::error::AgentError;
use async_trait::async_trait;
use std::sync::Arc;

// Kernel contract: the production code of `querymt-agent-mesh` and `querymt-agent-scheduler` names these types.
pub use querymt_agent_core::{OriginId, TurnPolicy};

/// How a principal's interactions with a session are scoped: the prefix its
/// verifier and connection ids carry, so two peers never see each other's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractionScope {
    /// The prefix of every id the principal binds.
    pub prefix: String,
}

/// What a principal holds, as a value: two principals of one origin are
/// compared by it, so no principal is downcast to compare two of them (design
/// D6). The bits are the principal's own; the kernel only hands them over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrincipalReach(u32);

impl PrincipalReach {
    /// The reach with the principal's own `bits`.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Whether this reach holds every bit `other` holds.
    #[must_use]
    pub const fn covers(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

/// Held while an interaction request is authorized, then asked once more
/// after the request waited for the session's interaction lock, so a change
/// that came in between is noticed without a store read.
pub trait InteractionCheck: Send {
    /// # Errors
    ///
    /// `AgentError::MeshAccessDenied` when the principal lost what the
    /// request needs.
    fn recheck(self: Box<Self>) -> Result<(), AgentError>;
}

/// Who asked for a turn or a change.
///
/// The trait answers what needs the principal's state. What the turn loop
/// reads on every step is a plain [`TurnPolicy`], computed once when the turn
/// starts. A turn of the host itself has no principal: it is
/// `TurnAuthority::Local`.
#[async_trait]
pub trait TurnPrincipal: std::fmt::Debug + Send + Sync + 'static {
    /// The origin this principal acts for.
    fn origin(&self) -> OriginId;

    /// What a log or a span calls the principal's origin.
    fn origin_label(&self) -> &'static str;

    /// Checks that the principal may still run a turn on the session's model
    /// `binding` (`provider`, `model`), or the turn at all with `None`.
    ///
    /// # Errors
    ///
    /// `AgentError::MeshAccessDenied` when it may not.
    async fn check(&self, binding: Option<(&str, &str)>) -> Result<(), AgentError>;

    /// Checks that the principal may still change stored state (for
    /// example a schedule). Called again before a deferred change is
    /// applied, so a grant revoked in between is noticed.
    ///
    /// # Errors
    ///
    /// `AgentError::MeshAccessDenied` when the principal may not, and an
    /// internal error when that cannot be decided now.
    async fn check_mutation(&self) -> Result<(), AgentError>;

    /// Checks a one-shot mutation of a session, at the last boundary before
    /// its side effect.
    ///
    /// # Errors
    ///
    /// As [`Self::check_mutation`].
    async fn check_session_mutation(&self) -> Result<(), AgentError>;

    /// Ends when the principal loses what `binding` needs, with the error
    /// that ends the turn.
    async fn revoked(&self, binding: Option<(&str, &str)>) -> AgentError;

    /// The rules of the turn this principal asks for.
    fn policy(&self) -> TurnPolicy;

    /// Whether the principal may use the tool called `name` on its turn.
    fn allows_tool(&self, name: &str) -> bool;

    /// The model the host's own access must allow for a turn on `session`:
    /// `None` when the model runs on the principal's own resources.
    fn host_binding<'a>(
        &self,
        session: &'a crate::session::provider::SessionHandle,
    ) -> Option<(&'a str, &'a str)>;

    /// Admits the turn on the model `session` is pinned to and returns the
    /// handle the turn runs on: the handle keeps this principal, which then
    /// shapes the provider the turn builds ([`Self::routes_off_host`],
    /// [`Self::request_for`], [`Self::wrap_provider`]).
    ///
    /// # Errors
    ///
    /// `AgentError::MeshAccessDenied` when the principal's access does not
    /// cover the model or its route.
    fn admit_session(
        self: Arc<Self>,
        session: crate::session::provider::SessionHandle,
        context_fallback: Option<usize>,
    ) -> Result<crate::session::provider::SessionHandle, AgentError>;

    /// Whether a model pinned to `node` runs there, under that node's own
    /// access and metering, and not on this host's providers.
    fn routes_off_host(&self, node: Option<&str>) -> bool;

    /// Adds to a request for the turn's provider what the principal carries
    /// for it (a pass for the node the model runs on).
    fn request_for<'a>(
        &self,
        request: crate::session::provider::ProviderRequest<'a>,
    ) -> crate::session::provider::ProviderRequest<'a>;

    /// Wraps a provider built on this host for the principal's turn, so its
    /// calls are metered under the principal's access. The wrap is for this
    /// turn and the pinned `binding` (`provider`, `model`) only.
    ///
    /// # Errors
    ///
    /// A session error when the principal's metering is unavailable.
    fn wrap_provider(
        &self,
        built: crate::session::provider::ProviderSnapshot,
        binding: (&str, &str),
        context_fallback: Option<usize>,
    ) -> Result<crate::session::provider::ProviderSnapshot, crate::session::SessionError>;

    /// How the principal's interactions with a session are scoped.
    fn interaction_scope(&self) -> InteractionScope;

    /// Authorizes an interaction request and keeps what the later recheck
    /// needs.
    ///
    /// # Errors
    ///
    /// `AgentError::MeshAccessDenied` when the principal may not.
    async fn open_interaction(&self) -> Result<Box<dyn InteractionCheck>, AgentError>;

    /// What this principal holds, compared by [`Self::can_control`].
    fn reach(&self) -> PrincipalReach;

    /// Whether this principal may control a turn whose principal holds
    /// `turn` (its [`Self::reach`]): the turn's principal must hold no more
    /// than this one does. Only called for two principals of one origin.
    fn can_control(&self, turn: PrincipalReach) -> bool;
}
