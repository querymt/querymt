use async_trait::async_trait;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroU64;

use crate::{ToolCall, Usage, error::LLMError};
use futures::Stream;
use std::pin::Pin;

pub mod http;
mod migration;
pub mod output;
pub mod streaming;

/// Version of the item-aware chat contract carried across serialized transports.
pub const ITEM_AWARE_CHAT_CONTRACT_VERSION: u32 = 1;

/// Whether any message retains semantics that require the item-aware contract.
pub fn messages_require_item_aware_contract(messages: &[ChatMessage]) -> bool {
    messages.iter().any(|message| {
        message
            .output()
            .is_some_and(ChatOutput::requires_item_aware_fidelity)
    })
}

/// Estimate prepared messages with a four-byte text heuristic and caller-supplied media costs.
/// This is neither a token count nor an upper bound.
#[doc(hidden)]
pub fn estimate_chat_tokens(
    messages: &[ChatMessage],
    estimate_media: impl Fn(&MediaPart) -> usize,
) -> usize {
    let text_tokens = |text: &str| text.len().div_ceil(4);
    messages.iter().fold(0usize, |total, message| {
        let content_tokens = match message.output() {
            Some(output) => output.items.iter().fold(0usize, |total, item| {
                let tokens = match item {
                    ChatOutputItem::Message(message) => {
                        message.parts.iter().fold(0usize, |total, part| {
                            total.saturating_add(match part {
                                ChatMessagePart::Text { text, .. } => text_tokens(text),
                                ChatMessagePart::Refusal { refusal, .. } => text_tokens(refusal),
                                ChatMessagePart::Media(media) => estimate_media(media),
                                ChatMessagePart::Opaque(_) => 0,
                            })
                        })
                    }
                    ChatOutputItem::Reasoning(reasoning) => reasoning
                        .summary
                        .iter()
                        .chain(&reasoning.content)
                        .fold(0usize, |total, part| {
                            total.saturating_add(text_tokens(&part.text))
                        }),
                    ChatOutputItem::FunctionCall(call) => {
                        text_tokens(&call.name).saturating_add(text_tokens(&call.arguments))
                    }
                    ChatOutputItem::Opaque(_) => 0,
                };
                total.saturating_add(tokens)
            }),
            None => message.input().map_or(0, |parts| {
                parts.iter().fold(0usize, |total, part| {
                    total.saturating_add(match part {
                        ChatInputPart::Text { text } => text_tokens(text),
                        ChatInputPart::Attachment(media) => estimate_media(media),
                        ChatInputPart::ToolResult(result) => result.parts.iter().fold(
                            result.name.as_deref().map_or(0, text_tokens),
                            |total, part| {
                                total.saturating_add(match part {
                                    ToolResultPart::Text { text } => text_tokens(text),
                                    ToolResultPart::Attachment(media) => estimate_media(media),
                                })
                            },
                        ),
                        ChatInputPart::ToolChange(change) => {
                            let added = change.added.iter().fold(0usize, |sum, tool| {
                                let definition = serde_json::to_string(tool).unwrap_or_default();
                                sum.saturating_add(text_tokens(&definition))
                            });
                            change
                                .removed
                                .iter()
                                .fold(added, |sum, name| sum.saturating_add(text_tokens(name)))
                        }
                    })
                })
            }),
        };
        // Roles, message boundaries and tool-result framing.
        total.saturating_add(content_tokens).saturating_add(4)
    })
}

pub use output::{
    ChatFunctionCallItem, ChatInputPart, ChatMessageItem, ChatMessagePart, ChatMessagePayload,
    ChatOpaqueItem, ChatOpaquePart, ChatOutput, ChatOutputItem, ChatOutputProvenance,
    ChatOutputStatus, ChatReasoningItem, ChatReasoningPart, ChatTextAnnotation, Extensions,
    INVALID_INPUT_EXTENSION, MediaKind, MediaNormalizationError, MediaPart, MediaSource, MediaType,
    MediaTypeError, ToolChange, ToolResult, ToolResultPart, empty_message_part,
};
pub use streaming::{
    ANTHROPIC_BLOCK_EXTENSION, ANTHROPIC_REDACTED_THINKING, ChatMessagePartDelta,
    ChatStreamAccumulator, ChatStreamAccumulatorError, ChatStreamFinish, LENGTH_CUTOFF_DETAIL,
    ReasoningPartKind, StructuredStreamEvent,
};

// ---------------------------------------------------------------------------
// Content — the legacy recursive content block
// ---------------------------------------------------------------------------
//
// The legacy `Content` type now lives in `migration` and is crate-private: it is
// reachable only for reading old persisted histories and serialized transports.
// Canonical values are `ChatInputPart` (supplied input) and `ChatOutput`
// (generated output).

/// Extract `<think>...</think>` blocks from text, returning (thinking, clean_content).
///
/// This handles the common pattern where local models (Qwen3, DeepSeek, QwQ)
/// output `<think>...</think>` inline in their response text.
///
/// Returns `(thinking_content, clean_content)` where:
/// - `thinking_content` is `Some(reasoning)` if `<think>` blocks were found, `None` otherwise
/// - `clean_content` is the text with all `<think>...</think>` blocks removed and trimmed
///
/// # Examples
///
/// ```
/// use querymt::chat::extract_thinking;
///
/// let (thinking, content) = extract_thinking("<think>reasoning here</think>\n\nHello!");
/// assert_eq!(thinking, Some("reasoning here".to_string()));
/// assert_eq!(content, "Hello!");
///
/// let (thinking, content) = extract_thinking("No thinking here");
/// assert_eq!(thinking, None);
/// assert_eq!(content, "No thinking here");
/// ```
pub fn extract_thinking(text: &str) -> (Option<String>, String) {
    const OPEN_TAG: &str = "<think>";
    const CLOSE_TAG: &str = "</think>";

    let mut thinking_parts = Vec::new();
    let mut clean_parts = Vec::new();
    let mut remaining = text;

    loop {
        match remaining.find(OPEN_TAG) {
            Some(open_pos) => {
                // Add text before the <think> tag to clean parts
                let before = &remaining[..open_pos];
                if !before.is_empty() {
                    clean_parts.push(before);
                }

                let after_open = &remaining[open_pos + OPEN_TAG.len()..];
                match after_open.find(CLOSE_TAG) {
                    Some(close_pos) => {
                        // Found a complete <think>...</think> block
                        let thinking_content = &after_open[..close_pos];
                        let trimmed = thinking_content.trim();
                        if !trimmed.is_empty() {
                            thinking_parts.push(trimmed.to_string());
                        }
                        remaining = &after_open[close_pos + CLOSE_TAG.len()..];
                    }
                    None => {
                        // Unclosed <think> tag — treat the rest as thinking content
                        let thinking_content = after_open.trim();
                        if !thinking_content.is_empty() {
                            thinking_parts.push(thinking_content.to_string());
                        }
                        break;
                    }
                }
            }
            None => {
                // No more <think> tags
                if !remaining.is_empty() {
                    clean_parts.push(remaining);
                }
                break;
            }
        }
    }

    if thinking_parts.is_empty() {
        (None, text.to_string())
    } else {
        let thinking = thinking_parts.join("\n\n");
        let clean = clean_parts.join("").trim().to_string();
        (Some(thinking), clean)
    }
}

/// Role of a participant in a chat conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatRole {
    /// The user/human participant in the conversation
    User,
    /// The AI assistant participant in the conversation
    Assistant,
}

/// Cache hint for providers that support prompt caching.
/// When set on a message, the provider may use it to mark cache breakpoints,
/// allowing the conversation prefix up to this point to be cached and reused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CacheHint {
    /// Ephemeral cache breakpoint. Providers that support caching (e.g., Anthropic)
    /// will cache the conversation prefix up to and including this message.
    /// The optional TTL requests a supported lifetime in seconds; providers
    /// validate/translate it, sometimes at request scope. None uses their default.
    /// This is not a deletion deadline or a guarantee of cache availability.
    /// Unsupported endpoints may ignore hints without changing message content.
    Ephemeral {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl_seconds: Option<u64>,
    },
}

/// The type of reasoning effort for a model's reasoning/thinking feature.
///
/// Providers that support reasoning map these levels to their own API format:
/// - **OpenAI-compatible**: passed as `reasoning_effort` string in the request body
/// - **Anthropic**: mapped to `thinking.budget_tokens` (or adaptive mode for newer models)
/// - **Google**: mapped to `thinkingConfig.thinkingBudget` or `thinkingConfig.thinkingLevel`
/// - **Ollama**: any effort level enables `think: true`
/// - **Providers without support**: warned and ignored
///
/// [`ReasoningEffort::None`] turns reasoning off where the provider can (for
/// example `reasoning_effort: "none"`, `think: false`, or a chat template's
/// `enable_thinking = false`). A peer built before it existed cannot decode
/// it; see [`ChatCapabilities::reasoning_effort_none`] and
/// [`ReasoningEffort::split_legacy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    /// No reasoning — thinking turned off where the provider allows it.
    /// `off` is accepted as an alias, as llama.cpp's server does.
    #[serde(alias = "off")]
    None,
    /// Low reasoning effort — minimal thinking, fastest responses
    Low,
    /// Medium reasoning effort — balanced thinking
    Medium,
    /// High reasoning effort — thorough thinking
    High,
    /// Maximum reasoning effort — deepest thinking, highest budget
    Max,
}

impl ReasoningEffort {
    /// Every level, lowest first.
    pub const ALL: [Self; 5] = [Self::None, Self::Low, Self::Medium, Self::High, Self::Max];

    /// The wire name of the level (`"none"`, `"low"`, ...).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }

    const fn bit(self) -> u8 {
        1 << self as u8
    }

    /// Splits `effort` for a record a peer built before [`ReasoningEffort::None`]
    /// existed may read: the effort that peer can decode (`None` in place of
    /// the `none` level, which it reads as "no effort set") and whether the
    /// level is `none`. [`ReasoningEffort::join_legacy`] reverses it.
    #[must_use]
    pub const fn split_legacy(effort: Option<Self>) -> (Option<Self>, bool) {
        match effort {
            Some(Self::None) => (None, true),
            other => (other, false),
        }
    }

    /// Reverses [`ReasoningEffort::split_legacy`]: the `none` flag wins over a
    /// missing effort; a set effort is kept as it is.
    #[must_use]
    pub const fn join_legacy(effort: Option<Self>, none: bool) -> Option<Self> {
        match (effort, none) {
            (None, true) => Some(Self::None),
            (effort, _) => effort,
        }
    }
}

