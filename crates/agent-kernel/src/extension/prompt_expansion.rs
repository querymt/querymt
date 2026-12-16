//! The `PromptExpansion` single port (design D6, deviations.md DEV-80): the
//! prompt text a slash command becomes, and the refusal of a command sent as
//! a steer.

use super::session_tools::SessionToolsCx;
use crate::error::AgentError;
use querymt_agent_core::events::SlashCommandRecord;

/// What a prompt's text became.
pub struct Expansion {
    /// The text the model receives (the input text when no command ran).
    pub text: String,
    /// The command that ran, if one did. Its `client_prompt_id` is the
    /// kernel's to fill.
    pub record: Option<SlashCommandRecord>,
}

/// A steering submission that names a command of the session's catalog. A
/// command is a new task, not a correction to the running one, so it is
/// never steered into a live turn.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("/{name} cannot be steered into a running turn; queue it or submit it with session/prompt")]
pub struct SteerRejection {
    /// The command's name, without the slash.
    pub name: String,
}

impl From<SteerRejection> for AgentError {
    fn from(error: SteerRejection) -> Self {
        Self::InvalidPromptContent {
            message: error.to_string(),
        }
    }
}

/// One provider, the skills extension. Without a provider text is not
/// expanded and nothing is rejected.
pub trait PromptExpansion: Send + Sync {
    /// Expands the first text block of a prompt. Called in the prompt path,
    /// not on a restricted turn, after the built-in parse and before the
    /// prompt hook is raised; the record is of the command that ran. A turn
    /// expands with the commands it started with.
    fn expand(&self, cx: &SessionToolsCx<'_>, text: &str) -> Expansion;

    /// Refuses a steer whose text names a command of the session. Called in
    /// the mailbox handler of a steer, after the built-in check, on
    /// restricted turns too.
    ///
    /// # Errors
    ///
    /// [`SteerRejection`] naming the recognised command.
    fn reject_steered(&self, cx: &SessionToolsCx<'_>, text: &str) -> Result<(), SteerRejection>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The refusal keeps the text it had as `SteeredCommandError`, and the
    /// kernel's error carries it as an invalid prompt.
    #[test]
    fn steer_rejection_message_text_is_unchanged() {
        let error = AgentError::from(SteerRejection {
            name: "review".into(),
        });
        assert_eq!(
            error.to_string(),
            AgentError::InvalidPromptContent {
                message: "/review cannot be steered into a running turn; queue it or submit it with session/prompt".into(),
            }
            .to_string()
        );
        assert!(matches!(
            error,
            AgentError::InvalidPromptContent { message }
                if message == "/review cannot be steered into a running turn; queue it or submit it with session/prompt"
        ));
    }
}
