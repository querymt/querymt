//! The `CommandCatalog` list port (design D6, deviations.md DEV-80): the
//! commands a session advertises.

use super::session_tools::SessionToolsCx;
use crate::acp::protocol::{AvailableCommand, AvailableCommandsUpdate};
use async_trait::async_trait;
use querymt_agent_core::slash::builtin::{Builtin, BuiltinHost};

/// The commands a provider advertises for a session. The kernel appends the
/// built-ins it holds in `querymt-agent-core` and sends the
/// `AvailableCommandsUpdate` to the client; the provider owns its registry,
/// its file watch and the reload, and signals a change after its registry
/// changed through [`SessionToolsCx::emitter`](super::SessionToolsCx::emitter).
///
/// A session advertises exactly the commands it expands (`PromptExpansion`).
///
/// `cx.tool_config()` is `None` in `advertised`, `opened` and `reload`: the
/// kernel asks the catalogs over the session's runtime, outside the actor's
/// mailbox, where the turn's tool selection is not at hand.
#[async_trait]
pub trait CommandCatalog: Send + Sync {
    /// The commands this provider advertises for the session of `cx`. A
    /// context without a runtime (an idle session) names the working
    /// directory the session would open with.
    fn advertised(&self, cx: &SessionToolsCx<'_>) -> Vec<AvailableCommand>;

    /// Called once when the session's actor was built, before it takes a
    /// prompt: the provider resolves the session's commands, records what
    /// the clients know and starts its watch of the session's folder.
    fn opened(&self, _cx: &SessionToolsCx<'_>) {}

    /// Reads the session's command sources again and signals a change when
    /// the advertised list differs from the one the clients last heard of.
    async fn reload(&self, _cx: &SessionToolsCx<'_>) {}
}

/// Appends the built-ins `host` can run to `update`.
pub fn append_builtins(update: &mut AvailableCommandsUpdate, host: BuiltinHost) {
    update.available_commands.extend(
        Builtin::ALL
            .into_iter()
            .filter(|builtin| builtin.available(host))
            .map(Builtin::entry),
    );
}