/// A set of [`ReasoningEffort`] levels, such as the levels a model
/// distinguishes (see [`ChatCapabilities::reasoning_effort_levels`]).
///
/// It is serialized as the list of level names, lowest first. Names this
/// build does not know are skipped when reading, so a newer peer may report
/// levels added later.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ReasoningEffortLevels(u8);

impl ReasoningEffortLevels {
    /// The empty set.
    pub const EMPTY: Self = Self(0);

    /// Whether `effort` is in the set.
    #[must_use]
    pub const fn contains(self, effort: ReasoningEffort) -> bool {
        self.0 & effort.bit() != 0
    }

    /// The set with `effort` added.
    #[must_use]
    pub const fn with(self, effort: ReasoningEffort) -> Self {
        Self(self.0 | effort.bit())
    }

    /// Whether the set is empty.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The levels in the set, lowest first.
    pub fn iter(self) -> impl Iterator<Item = ReasoningEffort> {
        ReasoningEffort::ALL
            .into_iter()
            .filter(move |effort| self.contains(*effort))
    }
}

impl FromIterator<ReasoningEffort> for ReasoningEffortLevels {
    fn from_iter<I: IntoIterator<Item = ReasoningEffort>>(iter: I) -> Self {
        iter.into_iter().fold(Self::EMPTY, Self::with)
    }
}

impl Serialize for ReasoningEffortLevels {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter().map(ReasoningEffort::as_str))
    }
}

impl<'de> Deserialize<'de> for ReasoningEffortLevels {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let names = Vec::<String>::deserialize(deserializer)?;
        Ok(names
            .iter()
            .filter_map(|name| name.parse::<ReasoningEffort>().ok())
            .collect())
    }
}

impl JsonSchema for ReasoningEffortLevels {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ReasoningEffortLevels".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let item = generator.subschema_for::<ReasoningEffort>();
        json_schema!({
            "type": "array",
            "items": item,
            "description": "Reasoning-effort level names, lowest first; unknown names are skipped."
        })
    }
}

/// Per-request overrides for generation settings.
///
/// A set field overrides the provider's configured value for a single chat
/// request; an unset field leaves the configured value in effect. Providers
/// report which fields they honour via
/// [`ChatProvider::capabilities`] and ignore the rest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GenerationOptions {
    /// Output-token cap for this request.
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// Reasoning effort for this request.
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
}

impl GenerationOptions {
    /// Options that override nothing.
    pub const NONE: Self = Self {
        max_tokens: None,
        reasoning_effort: None,
    };

    /// Returns `true` when no override is set.
    pub const fn is_empty(&self) -> bool {
        self.max_tokens.is_none() && self.reasoning_effort.is_none()
    }

    /// Returns `Some(self)` when at least one override is set, else `None`.
    ///
    /// Transports use this to omit empty options from the wire.
    pub const fn non_empty(self) -> Option<Self> {
        if self.is_empty() { None } else { Some(self) }
    }

    /// Sets the output-token cap override.
    #[must_use]
    pub const fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Sets the reasoning-effort override.
    #[must_use]
    pub const fn with_reasoning_effort(mut self, effort: ReasoningEffort) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }
}

/// Which [`GenerationOptions`] fields a provider honours per request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GenerationOptionSupport {
    /// The provider honours a per-request `max_tokens` override.
    #[serde(default)]
    pub max_tokens: bool,
    /// The provider honours a per-request `reasoning_effort` override.
    #[serde(default)]
    pub reasoning_effort: bool,
}

impl GenerationOptionSupport {
    /// No per-request option is honoured.
    pub const NONE: Self = Self {
        max_tokens: false,
        reasoning_effort: false,
    };

    /// Every per-request option is honoured.
    pub const ALL: Self = Self {
        max_tokens: true,
        reasoning_effort: true,
    };

    /// Returns `true` when at least one option is honoured.
    pub const fn any(&self) -> bool {
        self.max_tokens || self.reasoning_effort
    }

    /// Keeps only the overrides in `options` that this support set honours.
    #[must_use]
    pub const fn retain_supported(&self, options: GenerationOptions) -> GenerationOptions {
        GenerationOptions {
            max_tokens: if self.max_tokens {
                options.max_tokens
            } else {
                None
            },
            reasoning_effort: if self.reasoning_effort {
                options.reasoning_effort
            } else {
                None
            },
        }
    }
}

/// A single message in a chat conversation.
///
/// Each turn carries exactly one authoritative payload: canonical input parts
/// (user/tool-result turns) or structured output (assistant turns). Portable and
/// display projections are derived on demand from structured output and are
/// never stored as an independently mutable second source of truth.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    /// The role of who sent this message (user or assistant)
    pub role: ChatRole,
    /// The exclusive authoritative payload for this turn.
    payload: ChatMessagePayload,
    /// Optional cache hint. Providers that support caching (e.g., Anthropic)
    /// will translate this into provider-specific cache breakpoint markers.
    pub cache: Option<CacheHint>,
}

/// Serialization writes only the canonical exclusive payload. Legacy `content`
/// is never emitted; new records carry either `input` or `output`.
impl Serialize for ChatMessage {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        // The declared field count must match the fields actually written:
        // rmp-serde (the mesh wire codec) emits the map header from this count
        // and cannot correct it, so a conditional field here previously
        // corrupted multi-message payloads on the wire
        // (`invalid type: map, expected field identifier` on the remote host).
        let field_count = 2 + usize::from(self.cache.is_some());
        let mut state = serializer.serialize_struct("ChatMessage", field_count)?;
        state.serialize_field("role", &self.role)?;
        match &self.payload {
            ChatMessagePayload::Input(parts) => state.serialize_field("input", parts)?,
            ChatMessagePayload::Output(output) => state.serialize_field("output", output)?,
        }
        if self.cache.is_some() {
            state.serialize_field("cache", &self.cache)?;
        }
        state.end()
    }
}

/// Represents a parameter in a function tool
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ParameterProperty {
    /// The type of the parameter (e.g. "string", "number", "array", etc)
    #[serde(rename = "type")]
    pub property_type: String,
    /// Description of what the parameter does
    pub description: String,
    /// When type is "array", this defines the type of the array items
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<Box<ParameterProperty>>,
    /// When type is "enum", this defines the possible values for the parameter
    #[serde(skip_serializing_if = "Option::is_none", rename = "enum")]
    pub enum_list: Option<Vec<String>>,
}

/// Represents the parameters schema for a function tool
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ParametersSchema {
    /// The type of the parameters object (usually "object")
    #[serde(rename = "type")]
    pub schema_type: String,
    /// Map of parameter names to their properties
    pub properties: HashMap<String, ParameterProperty>,
    /// List of required parameter names
    pub required: Vec<String>,
}

/// Represents a function definition for a tool
#[cfg_attr(feature = "type-generation", typeshare::typeshare)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FunctionTool {
    /// The name of the function
    pub name: String,
    /// Description of what the function does
    pub description: String,
    /// The parameters schema for the function
    #[cfg_attr(feature = "type-generation", typeshare(serialized_as = "any"))]
    pub parameters: Value,
    /// Whether the provider should enforce strict schema adherence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

/// Defines rules for structured output responses based on [OpenAI's structured output requirements](https://platform.openai.com/docs/api-reference/chat/create#chat-create-response_format).
/// Individual providers may have additional requirements or restrictions, but these should be handled by each provider's backend implementation.
///
/// If you plan on deserializing into this struct, make sure the source text has a `"name"` field, since that's technically the only thing required by OpenAI.
///
/// ## Example
///
/// ```
/// use llm::chat::StructuredOutputFormat;
/// use serde_json::json;
///
/// let response_format = r#"
///     {
///         "name": "Student",
///         "description": "A student object",
///         "schema": {
///             "type": "object",
///             "properties": {
///                 "name": {
///                     "type": "string"
///                 },
///                 "age": {
///                     "type": "integer"
///                 },
///                 "is_student": {
///                     "type": "boolean"
///                 }
///             },
///             "required": ["name", "age", "is_student"]
///         }
///     }
/// "#;
/// let structured_output: StructuredOutputFormat = serde_json::from_str(response_format).unwrap();
/// assert_eq!(structured_output.name, "Student");
/// assert_eq!(structured_output.description, Some("A student object".to_string()));
/// ```
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, JsonSchema)]
pub struct StructuredOutputFormat {
    /// Name of the schema
    pub name: String,
    /// The description of the schema
    pub description: Option<String>,
    /// The JSON schema for the structured output
    pub schema: Option<Value>,
    /// Whether to enable strict schema adherence
    pub strict: Option<bool>,
}

/// Represents a tool that can be used in chat
#[cfg_attr(feature = "type-generation", typeshare::typeshare)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Tool {
    /// The type of tool (e.g. "function")
    #[serde(rename = "type")]
    pub tool_type: String,
    /// The function definition if this is a function tool
    pub function: FunctionTool,
}

/// Compile-time ABI guard: ensures Tool and FunctionTool struct sizes are consistent
/// across all compilation units (host binary and cdylib plugins).
///
/// This catches serde_json feature mismatches where `preserve_order` changes
/// `serde_json::Value` from 32 bytes (BTreeMap) to 72 bytes (IndexMap on 64-bit,
/// 48 bytes on 32-bit), which propagates through FunctionTool.parameters and causes
/// ABI incompatibility.
///
/// See: commit d893ffaee7637b6a673e72002772b77ead019382 (LLMProviderFactory fix)
/// and this fix that pins serde_json features at the workspace level.
const _: () = {
    // Calculate expected sizes from actual component sizes, accounting for alignment.
    // This handles different pointer widths (64-bit native vs 32-bit WASM).
    const STRING_SIZE: usize = std::mem::size_of::<String>();
    const VALUE_SIZE: usize = std::mem::size_of::<Value>();
    const VALUE_ALIGN: usize = std::mem::align_of::<Value>();

    // Helper to round up to next multiple of alignment
    const fn align_up(size: usize, align: usize) -> usize {
        (size + align - 1) & !(align - 1)
    }

    // FunctionTool = name + description + parameters + optional strictness, rounded
    // up to Value's alignment.
    const EXPECTED_FUNCTION_TOOL_SIZE: usize = align_up(
        STRING_SIZE + STRING_SIZE + VALUE_SIZE + std::mem::size_of::<Option<bool>>(),
        VALUE_ALIGN,
    );

    // Tool = tool_type (String) + function (FunctionTool)
    // Need to align String to FunctionTool's alignment (which matches Value's alignment)
    const EXPECTED_TOOL_SIZE: usize =
        align_up(STRING_SIZE, VALUE_ALIGN) + EXPECTED_FUNCTION_TOOL_SIZE;

    // Verify preserve_order is enabled by checking Value uses IndexMap (larger than BTreeMap).
    // With preserve_order: Value = 72 bytes on 64-bit, 48 bytes on 32-bit
    // Without preserve_order: Value = 32 bytes on 64-bit (BTreeMap is smaller)
    const MIN_VALUE_SIZE_FOR_PRESERVE_ORDER: usize = std::mem::size_of::<usize>() * 6;
    assert!(
        VALUE_SIZE >= MIN_VALUE_SIZE_FOR_PRESERVE_ORDER,
        "serde_json::Value too small - preserve_order feature may be disabled!"
    );

    assert!(
        std::mem::size_of::<Tool>() == EXPECTED_TOOL_SIZE,
        "Tool size mismatch! Unexpected struct layout change."
    );
    assert!(
        std::mem::size_of::<FunctionTool>() == EXPECTED_FUNCTION_TOOL_SIZE,
        "FunctionTool size mismatch! Unexpected struct layout change."
    );
};

