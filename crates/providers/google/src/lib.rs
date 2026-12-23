//! Google Gemini API client implementation for chat and completion functionality.
//!
//! This module provides integration with Google's Gemini models through their API.
//! It implements chat, completion and embedding capabilities via the Gemini API.
//!
//! # Features
//! - Chat conversations with system prompts and message history
//! - Text completion requests
//! - Configuration options for temperature, tokens, top_p, top_k etc.
//! - Streaming support
//!
//! # Example
//! ```no_run
//! use llm::backends::google::Google;
//! use llm::chat::{ChatMessage, ChatRole, ChatProvider, Tool};
//!
//! #[tokio::main]
//! async fn main() {
//! let client = Google::new(
//!     "your-api-key",
//!     None, // Use default model
//!     Some(1000), // Max tokens
//!     Some(0.7), // Temperature
//!     None, // Default timeout
//!     None, // No system prompt
//!     None, // No streaming
//!     None, // Default top_p
//!     None, // Default top_k
//!     None, // No JSON schema
//!     None, // No tools
//! );
//!
//! let messages = vec![
//!     ChatMessage::user().content("Hello!").build()
//! ];
//!
//! let response = client.chat(&messages).await.unwrap();
//! println!("{}", response);
//! }
//! ```

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use http::{Method, Request, Response, header::CONTENT_TYPE};
use log::trace;
use querymt::{
    FunctionCall, HTTPLLMProvider, ToolCall, Usage,
    auth::ApiKeyResolver,
    chat::{
        ChatCall, ChatCapabilities, ChatFunctionCallItem, ChatInputPart, ChatMessage, ChatOutput,
        ChatOutputItem, ChatRole, Extensions, FinishReason, MediaSource, ReasoningEffort,
        StructuredOutputFormat, Tool, ToolChoice,
        http::{ChatStreamParser, HTTPChatProvider, PreparedChatRequest},
    },
    completion::{CompletionRequest, CompletionResponse, http::HTTPCompletionProvider},
    embedding::http::HTTPEmbeddingProvider,
    error::{
        LLMError, ProviderErrorKind, ProviderFailure, classify_status_only, parse_retry_after,
    },
    plugin::HTTPLLMProviderFactory,
};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use url::Url;

/// Scoped extension key carrying a function call's provider-only thought
/// signature.
///
/// The signature is origin-scoped replay state. It is deliberately kept out of
/// the portable `call_id` (which is call/result correlation identity) so that
/// [`querymt::chat::ChatOutput::into_portable`] strips it without disturbing
/// call/result correlation.
const GOOGLE_THOUGHT_SIGNATURE: &str = "google_thought_signature";

/// Build a canonical function-call item for a Google response call.
///
/// Google correlates tool results by function name and returns no call ID, so a
/// plain local identifier is minted per call. The provider's `thoughtSignature`,
/// when present, is carried in scoped extensions.
fn google_function_call_item(
    call: &GoogleFunctionCall,
    thought_signature: Option<&str>,
    index: usize,
) -> ChatOutputItem {
    let mut extensions = Extensions::new();
    if let Some(signature) = thought_signature {
        extensions.insert(
            GOOGLE_THOUGHT_SIGNATURE.to_string(),
            Value::String(signature.to_string()),
        );
    }
    ChatOutputItem::FunctionCall(ChatFunctionCallItem {
        item_id: None,
        call_id: format!("call_{}_{}", call.name, index),
        name: call.name.clone(),
        arguments: serde_json::to_string(&call.args).unwrap_or_default(),
        status: None,
        extensions,
    })
}

/// Provider thought signature to echo when replaying a function call.
///
/// Current output stores it in scoped extensions. The legacy
/// `call_{name}:{signature}` encoding is decoded only so histories persisted
/// before the split remain resumable.
fn google_replay_signature(call: &ChatFunctionCallItem) -> Option<String> {
    if let Some(signature) = call
        .extensions
        .get(GOOGLE_THOUGHT_SIGNATURE)
        .and_then(Value::as_str)
    {
        return Some(signature.to_string());
    }
    let expected_prefix = format!("call_{}:", call.name);
    call.call_id
        .strip_prefix(&expected_prefix)
        .map(str::to_string)
}

/// Client for interacting with Google's Gemini API.
///
/// This struct holds the configuration and state needed to make requests to the Gemini API.
/// It implements the [`ChatProvider`], [`CompletionProvider`], and [`EmbeddingProvider`] traits.
#[derive(Debug, Clone, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct Google {
    /// API key for authentication with Google's API
    pub api_key: String,
    /// Model identifier (e.g. "gemini-1.5-flash")
    pub model: String,
    /// Maximum number of tokens to generate in responses
    pub max_tokens: Option<u32>,
    /// Sampling temperature between 0.0 and 1.0
    pub temperature: Option<f32>,
    /// Optional system prompt to set context
    #[serde(
        default,
        deserialize_with = "querymt::params::deserialize_system_string"
    )]
    #[schemars(schema_with = "querymt::params::schema_for_system_prompts")]
    pub system: Option<String>,
    /// Request timeout in seconds
    pub timeout_seconds: Option<u64>,
    /// Whether to stream responses
    pub stream: Option<bool>,
    /// Top-p sampling parameter
    pub top_p: Option<f32>,
    /// Top-k sampling parameter
    pub top_k: Option<u32>,
    /// JSON schema for structured output
    pub json_schema: Option<StructuredOutputFormat>,
    /// Available tools for function calling
    pub tools: Option<Vec<Tool>>,
    pub tool_choice: Option<ToolChoice>, // FIXME: currently not being used
    pub reasoning_effort: Option<ReasoningEffort>,
    pub thinking_budget: Option<u32>,
    pub cached_content: Option<String>,

    /// Optional resolver for dynamic credential refresh (e.g., OAuth tokens).
    #[serde(skip)]
    #[schemars(skip)]
    pub key_resolver: Option<Arc<dyn ApiKeyResolver>>,
}

#[derive(Serialize)]
struct GoogleChatRequest<'a> {
    /// List of conversation messages
    contents: Vec<GoogleChatContent<'a>>,
    /// Optional generation parameters
    #[serde(skip_serializing_if = "Option::is_none", rename = "generationConfig")]
    generation_config: Option<GoogleGenerationConfig>,
    /// Tools that the model can use
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<GoogleTool>>,
    /// Tools choice
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_config: Option<GoogleToolConfig>,
    /// Tools choice
    #[serde(skip_serializing_if = "Option::is_none", rename = "cachedContent")]
    cached_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_instruction: Option<GoogleSystemInstruction<'a>>,
}

/// Individual message in a chat conversation
#[derive(Serialize)]
struct GoogleChatContent<'a> {
    /// Role of the message sender ("user", "model", or "system")
    role: &'a str,
    /// Content parts of the message
    parts: Vec<GoogleContentPart<'a>>,
}

#[derive(Serialize)]
struct GoogleSystemInstruction<'a> {
    /// Content parts of the message
    parts: Vec<GoogleContentPart<'a>>,
}

/// Individual part of a content message
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GoogleContentPart<'a> {
    /// The actual text content
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<std::borrow::Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inline_data: Option<GoogleInlineData>,
    #[serde(skip_serializing_if = "Option::is_none")]
    function_call: Option<GoogleFunctionCall>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "functionResponse")]
    function_response: Option<GoogleFunctionResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thought: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "thoughtSignature")]
    thought_signature: Option<String>,
}

impl<'a> GoogleContentPart<'a> {
    fn text(text: impl Into<std::borrow::Cow<'a, str>>) -> Self {
        Self {
            text: Some(text.into()),
            inline_data: None,
            function_call: None,
            function_response: None,
            thought: None,
            thought_signature: None,
        }
    }

    fn thought(text: impl Into<std::borrow::Cow<'a, str>>) -> Self {
        Self {
            text: Some(text.into()),
            inline_data: None,
            function_call: None,
            function_response: None,
            thought: Some(true),
            thought_signature: None,
        }
    }

    fn inline_data(mime_type: String, data: String) -> Self {
        Self {
            text: None,
            inline_data: Some(GoogleInlineData { mime_type, data }),
            function_call: None,
            function_response: None,
            thought: None,
            thought_signature: None,
        }
    }

    fn function_call(name: String, args: Value, thought_signature: Option<String>) -> Self {
        Self {
            text: None,
            inline_data: None,
            function_call: Some(GoogleFunctionCall { name, args }),
            function_response: None,
            thought: None,
            thought_signature,
        }
    }

