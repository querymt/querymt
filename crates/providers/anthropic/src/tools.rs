//! Request tool definitions and strict tool-use selection.

use crate::config::Anthropic;
use crate::schema_compat::normalize_tool_schema;
use crate::strict_schema;
use querymt::chat::Tool;
use querymt::error::LLMError;
use serde::Serialize;
use serde_json::Value;
use std::borrow::Cow;

/// Anthropic-specific tool format that matches their API structure
#[derive(Serialize, Debug)]
pub(crate) struct AnthropicTool<'a> {
    pub(crate) name: String,
    pub(crate) description: &'a str,
    /// Borrowed original schema, or an owned converted copy for strict tools
    /// and schemas rewritten for Anthropic compatibility.
    #[serde(rename = "input_schema")]
    pub(crate) schema: Cow<'a, serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) strict: Option<bool>,
}

impl Anthropic {
    /// Builds the request tools, applying strictness where every check passes.
    ///
    /// A tool is eligible when its definition sets `strict: true` or its
    /// unprefixed name is in `strict_tools`. Per-tool schema incompatibility
    /// falls back for that tool only; unsupported models or exceeded budgets
    /// fall back for the whole request. Every fallback sends a schema that
    /// Anthropic can accept: the original when it is already compatible, or a
    /// rewritten copy when the original has a top-level combinator. The
    /// caller's tool definition is never mutated.
    pub(crate) fn build_tools<'a>(
        &self,
        tools: &'a [Tool],
    ) -> Result<Vec<AnthropicTool<'a>>, LLMError> {
        self.build_tools_reserving(tools, &[])
    }

    /// Like [`Self::build_tools`], for tools sent after other strict tools
    /// (`reserved`, their converted schemas): the request-wide strict limits
    /// count the reserved schemas too, and `tools` fall back to non-strict
    /// when they would exceed them.
    pub(crate) fn build_tools_reserving<'a>(
        &self,
        tools: &'a [Tool],
        reserved: &[Value],
    ) -> Result<Vec<AnthropicTool<'a>>, LLMError> {
        let normalized: Vec<Cow<'a, Value>> = tools
            .iter()
            .map(|tool| normalize_tool_schema(&tool.function.name, &tool.function.parameters))
            .collect::<Result<_, _>>()?;

        let plain = || -> Vec<AnthropicTool<'a>> {
            tools
                .iter()
                .zip(&normalized)
                .map(|(tool, schema)| AnthropicTool {
                    name: self.prefix_tool_name(&tool.function.name),
                    description: &tool.function.description,
                    schema: schema.clone(),
                    strict: None,
                })
                .collect()
        };

        let names: &[String] = self.strict_tools.as_deref().unwrap_or_default();
        let eligible: Vec<bool> = tools
            .iter()
            .map(|tool| tool.function.strict == Some(true) || names.contains(&tool.function.name))
            .collect();
        if !eligible.iter().any(|e| *e) {
            return Ok(plain());
        }

        if !self
            .parsed_model()
            .is_some_and(|model| model.supports_strict_tools())
        {
            log::debug!(target: "qmt_anthropic", "strict tools omitted: model {} does not support them", self.model);
            return Ok(plain());
        }

        // Convert each eligible schema on a copy; incompatible tools fall back
        // individually and are excluded from the budget counts.
        let converted: Vec<Option<Value>> = tools
            .iter()
            .zip(&eligible)
            .zip(&normalized)
            .map(|((tool, eligible), schema)| {
                if !*eligible {
                    return None;
                }
                match strict_schema::convert(schema.as_ref()) {
                    Ok(schema) => Some(schema),
                    Err(err) => {
                        log::warn!(
                            target: "qmt_anthropic",
                            "tool {} sent without strict: unsupported schema ({err})",
                            tool.function.name
                        );
                        None
                    }
                }
            })
            .collect();

        let strict_schemas: Vec<Value> = converted.iter().flatten().cloned().collect();
        if strict_schemas.is_empty() {
            return Ok(plain());
        }
        let counted: Vec<Value> = reserved.iter().chain(&strict_schemas).cloned().collect();
        if let Err(limit) = strict_schema::budget(&counted) {
            log::warn!(target: "qmt_anthropic", "strict tools omitted for this request: {limit}");
            return Ok(plain());
        }

        Ok(tools
            .iter()
            .zip(converted)
            .zip(normalized)
            .map(|((tool, converted), normalized)| {
                let (schema, strict) = match converted {
                    Some(schema) => (Cow::Owned(schema), Some(true)),
                    None => (normalized, None),
                };
                AnthropicTool {
                    name: self.prefix_tool_name(&tool.function.name),
                    description: &tool.function.description,
                    schema,
                    strict,
                }
            })
            .collect())
    }
}