/// Tool choice determines how the LLM uses available tools.
/// The behavior is standardized across different LLM providers.
#[derive(Debug, Clone, Default)]
pub enum ToolChoice {
    /// Model can use any tool, but it must use at least one.
    /// This is useful when you want to force the model to use tools.
    Any,

    /// Model can use any tool, and may elect to use none.
    /// This is the default behavior and gives the model flexibility.
    #[default]
    Auto,

    /// Model must use the specified tool and only the specified tool.
    /// The string parameter is the name of the required tool.
    /// This is useful when you want the model to call a specific function.
    Tool(String),

    /// Explicitly disables the use of tools.
    /// The model will not use any tools even if they are provided.
    None,
}

impl Serialize for ToolChoice {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            ToolChoice::Any => serializer.serialize_str("required"),
            ToolChoice::Auto => serializer.serialize_str("auto"),
            ToolChoice::None => serializer.serialize_str("none"),
            ToolChoice::Tool(name) => {
                use serde::ser::SerializeMap;

                // For tool_choice: {"type": "function", "function": {"name": "function_name"}}
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("type", "function")?;

                // Inner function object
                let mut function_obj = std::collections::HashMap::new();
                function_obj.insert("name", name.as_str());

                map.serialize_entry("function", &function_obj)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for ToolChoice {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ToolChoiceVisitor;

        impl<'de> Visitor<'de> for ToolChoiceVisitor {
            type Value = ToolChoice;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a string (`required`, `auto`, `none`) or an object `{ type: \"function\", function: { name: ... } }`")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                match value {
                    "required" => Ok(ToolChoice::Any),
                    "auto" => Ok(ToolChoice::Auto),
                    "none" => Ok(ToolChoice::None),
                    other => Err(de::Error::unknown_variant(
                        other,
                        &["required", "auto", "none"],
                    )),
                }
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut seen_name: Option<String> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "type" => {
                            let t: String = map.next_value()?;
                            if t != "function" {
                                return Err(de::Error::invalid_value(
                                    de::Unexpected::Str(&t),
                                    &"function",
                                ));
                            }
                        }
                        "function" => {
                            // function is an object with a `name` field
                            let func_map: serde_json::Map<String, serde_json::Value> =
                                map.next_value()?;
                            if let Some(serde_json::Value::String(name)) = func_map.get("name") {
                                seen_name = Some(name.clone());
                            } else {
                                return Err(de::Error::missing_field("name"));
                            }
                        }
                        _ => {
                            // skip unexpected keys
                            let _ignored: serde_json::Value = map.next_value()?;
                        }
                    }
                }
                // ensure we got a function name
                let name = seen_name.ok_or_else(|| de::Error::missing_field("function"))?;
                Ok(ToolChoice::Tool(name))
            }
        }

        deserializer.deserialize_any(ToolChoiceVisitor)
    }
}

impl JsonSchema for ToolChoice {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ToolChoice".into()
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "anyOf": [
                {
                    "type": "string",
                    "description": "One of the string options: \"required\", \"auto\", \"none\"",
                    "enum": ["required", "auto", "none"]
                },
                {
                    "type": "object",
                    "required": ["type", "function"],
                    "properties": {
                        "type": {
                            "type": "string",
                            "enum": ["function"]
                        },
                        "function": {
                            "type": "object",
                            "required": ["name"],
                            "properties": {
                                "name": { "type": "string" }
                            }
                        }
                    }
                }
            ]
        })
    }
}

impl From<ChatOutput> for ChatMessage {
    fn from(output: ChatOutput) -> Self {
        ChatMessage::from_assistant_output(output)
    }
}

impl From<&ChatOutput> for ChatMessage {
    fn from(output: &ChatOutput) -> Self {
        ChatMessage::from_assistant_output(output.clone())
    }
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    Length,
    ContentFilter,
    ToolCalls,
    Error,
    Other,
    Unknown,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamChunk {
    /// Item-aware response metadata, lifecycle, delta, or snapshot event.
    Structured(StructuredStreamEvent),

    /// Text content delta
    Text(String),

    /// Thinking/reasoning content delta from the model.
    /// This is emitted separately from `Text` so consumers can display or
    /// store reasoning content differently (e.g., dimmed text, separate field).
    Thinking(String),

    /// Signature for the current thinking block (providers that require
    /// signed thinking replay emit this once the block is complete).
    ThinkingSignature(String),

    /// Opaque redacted thinking block (e.g. Anthropic `redacted_thinking`).
    /// The payload is provider state that must be replayed unchanged; it is
    /// never shown to users and is redacted from `Debug` output.
    RedactedThinking(String),

    /// Tool use block started (contains tool id and name)
    ToolUseStart {
        /// The index of this content block in the response
        index: usize,
        /// The unique ID for this tool use
        id: String,
        /// The name of the tool being called
        name: String,
    },

    /// Tool use input JSON delta (partial JSON string)
    ToolUseInputDelta {
        /// The index of this content block
        index: usize,
        /// Partial JSON string for the tool input
        partial_json: String,
    },

    /// Tool use block complete with assembled ToolCall
    ToolUseComplete {
        /// The index of this content block
        index: usize,
        /// The complete tool call with id, name, and parsed arguments
        tool_call: ToolCall,
        /// Provider-scoped call metadata (e.g. a replay signature) that belongs
        /// to the call's origin and is stripped by portable projection.
        #[serde(default, skip_serializing_if = "Extensions::is_empty")]
        extensions: Extensions,
    },

    /// Usage metadata containing token counts
    Usage(Usage),

    /// Stream ended with finish reason
    Done {
        /// The typed finish reason from the provider, mapped at emission time
        /// using the same logic as the canonical output finish reason.
        finish_reason: FinishReason,
    },
}

impl fmt::Debug for StreamChunk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StreamChunk::Structured(event) => f.debug_tuple("Structured").field(event).finish(),
            StreamChunk::Text(text) => f.debug_tuple("Text").field(text).finish(),
            StreamChunk::Thinking(text) => f.debug_tuple("Thinking").field(text).finish(),
            StreamChunk::ThinkingSignature(signature) => {
                f.debug_tuple("ThinkingSignature").field(signature).finish()
            }
            StreamChunk::RedactedThinking(_) => f
                .debug_tuple("RedactedThinking")
                .field(&"[REDACTED]")
                .finish(),
            StreamChunk::ToolUseStart { index, id, name } => f
                .debug_struct("ToolUseStart")
                .field("index", index)
                .field("id", id)
                .field("name", name)
                .finish(),
            StreamChunk::ToolUseInputDelta {
                index,
                partial_json,
            } => f
                .debug_struct("ToolUseInputDelta")
                .field("index", index)
                .field("partial_json", partial_json)
                .finish(),
            StreamChunk::ToolUseComplete {
                index,
                tool_call,
                extensions,
            } => f
                .debug_struct("ToolUseComplete")
                .field("index", index)
                .field("tool_call", tool_call)
                .field("extensions", extensions)
                .finish(),
            StreamChunk::Usage(usage) => f.debug_tuple("Usage").field(usage).finish(),
            StreamChunk::Done { finish_reason } => f
                .debug_struct("Done")
                .field("finish_reason", finish_reason)
                .finish(),
        }
    }
}

/// Boxed stream of chat chunks returned by [`ChatProvider::chat_stream`].
pub type ChatStream = Pin<Box<dyn Stream<Item = Result<StreamChunk, LLMError>> + Send>>;

/// One chat request: the conversation, optional tools and per-request
/// [`GenerationOptions`].
///
/// This is the single value every chat entry point takes, so a new request
/// parameter is a new field here (or on [`GenerationOptions`]), never a new
/// provider method. Wrappers forward the whole value, so nothing is dropped
/// silently.
///
/// ```
/// use querymt::chat::{ChatCall, GenerationOptions};
///
/// let call = ChatCall::new(&[]).options(GenerationOptions::default().with_max_tokens(64_000));
/// assert_eq!(call.options.max_tokens, Some(64_000));
/// assert!(call.tools.is_none());
/// ```
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct ChatCall<'a> {
    /// The conversation history.
    pub messages: &'a [ChatMessage],
    /// Tools available to the model. `None` disables tools for this call, even
    /// if the provider has tools configured.
    pub tools: Option<&'a [Tool]>,
    /// Per-request overrides of the provider's configured settings.
    pub options: GenerationOptions,
}

impl<'a> ChatCall<'a> {
    /// A call over `messages` with no tools and no option overrides.
    #[must_use]
    pub const fn new(messages: &'a [ChatMessage]) -> Self {
        Self {
            messages,
            tools: None,
            options: GenerationOptions::NONE,
        }
    }

    /// Sets the tools offered to the model.
    #[must_use]
    pub const fn tools(mut self, tools: &'a [Tool]) -> Self {
        self.tools = Some(tools);
        self
    }

    /// Sets the tools offered to the model; `None` offers no tools.
    #[must_use]
    pub const fn maybe_tools(mut self, tools: Option<&'a [Tool]>) -> Self {
        self.tools = tools;
        self
    }

    /// Sets the per-request generation options.
    #[must_use]
    pub const fn options(mut self, options: GenerationOptions) -> Self {
        self.options = options;
        self
    }

    /// The same call over different messages (e.g. after provider-side
    /// rewriting), keeping tools and options.
    #[must_use]
    pub const fn with_messages(mut self, messages: &'a [ChatMessage]) -> Self {
        self.messages = messages;
        self
    }
}