    fn function_response(name: String, content: Value) -> Self {
        Self {
            text: None,
            inline_data: None,
            function_call: None,
            function_response: Some(GoogleFunctionResponse {
                name: name.clone(),
                response: GoogleFunctionResponseContent { name, content },
            }),
            thought: None,
            thought_signature: None,
        }
    }
}

#[derive(Serialize)]
struct GoogleInlineData {
    mime_type: String,
    data: String,
}

/// Configuration parameters for text generation
#[derive(Serialize)]
struct GoogleGenerationConfig {
    /// Maximum tokens to generate
    #[serde(skip_serializing_if = "Option::is_none", rename = "maxOutputTokens")]
    max_output_tokens: Option<u32>,
    /// Sampling temperature
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    /// Top-p sampling parameter
    #[serde(skip_serializing_if = "Option::is_none", rename = "topP")]
    top_p: Option<f32>,
    /// Top-k sampling parameter
    #[serde(skip_serializing_if = "Option::is_none", rename = "topK")]
    top_k: Option<u32>,
    /// The MIME type of the response
    #[serde(skip_serializing_if = "Option::is_none")]
    response_mime_type: Option<GoogleResponseMimeType>,
    /// A schema for structured output
    #[serde(skip_serializing_if = "Option::is_none")]
    response_schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "thinkingConfig")]
    thinking_config: Option<GoogleThinkingConfig>,
}

/// Configuration parameters for text generation
#[derive(Serialize)]
struct GoogleThinkingConfig {
    #[serde(skip_serializing_if = "Option::is_none", rename = "includeThoughts")]
    include_thoughts: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "thinkingBudget")]
    thinking_budget: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "thinkingLevel")]
    thinking_level: Option<String>,
}

/// Response from the chat completion API
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct GoogleChatResponse {
    /// Generated completion candidates; none when the prompt was blocked
    #[serde(default)]
    candidates: Vec<GoogleCandidate>,
    /// Why the prompt was blocked, when it was
    prompt_feedback: Option<GooglePromptFeedback>,
    #[serde(rename = "usageMetadata")]
    usage: Option<GoogleUsageMetadata>,
}

/// Feedback on the prompt itself
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct GooglePromptFeedback {
    block_reason: Option<String>,
}

/// Map a candidate's `finishReason`, streamed or not.
///
/// Gemini reports `STOP` for a reply that calls functions, so `has_calls` turns
/// a normal stop into [`FinishReason::ToolCalls`]. Any other reason keeps its
/// meaning: the calls of a reply that was cut off or blocked must not run.
fn google_finish_reason(raw: &str, has_calls: bool) -> FinishReason {
    match raw {
        "STOP" if has_calls => FinishReason::ToolCalls,
        "STOP" => FinishReason::Stop,
        "MAX_TOKENS" => FinishReason::Length,
        "SAFETY"
        | "RECITATION"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "IMAGE_RECITATION" => FinishReason::ContentFilter,
        "MALFORMED_FUNCTION_CALL" | "MALFORMED_RESPONSE" | "UNEXPECTED_TOOL_CALL" => {
            FinishReason::Error
        }
        "OTHER"
        | "IMAGE_OTHER"
        | "LANGUAGE"
        | "NO_IMAGE"
        | "TOO_MANY_TOOL_CALLS"
        | "MISSING_THOUGHT_SIGNATURE" => FinishReason::Other,
        "FINISH_REASON_UNSPECIFIED" => FinishReason::Unknown,
        _ => {
            log::warn!("unknown finishReason {raw:?}");
            FinishReason::Unknown
        }
    }
}

/// Gemini `usageMetadata`, before normalization.
///
/// Per the API reference, `promptTokenCount` is the total effective prompt
/// *including* `cachedContentTokenCount`, and `totalTokenCount` is prompt +
/// tool-use prompt + thoughts + candidates, so `candidatesTokenCount`
/// excludes thoughts. QueryMT categories are exclusive, so cached tokens are
/// subtracted from the prompt and thoughts are reported as reasoning.
/// Gemini reports no cache-write counter, so `cache_write` stays 0.
#[derive(Deserialize, Debug, Clone, Default)]
struct GoogleUsageMetadata {
    #[serde(default, rename = "promptTokenCount")]
    prompt_tokens: u32,
    #[serde(default, rename = "cachedContentTokenCount")]
    cached_tokens: u32,
    #[serde(default, rename = "candidatesTokenCount")]
    candidate_tokens: u32,
    #[serde(default, rename = "toolUsePromptTokenCount")]
    tool_use_prompt_tokens: u32,
    #[serde(default, rename = "thoughtsTokenCount")]
    thought_tokens: u32,
}

impl From<GoogleUsageMetadata> for Usage {
    fn from(usage: GoogleUsageMetadata) -> Self {
        Usage {
            // Tool-use prompt tokens are input-side and not part of the prompt count.
            input_tokens: usage
                .prompt_tokens
                .saturating_sub(usage.cached_tokens)
                .saturating_add(usage.tool_use_prompt_tokens),
            output_tokens: usage.candidate_tokens,
            reasoning_tokens: usage.thought_tokens,
            cache_read: usage.cached_tokens,
            cache_write: 0,
            cache_write_tiers: None,
        }
    }
}

impl std::fmt::Display for GoogleChatResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.text_projection(), self.tool_calls_projection()) {
            (Some(text), Some(tool_calls)) => {
                for call in tool_calls {
                    write!(f, "{:?}", call)?;
                }
                write!(f, "{}", text)
            }
            (Some(text), None) => write!(f, "{}", text),
            (None, Some(tool_calls)) => {
                for call in tool_calls {
                    write!(f, "{:?}", call)?;
                }
                Ok(())
            }
            (None, None) => write!(f, ""),
        }
    }
}

/// Individual completion candidate
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct GoogleCandidate {
    /// Content of the candidate response; absent when it was blocked
    #[serde(default)]
    content: GoogleResponseContent,
    /// Finish reason (only present in final streaming chunk or complete response)
    finish_reason: Option<String>,
    /// Index of this candidate; absent when it is the only one
    #[serde(default)]
    index: usize,
}

/// Response content block
#[derive(Default, Deserialize, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GoogleResponseContent {
    /// Parts making up the content
    #[serde(default)]
    parts: Vec<GoogleResponsePart>,
    /// Function calls if any are used
    #[serde(skip_serializing_if = "Option::is_none")]
    function_call: Option<GoogleFunctionCall>,
    /// Function calls as array
    #[serde(skip_serializing_if = "Option::is_none")]
    function_calls: Option<Vec<GoogleFunctionCall>>,
}

impl GoogleChatResponse {
    fn text_projection(&self) -> Option<String> {
        self.candidates.first().map(|c| {
            c.content
                .parts
                .iter()
                .filter(|p| !p.thought)
                .map(|p| p.text.clone().unwrap_or_default())
                .collect()
        })
    }

    fn thinking_projection(&self) -> Option<String> {
        self.candidates.first().and_then(|c| {
            let thoughts: String = c
                .content
                .parts
                .iter()
                .filter(|p| p.thought)
                .map(|p| p.text.clone().unwrap_or_default())
                .collect();
            if thoughts.is_empty() {
                None
            } else {
                Some(thoughts)
            }
        })
    }

