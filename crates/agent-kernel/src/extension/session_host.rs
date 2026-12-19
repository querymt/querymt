use super::profile_binding::SessionProfileBinding;
use crate::acp::protocol::Error;
use crate::agent::AgentRuntime;
use async_trait::async_trait;
use std::sync::Arc;

/// The runtime that owns a session, with the fields its errors report.
#[derive(Clone)]
#[non_exhaustive]
pub struct HostedSession {
    /// The owning runtime: a profile's root or one of its delegates.
    pub runtime: Arc<AgentRuntime>,
    /// The profile the session is bound to, if any (`profileId` in errors).
    pub(crate) profile_id: Option<String>,
    /// The agent that hosts the session, if any (`agentId` in errors).
    pub agent_id: Option<String>,
}

impl HostedSession {
    /// A session hosted by `runtime`, with no profile or agent to report.
    #[must_use]
    pub fn new(runtime: Arc<AgentRuntime>) -> Self {
        Self {
            runtime,
            profile_id: None,
            agent_id: None,
        }
    }
}

/// Says which runtime owns a session (design D3). A list port: the first host
/// that claims the session answers.
///
/// One connection serves sessions of several runtimes. A method call is
/// served by the connection's runtime; a handler that is about a session asks
/// this list for the runtime that owns it (design D4).
///
/// **After its provider stopped**, a host still answers: `resolve` and
/// `resolve_loaded` with the answer it gives for a session it does not know,
/// `adopt` with an error that refuses the call, and `forget` as a no-op. No
/// call waits for the provider.
#[async_trait]
pub trait SessionHost: Send + Sync {
    /// The runtime that owns `session_id`, built if needed. `Ok(None)`: not a
    /// session of this host.
    ///
    /// # Errors
    ///
    /// The error the host reports for a session it claims and cannot serve.
    async fn resolve(&self, session_id: &str) -> Result<Option<HostedSession>, Error>;

    /// The same, without building a runtime or loading a session.
    async fn resolve_loaded(&self, session_id: &str) -> Option<HostedSession>;

    /// Gives a stored session that has no owner one, where the host does that
    /// today.
    ///
    /// # Errors
    ///
    /// The error the host reports when it cannot adopt the session.
    async fn adopt(&self, _session_id: &str) -> Result<(), Error> {
        Ok(())
    }

    /// Called when the session is deleted.
    async fn forget(&self, _session_id: &str) {}

    /// The profile binding of `session_id`, if this host keeps one. Builds
    /// nothing.
    async fn session_binding(&self, _session_id: &str) -> Option<SessionProfileBinding> {
        None
    }
}
