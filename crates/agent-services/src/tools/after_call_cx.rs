//! What the kernel gives [`Tool::after_call`](crate::tools::Tool::after_call).

use super::after_call_error::AfterCallError;
use crate::session::runtime::RuntimeContext;
use querymt_agent_core::agent_mode::AgentMode;
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_core::stage::StageRaiser;
use querymt_agent_core::{OriginId, TurnPolicy};
use std::path::Path;

/// The turn a finished tool call belongs to, as the runtime lets a tool see it.
///
/// The runtime implements it over the turn. A tool reads what it needs to
/// decide what its call sets off, and may rewrite the result and the
/// arguments that are stored for the call. The roster and the workspace
/// service of a delegation are not here: the extension that builds the tool
/// hands them to it.
#[async_trait::async_trait]
pub trait AfterCallCx: Send {
    /// The id of the finished call.
    fn call_id(&self) -> &str;
    /// The session the call ran in.
    fn session_id(&self) -> &str;
    /// The turn the call belongs to.
    fn turn_id(&self) -> &str;
    /// The batch of calls the call was ordered in.
    fn batch_id(&self) -> &str;
    /// The cycle of the turn.
    fn cycle_id(&self) -> &str;
    /// The working directory of the session.
    fn cwd(&self) -> Option<&Path>;
    /// The model the session runs, as `provider/model`.
    fn model(&self) -> &str;
    /// The permission mode of the session.
    fn permission_mode(&self) -> AgentMode;

    /// The rules of the turn: whether it is restricted, and how it reads files.
    fn policy(&self) -> TurnPolicy;
    /// Whether the turn's requester may use the tool called `name`.
    fn allows_tool(&self, name: &str) -> bool;
    /// The origin the turn acts for, as a stored record would carry it.
    fn origin(&self) -> OriginId;
    /// Checks that the turn's requester still holds the authority the turn
    /// started with.
    ///
    /// # Errors
    ///
    /// [`AfterCallError::Refused`] with the reason when it does not, and
    /// [`AfterCallError::Other`] when that cannot be decided now.
    async fn require_authority(&mut self) -> Result<(), AfterCallError>;

    /// The result the call produced, as it would be stored.
    fn result(&self) -> &[querymt::chat::ToolResultPart];
    /// Whether the stored result is an error.
    fn result_is_error(&self) -> bool;
    /// Replaces the stored result and its error flag.
    fn set_result(&mut self, content: Vec<querymt::chat::ToolResultPart>, is_error: bool);
    /// The arguments stored for the call.
    fn stored_args(&self) -> &serde_json::Value;
    /// Replaces the arguments stored for the call.
    fn set_stored_args(&mut self, args: serde_json::Value);

    /// The records of the session (delegations, artifacts).
    fn records(&mut self) -> &mut RuntimeContext;
    /// Emits an event in the session's stream.
    async fn emit(&mut self, kind: AgentEventKind);
    /// Raises stages for the session.
    fn raiser(&self) -> &dyn StageRaiser;
}