    fn tool_calls_projection(&self) -> Option<Vec<ToolCall>> {
        self.candidates.first().and_then(|c| {
            // First check for function calls at the part level (new API format)
            let part_function_calls: Vec<ToolCall> = c
                .content
                .parts
                .iter()
                .filter_map(|part| {
                    part.function_call.as_ref().map(|f| {
                        let id = format!("call_{}", f.name);

                        ToolCall {
                            id,
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name: f.name.clone(),
                                arguments: serde_json::to_string(&f.args).unwrap_or_default(),
                            },
                        }
                    })
                })
                .collect();

            if !part_function_calls.is_empty() {
                return Some(part_function_calls);
            }

            // Otherwise check for function_calls/function_call at the content level (older format)
            if let Some(fc) = &c.content.function_calls {
                // Process array of function calls
                Some(
                    fc.iter()
                        .map(|f| {
                            let id = format!("call_{}", f.name);

                            ToolCall {
                                id,
                                call_type: "function".to_string(),
                                function: FunctionCall {
                                    name: f.name.clone(),
                                    arguments: serde_json::to_string(&f.args).unwrap_or_default(),
                                },
                            }
                        })
                        .collect(),
                )
            } else {
                c.content.function_call.as_ref().map(|f| {
                    let id = format!("call_{}", f.name);

                    vec![ToolCall {
                        id,
                        call_type: "function".to_string(),
                        function: FunctionCall {
                            name: f.name.clone(),
                            arguments: serde_json::to_string(&f.args).unwrap_or_default(),
                        },
                    }]
                })
            }
        })
    }

    /// Canonical function-call items for this response.
    ///
    /// Prefers part-level calls (which may carry a per-call thought signature)
    /// and falls back to the older content-level shapes. Each call's
    /// provider-only signature is preserved in scoped extensions rather than the
    /// portable `call_id`.
    fn function_call_items(&self) -> Vec<ChatOutputItem> {
        let Some(candidate) = self.candidates.first() else {
            return Vec::new();
        };

        let mut items: Vec<ChatOutputItem> = candidate
            .content
            .parts
            .iter()
            .enumerate()
            .filter_map(|(index, part)| {
                part.function_call.as_ref().map(|function_call| {
                    google_function_call_item(
                        function_call,
                        part.thought_signature.as_deref(),
                        index,
                    )
                })
            })
            .collect();

        if !items.is_empty() {
            return items;
        }

        if let Some(function_call) = &candidate.content.function_call {
            items.push(google_function_call_item(function_call, None, 0));
        }
        if let Some(function_calls) = &candidate.content.function_calls {
            for (index, function_call) in function_calls.iter().enumerate() {
                items.push(google_function_call_item(function_call, None, index));
            }
        }

        items
    }

    /// The reason generation stopped; `None` while a stream goes on.
    fn finish_reason_projection(&self, has_calls: bool) -> Option<FinishReason> {
        match self.candidates.first() {
            Some(candidate) => candidate
                .finish_reason
                .as_deref()
                .map(|raw| google_finish_reason(raw, has_calls)),
            None => {
                let reason = self.prompt_feedback.as_ref()?.block_reason.as_deref()?;
                log::info!("prompt blocked: {reason}");
                Some(FinishReason::ContentFilter)
            }
        }
    }
}

impl From<GoogleChatResponse> for ChatOutput {
    fn from(response: GoogleChatResponse) -> Self {
        let text = response.text_projection();
        let thinking = response.thinking_projection();
        let usage = response.usage.clone().map(Usage::from);
        let calls = response.function_call_items();
        let finish_reason = response
            .finish_reason_projection(!calls.is_empty())
            .or_else(|| (!calls.is_empty()).then_some(FinishReason::ToolCalls));

        // Function calls are appended canonically so their provider-only
        // thought signatures stay in scoped extensions; `from_projections`
        // cannot carry them.
        let mut output = ChatOutput::from_projections(thinking, text, None, usage, finish_reason);
        output.items.extend(calls);
        output
    }
}

/// Individual part of response content
#[derive(Deserialize, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GoogleResponsePart {
    /// Text content of this part (may be absent if functionCall is present)
    text: Option<String>,
    /// Function call contained in this part
    function_call: Option<GoogleFunctionCall>,
    /// Whether this part is a thought part
    #[serde(default)]
    thought: bool,
    /// Thought signature for the function call
    #[serde(skip_serializing_if = "Option::is_none", rename = "thoughtSignature")]
    thought_signature: Option<String>,
}

/// Google's function calling tool definition
#[derive(Serialize, Debug)]
struct GoogleTool {
    /// The function declarations array
    #[serde(rename = "functionDeclarations")]
    function_declarations: Vec<GoogleFunctionDeclaration>,
}

/// MIME type of the response
#[derive(Deserialize, Debug, Serialize)]
enum GoogleResponseMimeType {
    /// Plain text response
    #[serde(rename = "text/plain")]
    PlainText,
    /// JSON response
    #[serde(rename = "application/json")]
    Json,
    /// ENUM as a string response in the response candidates.
    #[serde(rename = "text/x.enum")]
    Enum,
}

/// Google's tool configuration
#[derive(Serialize, Debug)]
struct GoogleToolConfig {
    #[serde(
        skip_serializing_if = "Option::is_none",
        rename = "functionCallingConfig"
    )]
    function_calling_config: Option<FunctionCallingConfig>,
}

#[derive(Serialize, Debug)]
struct FunctionCallingConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        rename = "allowedFunctionNames"
    )]
    allowed_function_names: Option<Vec<String>>,
}

/// Google function declaration, similar to OpenAI's function definition
#[derive(Serialize, Debug)]
struct GoogleFunctionDeclaration {
    /// Name of the function
    name: String,
    /// Description of what the function does
    description: String,
    /// Parameters for the function
    parameters: GoogleFunctionParameters,
}

impl From<&Tool> for GoogleFunctionDeclaration {
    fn from(tool: &Tool) -> Self {
        fn remove_additional(v: &mut Value) {
            match v {
                Value::Object(map) => {
                    // Remove this object's `additionalProperties` key, if present.
                    map.remove("additionalProperties");
                    // Recurse into all remaining values
                    for child in map.values_mut() {
                        remove_additional(child);
                    }
                }
                Value::Array(arr) => {
                    // If it's an array, recurse into each element
                    for child in arr.iter_mut() {
                        remove_additional(child);
                    }
                }
                _ => {}
            }
        }

        let properties_value = tool
            .function
            .parameters
            .get("properties")
            .map(|p| {
                let mut props = p.clone();
                remove_additional(&mut props);
                props
            })
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));

        GoogleFunctionDeclaration {
            name: tool.function.name.clone(),
            description: tool.function.description.clone(),
            parameters: GoogleFunctionParameters {
                schema_type: "object".to_string(),
                properties: properties_value,
                required: tool
                    .function
                    .parameters
                    .get("required")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(|s| s.to_string()))
                            .collect::<Vec<String>>()
                    })
                    .unwrap_or_default(),
            },
        }
    }
}

/// Google function parameters schema
#[derive(Serialize, Debug)]
struct GoogleFunctionParameters {
    /// The type of parameters object (usually "object")
    #[serde(rename = "type")]
    schema_type: String,
    /// Map of parameter names to their properties
    properties: Value,
    /// List of required parameter names
    required: Vec<String>,
}

/// Google function call object in response
#[derive(Deserialize, Debug, Serialize)]
struct GoogleFunctionCall {
    /// Name of the function to call
    name: String,
    /// Arguments for the function call as structured JSON
    #[serde(default)]
    args: Value,
}

/// Google function response wrapper for function results
///
/// Format follows Google's Gemini API specification for function calling results:
/// https://ai.google.dev/docs/function_calling
///
/// The expected format is:
/// {
///   "role": "function",
///   "parts": [{
///     "functionResponse": {
///       "name": "function_name",
///       "response": {
///         "name": "function_name",
///         "content": { ... } // JSON content returned by the function
///       }
///     }
///   }]
/// }
#[derive(Deserialize, Debug, Serialize)]
struct GoogleFunctionResponse {
    /// Name of the function that was called
    name: String,
    /// Response from the function as structured JSON
    response: GoogleFunctionResponseContent,
}

#[derive(Deserialize, Debug, Serialize)]
struct GoogleFunctionResponseContent {
    /// Name of the function that was called
    name: String,
    /// Content of the function response
    content: Value,
}

/// Request body for embedding content
#[derive(Serialize)]
struct GoogleEmbeddingRequest<'a> {
    model: &'a str,
    content: GoogleEmbeddingContent<'a>,
}

#[derive(Serialize)]
struct GoogleEmbeddingContent<'a> {
    parts: Vec<GoogleContentPart<'a>>,
}

/// Response from the embedding API
#[derive(Deserialize)]
struct GoogleEmbeddingResponse {
    embedding: GoogleEmbedding,
}

#[derive(Deserialize)]
struct GoogleEmbedding {
    values: Vec<f32>,
}

impl Google {
    fn default_base_url() -> Url {
        Url::parse("https://generativelanguage.googleapis.com/v1beta/models/").unwrap()
    }

    /// Returns the current API key, using the resolver if available.
    fn resolved_key(&self) -> String {
        if let Some(ref resolver) = self.key_resolver {
            resolver.current()
        } else {
            self.api_key.clone()
        }
    }

    fn is_gemini_2_5(&self) -> bool {
        self.model.contains("2.5")
    }

    fn effort_to_budget(effort: ReasoningEffort) -> u32 {
        match effort {
            ReasoningEffort::Low => 1_024,
            ReasoningEffort::Medium => 8_000,
            ReasoningEffort::High => 16_000,
            ReasoningEffort::Max => 24_576,
        }
    }

    fn effort_to_level(effort: ReasoningEffort) -> String {
        match effort {
            ReasoningEffort::Low => "low".to_string(),
            ReasoningEffort::Medium | ReasoningEffort::High | ReasoningEffort::Max => {
                "high".to_string()
            }
        }
    }