/// How a provider's prompt cache can be steered, for the configured model and
/// endpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PromptCacheCapabilities {
    /// The provider honours explicit cache breakpoints (hints) on system
    /// sections and messages.
    #[serde(default)]
    pub explicit_breakpoints: bool,
    /// The longest cache lifetime in seconds the provider accepts; `None` when
    /// the lifetime cannot be chosen. A requested lifetime is sent as the
    /// shortest one the provider supports that is at least as long.
    #[serde(default)]
    pub max_ttl_secs: Option<u32>,
}

impl PromptCacheCapabilities {
    /// No explicit breakpoints and no selectable lifetime.
    pub const NONE: Self = Self {
        explicit_breakpoints: false,
        max_ttl_secs: None,
    };

    /// Explicit breakpoints whose lifetime cannot be chosen.
    pub const BREAKPOINTS: Self = Self {
        explicit_breakpoints: true,
        max_ttl_secs: None,
    };

    /// Sets the longest selectable lifetime in seconds.
    #[must_use]
    pub const fn with_max_ttl_secs(mut self, secs: u32) -> Self {
        self.max_ttl_secs = Some(secs);
        self
    }

    /// The lifetime a default hint requests for a configured `ttl_secs`:
    /// `min(ttl_secs, max_ttl_secs)`, or `None` when `ttl_secs` is 0 or the
    /// provider declares no selectable lifetime.
    #[must_use]
    pub fn default_hint_ttl(&self, ttl_secs: u32) -> Option<u32> {
        match (ttl_secs, self.max_ttl_secs) {
            (0, _) | (_, None) => None,
            (wanted, Some(max)) => Some(wanted.min(max)),
        }
    }
}

/// Reads an optional window and maps `0` to `None`, so a provider that sends
/// `0` reports no window and its other capabilities are still read.
fn window_or_none<'de, D>(deserializer: D) -> Result<Option<NonZeroU64>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<u64>::deserialize(deserializer)?.and_then(NonZeroU64::new))
}

/// What a provider supports for chat calls.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChatCapabilities {
    /// Prompt-cache support for the configured model and endpoint. A provider
    /// or plugin that reports no declaration gets no default cache hints.
    #[serde(default)]
    pub prompt_cache: PromptCacheCapabilities,
    /// The provider supports streaming responses.
    #[serde(default)]
    pub streaming: bool,
    /// Which per-request [`GenerationOptions`] the provider honours. Options
    /// outside this set are ignored without failing the request.
    #[serde(default)]
    pub options: GenerationOptionSupport,
    /// Tools can be added, removed and redefined by a message inside the
    /// conversation (a [`ToolChange`] input part) for the configured model and
    /// endpoint. A provider or plugin that reports no value does not support
    /// it, and the caller never sends it a tool-change message.
    #[serde(default)]
    pub tool_updates: bool,
    /// Context window of the configured model, in tokens. `None` when the
    /// provider does not know it; the caller then uses its catalog. A value of
    /// `0` is read as `None` when deserializing, although the generated schema
    /// gives a minimum of 1.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "window_or_none"
    )]
    pub context_window: Option<NonZeroU64>,
    /// The reasoning-effort levels the configured model distinguishes, lowest
    /// first (as llama.cpp's `reasoning_effort_levels`), so a client can hide
    /// the levels it ignores. `None` when the provider does not know them;
    /// every level is then offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort_levels: Option<ReasoningEffortLevels>,
    /// The provider decodes [`ReasoningEffort::None`]. Plugin shims and mesh
    /// hosts built with the level set this when they report capabilities; a
    /// plugin or peer built before it existed reports nothing, and hosts send
    /// it no effort in place of `none` (see
    /// [`ChatCapabilities::options_for_peer`]) instead of a value it would
    /// fail to decode.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reasoning_effort_none: bool,
}

impl ChatCapabilities {
    /// No streaming, no per-request options, no tool updates and no known
    /// context window.
    pub const NONE: Self = Self {
        prompt_cache: PromptCacheCapabilities::NONE,
        streaming: false,
        options: GenerationOptionSupport::NONE,
        tool_updates: false,
        context_window: None,
        reasoning_effort_levels: None,
        reasoning_effort_none: false,
    };

    /// Sets the reasoning-effort levels the configured model distinguishes.
    #[must_use]
    pub const fn with_reasoning_effort_levels(mut self, levels: ReasoningEffortLevels) -> Self {
        self.reasoning_effort_levels = Some(levels);
        self
    }

    /// Marks the capabilities as reported by a peer that decodes
    /// [`ReasoningEffort::None`]. Plugin shims and mesh hosts call it on what
    /// they report; a provider does not need to.
    #[must_use]
    pub const fn with_reasoning_effort_none(mut self) -> Self {
        self.reasoning_effort_none = true;
        self
    }

    /// `options` as they can be sent to the peer that reported these
    /// capabilities: a peer that does not decode [`ReasoningEffort::None`]
    /// gets no effort in place of it and keeps its configured effort.
    #[must_use]
    pub fn options_for_peer(&self, mut options: GenerationOptions) -> GenerationOptions {
        if options.reasoning_effort == Some(ReasoningEffort::None) && !self.reasoning_effort_none {
            log::warn!(
                "The provider was built before reasoning effort `none` existed; sending it no reasoning effort, so it keeps its configured one. Rebuild or update the provider plugin to turn reasoning off"
            );
            options.reasoning_effort = None;
        }
        options
    }

    /// Sets the context window of the configured model, in tokens.
    #[must_use]
    pub const fn with_context_window(mut self, window: NonZeroU64) -> Self {
        self.context_window = Some(window);
        self
    }

    /// Sets the prompt-cache declaration.
    #[must_use]
    pub const fn with_prompt_cache(mut self, prompt_cache: PromptCacheCapabilities) -> Self {
        self.prompt_cache = prompt_cache;
        self
    }

    /// Sets whether tool changes inside the conversation are supported.
    #[must_use]
    pub const fn with_tool_updates(mut self, tool_updates: bool) -> Self {
        self.tool_updates = tool_updates;
        self
    }

    /// Sets whether streaming is supported.
    #[must_use]
    pub const fn with_streaming(mut self, streaming: bool) -> Self {
        self.streaming = streaming;
        self
    }

    /// Sets which per-request options are honoured.
    #[must_use]
    pub const fn with_options(mut self, options: GenerationOptionSupport) -> Self {
        self.options = options;
        self
    }
}

/// Fails a request that contains a [`ToolChange`] part, for a provider that
/// does not support tool changes inside the conversation.
///
/// Adapters call this before building a request so a tool-change message is
/// never silently dropped.
pub fn reject_tool_changes(provider: &str, messages: &[ChatMessage]) -> Result<(), LLMError> {
    if messages.iter().any(ChatMessage::has_tool_change) {
        return Err(LLMError::InvalidRequest(format!(
            "provider `{provider}` does not support tool-change messages"
        )));
    }
    Ok(())
}

/// Unified chat interface for synchronous and streaming interactions, with or
/// without tools.
///
/// Both entry points take a [`ChatCall`], so messages, tools and per-request
/// [`GenerationOptions`] always travel together. Providers report what they
/// support through [`ChatProvider::capabilities`].
///
/// # Examples
///
/// ```rust,ignore
/// let call = ChatCall::new(&messages).tools(&tools);
/// let response = provider.chat(&call).await?;
///
/// let mut stream = provider.chat_stream(&call).await?;
/// while let Some(chunk) = stream.next().await {
///     // Process chunk
/// }
/// ```
#[async_trait]
pub trait ChatProvider: Send + Sync {
    /// Chat interaction.
    ///
    /// Returns the authoritative item-aware [`ChatOutput`]. Text, visible
    /// reasoning, executable function calls, usage, and finish reason are
    /// derived projections of that value.
    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError>;

    /// Streaming chat interaction.
    ///
    /// Returns a stream of [`StreamChunk`] events (text deltas, tool use
    /// events and completion signals). Providers that report
    /// [`ChatCapabilities::streaming`] must override this; the default returns
    /// [`LLMError::NotImplemented`].
    async fn chat_stream(&self, call: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
        let _ = call;
        Err(LLMError::NotImplemented(
            "Streaming not supported by this provider".into(),
        ))
    }

    /// What this provider supports. Defaults to nothing.
    fn capabilities(&self) -> ChatCapabilities {
        ChatCapabilities::NONE
    }

    /// The provenance this provider stamps on the output it produces now, with
    /// the protocol and endpoint of its current configuration: the identity a
    /// stored reply must carry to be replayed to this provider in its native
    /// form.
    ///
    /// `None` (the default) means the provider does not say: it stamps no
    /// provenance, or it cannot report it (a plugin or a remote peer). A caller
    /// then falls back to what it can infer from stored output.
    fn output_provenance(&self) -> Option<ChatOutputProvenance> {
        None
    }
}

/// Whether a stream chunk is a semantic terminal.
///
/// Both the legacy `Done` marker and the canonical structured
/// [`StructuredStreamEvent::ResponseTerminal`] are terminals. Transports must
/// treat either as terminal for acknowledgement, buffering, lifecycle
/// completion, and receiver shutdown; they must not wait for a legacy `Done`
/// that a canonical-only provider will never send.
pub fn chunk_is_terminal(chunk: &StreamChunk) -> bool {
    matches!(
        chunk,
        StreamChunk::Done { .. }
            | StreamChunk::Structured(StructuredStreamEvent::ResponseTerminal { .. })
    )
}

impl fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ReasoningEffort {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "none" | "off" => Ok(ReasoningEffort::None),
            "low" => Ok(ReasoningEffort::Low),
            "medium" => Ok(ReasoningEffort::Medium),
            "high" => Ok(ReasoningEffort::High),
            "max" => Ok(ReasoningEffort::Max),
            other => Err(format!(
                "unknown reasoning effort '{}', expected one of: none, low, medium, high, max",
                other
            )),
        }
    }
}

/// Validation failure for a message whose role and payload conflict.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChatMessageConsistencyError {
    #[error("structured output is only valid on assistant messages")]
    StructuredOutputOnUserMessage,
    #[error("structured message item role does not match its assistant envelope")]
    StructuredItemRoleMismatch,
}

