//! The built-in command handler (design D6, deviations.md DEV-83, user
//! decision "PROMPT SEAM"): one handler per [`Builtin`] that answers a
//! prompt naming that built-in.

use crate::acp::protocol::{Error, PromptRequest, PromptResponse};
use crate::agent::AgentRuntime;
use async_trait::async_trait;
use querymt_agent_core::slash::builtin::BuiltinInvocation;

/// Answers `session/prompt` for one [`Builtin`](querymt_agent_core::slash::builtin::Builtin).
///
/// The kernel parses the prompt (`Builtin::parse`) and, when a handler is
/// registered for the parsed built-in, calls it in the prompt path before the
/// session is checked for writability and without a session actor: the
/// handler decides for itself which states of the session it serves. The
/// refusals of the command on a turn, a queue and a steer stay in the
/// kernel's parse. `Compact` has no handler and stays kernel code.
///
/// Registered through [`PortsMut::builtin_command`](super::PortsMut::builtin_command);
/// a second handler for the same built-in is an install error.
#[async_trait]
pub trait BuiltinCommandHandler: Send + Sync {
    /// Answers the prompt `request`, which parsed as `invocation`. The reply
    /// carries the answer's text for an in-process caller
    /// ([`with_run_outcome`](querymt_agent_core::meta::with_run_outcome)).
    ///
    /// # Errors
    ///
    /// The protocol error the prompt fails with; a command that ran and
    /// failed is a reply, not an error, when the handler says so.
    async fn handle(
        &self,
        runtime: &AgentRuntime,
        invocation: BuiltinInvocation,
        request: &PromptRequest,
    ) -> Result<PromptResponse, Error>;
}