    fn resolve_thinking_config(&self) -> Option<GoogleThinkingConfig> {
        if let Some(thinking_budget) = self.thinking_budget {
            return Some(GoogleThinkingConfig {
                include_thoughts: Some(true),
                thinking_budget: Some(thinking_budget),
                thinking_level: None,
            });
        }

        let effort = self.reasoning_effort?;
        if self.is_gemini_2_5() {
            Some(GoogleThinkingConfig {
                include_thoughts: Some(true),
                thinking_budget: Some(Self::effort_to_budget(effort)),
                thinking_level: None,
            })
        } else {
            Some(GoogleThinkingConfig {
                include_thoughts: Some(true),
                thinking_budget: None,
                thinking_level: Some(Self::effort_to_level(effort)),
            })
        }
    }
}

impl HTTPChatProvider for Google {
    fn classify_chat_error(&self, response: &Response<Vec<u8>>) -> LLMError {
        classify_google_http_error(response)
    }

    fn prepare_chat_request(
        &self,
        call: &ChatCall<'_>,
        stream: bool,
    ) -> Result<PreparedChatRequest, LLMError> {
        if stream && self.stream != Some(true) {
            let mut cfg = self.clone();
            cfg.stream = Some(true);
            return cfg.prepare_chat_request(call, true);
        }
        let (messages, tools) = (call.messages, call.tools);
        let resolved_key = self.resolved_key();
        if resolved_key.is_empty() {
            return Err(LLMError::AuthError("Missing Google API key".into()));
        }

        let mut chat_contents = Vec::with_capacity(messages.len());

        if self.cached_content.is_some() && self.tools().is_some() {
            return Err(LLMError::InvalidRequest(
                "Cached content is set and tools as well!".to_string(),
            ));
        }

        for msg in messages {
            let parts = msg.portable_input_parts();
            let has_tool_result = parts.iter().any(ChatInputPart::is_tool_result);
            let role = if has_tool_result {
                "function"
            } else {
                match msg.role {
                    ChatRole::User => "user",
                    ChatRole::Assistant => "model",
                }
            };

            let mut google_parts = Vec::new();

            // Replay generated function calls / reasoning from structured output.
            if let Some(output) = msg.output() {
                for item in &output.items {
                    match item {
                        ChatOutputItem::FunctionCall(call) => {
                            // Echo the provider signature only when it is present
                            // as scoped origin state; portable projection strips it.
                            let signature = google_replay_signature(call);
                            let arguments = call.parse_arguments().unwrap_or(Value::Null);
                            google_parts.push(GoogleContentPart::function_call(
                                call.name.clone(),
                                arguments,
                                signature,
                            ));
                        }
                        ChatOutputItem::Reasoning(reasoning) => {
                            for part in reasoning.summary.iter().chain(&reasoning.content) {
                                if !part.text.is_empty() {
                                    google_parts.push(GoogleContentPart::thought(&part.text));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }

            // Canonical input parts are consumed directly; text parts own their
            // strings so the borrowed Google parts below stay valid.
            for part in &parts {
                match part {
                    ChatInputPart::Text { text } => {
                        if !text.is_empty() {
                            google_parts.push(GoogleContentPart::text(text.clone()));
                        }
                    }
                    // Tool changes are rejected by the host adapter (no `tool_updates`).
                    ChatInputPart::ToolChange(_) => {}
                    ChatInputPart::Attachment(media) => match media.source() {
                        MediaSource::Inline { data } => {
                            if let Some(media_type) = media.media_type() {
                                google_parts.push(GoogleContentPart::inline_data(
                                    media_type.to_string(),
                                    BASE64.encode(data),
                                ));
                            }
                        }
                        MediaSource::DataUrl { url } | MediaSource::Url { url } => {
                            // Google input parts do not expose a direct image URL
                            // field, so preserve the reference as text.
                            google_parts.push(GoogleContentPart::text(url.clone()));
                        }
                        MediaSource::ProviderFile { .. } => {}
                    },
                    ChatInputPart::ToolResult(result) => {
                        let text = result.text_content();
                        let payload = if text.is_empty() {
                            Value::Null
                        } else {
                            Value::String(text)
                        };
                        google_parts.push(GoogleContentPart::function_response(
                            result
                                .name
                                .clone()
                                .unwrap_or_else(|| result.call_id.clone()),
                            payload,
                        ));
                    }
                }
            }

            chat_contents.push(GoogleChatContent {
                role,
                parts: google_parts,
            });
        }

        // Add system message if present
        let system_instruction = self.system.as_ref().map(|system| GoogleSystemInstruction {
            parts: vec![GoogleContentPart::text(system)],
        });

        // Convert tools to Google's format if provided
        let google_tools = tools.map(|t| {
            vec![GoogleTool {
                function_declarations: t.iter().map(GoogleFunctionDeclaration::from).collect(),
            }]
        });

        // Build generation config
        let generation_config = {
            // If json_schema and json_schema.schema are not None, use json_schema.schema as the response schema and set response_mime_type to JSON
            // Google's API doesn't need the schema to have a "name" field, so we can just use the schema directly.
            let (response_mime_type, response_schema) = if let Some(json_schema) = &self.json_schema
            {
                if let Some(schema) = &json_schema.schema {
                    // If the schema has an "additionalProperties" field (as required by OpenAI), remove it as Google's API doesn't support it
                    let mut schema = schema.clone();

                    if let Some(obj) = schema.as_object_mut() {
                        obj.remove("additionalProperties");
                    }

                    (Some(GoogleResponseMimeType::Json), Some(schema))
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            };

            let thinking_config = self.resolve_thinking_config();

            Some(GoogleGenerationConfig {
                max_output_tokens: self.max_tokens,
                temperature: self.temperature,
                top_p: self.top_p,
                top_k: self.top_k,
                response_mime_type,
                response_schema,
                thinking_config,
            })
        };

        let req_body = GoogleChatRequest {
            contents: chat_contents,
            generation_config,
            tools: google_tools,
            tool_config: None, // FIXME
            cached_content: self.cached_content.clone(),
            system_instruction,
        };

        let json_body = serde_json::to_vec(&req_body)?;

        // Use streamGenerateContent endpoint when streaming is enabled
        let endpoint = if self.stream.unwrap_or(false) {
            "streamGenerateContent"
        } else {
            "generateContent"
        };

        let path = format!(
            "{}{}:{}",
            Google::default_base_url().path(),
            &self.model,
            endpoint
        );
        let mut url = Google::default_base_url()
            .join(&path)
            .map_err(|e| LLMError::HttpError(e.to_string()))?;
        url.set_query(Some(&format!("key={}", &resolved_key)));

        let request = Request::builder()
            .method(Method::POST)
            .uri(url.as_str())
            .header(CONTENT_TYPE, "application/json")
            .body(json_body)?;
        Ok(PreparedChatRequest::stateless(request))
    }

    fn parse_chat(
        &self,
        resp: Response<Vec<u8>>,
        _context: serde_json::Value,
    ) -> Result<ChatOutput, LLMError> {
        debug_assert!(
            resp.status().is_success(),
            "parse_chat is success-only; adapter must classify non-success first"
        );

        let json_resp: Result<GoogleChatResponse, serde_json::Error> =
            serde_json::from_slice(resp.body());

        match json_resp {
            Ok(response) => Ok(response.into()),
            Err(e) => {
                // Return a more descriptive error with the raw response
                Err(LLMError::ResponseFormatError {
                    message: format!("Failed to decode Google API response: {}", e),
                    raw_response: String::from_utf8(resp.into_body())?,
                })
            }
        }
    }

    fn chat_stream_parser(
        &self,
        _context: serde_json::Value,
    ) -> Result<Box<dyn ChatStreamParser>, LLMError> {
        Ok(Box::new(GoogleStreamParser::default()))
    }

    fn capabilities(&self) -> ChatCapabilities {
        ChatCapabilities::NONE.with_streaming(true)
    }
}

impl HTTPCompletionProvider for Google {
    fn complete_request(&self, req: &CompletionRequest) -> Result<Request<Vec<u8>>, LLMError> {
        let chat_message = ChatMessage::user().text(req.prompt.clone()).build();
        self.prepare_chat_request(&ChatCall::new(&[chat_message]), false)
            .map(|prepared| prepared.request)
    }

    fn parse_complete(&self, resp: Response<Vec<u8>>) -> Result<CompletionResponse, LLMError> {
        let chat_response = self.parse_chat(resp, serde_json::Value::Null)?;
        if let Some(text) = chat_response.text() {
            Ok(CompletionResponse { text })
        } else {
            Err(LLMError::ProviderError(
                "No answer returned by Google".to_string(),
            ))
        }
    }
}

impl HTTPEmbeddingProvider for Google {
    fn embed_request(&self, inputs: &[String]) -> Result<Request<Vec<u8>>, LLMError> {
        let resolved_key = self.resolved_key();
        if resolved_key.is_empty() {
            return Err(LLMError::AuthError("Missing Google API key".to_string()));
        }
        let embedding_model = "text-embedding-004";

        //let mut embeddings = Vec::new();

        // Process each text separately as Gemini API accepts one text at a time
        let mut json_body;
        for text in inputs {
            let req_body = GoogleEmbeddingRequest {
                model: "models/text-embedding-004",
                content: GoogleEmbeddingContent {
                    parts: vec![GoogleContentPart::text(text)],
                },
            };
            json_body = serde_json::to_vec(&req_body)?;
        }

        let mut url = Google::default_base_url()
            .join(embedding_model)
            .map_err(|e| LLMError::HttpError(e.to_string()))?
            .join(":embedContent")
            .map_err(|e| LLMError::HttpError(e.to_string()))?;
        url.set_query(Some(&format!("key={}", &resolved_key)));

        unimplemented!();
        Err(LLMError::ProviderError("asd".to_string()))
        /*
        Ok(Request::builder()
            .method(Method::POST)
            .uri(url.as_str())
            .header(CONTENT_TYPE, "application/json")
            .body(json_body)?)
            */
    }

    fn parse_embed(&self, resp: Response<Vec<u8>>) -> Result<Vec<Vec<f32>>, LLMError> {
        let embedding_resp: GoogleEmbeddingResponse = serde_json::from_slice(resp.body())?;
        let _x = embedding_resp.embedding.values;
        //Ok(embedding_resp.embedding.values)
        todo!("finish google embedding");
        Err(LLMError::ProviderError("asd".to_string()))
    }
}

impl HTTPLLMProvider for Google {
    fn tools(&self) -> Option<&[Tool]> {
        self.tools.as_deref()
    }

    fn key_resolver(&self) -> Option<&Arc<dyn ApiKeyResolver>> {
        self.key_resolver.as_ref()
    }

    fn set_key_resolver(&mut self, resolver: Arc<dyn ApiKeyResolver>) {
        self.key_resolver = Some(resolver);
    }
}

#[derive(Default)]
struct GoogleStreamParser {
    buffer: String,
    /// Function calls produced so far.
    calls: usize,
}

impl ChatStreamParser for GoogleStreamParser {
    fn parse_chunk(&mut self, chunk: &[u8]) -> Result<Vec<querymt::chat::StreamChunk>, LLMError> {
        let text =
            std::str::from_utf8(chunk).map_err(|e| LLMError::GenericError(format!("{:#}", e)))?;

        self.buffer.push_str(text);

        let (extracted_chunks, bytes_consumed) =
            extract_complete_json_objects(&self.buffer, &mut self.calls)?;

        if bytes_consumed > 0 {
            self.buffer.drain(..bytes_consumed);
        }

        for chunk in &extracted_chunks {
            if matches!(chunk, querymt::chat::StreamChunk::Done { .. }) {
                self.buffer.clear();
                break;
            }
        }

        Ok(extracted_chunks)
    }
}

/// Extract complete JSON objects from a buffer containing Google's streaming array format
/// Returns (extracted StreamChunks, number of bytes consumed from buffer)
fn extract_complete_json_objects(
    buffer: &str,
    calls: &mut usize,
) -> Result<(Vec<querymt::chat::StreamChunk>, usize), LLMError> {
    let mut bytes_consumed = 0;

    // Strip leading whitespace and array opening bracket
    let trimmed = buffer.trim_start();
    let working_text = if let Some(stripped) = trimmed.strip_prefix('[') {
        bytes_consumed += buffer.len() - trimmed.len() + 1; // whitespace + '['
        stripped
    } else {
        trimmed
    };

    // Strip leading comma and whitespace (between array elements)
    let working_text = working_text.trim_start();
    if let Some(stripped) = working_text.strip_prefix(',') {
        bytes_consumed += 1;
        let working_text = stripped.trim_start();
        bytes_consumed +=
            working_text.as_ptr() as usize - (buffer.as_ptr() as usize + bytes_consumed);

        // Now try to parse JSON objects from the working text
        return try_parse_json_objects(buffer, bytes_consumed, working_text, calls);
    }

    try_parse_json_objects(buffer, bytes_consumed, working_text, calls)
}

fn try_parse_json_objects(
    original_buffer: &str,
    initial_offset: usize,
    text: &str,
    calls: &mut usize,
) -> Result<(Vec<querymt::chat::StreamChunk>, usize), LLMError> {
    use serde_json::Deserializer;

    let mut result_chunks = Vec::new();
    let mut total_consumed = initial_offset;

    // Value first so mid-stream `{"error":{...}}` objects are classified, not
    // left as incomplete GoogleChatResponse parse failures.
    let mut deserializer = Deserializer::from_str(text).into_iter::<Value>();

    while let Some(result) = deserializer.next() {
        match result {
            Ok(value) => {
                let byte_offset = deserializer.byte_offset();
                total_consumed = initial_offset + byte_offset;

                if value.get("error").is_some() {
                    return Err(map_google_error_value(&value, None, None, true).into());
                }

                match serde_json::from_value::<GoogleChatResponse>(value.clone()) {
                    Ok(response) => {
                        let chunks = extract_google_stream_chunks(response, calls);
                        result_chunks.extend(chunks);
                    }
                    Err(error) => {
                        // Complete JSON that is neither a chat chunk nor an error —
                        // skip it rather than stalling the stream.
                        trace!("skipping unknown Google stream object: {error}; value={value}");
                    }
                }
            }
            Err(_e) => {
                // Incomplete JSON — leave the rest in the buffer.
                break;
            }
        }
    }

    // Check if there's a trailing ] (end of array)
    if total_consumed < original_buffer.len() {
        let remaining = &original_buffer[total_consumed..];
        let trimmed_remaining = remaining.trim_start();
        if trimmed_remaining.starts_with(']') {
            // Consume the closing bracket and any whitespace before it
            total_consumed += remaining.len() - trimmed_remaining.len() + 1;
        }
    }

    Ok((result_chunks, total_consumed))
}

/// Map Google Generative Language API error `status` strings to kinds.
fn google_error_kind(status: &str) -> Option<ProviderErrorKind> {
    match status {
        "RESOURCE_EXHAUSTED" | "RESOURCE_EXHAUSTED_ERROR" => Some(ProviderErrorKind::RateLimited),
        "UNAUTHENTICATED" | "PERMISSION_DENIED" => Some(ProviderErrorKind::Authentication),
        "INVALID_ARGUMENT" | "FAILED_PRECONDITION" | "NOT_FOUND" | "OUT_OF_RANGE" => {
            Some(ProviderErrorKind::InvalidRequest)
        }
        "UNAVAILABLE" => Some(ProviderErrorKind::ServerOverloaded),
        "DEADLINE_EXCEEDED" | "INTERNAL" | "UNKNOWN" => Some(ProviderErrorKind::UnknownTransient),
        _ => None,
    }
}

fn parse_google_duration(value: &str) -> Option<std::time::Duration> {
    let value = value.trim().strip_suffix('s')?;
    let seconds = value.parse::<f64>().ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    Some(std::time::Duration::from_secs_f64(seconds))
}

fn google_retry_after_secs(error: Option<&Value>, header_retry_after: Option<u64>) -> Option<u64> {
    header_retry_after.or_else(|| {
        error?
            .get("details")?
            .as_array()?
            .iter()
            .find_map(|detail| {
                let is_retry_info = detail
                    .get("@type")
                    .and_then(Value::as_str)
                    .is_some_and(|ty| {
                        ty.ends_with("google.rpc.RetryInfo") || ty.ends_with("RetryInfo")
                    });
                is_retry_info
                    .then(|| detail.get("retryDelay"))
                    .flatten()
                    .and_then(|delay| match delay {
                        Value::String(value) => parse_google_duration(value),
                        Value::Object(value) => {
                            let seconds = value.get("seconds").and_then(|v| {
                                v.as_u64()
                                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
                            })?;
                            let nanos = value.get("nanos").and_then(Value::as_u64).unwrap_or(0);
                            Some(std::time::Duration::new(
                                seconds,
                                nanos.min(999_999_999) as u32,
                            ))
                        }
                        _ => None,
                    })
                    .map(|duration| duration.as_secs() + u64::from(duration.subsec_nanos() > 0))
            })
    })
}

fn map_google_error_value(
    envelope: &Value,
    header_retry_after: Option<u64>,
    request_id: Option<&str>,
    unknown_transient: bool,
) -> ProviderFailure {
    let error = envelope.get("error");
    let retry_after_secs = google_retry_after_secs(error, header_retry_after);
    let message = error
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            error
                .and_then(|e| e.get("status"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "google request failed".to_owned());

    let status_str = error
        .and_then(|e| e.get("status"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let code = error.and_then(|e| e.get("code")).and_then(|c| {
        c.as_i64()
            .map(|n| n.to_string())
            .or_else(|| c.as_str().map(str::to_owned))
    });

    let message_lower = message.to_ascii_lowercase();
    let structured_kind = status_str.as_deref().and_then(google_error_kind);
    let kind = if let Some(kind) = structured_kind {
        kind
    } else if message_lower.contains("token")
        && (message_lower.contains("limit")
            || message_lower.contains("context")
            || message_lower.contains("too long")
            || message_lower.contains("maximum"))
    {
        ProviderErrorKind::ContextWindowExceeded
    } else if unknown_transient {
        ProviderErrorKind::UnknownTransient
    } else {
        ProviderErrorKind::UnknownPermanent
    };

    ProviderFailure::new(kind, message)
        .with_error_type(status_str)
        .with_code(code)
        .with_request_id(request_id.map(str::to_owned))
        .with_retry_after_secs(retry_after_secs)
}

fn classify_google_http_error(response: &Response<Vec<u8>>) -> LLMError {
    let status = response.status().as_u16();
    let retry_after_secs = parse_retry_after(response.headers());
    let request_id = response
        .headers()
        .get("x-request-id")
        .or_else(|| response.headers().get("request-id"))
        .and_then(|value| value.to_str().ok());
    let status_guess_transient = matches!(status, 408 | 425 | 429 | 500..=599);

    if let Ok(envelope) = serde_json::from_slice::<Value>(response.body())
        && envelope.get("error").is_some()
    {
        return map_google_error_value(
            &envelope,
            retry_after_secs,
            request_id,
            status_guess_transient,
        )
        .into();
    }

    classify_status_only(status, response.headers(), response.body())
}

/// Append the chunks of one complete function call, the stream's `calls`th.
fn push_function_call(
    chunks: &mut Vec<querymt::chat::StreamChunk>,
    calls: &mut usize,
    function_call: &GoogleFunctionCall,
    extensions: Extensions,
) {
    let index = *calls;
    *calls += 1;
    let name = function_call.name.clone();
    let id = format!("call_{name}_{index}");
    chunks.push(querymt::chat::StreamChunk::ToolUseStart {
        index,
        id: id.clone(),
        name: name.clone(),
    });
    chunks.push(querymt::chat::StreamChunk::ToolUseComplete {
        index,
        tool_call: querymt::ToolCall {
            id,
            call_type: "function".to_string(),
            function: querymt::FunctionCall {
                name,
                arguments: serde_json::to_string(&function_call.args).unwrap_or_default(),
            },
        },
        extensions,
    });
}

/// Extract StreamChunks from a GoogleChatResponse
///
/// `calls` counts the function calls the stream has produced so far. Their ids
/// and indexes come from it, because calls arrive in separate chunks and the
/// finish reason may follow in one without any.
fn extract_google_stream_chunks(
    response: GoogleChatResponse,
    calls: &mut usize,
) -> Vec<querymt::chat::StreamChunk> {
    let mut chunks = Vec::new();

    if let Some(candidate) = response.candidates.first() {
        // Extract text from parts
        for part in &candidate.content.parts {
            if let Some(text) = &part.text
                && !text.is_empty()
            {
                if part.thought {
                    chunks.push(querymt::chat::StreamChunk::Thinking(text.clone()));
                } else {
                    chunks.push(querymt::chat::StreamChunk::Text(text.clone()));
                }
            }

            if let Some(function_call) = &part.function_call {
                let mut extensions = Extensions::new();
                if let Some(signature) = &part.thought_signature {
                    extensions.insert(
                        GOOGLE_THOUGHT_SIGNATURE.to_string(),
                        Value::String(signature.clone()),
                    );
                }
                push_function_call(&mut chunks, calls, function_call, extensions);
            }
        }

        // Content-level function calls (older format)
        let content = &candidate.content;
        for function_call in content
            .function_call
            .iter()
            .chain(content.function_calls.iter().flatten())
        {
            push_function_call(&mut chunks, calls, function_call, Extensions::new());
        }
    }

    // Emit usage BEFORE Done so consumers that break on Done still
    // capture Usage.  Google includes usage only in the final response
    // alongside finish_reason.
    let finish_reason = response.finish_reason_projection(*calls > 0);
    if let Some(usage) = response.usage {
        chunks.push(querymt::chat::StreamChunk::Usage(usage.into()));
    }
    if let Some(finish_reason) = finish_reason {
        chunks.push(querymt::chat::StreamChunk::Done { finish_reason });
    }

    chunks
}

struct GoogleFactory;
impl HTTPLLMProviderFactory for GoogleFactory {
    fn name(&self) -> &str {
        "google"
    }

    fn api_key_name(&self) -> Option<String> {
        Some("GEMINI_API_KEY".into())
    }

    fn list_models_request(&self, cfg: &str) -> Result<Request<Vec<u8>>, LLMError> {
        let cfg: Value = serde_json::from_str(cfg)?;
        let mut base_url = match cfg.get("base_url").and_then(Value::as_str) {
            Some(base_url_str) => Url::parse(base_url_str)?,
            None => Google::default_base_url(),
        };

        match cfg.get("api_key").and_then(Value::as_str) {
            Some(api_key) => {
                base_url.set_query(Some(&format!("key={}", api_key)));

                Ok(Request::builder()
                    .method(Method::GET)
                    .header(CONTENT_TYPE, "application/json")
                    .uri(base_url.as_str())
                    .body(Vec::new())?)
            }
            None => Err(LLMError::AuthError("Missing Google API key".into())),
        }
    }

    fn parse_list_models(&self, resp: Response<Vec<u8>>) -> Result<Vec<String>, LLMError> {
        let resp_json: Value = serde_json::from_slice(resp.body())?;
        let arr = resp_json
            .get("models")
            .and_then(Value::as_array)
            .ok_or_else(|| LLMError::InvalidRequest("`models` missing or not an array".into()))?;

        let names = arr
            .iter()
            .filter_map(|m| m.get("name"))
            .filter_map(Value::as_str)
            .filter_map(|v| v.strip_prefix("models/"))
            .map(String::from)
            .collect();
        Ok(names)
    }

    fn config_schema(&self) -> String {
        let schema = schema_for!(Google);
        serde_json::to_string(&schema).expect("Google JSON Schema should always serialize")
    }

    fn from_config(&self, cfg: &str) -> Result<Box<dyn HTTPLLMProvider>, LLMError> {
        let provider: Google = serde_json::from_str(cfg)?;
        Ok(Box::new(provider))
    }
}

/// Creates a Google HTTP factory for direct static registration.
pub fn create_http_factory() -> Arc<dyn HTTPLLMProviderFactory> {
    Arc::new(GoogleFactory)
}

#[cfg(feature = "extism")]
mod extism_exports {
    use super::{Google, GoogleFactory};
    use querymt_extism_macros::impl_extism_http_plugin;

    impl_extism_http_plugin! {
        config = Google,
        factory = GoogleFactory,
        name   = "google",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt::chat::http::HTTPChatProvider;

    #[test]
    fn classify_http_resource_exhausted_is_rate_limited() {
        let google = test_google();
        let response = Response::builder()
            .status(429)
            .header(http::header::RETRY_AFTER, "15")
            .header("x-request-id", "req-google-http")
            .body(
                br#"{"error":{"code":429,"message":"Resource exhausted","status":"RESOURCE_EXHAUSTED"}}"#
                    .to_vec(),
            )
            .unwrap();
        let error = google.classify_chat_error(&response);
        assert!(error.is_retryable());
        assert_eq!(error.retry_after_secs(), Some(15));
        match &error {
            LLMError::ProviderResponseError(failure) => {
                assert_eq!(failure.kind(), ProviderErrorKind::RateLimited);
                assert_eq!(failure.error_type(), Some("RESOURCE_EXHAUSTED"));
                assert_eq!(failure.code(), Some("429"));
                assert_eq!(failure.request_id(), Some("req-google-http"));
            }
            other => panic!("expected ProviderResponseError, got {other}"),
        }
    }

    fn test_google() -> Google {
        Google {
            api_key: "test".into(),
            model: "gemini-2.0-flash".into(),
            max_tokens: None,
            temperature: None,
            system: None,
            timeout_seconds: None,
            stream: Some(true),
            top_p: None,
            top_k: None,
            json_schema: None,
            tools: None,
            tool_choice: None,
            reasoning_effort: None,
            thinking_budget: None,
            cached_content: None,
            key_resolver: None,
        }
    }

    #[test]
    fn classify_http_google_retry_info_is_preserved() {
        let response = Response::builder()
            .status(429)
            .body(
                br#"{"error":{"code":429,"message":"Quota metric exhausted","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"1.5s"}]}}"#
                    .to_vec(),
            )
            .unwrap();
        let error = classify_google_http_error(&response);
        assert!(error.is_retryable());
        assert_eq!(error.retry_after_secs(), Some(2));
    }

    #[test]
    fn classify_http_quota_metric_message_remains_rate_limited() {
        let response = Response::builder()
            .status(429)
            .header(http::header::RETRY_AFTER, "9")
            .body(
                br#"{"error":{"code":429,"message":"Quota exceeded for quota metric 'GenerateContent requests per minute'","status":"RESOURCE_EXHAUSTED"}}"#
                    .to_vec(),
            )
            .unwrap();
        let error = classify_google_http_error(&response);
        assert!(error.is_retryable());
        assert_eq!(error.retry_after_secs(), Some(9));
        match &error {
            LLMError::ProviderResponseError(failure) => {
                assert_eq!(failure.kind(), ProviderErrorKind::RateLimited);
            }
            other => panic!("expected ProviderResponseError, got {other}"),
        }
    }

    #[test]
    fn classify_http_common_current_quota_message_is_rate_limited() {
        let response = Response::builder()
            .status(429)
            .body(
                br#"{"error":{"code":429,"message":"You exceeded your current quota","status":"RESOURCE_EXHAUSTED"}}"#
                    .to_vec(),
            )
            .unwrap();
        let error = classify_google_http_error(&response);
        assert!(error.is_retryable());
        match &error {
            LLMError::ProviderResponseError(failure) => {
                assert_eq!(failure.kind(), ProviderErrorKind::RateLimited);
            }
            other => panic!("expected ProviderResponseError, got {other}"),
        }
    }

    #[test]
    fn classify_http_structured_status_beats_quota_prose() {
        let response = Response::builder()
            .status(400)
            .body(
                br#"{"error":{"code":400,"message":"Quota wording from a gateway","status":"INVALID_ARGUMENT"}}"#
                    .to_vec(),
            )
            .unwrap();
        let error = classify_google_http_error(&response);
        assert!(matches!(
            error,
            LLMError::ProviderResponseError(ref failure)
                if failure.kind() == ProviderErrorKind::InvalidRequest
        ));
    }

    #[test]
    fn generic_token_input_prose_is_not_context_window_overflow() {
        let error = map_google_error_value(
            &serde_json::json!({
                "error": {
                    "message": "Input token accounting service is unavailable",
                    "status": "VENDOR_FAILURE"
                }
            }),
            None,
            None,
            false,
        );

        assert_eq!(error.kind(), ProviderErrorKind::UnknownPermanent);
    }

    #[test]
    fn classify_http_missing_message_uses_safe_fallback() {
        let response = Response::builder()
            .status(500)
            .body(br#"{"error":{"details":[{"private":"secret"}]}}"#.to_vec())
            .unwrap();
        let error = classify_google_http_error(&response);
        assert!(matches!(
            error,
            LLMError::ProviderResponseError(ref failure)
                if failure.message() == "google request failed"
                    && !failure.message().contains("private")
        ));
    }

    #[test]
    fn classify_http_unauthenticated_is_permanent() {
        let response = Response::builder()
            .status(401)
            .body(
                br#"{"error":{"code":401,"message":"API key not valid","status":"UNAUTHENTICATED"}}"#
                    .to_vec(),
            )
            .unwrap();
        let error = classify_google_http_error(&response);
        assert!(!error.is_retryable());
        match &error {
            LLMError::ProviderResponseError(failure) => {
                assert_eq!(failure.kind(), ProviderErrorKind::Authentication);
            }
            other => panic!("expected ProviderResponseError, got {other}"),
        }
    }

    #[test]
    fn classify_http_unavailable_is_overloaded() {
        let response = Response::builder()
            .status(503)
            .body(
                br#"{"error":{"code":503,"message":"The service is currently unavailable","status":"UNAVAILABLE"}}"#
                    .to_vec(),
            )
            .unwrap();
        let error = classify_google_http_error(&response);
        assert!(error.is_retryable());
        match &error {
            LLMError::ProviderResponseError(failure) => {
                assert_eq!(failure.kind(), ProviderErrorKind::ServerOverloaded);
            }
            other => panic!("expected ProviderResponseError, got {other}"),
        }
    }

    #[test]
    fn classify_http_invalid_argument_is_permanent() {
        let response = Response::builder()
            .status(400)
            .body(
                br#"{"error":{"code":400,"message":"Invalid value at 'contents'","status":"INVALID_ARGUMENT"}}"#
                    .to_vec(),
            )
            .unwrap();
        let error = classify_google_http_error(&response);
        assert!(!error.is_retryable());
        match &error {
            LLMError::ProviderResponseError(failure) => {
                assert_eq!(failure.kind(), ProviderErrorKind::InvalidRequest);
            }
            other => panic!("expected ProviderResponseError, got {other}"),
        }
    }

    /// `usageMetadata` shape from the Gemini API reference: the prompt count
    /// includes cached content; `totalTokenCount` = prompt + tool-use +
    /// thoughts + candidates, so candidates exclude thoughts.
    const GEMINI_RESPONSE_WITH_USAGE: &str = r#"{
        "candidates": [{"content": {"parts": [{"text": "hi"}]}, "finishReason": "STOP", "index": 0}],
        "usageMetadata": {
            "promptTokenCount": 1000, "cachedContentTokenCount": 600,
            "candidatesTokenCount": 100, "thoughtsTokenCount": 40,
            "toolUsePromptTokenCount": 7, "totalTokenCount": 1147
        }
    }"#;

    fn expected_gemini_usage() -> Usage {
        Usage {
            // 1000 prompt - 600 cached + 7 tool-use prompt.
            input_tokens: 407,
            output_tokens: 100,
            reasoning_tokens: 40,
            cache_read: 600,
            cache_write: 0,
            cache_write_tiers: None,
        }
    }

    #[test]
    fn non_streaming_usage_subtracts_cache_and_reports_thoughts_as_reasoning() {
        let google = test_google();
        let response = Response::builder()
            .status(200)
            .body(GEMINI_RESPONSE_WITH_USAGE.as_bytes().to_vec())
            .unwrap();
        let output = google
            .parse_chat(response, serde_json::Value::Null)
            .unwrap();
        let usage = output.usage.unwrap();
        assert_eq!(usage, expected_gemini_usage());
        // Exclusive categories add back to the provider's total once.
        let total = usage.input_tokens
            + usage.output_tokens
            + usage.reasoning_tokens
            + usage.cache_read
            + usage.cache_write;
        assert_eq!(total, 1147);
    }

    #[test]
    fn streaming_final_usage_matches_non_streaming() {
        let google = test_google();
        let mut parser = google.chat_stream_parser(serde_json::Value::Null).unwrap();
        let chunks = parser
            .parse_chunk(GEMINI_RESPONSE_WITH_USAGE.as_bytes())
            .unwrap();
        let usage: Vec<_> = chunks
            .iter()
            .filter_map(|c| match c {
                querymt::chat::StreamChunk::Usage(u) => Some(u.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(usage, vec![expected_gemini_usage()]);
    }

    #[test]
    fn usage_without_cache_or_thought_fields_defaults_to_zero() {
        let google = test_google();
        let body = br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]},"finishReason":"STOP","index":0}],
            "usageMetadata":{"promptTokenCount":50,"candidatesTokenCount":5,"totalTokenCount":55}}"#;
        let response = Response::builder().status(200).body(body.to_vec()).unwrap();
        let usage = google
            .parse_chat(response, serde_json::Value::Null)
            .unwrap()
            .usage
            .unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.reasoning_tokens,
                usage.cache_read
            ),
            (50, 5, 0, 0)
        );
    }

    #[test]
    fn stream_parser_classifies_mid_stream_error_object() {
        let google = test_google();
        let mut parser = google.chat_stream_parser(serde_json::Value::Null).unwrap();
        let chunk = br#"{"error":{"code":429,"message":"Resource exhausted","status":"RESOURCE_EXHAUSTED"}}"#;
        let err = parser
            .parse_chunk(chunk)
            .expect_err("mid-stream error object must classify");
        assert!(err.is_retryable());
        match &err {
            LLMError::ProviderResponseError(failure) => {
                assert_eq!(failure.kind(), ProviderErrorKind::RateLimited);
            }
            other => panic!("expected ProviderResponseError, got {other}"),
        }
    }

    #[test]
    fn stream_parser_keeps_unknown_google_server_error_retryable() {
        let google = test_google();
        let mut parser = google.chat_stream_parser(serde_json::Value::Null).unwrap();
        let chunk =
            br#"{"error":{"code":500,"message":"Internal server error","status":"INTERNAL"}}"#;
        let error = parser
            .parse_chunk(chunk)
            .expect_err("mid-stream server error must classify");

        assert!(error.is_retryable());
        match error {
            LLMError::ProviderResponseError(failure) => {
                assert_eq!(failure.kind(), ProviderErrorKind::UnknownTransient);
            }
            other => panic!("expected ProviderResponseError, got {other}"),
        }
    }

    /// The canonical output of `objects` as one response body each way: the
    /// last object alone, and all of them streamed as a JSON array.
    fn streamed(objects: &[Value]) -> querymt::chat::ChatStreamFinish {
        let google = test_google();
        let mut parser = google.chat_stream_parser(Value::Null).unwrap();
        let mut accumulator = querymt::chat::ChatStreamAccumulator::new();
        for (index, object) in objects.iter().enumerate() {
            let separator = if index == 0 { "[" } else { ",\n" };
            for chunk in parser
                .parse_chunk(format!("{separator}{object}").as_bytes())
                .unwrap()
            {
                accumulator.push(&chunk).unwrap();
            }
        }
        accumulator.finish()
    }

    fn non_streamed(object: &Value) -> ChatOutput {
        let response = Response::builder()
            .status(200)
            .body(object.to_string().into_bytes())
            .unwrap();
        test_google().parse_chat(response, Value::Null).unwrap()
    }

    #[test]
    fn finish_reasons_map_identically_on_both_paths() {
        use FinishReason::{ContentFilter, Error, Length, Other, Stop, Unknown};
        for (raw, expected) in [
            ("STOP", Stop),
            ("MAX_TOKENS", Length),
            ("SAFETY", ContentFilter),
            ("RECITATION", ContentFilter),
            ("BLOCKLIST", ContentFilter),
            ("PROHIBITED_CONTENT", ContentFilter),
            ("SPII", ContentFilter),
            ("IMAGE_SAFETY", ContentFilter),
            ("IMAGE_PROHIBITED_CONTENT", ContentFilter),
            ("IMAGE_RECITATION", ContentFilter),
            ("MALFORMED_FUNCTION_CALL", Error),
            ("MALFORMED_RESPONSE", Error),
            ("UNEXPECTED_TOOL_CALL", Error),
            ("OTHER", Other),
            ("IMAGE_OTHER", Other),
            ("LANGUAGE", Other),
            ("NO_IMAGE", Other),
            ("TOO_MANY_TOOL_CALLS", Other),
            ("MISSING_THOUGHT_SIGNATURE", Other),
            ("FINISH_REASON_UNSPECIFIED", Unknown),
            ("SOMETHING_NEW", Unknown),
        ] {
            // A blocked candidate has neither content nor an index.
            let object = serde_json::json!({"candidates": [{"finishReason": raw}]});
            assert_eq!(non_streamed(&object).finish_reason, Some(expected), "{raw}");
            let finish = streamed(&[object]);
            assert_eq!(
                finish.is_completed(),
                expected != Error,
                "{raw}: {finish:?}"
            );
            assert_eq!(finish.output().finish_reason, Some(expected), "{raw}");
        }
    }

    #[test]
    fn blocked_prompt_is_a_refusal_on_both_paths() {
        let object = serde_json::json!({
            "promptFeedback": {"blockReason": "PROHIBITED_CONTENT"},
            "usageMetadata": {"promptTokenCount": 5, "totalTokenCount": 5}
        });
        let expected = Some(FinishReason::ContentFilter);
        let output = non_streamed(&object);
        assert_eq!(output.finish_reason, expected);
        assert!(output.items.is_empty());
        let finish = streamed(&[object]);
        assert!(finish.is_completed(), "{finish:?}");
        assert_eq!(finish.output().finish_reason, expected);
        assert_eq!(finish.output().usage.as_ref().unwrap().input_tokens, 5);
    }

    /// Gemini streams each call in a chunk of its own and ends with `STOP`,
    /// often in a chunk without a call.
    #[test]
    fn streamed_function_calls_are_pending_tool_calls() {
        let call = |q: &str| {
            serde_json::json!({"candidates": [{"content": {"parts": [
                {"functionCall": {"name": "lookup", "args": {"q": q}}}
            ]}}]})
        };
        let stop = |reason: &str| {
            serde_json::json!({"candidates": [{
                "content": {"parts": [{"text": ""}]}, "finishReason": reason
            }]})
        };
        let finish = streamed(&[call("a"), call("b"), stop("STOP")]);
        assert!(finish.is_completed(), "{finish:?}");
        let output = finish.output();
        assert_eq!(output.finish_reason, Some(FinishReason::ToolCalls));
        let calls: Vec<_> = output
            .function_calls()
            .map(|call| (call.call_id.as_str(), call.arguments.as_str()))
            .collect();
        assert_eq!(
            calls,
            [
                ("call_lookup_0", r#"{"q":"a"}"#),
                ("call_lookup_1", r#"{"q":"b"}"#)
            ]
        );

        // Any other reason is not turned into permission to run the calls.
        let finish = streamed(&[call("a"), stop("MALFORMED_FUNCTION_CALL")]);
        assert_eq!(finish.output().finish_reason, Some(FinishReason::Error));
    }

    fn function_call_response(thought_signature: Option<&str>) -> GoogleChatResponse {
        GoogleChatResponse {
            candidates: vec![GoogleCandidate {
                content: GoogleResponseContent {
                    parts: vec![GoogleResponsePart {
                        text: None,
                        function_call: Some(GoogleFunctionCall {
                            name: "lookup".into(),
                            args: serde_json::json!({"q": "rust"}),
                        }),
                        thought: false,
                        thought_signature: thought_signature.map(str::to_string),
                    }],
                    function_call: None,
                    function_calls: None,
                },
                finish_reason: Some("STOP".into()),
                index: 0,
            }],
            prompt_feedback: None,
            usage: None,
        }
    }

    #[test]
    fn thought_signature_is_scoped_not_embedded_in_call_id() {
        let output: ChatOutput = function_call_response(Some("sig-123")).into();
        let call = output
            .function_calls()
            .next()
            .expect("expected a function call");
        assert!(
            !call.call_id.contains("sig-123"),
            "provider signature must not be embedded in the portable call ID"
        );
        assert_eq!(
            call.extensions.get(GOOGLE_THOUGHT_SIGNATURE),
            Some(&Value::String("sig-123".into())),
            "signature is carried as scoped origin state"
        );
        assert_eq!(output.finish_reason, Some(FinishReason::ToolCalls));

        // Portable projection strips the signature without touching call_id.
        let portable = output.clone().into_portable();
        let portable_call = portable
            .function_calls()
            .next()
            .expect("portable output keeps the call");
        assert_eq!(
            portable_call.call_id, call.call_id,
            "portable projection keeps call identity for correlation"
        );
        assert!(
            !portable_call
                .extensions
                .contains_key(GOOGLE_THOUGHT_SIGNATURE),
            "portable projection strips the provider-only signature"
        );
    }

    #[test]
    fn google_replay_signature_reads_scoped_extension_and_legacy_id() {
        let mut call = ChatFunctionCallItem {
            item_id: None,
            call_id: "call_lookup_0".into(),
            name: "lookup".into(),
            arguments: "{}".into(),
            status: None,
            extensions: Extensions::new(),
        };
        assert_eq!(google_replay_signature(&call), None);
        call.extensions.insert(
            GOOGLE_THOUGHT_SIGNATURE.into(),
            Value::String("scoped".into()),
        );
        assert_eq!(google_replay_signature(&call), Some("scoped".into()));

        // Histories persisted before the split still decode the legacy prefix.
        let legacy = ChatFunctionCallItem {
            call_id: "call_lookup:legacy-sig".into(),
            extensions: Extensions::new(),
            ..call.clone()
        };
        assert_eq!(google_replay_signature(&legacy), Some("legacy-sig".into()));
    }
}