impl ChatMessage {
    fn validate_role_payload(
        role: &ChatRole,
        payload: &ChatMessagePayload,
    ) -> Result<(), ChatMessageConsistencyError> {
        match (role, payload) {
            (ChatRole::Assistant, ChatMessagePayload::Output(output)) => {
                if output.items.iter().any(|item| {
                    matches!(
                        item,
                        ChatOutputItem::Message(message) if &message.role != role
                    )
                }) {
                    return Err(ChatMessageConsistencyError::StructuredItemRoleMismatch);
                }
                Ok(())
            }
            (ChatRole::User, ChatMessagePayload::Output(_)) => {
                Err(ChatMessageConsistencyError::StructuredOutputOnUserMessage)
            }
            (_, ChatMessagePayload::Input(_)) => Ok(()),
        }
    }

    /// Validate that the payload matches the message role.
    ///
    /// Assistant input payloads are valid explicit portable projections. Only
    /// structured output is role-restricted because it represents generated
    /// assistant semantics.
    pub fn validate_output_consistency(&self) -> Result<(), ChatMessageConsistencyError> {
        Self::validate_role_payload(&self.role, &self.payload)
    }

    /// Replace the authoritative structured output payload.
    pub fn replace_output(
        &mut self,
        output: ChatOutput,
    ) -> Result<(), ChatMessageConsistencyError> {
        let payload = ChatMessagePayload::output(output);
        Self::validate_role_payload(&self.role, &payload)?;
        self.payload = payload;
        Ok(())
    }

    /// Replace the authoritative payload with portable input parts.
    ///
    /// This is valid for both user turns and explicitly downgraded assistant
    /// turns. Any previous structured continuation is discarded.
    pub fn replace_input(&mut self, parts: Vec<ChatInputPart>) {
        self.payload = ChatMessagePayload::Input(parts);
    }

    /// Explicitly remove origin-scoped continuation from structured output.
    ///
    /// Portable message, reasoning, and function-call semantics remain canonical
    /// output so call IDs and names survive cross-provider replay. The discarded
    /// identities and encrypted state cannot be restored afterwards.
    pub fn into_portable(mut self) -> Self {
        self.payload = match self.payload {
            ChatMessagePayload::Input(parts) => ChatMessagePayload::Input(parts),
            ChatMessagePayload::Output(output) => {
                ChatMessagePayload::output(output.into_portable())
            }
        };
        self
    }

    /// Borrow the authoritative payload.
    pub fn payload(&self) -> &ChatMessagePayload {
        &self.payload
    }

    /// Borrow authoritative input parts without allocating.
    pub fn input(&self) -> Option<&[ChatInputPart]> {
        self.payload.as_input()
    }

    /// Append an input part to an input payload.
    ///
    /// Returns `false` (leaving the message unchanged) if the payload is
    /// structured output, since the two forms are exclusive.
    pub fn push_input_part(&mut self, part: ChatInputPart) -> bool {
        match &mut self.payload {
            ChatMessagePayload::Input(parts) => {
                parts.push(part);
                true
            }
            ChatMessagePayload::Output(_) => false,
        }
    }

    /// Set the message role.
    ///
    /// A structured output payload cannot be moved onto a user turn; in that
    /// case the output is projected to portable input parts instead.
    pub fn with_role(mut self, role: ChatRole) -> Self {
        if role == ChatRole::User && self.payload.is_output() {
            self.payload = ChatMessagePayload::Input(self.payload.into_portable());
        }
        self.role = role;
        self
    }

    /// Create an owned lossy portable projection of this message's payload.
    pub fn portable_input_parts(&self) -> Vec<ChatInputPart> {
        self.payload.portable_parts()
    }

    /// Borrow the authoritative structured output, if this is an output turn.
    pub fn output(&self) -> Option<&ChatOutput> {
        self.payload.as_output()
    }

    /// Create a new builder for a user message.
    pub fn user() -> ChatMessageBuilder {
        ChatMessageBuilder::new(ChatRole::User)
    }

    /// Create a new builder for an assistant message.
    pub fn assistant() -> ChatMessageBuilder {
        ChatMessageBuilder::new(ChatRole::Assistant)
    }

    /// Convenience: create a user message from canonical input parts.
    pub fn from_user_parts(parts: Vec<ChatInputPart>) -> Self {
        ChatMessage {
            role: ChatRole::User,
            payload: ChatMessagePayload::Input(parts),
            cache: None,
        }
    }

    /// Convenience: create an assistant message from structured output.
    pub fn from_assistant_output(output: ChatOutput) -> Self {
        Self::try_from_assistant_output(output)
            .expect("assistant output message items must have the assistant role")
    }

    /// Create an assistant message while validating all role-bearing output items.
    pub fn try_from_assistant_output(
        output: ChatOutput,
    ) -> Result<Self, ChatMessageConsistencyError> {
        let payload = ChatMessagePayload::output(output);
        Self::validate_role_payload(&ChatRole::Assistant, &payload)?;
        Ok(ChatMessage {
            role: ChatRole::Assistant,
            payload,
            cache: None,
        })
    }

    /// Extract concatenated text from canonical input parts or output text.
    pub fn text(&self) -> String {
        match &self.payload {
            ChatMessagePayload::Input(parts) => parts
                .iter()
                .filter_map(|part| part.as_text())
                .collect::<Vec<_>>()
                .join(""),
            ChatMessagePayload::Output(output) => output.text().unwrap_or_default(),
        }
    }

    /// Check whether the message carries a supported local function call.
    pub fn has_tool_use(&self) -> bool {
        self.function_calls().next().is_some()
    }

    /// Iterate over canonical generated function-call items without allocation.
    pub fn function_calls(&self) -> impl Iterator<Item = &ChatFunctionCallItem> {
        self.output()
            .into_iter()
            .flat_map(|output| output.function_calls())
    }

    /// Create a user-role message that changes the offered tools from this
    /// point of the conversation on.
    pub fn from_tool_change(change: ToolChange) -> Self {
        Self::from_user_parts(vec![ChatInputPart::ToolChange(change)])
    }

    /// Whether any input part of this message is a [`ToolChange`].
    pub fn has_tool_change(&self) -> bool {
        match &self.payload {
            ChatMessagePayload::Input(parts) => parts.iter().any(ChatInputPart::is_tool_change),
            ChatMessagePayload::Output(_) => false,
        }
    }

    /// Check whether the message carries any tool result input part.
    pub fn has_tool_result(&self) -> bool {
        match &self.payload {
            ChatMessagePayload::Input(parts) => parts.iter().any(ChatInputPart::is_tool_result),
            ChatMessagePayload::Output(_) => false,
        }
    }

    /// Extract visible reasoning text, if any.
    pub fn thinking(&self) -> Option<String> {
        match &self.payload {
            ChatMessagePayload::Input(_) => None,
            ChatMessagePayload::Output(output) => output.thinking(),
        }
    }
}

/// Deserialization DTO accepting canonical and legacy message records.
///
/// Old `{ role, content }` records, the transitional
/// `{ role, content, output }` shape, and the canonical `{ role, input }` or
/// `{ role, output }` shape all normalize into the exclusive payload here,
/// once, at the migration boundary. A transitional record whose `content` and
/// `output` disagree is rejected as a stale duplicate representation.
#[derive(Deserialize)]
struct ChatMessageDto {
    role: ChatRole,
    #[serde(default)]
    content: Option<Vec<migration::Content>>,
    #[serde(default)]
    cache: Option<CacheHint>,
    #[serde(default)]
    output: Option<ChatOutput>,
    #[serde(default)]
    input: Option<Vec<ChatInputPart>>,
}

impl<'de> Deserialize<'de> for ChatMessage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let dto = ChatMessageDto::deserialize(deserializer)?;

        let payload = match (dto.output, dto.input, dto.content) {
            // Canonical exclusive shapes.
            (Some(output), None, None) => ChatMessagePayload::output(output),
            (None, Some(parts), None) => ChatMessagePayload::Input(parts),
            // Transitional `{ role, content, output }` records: `output` is
            // authoritative. Any non-empty `content` must be a projection of it,
            // otherwise the record is a stale duplicate representation.
            (Some(output), None, Some(content)) => ChatMessagePayload::output(
                migration::normalize_transitional_output(&content, output)
                    .map_err(de::Error::custom)?,
            ),
            // Legacy records. The role decides the path: an assistant turn is
            // generated output and collapses into exactly one `ChatOutput`,
            // while user/tool turns normalize into canonical input parts.
            (None, None, Some(content)) if dto.role == ChatRole::Assistant => {
                ChatMessagePayload::output(
                    migration::normalize_legacy_assistant(content).map_err(de::Error::custom)?,
                )
            }
            (None, None, Some(content)) => ChatMessagePayload::Input(
                migration::normalize_legacy_input(&content).map_err(de::Error::custom)?,
            ),
            (None, None, None) => ChatMessagePayload::Input(Vec::new()),
            _ => {
                return Err(de::Error::custom(
                    "message record mixes exclusive payload representations",
                ));
            }
        };

        ChatMessage::validate_role_payload(&dto.role, &payload).map_err(de::Error::custom)?;

        Ok(ChatMessage {
            role: dto.role,
            payload,
            cache: dto.cache,
        })
    }
}

/// Builder for ChatMessage.
///
/// Accumulates canonical input parts and produces a `ChatMessage`.
#[derive(Debug)]
pub struct ChatMessageBuilder {
    role: ChatRole,
    parts: Vec<ChatInputPart>,
    /// Ordered generated output items (reasoning, messages, function calls).
    output_items: Vec<ChatOutputItem>,
    cache: Option<CacheHint>,
}

impl ChatMessageBuilder {
    /// Create a new ChatMessageBuilder with specified role.
    pub fn new(role: ChatRole) -> Self {
        Self {
            role,
            parts: Vec::new(),
            output_items: Vec::new(),
            cache: None,
        }
    }

    fn push_message_part(&mut self, part: ChatMessagePart) {
        if let Some(ChatOutputItem::Message(message)) = self.output_items.last_mut() {
            message.parts.push(part);
            return;
        }
        self.output_items
            .push(ChatOutputItem::Message(ChatMessageItem {
                id: None,
                role: ChatRole::Assistant,
                phase: None,
                status: None,
                parts: vec![part],
                extensions: Default::default(),
            }));
    }

    /// Append text in message order.
    pub fn text(mut self, s: impl Into<String>) -> Self {
        let text = s.into();
        if self.role == ChatRole::Assistant {
            self.push_message_part(ChatMessagePart::Text {
                text,
                annotations: Vec::new(),
                extensions: Default::default(),
            });
        } else {
            self.parts.push(ChatInputPart::text(text));
        }
        self
    }

