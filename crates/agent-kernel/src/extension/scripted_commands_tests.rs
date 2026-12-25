//! A scripted provider of the two ports `PromptExpansion` and
//! `CommandCatalog`, named for no feature (task 7.4a, DEV-80). Kernel tests
//! that are about the kernel's reaction to an expansion or to a catalog use
//! it in place of the skills extension. It holds no test (rule of 11.3).

use super::{
    CommandCatalog, Expansion, PromptExpansion, SessionToolsCx, SteerRejection, TurnPorts,
};
use crate::acp::protocol::AvailableCommand;
use crate::agent::agent_config::KernelContext;
use querymt_agent_core::events::{SlashCommandEffect, SlashCommandRecord, SlashCommandSource};
use std::sync::Arc;

/// Commands that expand `/<name> <arguments>` into a template where
/// `$ARGUMENTS` stands for the arguments, and that a session advertises.
pub struct ScriptedCommands {
    commands: Vec<(String, String)>,
    source: SlashCommandSource,
}

impl ScriptedCommands {
    /// A provider of the commands `(name, template)`.
    #[must_use]
    pub fn new(commands: &[(&str, &str)]) -> Arc<Self> {
        Self::from_source(SlashCommandSource::Global, commands)
    }

    /// Like [`Self::new`], with the commands recorded as coming from
    /// `source` (what the kernel copies into the record of a prompt).
    #[must_use]
    pub fn from_source(source: SlashCommandSource, commands: &[(&str, &str)]) -> Arc<Self> {
        Arc::new(Self {
            commands: commands
                .iter()
                .map(|(name, template)| ((*name).to_owned(), (*template).to_owned()))
                .collect(),
            source,
        })
    }

    /// Makes `config`'s turns ask this provider for both ports, in place of
    /// what its table held for them (the session-tool providers stay).
    pub fn install_on(self: &Arc<Self>, config: &KernelContext) {
        let held = config.turn_ports.load();
        config.turn_ports.store(Arc::new(TurnPorts {
            session_tools: held.session_tools.clone(),
            prompt_expansion: Some(self.clone()),
            command_catalogs: vec![self.clone()],
            model_selection: held.model_selection.clone(),
            session_placement: held.session_placement.clone(),
            tool_state: held.tool_state.clone(),
        }));
    }

    fn parse<'a>(&self, text: &'a str) -> Option<(&str, &'a str, &str)> {
        let rest = text.trim_start().strip_prefix('/')?;
        let (name, arguments) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let (known, template) = self.commands.iter().find(|(known, _)| known == name)?;
        Some((known.as_str(), arguments.trim(), template.as_str()))
    }
}

impl PromptExpansion for ScriptedCommands {
    fn expand(&self, _: &SessionToolsCx<'_>, text: &str) -> Expansion {
        match self.parse(text) {
            Some((name, arguments, template)) => Expansion {
                text: template.replace("$ARGUMENTS", arguments),
                record: Some(SlashCommandRecord {
                    name: name.to_owned(),
                    arguments: arguments.to_owned(),
                    source: self.source,
                    effect: SlashCommandEffect::Prompt,
                    client_prompt_id: None,
                }),
            },
            None => Expansion {
                text: text.to_owned(),
                record: None,
            },
        }
    }

    fn reject_steered(&self, _: &SessionToolsCx<'_>, text: &str) -> Result<(), SteerRejection> {
        match self.parse(text) {
            Some((name, ..)) => Err(SteerRejection {
                name: name.to_owned(),
            }),
            None => Ok(()),
        }
    }
}

#[async_trait::async_trait]
impl CommandCatalog for ScriptedCommands {
    fn advertised(&self, _: &SessionToolsCx<'_>) -> Vec<AvailableCommand> {
        self.commands
            .iter()
            .map(|(name, _)| AvailableCommand::new(name.clone(), format!("{name} command")))
            .collect()
    }
}

/// The ports of a composition whose only provider is this model selection.
#[cfg(test)]
pub(crate) fn selecting(selection: Arc<dyn super::ModelSelection>) -> TurnPorts {
    TurnPorts {
        model_selection: Some(selection),
        ..TurnPorts::default()
    }
}

/// [`super::reported_model_id`] for the tests of the packages that implement the
/// `ModelSelection` port (DEV-139: `pub` under `test-support` only).
#[must_use]
pub fn reported_model_id_for_tests<'a>(
    selection: Option<&Arc<dyn super::ModelSelection>>,
    binding: &'a querymt_agent_core::session_control::SessionModelBinding,
) -> Option<&'a str> {
    super::reported_model_id(selection, binding)
}

/// [`super::TurnPorts::tool_state`] for the one test that pins which values the
/// extensions registered for their tools (DEV-169 (5): `pub` under
/// `test-support` only; its only user is the pin test of `querymt-agent`).
#[must_use]
pub fn tool_state_for_tests(
    ports: &super::TurnPorts,
) -> &Arc<querymt_agent_core::type_map::TypeMap> {
    ports.tool_state()
}
