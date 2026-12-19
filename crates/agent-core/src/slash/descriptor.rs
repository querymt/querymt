//! The descriptor every slash command carries in its ACP catalog entry
//! (`_meta.querymt`). Built-in and user-defined commands share it.

use crate::events::{SlashCommandEffect, SlashCommandSource};
use crate::protocol::Meta;
use serde::{Deserialize, Serialize};

/// How much input a command needs, as declared by `arguments:` in its
/// frontmatter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ArgumentsNeed {
    /// The command takes no input.
    None,
    /// The command works with or without input.
    Optional,
    /// The command is meant to be sent with input.
    Required,
}

impl ArgumentsNeed {
    /// The wire value of the catalog descriptor's `input` field.
    pub fn as_str(self) -> &'static str {
        match self {
            ArgumentsNeed::None => "none",
            ArgumentsNeed::Optional => "optional",
            ArgumentsNeed::Required => "required",
        }
    }
}

/// The submissions a catalog entry can be run from, as `accepts` names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptedSubmission {
    /// `session/prompt`.
    Prompt,
    /// Queued or scheduled input.
    Queue,
}

impl AcceptedSubmission {
    fn as_str(self) -> &'static str {
        match self {
            AcceptedSubmission::Prompt => "prompt",
            AcceptedSubmission::Queue => "queue",
        }
    }
}

/// One operation a command offers as its first argument, advertised as an
/// element of `_meta.querymt.subcommands`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subcommand {
    /// One word, as typed after the command name.
    pub name: &'static str,
    /// One line for people.
    pub description: &'static str,
}

/// The `_meta` of a catalog entry: `_meta.querymt` with the command's
/// `source`, `effect`, `input` and `accepts`, and its `subcommands` when it
/// has any. Built-in and user-defined commands share these fields.
pub fn descriptor_meta(
    source: SlashCommandSource,
    effect: SlashCommandEffect,
    input: ArgumentsNeed,
    accepts: &[AcceptedSubmission],
    subcommands: &[Subcommand],
) -> Meta {
    let accepts: Vec<&str> = accepts.iter().map(|via| via.as_str()).collect();
    let mut descriptor = serde_json::json!({
        "source": source,
        "effect": effect,
        "input": input.as_str(),
        "accepts": accepts,
    });
    if !subcommands.is_empty() {
        descriptor["subcommands"] = subcommands
            .iter()
            .map(|sub| serde_json::json!({ "name": sub.name, "description": sub.description }))
            .collect();
    }
    Meta::from_iter([(crate::meta::QUERYMT_META_NAMESPACE.to_owned(), descriptor)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_writes_subcommands_when_given() {
        let meta = descriptor_meta(
            crate::events::SlashCommandSource::Builtin,
            SlashCommandEffect::Action,
            ArgumentsNeed::Required,
            &[AcceptedSubmission::Prompt],
            &[Subcommand {
                name: "list",
                description: "List things",
            }],
        );
        let value = serde_json::to_value(meta).unwrap();
        assert_eq!(
            value["querymt"]["subcommands"],
            serde_json::json!([{ "name": "list", "description": "List things" }])
        );
    }
}