    /// Append visible reasoning text.
    pub fn thinking(mut self, s: impl Into<String>) -> Self {
        let text = s.into();
        if text.is_empty() {
            return self;
        }
        if self.role == ChatRole::Assistant {
            self.output_items
                .push(ChatOutputItem::Reasoning(ChatReasoningItem {
                    id: None,
                    summary: Vec::new(),
                    content: vec![ChatReasoningPart::text(text)],
                    encrypted_content: None,
                    signature: None,
                    status: None,
                    extensions: Default::default(),
                }));
        } else {
            self.parts.push(ChatInputPart::text(text));
        }
        self
    }

    /// Append a validated inline image.
    pub fn image(self, media_type: MediaType, data: Vec<u8>) -> Self {
        let media = MediaPart::new(
            MediaKind::Image,
            Some(media_type),
            MediaSource::Inline { data },
        )
        .expect("typed inline image satisfies media invariants");
        self.attachment(media)
    }

    /// Parse and append an inline image, returning malformed MIME explicitly.
    pub fn try_image(
        self,
        mime: impl AsRef<str>,
        data: Vec<u8>,
    ) -> Result<Self, MediaNormalizationError> {
        let media_type = mime.as_ref().parse()?;
        let media = MediaPart::new(
            MediaKind::Image,
            Some(media_type),
            MediaSource::Inline { data },
        )?;
        Ok(self.attachment(media))
    }

    /// Append an image referenced by URL.
    pub fn image_url(self, url: impl Into<String>) -> Self {
        let media = MediaPart::new(MediaKind::Image, None, MediaSource::Url { url: url.into() })
            .expect("URL attachment without MIME is valid");
        self.attachment(media)
    }

    /// Append an inline PDF document.
    pub fn pdf(self, data: Vec<u8>) -> Self {
        let media = MediaPart::new(
            MediaKind::Document,
            Some("application/pdf".parse().expect("static MIME is valid")),
            MediaSource::Inline { data },
        )
        .expect("typed inline PDF satisfies media invariants");
        self.attachment(media)
    }

    /// Append a validated attachment without changing its generated/input role.
    pub fn attachment(mut self, media: MediaPart) -> Self {
        if self.role == ChatRole::Assistant {
            self.push_message_part(ChatMessagePart::Media(Box::new(media)));
        } else {
            self.parts.push(ChatInputPart::attachment(media));
        }
        self
    }

    /// Append a generated function call.
    pub fn tool_use(mut self, id: impl Into<String>, name: impl Into<String>, args: Value) -> Self {
        assert_eq!(
            self.role,
            ChatRole::Assistant,
            "function calls can only be built on assistant messages"
        );
        self.output_items
            .push(ChatOutputItem::FunctionCall(ChatFunctionCallItem {
                item_id: None,
                call_id: id.into(),
                name: name.into(),
                arguments: args.to_string(),
                status: None,
                extensions: Default::default(),
            }));
        self
    }

    /// Append an already constructed correlated tool result.
    pub fn tool_result_value(mut self, result: ToolResult) -> Self {
        assert_eq!(
            self.role,
            ChatRole::User,
            "tool results can only be built on user messages"
        );
        self.parts.push(ChatInputPart::tool_result(result));
        self
    }

    /// Append a correlated tool result from its component fields.
    pub fn tool_result(
        self,
        id: String,
        name: Option<String>,
        is_error: bool,
        parts: Vec<ToolResultPart>,
    ) -> Self {
        let mut result = ToolResult::new(id);
        result.name = name;
        result.is_error = is_error;
        result.parts = parts;
        self.tool_result_value(result)
    }

    /// Append an arbitrary canonical input part.
    pub fn part(mut self, part: ChatInputPart) -> Self {
        assert_eq!(
            self.role,
            ChatRole::User,
            "canonical input parts can only be appended to user messages; use attachment() or text() for assistant output"
        );
        self.parts.push(part);
        self
    }

    /// Set cache hint for this message.
    pub fn cache(mut self, cache: CacheHint) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Build the canonical message.
    pub fn build(self) -> ChatMessage {
        let payload = if self.role == ChatRole::Assistant {
            ChatMessagePayload::output(ChatOutput {
                items: self.output_items,
                status: Some(ChatOutputStatus::Completed),
                ..ChatOutput::default()
            })
        } else {
            ChatMessagePayload::Input(self.parts)
        };
        ChatMessage {
            role: self.role,
            payload,
            cache: self.cache,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_canonical_text_once_with_overhead_per_message() {
        let messages = [
            ChatMessage::user().text("\u{e9}\u{e9}\u{e9}").build(),
            ChatOutput::from_projections(None, Some("answer".into()), None, None, None).into(),
            ChatMessage::user().build(),
        ];
        assert_eq!(
            estimate_chat_tokens(&messages, |_| unreachable!()),
            2 + 2 + 3 * 4
        );
        assert_eq!(estimate_chat_tokens(&[], |_| unreachable!()), 0);
    }

    #[test]
    fn large_text_still_exceeds_a_context_window() {
        let message = ChatMessage::user().text("x".repeat(400_004)).build();
        assert_eq!(
            estimate_chat_tokens(&[message], |_| unreachable!()),
            100_005
        );
    }

    #[test]
    fn output_estimate_counts_visible_content_not_transport_metadata() {
        let mut output = ChatOutput::from_projections(
            Some("thinking".into()),
            Some("text".into()),
            Some(vec![ToolCall {
                id: "call-identifier-is-not-counted".into(),
                call_type: "function".into(),
                function: crate::FunctionCall {
                    name: "read".into(),
                    arguments: "{}".into(),
                },
            }]),
            None,
            Some(FinishReason::Stop),
        );
        let estimate =
            |output: ChatOutput| estimate_chat_tokens(&[output.into()], |_| unreachable!());
        let expected = 2 + 1 + 1 + 1 + 4;
        assert_eq!(estimate(output.clone()), expected);

        let opaque = serde_json::json!({"unrecognized": "x".repeat(1000)});
        output
            .extensions
            .insert("raw_response".into(), opaque.clone());
        output.response_id = Some("response-id-not-in-prompt".into());
        for item in &mut output.items {
            match item {
                ChatOutputItem::Reasoning(reasoning) => {
                    reasoning.encrypted_content = Some("encrypted-reasoning".into());
                    reasoning.summary.push(ChatReasoningPart {
                        text: "summary".into(),
                        extensions: Default::default(),
                    });
                }
                ChatOutputItem::Message(message) => message.parts.extend([
                    ChatMessagePart::Refusal {
                        refusal: "can't".into(),
                        extensions: Default::default(),
                    },
                    ChatMessagePart::Opaque(ChatOpaquePart {
                        original_type: "future_part".into(),
                        payload: opaque.clone(),
                    }),
                ]),
                _ => {}
            }
        }
        output.items.push(ChatOutputItem::Opaque(ChatOpaqueItem {
            original_type: "future_item".into(),
            payload: opaque,
        }));
        assert_eq!(estimate(output), expected + 2 + 2);
    }

    #[test]
    fn estimates_media_in_input_output_and_tool_results_via_the_callback() {
        let media = MediaPart::new(
            MediaKind::Image,
            Some("image/png".parse().unwrap()),
            MediaSource::Inline {
                data: vec![1, 2, 3],
            },
        )
        .unwrap();
        let messages = [
            ChatMessage::from_user_parts(vec![ChatInputPart::attachment(media.clone())]),
            ChatMessage::from_user_parts(vec![ChatInputPart::tool_result(
                ToolResult::new("ignored-call-id")
                    .with_name("fetch")
                    .with_text("preview")
                    .with_attachment(media.clone()),
            )]),
            ChatMessage::assistant().attachment(media.clone()).build(),
        ];
        let calls = std::cell::Cell::new(0);
        let estimate = estimate_chat_tokens(&messages, |part| {
            assert_eq!(part, &media);
            calls.set(calls.get() + 1);
            7
        });
        assert_eq!(calls.get(), 3);
        assert_eq!(estimate, 3 * 7 + 2 + 2 + 3 * 4);
        assert_eq!(estimate_chat_tokens(&messages, |_| usize::MAX), usize::MAX);
    }

    #[test]
    fn tool_change_estimate_includes_definitions_and_removed_names() {
        let tool = sample_tool("search");
        let definition = serde_json::to_string(&tool).unwrap();
        let message = ChatMessage::from_tool_change(ToolChange {
            added: vec![tool],
            removed: vec!["read".into(), "write".into()],
        });
        assert_eq!(
            estimate_chat_tokens(&[message], |_| unreachable!()),
            definition.len().div_ceil(4) + 1 + 2 + 4
        );
    }

    #[test]
    fn generation_options_default_is_empty() {
        assert!(GenerationOptions::default().is_empty());
        assert_eq!(GenerationOptions::default(), GenerationOptions::NONE);
        assert!(!GenerationOptions::default().with_max_tokens(1).is_empty());
        assert!(
            !GenerationOptions::default()
                .with_reasoning_effort(ReasoningEffort::Low)
                .is_empty()
        );
    }

    #[test]
    fn generation_options_deserialize_with_missing_fields() {
        let options: GenerationOptions = serde_json::from_str("{}").unwrap();
        assert!(options.is_empty());

        let options: GenerationOptions =
            serde_json::from_str(r#"{"max_tokens":64000,"reasoning_effort":"low"}"#).unwrap();
        assert_eq!(options.max_tokens, Some(64_000));
        assert_eq!(options.reasoning_effort, Some(ReasoningEffort::Low));
    }

    /// `ReasoningEffort` as a peer built before the `none` level decodes it.
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "snake_case")]
    #[allow(dead_code)]
    enum OldReasoningEffort {
        Low,
        Medium,
        High,
        Max,
    }

    /// `GenerationOptions` as such a peer decodes them.
    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct OldGenerationOptions {
        #[serde(default)]
        max_tokens: Option<u32>,
        #[serde(default)]
        reasoning_effort: Option<OldReasoningEffort>,
    }

    #[test]
    fn reasoning_effort_none_round_trips_and_accepts_off() {
        assert_eq!(
            serde_json::to_string(&ReasoningEffort::None).unwrap(),
            "\"none\""
        );
        for name in ["\"none\"", "\"off\""] {
            let effort: ReasoningEffort = serde_json::from_str(name).unwrap();
            assert_eq!(effort, ReasoningEffort::None);
        }
        assert_eq!("OFF".parse::<ReasoningEffort>(), Ok(ReasoningEffort::None));
        assert_eq!(ReasoningEffort::None.to_string(), "none");
        // Stored values of the existing levels still load.
        for effort in ["low", "medium", "high", "max"] {
            let parsed: ReasoningEffort =
                serde_json::from_value(serde_json::json!(effort)).unwrap();
            assert_eq!(parsed.as_str(), effort);
        }
    }

    #[test]
    fn legacy_split_hides_only_the_none_level() {
        use ReasoningEffort as E;
        assert_eq!(E::split_legacy(Some(E::None)), (None, true));
        assert_eq!(E::split_legacy(Some(E::High)), (Some(E::High), false));
        assert_eq!(E::split_legacy(None), (None, false));
        for effort in [None, Some(E::None), Some(E::Low), Some(E::Max)] {
            let (legacy, none) = E::split_legacy(effort);
            assert_eq!(E::join_legacy(legacy, none), effort);
        }
    }

    #[test]
    fn reasoning_effort_levels_serialize_as_names_and_skip_unknown_ones() {
        let levels: ReasoningEffortLevels = [ReasoningEffort::Max, ReasoningEffort::None]
            .into_iter()
            .collect();
        assert_eq!(
            serde_json::to_value(levels).unwrap(),
            serde_json::json!(["none", "max"])
        );
        let read: ReasoningEffortLevels =
            serde_json::from_value(serde_json::json!(["none", "minimal", "xhigh", "max"])).unwrap();
        assert_eq!(read, levels);
        assert!(read.contains(ReasoningEffort::None) && !read.contains(ReasoningEffort::Low));
    }

    #[test]
    fn capabilities_of_an_old_peer_decode_without_the_new_fields() {
        let caps: ChatCapabilities = serde_json::from_str(
            r#"{"streaming":true,"options":{"max_tokens":true,"reasoning_effort":true}}"#,
        )
        .unwrap();
        assert_eq!(caps.reasoning_effort_levels, None);
        assert!(!caps.reasoning_effort_none);
        // Unset, the new fields are not written: what an old peer reads is unchanged.
        let json = serde_json::to_value(ChatCapabilities::NONE).unwrap();
        assert!(json.get("reasoning_effort_levels").is_none());
        assert!(json.get("reasoning_effort_none").is_none());
        // Set, an old peer skips them.
        #[derive(Deserialize)]
        struct OldCapabilities {
            streaming: bool,
        }
        let new = ChatCapabilities::NONE
            .with_streaming(true)
            .with_reasoning_effort_none()
            .with_reasoning_effort_levels([ReasoningEffort::None].into_iter().collect());
        let old: OldCapabilities =
            serde_json::from_value(serde_json::to_value(new).unwrap()).unwrap();
        assert!(old.streaming);
    }

    #[test]
    fn options_for_an_old_peer_carry_no_none_effort() {
        let none = GenerationOptions::NONE
            .with_max_tokens(64)
            .with_reasoning_effort(ReasoningEffort::None);
        // Without the gate, an old peer fails to decode the request.
        let raw = serde_json::to_value(none).unwrap();
        assert!(serde_json::from_value::<OldGenerationOptions>(raw).is_err());

        let old_peer = ChatCapabilities::NONE.with_options(GenerationOptionSupport::ALL);
        let sent = old_peer.options_for_peer(none);
        assert_eq!(
            sent.reasoning_effort, None,
            "the peer keeps its configured effort"
        );
        assert_eq!(sent.max_tokens, Some(64));
        let old: OldGenerationOptions =
            serde_json::from_value(serde_json::to_value(sent).unwrap()).unwrap();
        assert!(old.reasoning_effort.is_none());

        let new_peer = old_peer.with_reasoning_effort_none();
        assert_eq!(new_peer.options_for_peer(none), none);
        // Other levels reach an old peer unchanged.
        let high = GenerationOptions::NONE.with_reasoning_effort(ReasoningEffort::High);
        assert_eq!(old_peer.options_for_peer(high), high);
    }

    #[test]
    fn retain_supported_drops_unsupported_overrides() {
        let options = GenerationOptions::default()
            .with_max_tokens(128_000)
            .with_reasoning_effort(ReasoningEffort::Low);

        assert_eq!(
            GenerationOptionSupport::NONE.retain_supported(options),
            GenerationOptions::NONE
        );
        assert_eq!(
            GenerationOptionSupport::ALL.retain_supported(options),
            options
        );

        let only_tokens = GenerationOptionSupport {
            max_tokens: true,
            ..GenerationOptionSupport::NONE
        };
        assert_eq!(
            only_tokens.retain_supported(options),
            GenerationOptions::default().with_max_tokens(128_000)
        );
    }

    #[test]
    fn chat_call_builder_sets_tools_and_options() {
        let messages = [ChatMessage::user().text("hi").build()];
        let tools: [Tool; 0] = [];
        let options = GenerationOptions::default().with_max_tokens(64_000);

        let call = ChatCall::new(&messages).tools(&tools).options(options);

        assert_eq!(call.messages.len(), 1);
        assert_eq!(call.tools.map(<[Tool]>::len), Some(0));
        assert_eq!(call.options, options);
        assert!(ChatCall::new(&messages).tools.is_none());
        assert!(ChatCall::new(&messages).options.is_empty());
    }

    #[test]
    fn chat_capabilities_default_is_none() {
        assert_eq!(ChatCapabilities::default(), ChatCapabilities::NONE);
        let caps = ChatCapabilities::NONE
            .with_streaming(true)
            .with_options(GenerationOptionSupport::ALL);
        assert!(caps.streaming && caps.options.any());
    }

    #[test]
    fn chat_capabilities_deserialize_with_missing_fields() {
        let caps: ChatCapabilities = serde_json::from_str("{}").unwrap();
        assert_eq!(caps, ChatCapabilities::NONE);
    }

    #[test]
    fn capabilities_without_tool_updates_are_read_as_false() {
        // A plugin built before the declaration existed reports no value.
        let caps: ChatCapabilities = serde_json::from_str(
            r#"{"streaming":true,"options":{"max_tokens":true,"reasoning_effort":false}}"#,
        )
        .unwrap();
        assert!(caps.streaming);
        assert!(!caps.tool_updates);
    }

    #[test]
    fn prompt_cache_defaults_to_nothing_declared() {
        let caps = ChatCapabilities::default();
        assert!(!caps.prompt_cache.explicit_breakpoints);
        assert_eq!(caps.prompt_cache.max_ttl_secs, None);
        assert_eq!(caps.prompt_cache, PromptCacheCapabilities::NONE);
    }

    #[test]
    fn prompt_cache_round_trips_through_json() {
        let caps = ChatCapabilities::NONE
            .with_prompt_cache(PromptCacheCapabilities::BREAKPOINTS.with_max_ttl_secs(3600));
        let json = serde_json::to_value(caps).unwrap();
        assert_eq!(
            json["prompt_cache"],
            serde_json::json!({"explicit_breakpoints": true, "max_ttl_secs": 3600})
        );
        let back: ChatCapabilities = serde_json::from_value(json).unwrap();
        assert_eq!(back, caps);
    }

    #[test]
    fn capabilities_without_prompt_cache_are_read_as_nothing_declared() {
        // A plugin built before the declaration existed omits the field.
        let caps: ChatCapabilities = serde_json::from_str(
            r#"{"streaming":true,"options":{"max_tokens":true,"reasoning_effort":false}}"#,
        )
        .unwrap();
        assert_eq!(caps.prompt_cache, PromptCacheCapabilities::NONE);
        // A partial declaration defaults the missing field.
        let caps: ChatCapabilities =
            serde_json::from_str(r#"{"prompt_cache":{"explicit_breakpoints":true}}"#).unwrap();
        assert_eq!(caps.prompt_cache, PromptCacheCapabilities::BREAKPOINTS);
    }

    #[test]
    fn default_hint_ttl_is_the_configured_lifetime_capped_at_the_maximum() {
        let anthropic = PromptCacheCapabilities::BREAKPOINTS.with_max_ttl_secs(3600);
        let responses = PromptCacheCapabilities::BREAKPOINTS.with_max_ttl_secs(1800);
        assert_eq!(anthropic.default_hint_ttl(3600), Some(3600));
        assert_eq!(anthropic.default_hint_ttl(600), Some(600));
        assert_eq!(responses.default_hint_ttl(3600), Some(1800));
        // The default lifetime and a fixed lifetime request nothing.
        assert_eq!(anthropic.default_hint_ttl(0), None);
        assert_eq!(
            PromptCacheCapabilities::BREAKPOINTS.default_hint_ttl(3600),
            None
        );
        assert_eq!(PromptCacheCapabilities::NONE.default_hint_ttl(3600), None);
    }

    #[test]
    fn tool_updates_round_trip_through_json() {
        let caps = ChatCapabilities::NONE.with_tool_updates(true);
        let json = serde_json::to_string(&caps).unwrap();
        let back: ChatCapabilities = serde_json::from_str(&json).unwrap();
        assert!(back.tool_updates);
        assert_eq!(back, caps);
    }

    fn sample_tool(name: &str) -> Tool {
        Tool {
            tool_type: "function".into(),
            function: FunctionTool {
                name: name.into(),
                description: format!("{name} tool"),
                parameters: serde_json::json!({"type": "object", "properties": {}}),
                strict: Some(true),
            },
        }
    }

    #[test]
    fn tool_change_message_round_trips_through_json() {
        let message = ChatMessage::from_tool_change(ToolChange {
            added: vec![sample_tool("deploy"), sample_tool("skill")],
            removed: vec!["old".into()],
        });
        assert!(message.has_tool_change());
        let json = serde_json::to_string(&message).unwrap();
        let back: ChatMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back, message);
        let change = back.input().unwrap()[0].as_tool_change().unwrap();
        assert_eq!(change.added.len(), 2);
        assert_eq!(change.removed, vec!["old".to_string()]);
        assert!(!ChatMessage::from_user_parts(vec![ChatInputPart::text("x")]).has_tool_change());
    }

    #[test]
    fn tool_change_has_no_fields_besides_the_definitions_and_names() {
        // The type crosses the plugin boundary: only what a provider is sent
        // belongs on it.
        let json = serde_json::to_value(ToolChange::new(Vec::new(), vec!["x".into()])).unwrap();
        assert_eq!(json, serde_json::json!({"added": [], "removed": ["x"]}));
    }

    #[test]
    fn provider_without_the_declaration_rejects_a_tool_change() {
        let messages = vec![
            ChatMessage::from_user_parts(vec![ChatInputPart::text("hi")]),
            ChatMessage::from_tool_change(ToolChange {
                added: vec![sample_tool("deploy")],
                removed: Vec::new(),
            }),
        ];
        let err = reject_tool_changes("acme", &messages).unwrap_err();
        assert!(err.to_string().contains("acme"), "{err}");
        assert!(reject_tool_changes("acme", &messages[..1]).is_ok());
    }

    struct ChatOnly;

    #[async_trait]
    impl ChatProvider for ChatOnly {
        async fn chat(&self, _call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
            Ok(ChatOutput::default())
        }
    }

    #[tokio::test]
    async fn chat_only_provider_reports_no_capabilities_and_no_streaming() {
        let provider = ChatOnly;
        assert_eq!(provider.capabilities(), ChatCapabilities::NONE);
        let err = provider.chat_stream(&ChatCall::new(&[])).await.err();
        assert!(matches!(err, Some(LLMError::NotImplemented(_))));
    }

    #[test]
    fn extract_thinking_handles_multiple_blocks() {
        let input = "start <think>reasoning 1</think> middle <think>reasoning 2</think> end";
        let (thinking, content) = extract_thinking(input);

        assert_eq!(thinking, Some("reasoning 1\n\nreasoning 2".to_string()));
        assert_eq!(content, "start  middle  end");
    }

    #[test]
    fn extract_thinking_handles_unclosed_block() {
        let input = "before <think>streamed rationale still open";
        let (thinking, content) = extract_thinking(input);

        assert_eq!(thinking, Some("streamed rationale still open".to_string()));
        assert_eq!(content, "before");
    }

    #[test]
    fn extract_thinking_returns_original_when_no_blocks_present() {
        let input = "plain response";
        let (thinking, content) = extract_thinking(input);

        assert_eq!(thinking, None);
        assert_eq!(content, "plain response");
    }

    #[test]
    fn builder_produces_correct_blocks() {
        let msg = ChatMessage::user()
            .text("Hello")
            .image("image/png".parse().unwrap(), vec![1, 2, 3])
            .build();

        assert_eq!(msg.role, ChatRole::User);
        assert_eq!(msg.input().unwrap().len(), 2);
        assert_eq!(msg.text(), "Hello");
    }

    #[test]
    fn assistant_builder_preserves_text_attachment_and_call_order() {
        let media = MediaPart::new(
            MediaKind::Image,
            Some("image/png".parse().unwrap()),
            MediaSource::Inline {
                data: vec![1, 2, 3],
            },
        )
        .unwrap();
        let message = ChatMessage::assistant()
            .text("before")
            .attachment(media)
            .tool_use("call_1", "lookup", serde_json::json!({"q": "rust"}))
            .text("after")
            .build();

        let output = message.output().expect("assistant output");
        assert_eq!(output.items.len(), 3);
        let ChatOutputItem::Message(first) = &output.items[0] else {
            panic!("expected first message item");
        };
        assert_eq!(first.parts.len(), 2);
        assert!(matches!(first.parts[1], ChatMessagePart::Media(_)));
        assert!(matches!(output.items[1], ChatOutputItem::FunctionCall(_)));
        assert!(matches!(output.items[2], ChatOutputItem::Message(_)));
    }

    #[test]
    fn portable_assistant_message_remains_valid_and_keeps_calls() {
        let message = ChatMessage::assistant()
            .thinking("visible")
            .tool_use("call_1", "lookup", serde_json::json!({"q": "rust"}))
            .build()
            .into_portable();

        assert!(message.validate_output_consistency().is_ok());
        let output = message.output().expect("portable canonical output");
        assert!(!output.requires_item_aware_fidelity());
        assert_eq!(output.function_calls().count(), 1);
    }

    #[test]
    fn invalid_builder_mime_is_explicit() {
        let error = ChatMessage::user()
            .try_image("not a mime", vec![1])
            .expect_err("invalid MIME must not be ignored");
        assert!(matches!(error, MediaNormalizationError::MediaType(_)));
    }

    #[test]
    fn builder_thinking_skips_empty() {
        let msg = ChatMessage::assistant()
            .thinking("")
            .text("response")
            .build();

        assert_eq!(msg.portable_input_parts().len(), 1);
        assert!(msg.thinking().is_none());
    }

    #[test]
    fn chat_message_has_tool_use() {
        // Generated function calls live only in structured output. The
        // assistant builder records them there rather than as ordinary input,
        // so they are never silently dropped.
        let msg = ChatMessage::assistant()
            .text("Let me search")
            .tool_use("t1", "search", serde_json::json!({"q": "rust"}))
            .build();

        let output = msg.output().expect("assistant output payload");
        assert_eq!(output.tool_calls().unwrap().len(), 1);
        assert!(msg.has_tool_use());
        assert_eq!(msg.function_calls().count(), 1);
        assert!(!msg.has_tool_result());
        // The call is not also accepted as an ordinary input part variant.
        assert!(msg.payload.as_input().is_none());
    }

    #[test]
    fn function_tool_omits_unspecified_strictness() {
        let legacy = serde_json::json!({
            "name": "lookup",
            "description": "Look up data",
            "parameters": {"type": "object"}
        });

        let tool: FunctionTool = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(tool.strict, None);
        assert_eq!(serde_json::to_value(&tool).unwrap(), legacy);

        let strict = FunctionTool {
            strict: Some(true),
            ..tool
        };
        assert_eq!(serde_json::to_value(strict).unwrap()["strict"], true);
    }

    #[test]
    fn old_message_json_normalizes_to_canonical_payload() {
        // A legacy user turn normalizes into canonical input parts.
        let user_json = serde_json::json!({
            "role": "User",
            "content": [{"type": "text", "text": "hello"}]
        });
        let user_message: ChatMessage = serde_json::from_value(user_json).unwrap();
        assert_eq!(
            user_message.input().unwrap(),
            vec![ChatInputPart::text("hello")]
        );
        assert_eq!(
            serde_json::to_value(&user_message).unwrap(),
            serde_json::json!({
                "role": "User",
                "input": [{"type": "text", "text": "hello"}]
            })
        );

        // A legacy assistant turn is generated output and collapses into one
        // authoritative `ChatOutput` payload, not independently mutable input.
        let assistant_json = serde_json::json!({
            "role": "Assistant",
            "content": [{"type": "text", "text": "hi there"}]
        });
        let assistant_message: ChatMessage = serde_json::from_value(assistant_json).unwrap();
        let output = assistant_message
            .output()
            .expect("assistant output payload");
        assert_eq!(output.text().as_deref(), Some("hi there"));
        assert!(assistant_message.payload.as_input().is_none());
        // Canonical serialization emits only the exclusive canonical payload.
        let saved = serde_json::to_value(&assistant_message).unwrap();
        assert!(saved.get("content").is_none());
        assert!(saved.get("output").is_some());
        assert!(saved.get("input").is_none());
    }

    #[test]
    fn shipped_transitional_message_normalizes_and_resaves_canonically() {
        let output = ChatOutput::from_projections(
            Some("reasoning".into()),
            Some("authoritative".into()),
            None,
            None,
            Some(FinishReason::Stop),
        );
        let transitional = serde_json::json!({
            "role": "Assistant",
            "content": [
                {"type": "thinking", "text": "reasoning"},
                {"type": "text", "text": "authoritative"}
            ],
            "output": serde_json::to_value(&output).unwrap()
        });

        let message: ChatMessage = serde_json::from_value(transitional).unwrap();
        assert_eq!(message.output(), Some(&output));
        let saved = serde_json::to_value(message).unwrap();
        assert!(saved.get("content").is_none());
        assert_eq!(
            saved.get("output"),
            Some(&serde_json::to_value(output).unwrap())
        );
    }

    #[test]
    fn shipped_transitional_message_with_empty_projection_is_accepted() {
        let output = ChatOutput::from_projections(
            None,
            Some("authoritative".into()),
            None,
            None,
            Some(FinishReason::Stop),
        );
        let transitional = serde_json::json!({
            "role": "Assistant",
            "content": [],
            "output": serde_json::to_value(&output).unwrap()
        });

        let message: ChatMessage = serde_json::from_value(transitional).unwrap();
        assert_eq!(message.output(), Some(&output));
    }

    #[test]
    fn transitional_message_with_stale_projection_is_rejected() {
        let output = ChatOutput::from_projections(
            None,
            Some("authoritative".into()),
            None,
            None,
            Some(FinishReason::Stop),
        );
        let stale = serde_json::json!({
            "role": "Assistant",
            "content": [{"type": "text", "text": "stale edit"}],
            "output": serde_json::to_value(&output).unwrap()
        });

        let err = serde_json::from_value::<ChatMessage>(stale).unwrap_err();
        assert!(err.to_string().contains("does not match"));
    }

    #[test]
    fn structured_output_rejects_user_and_mismatched_item_roles() {
        let output = ChatOutput {
            items: vec![ChatOutputItem::Message(ChatMessageItem {
                id: None,
                role: ChatRole::User,
                phase: None,
                status: None,
                parts: vec![ChatMessagePart::Text {
                    text: "wrong role".into(),
                    annotations: Vec::new(),
                    extensions: Extensions::new(),
                }],
                extensions: Extensions::new(),
            })],
            ..ChatOutput::default()
        };
        let mut user = ChatMessage::from_user_parts(Vec::new());
        assert_eq!(
            user.replace_output(output.clone()),
            Err(ChatMessageConsistencyError::StructuredOutputOnUserMessage)
        );

        assert!(matches!(
            ChatMessage::try_from_assistant_output(output.clone()),
            Err(ChatMessageConsistencyError::StructuredItemRoleMismatch)
        ));

        let mut assistant = ChatMessage::from_assistant_output(ChatOutput::default());
        assert_eq!(
            assistant.replace_output(output.clone()),
            Err(ChatMessageConsistencyError::StructuredItemRoleMismatch)
        );

        let invalid_json = serde_json::json!({
            "role": "Assistant",
            "output": output
        });
        let error = serde_json::from_value::<ChatMessage>(invalid_json).unwrap_err();
        assert!(error.to_string().contains("role does not match"));
    }

    #[test]
    fn tool_choice_schema_has_any_of() {
        let schema = schemars::schema_for!(ToolChoice);
        let schema_json = serde_json::to_string_pretty(&schema).unwrap();
        assert!(
            schema_json.contains("anyOf"),
            "schema should contain anyOf: {schema_json}"
        );
        assert!(
            schema_json.contains("auto"),
            "schema should contain 'auto' enum value: {schema_json}"
        );
        assert!(
            schema_json.contains("required"),
            "schema should contain 'required': {schema_json}"
        );
        assert!(
            schema_json.contains("function"),
            "schema should contain 'function': {schema_json}"
        );
    }
}
