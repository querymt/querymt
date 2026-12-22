use http::{Request, Response};
use qmt_openai::api::{
    OpenAIProviderConfig, OpenAIToolUseState, classify_openai_http_error, openai_chat_request,
    openai_embed_request, openai_list_models_request, openai_parse_chat, openai_parse_embed,
    openai_parse_list_models, parse_openai_sse_chunk, url_schema,
};
use querymt::{
    HTTPLLMProvider,
    chat::{
        ChatCall, ChatCapabilities, ChatMessage, ChatOutput, StreamChunk, StructuredOutputFormat,
        Tool, ToolChoice,
        http::{ChatStreamParser, HTTPChatProvider, PreparedChatRequest},
    },
    completion::{CompletionRequest, CompletionResponse, http::HTTPCompletionProvider},
    embedding::http::HTTPEmbeddingProvider,
    error::LLMError,
    plugin::HTTPLLMProviderFactory,
};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use url::Url;

fn normalize_base_url(mut url: Url) -> Url {
    if !url.path().ends_with('/') {
        let p = url.path().to_string();
        url.set_path(&(p + "/"));
    }
    url
}

fn deserialize_base_url<'de, D>(deserializer: D) -> Result<Url, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let url = Url::deserialize(deserializer)?;
    Ok(normalize_base_url(url))
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct Deepseek {
    #[schemars(schema_with = "url_schema")]
    #[serde(
        default = "Deepseek::default_base_url",
        deserialize_with = "deserialize_base_url"
    )]
    pub base_url: Url,
    pub api_key: String,
    pub model: String,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    #[serde(default, deserialize_with = "querymt::params::deserialize_system_vec")]
    #[schemars(schema_with = "querymt::params::schema_for_system_prompts")]
    pub system: Vec<String>,
    pub timeout_seconds: Option<u64>,
    pub stream: Option<bool>,
    pub top_p: Option<f32>,
    pub top_k: Option<u32>,
    pub tools: Option<Vec<Tool>>,
    pub tool_choice: Option<ToolChoice>,
    pub json_schema: Option<StructuredOutputFormat>,
    pub reasoning_effort: Option<querymt::chat::ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<serde_json::Map<String, Value>>,
}

impl OpenAIProviderConfig for Deepseek {
    fn api_key(&self) -> &str {
        &self.api_key
    }

    fn base_url(&self) -> &Url {
        &self.base_url
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn max_tokens(&self) -> Option<&u32> {
        self.max_tokens.as_ref()
    }

    fn temperature(&self) -> Option<&f32> {
        self.temperature.as_ref()
    }

    fn system(&self) -> std::borrow::Cow<'_, [String]> {
        std::borrow::Cow::Borrowed(&self.system)
    }

    fn timeout_seconds(&self) -> Option<&u64> {
        self.timeout_seconds.as_ref()
    }

    fn stream(&self) -> Option<&bool> {
        self.stream.as_ref()
    }

    fn top_p(&self) -> Option<&f32> {
        self.top_p.as_ref()
    }

    fn top_k(&self) -> Option<&u32> {
        self.top_k.as_ref()
    }

    fn tools(&self) -> Option<&[Tool]> {
        self.tools.as_deref()
    }

    fn tool_choice(&self) -> Option<&ToolChoice> {
        self.tool_choice.as_ref()
    }

    fn embedding_encoding_format(&self) -> Option<&str> {
        None
    }

    fn embedding_dimensions(&self) -> Option<&u32> {
        None
    }

    fn reasoning_effort(&self) -> Option<querymt::chat::ReasoningEffort> {
        // `none` is sent as disabled thinking (see `extra_body`).
        self.reasoning_effort
            .filter(|effort| *effort != querymt::chat::ReasoningEffort::None)
    }

    fn json_schema(&self) -> Option<&StructuredOutputFormat> {
        self.json_schema.as_ref()
    }

    fn extra_body(&self) -> Option<serde_json::Map<String, Value>> {
        // DeepSeek defaults thinking mode to enabled. We always explicitly set
        // the toggle so the user has full control:
        //   - reasoning_effort set  → {"thinking": {"type": "enabled"}}
        //   - reasoning_effort None or `none` → {"thinking": {"type": "disabled"}}
        let mut map = self.extra_body.clone();
        let thinking = if self.reasoning_effort().is_some() {
            serde_json::json!({"type": "enabled"})
        } else {
            serde_json::json!({"type": "disabled"})
        };
        map.get_or_insert_with(serde_json::Map::default)
            .insert("thinking".to_string(), thinking);
        map
    }
}

impl HTTPChatProvider for Deepseek {
    fn classify_chat_error(&self, response: &Response<Vec<u8>>) -> LLMError {
        classify_openai_http_error(response)
    }

    fn prepare_chat_request(
        &self,
        call: &ChatCall<'_>,
        stream: bool,
    ) -> Result<PreparedChatRequest, LLMError> {
        let request = if stream {
            let mut cfg = self.clone();
            cfg.stream = Some(true);
            openai_chat_request(&cfg, call.messages, call.tools)
        } else {
            openai_chat_request(self, call.messages, call.tools)
        }?;
        Ok(PreparedChatRequest::stateless(request))
    }

    fn parse_chat(
        &self,
        response: Response<Vec<u8>>,
        _context: serde_json::Value,
    ) -> Result<ChatOutput, LLMError> {
        openai_parse_chat(self, response)
    }

    fn chat_stream_parser(
        &self,
        _context: serde_json::Value,
    ) -> Result<Box<dyn ChatStreamParser>, LLMError> {
        Ok(Box::new(DeepseekStreamParser::default()))
    }

    fn capabilities(&self) -> ChatCapabilities {
        ChatCapabilities::NONE.with_streaming(true)
    }
}

#[derive(Default)]
struct DeepseekStreamParser {
    tool_states: HashMap<usize, OpenAIToolUseState>,
}

impl ChatStreamParser for DeepseekStreamParser {
    fn parse_chunk(&mut self, chunk: &[u8]) -> Result<Vec<StreamChunk>, LLMError> {
        parse_openai_sse_chunk(chunk, &mut self.tool_states)
    }
}

impl HTTPEmbeddingProvider for Deepseek {
    fn embed_request(&self, inputs: &[String]) -> Result<Request<Vec<u8>>, LLMError> {
        openai_embed_request(self, inputs)
    }

    fn parse_embed(&self, resp: Response<Vec<u8>>) -> Result<Vec<Vec<f32>>, LLMError> {
        openai_parse_embed(self, resp)
    }
}

impl HTTPCompletionProvider for Deepseek {
    fn complete_request(&self, _req: &CompletionRequest) -> Result<Request<Vec<u8>>, LLMError> {
        !unimplemented!("feature is missing!")
    }

    fn parse_complete(&self, _resp: Response<Vec<u8>>) -> Result<CompletionResponse, LLMError> {
        !unimplemented!("feature is missing!")
    }
}

impl HTTPLLMProvider for Deepseek {
    fn tools(&self) -> Option<&[Tool]> {
        self.tools.as_deref()
    }
}

impl Deepseek {
    fn default_base_url() -> Url {
        Url::parse("https://api.deepseek.com/").unwrap()
    }
}

struct DeepseekFactory;

impl HTTPLLMProviderFactory for DeepseekFactory {
    fn name(&self) -> &str {
        "deepseek"
    }

    fn api_key_name(&self) -> Option<String> {
        Some("DEEPSEEK_API_KEY".into())
    }

    fn list_models_request(&self, cfg: &str) -> Result<Request<Vec<u8>>, LLMError> {
        let cfg: Value = serde_json::from_str(cfg)?;
        let base_url = match cfg.get("base_url").and_then(Value::as_str) {
            Some(base_url_str) => normalize_base_url(Url::parse(base_url_str)?),
            None => Deepseek::default_base_url(),
        };
        openai_list_models_request(&base_url, &cfg)
    }

    fn parse_list_models(&self, resp: Response<Vec<u8>>) -> Result<Vec<String>, LLMError> {
        openai_parse_list_models(&resp)
    }

    fn config_schema(&self) -> String {
        let schema = schema_for!(Deepseek);
        serde_json::to_string(&schema).expect("DeepSeek JSON Schema should always serialize")
    }

    fn from_config(&self, cfg: &str) -> Result<Box<dyn HTTPLLMProvider>, LLMError> {
        let mut provider: Deepseek = serde_json::from_str(cfg)?;
        provider.base_url = normalize_base_url(provider.base_url);
        Ok(Box::new(provider))
    }
}

/// Creates a DeepSeek HTTP factory for direct static registration.
pub fn create_http_factory() -> Arc<dyn HTTPLLMProviderFactory> {
    Arc::new(DeepseekFactory)
}

#[cfg(test)]
mod tests {
    use super::Deepseek;
    use querymt::chat::{ChatCall, ChatMessage, ToolResultPart, http::HTTPChatProvider};
    use serde_json::Value;

    #[test]
    fn stream_request_keeps_context_inside_tool_response_batch() {
        let provider: Deepseek = serde_json::from_value(serde_json::json!({
            "api_key": "test-key",
            "model": "deepseek-chat"
        }))
        .unwrap();
        let messages = vec![
            ChatMessage::assistant()
                .tool_use("call_1", "ls", serde_json::json!({"path": "."}))
                .build(),
            ChatMessage::user()
                .tool_result(
                    "call_1".to_string(),
                    Some("ls".to_string()),
                    false,
                    vec![ToolResultPart::text("specs.md")],
                )
                .text("<run-objective>Collect benchmark data</run-objective>")
                .build(),
        ];

        let request = provider
            .prepare_chat_request(&ChatCall::new(&messages).maybe_tools(None), true)
            .map(|p| p.request)
            .unwrap();
        let body: Value = serde_json::from_slice(request.body()).unwrap();
        let api_messages = body["messages"].as_array().unwrap();

        assert_eq!(api_messages.len(), 2);
        assert_eq!(api_messages[1]["role"], "tool");
        assert_eq!(api_messages[1]["tool_call_id"], "call_1");
        assert!(
            api_messages[1]["content"]
                .as_str()
                .unwrap()
                .contains("<run-objective>")
        );
    }

    #[test]
    fn effort_none_disables_thinking_and_sends_no_effort() {
        let provider: Deepseek = serde_json::from_value(serde_json::json!({
            "api_key": "test-key",
            "model": "deepseek-chat",
            "reasoning_effort": "none"
        }))
        .unwrap();
        let messages = vec![ChatMessage::user().text("hi").build()];
        let request = provider
            .prepare_chat_request(&ChatCall::new(&messages), false)
            .map(|p| p.request)
            .unwrap();
        let body: Value = serde_json::from_slice(request.body()).unwrap();
        assert_eq!(body["thinking"]["type"], "disabled");
        assert!(body.get("reasoning_effort").is_none());
    }
}

#[cfg(feature = "extism")]
mod extism_exports {
    use super::{Deepseek, DeepseekFactory};
    use querymt_extism_macros::impl_extism_http_plugin;

    impl_extism_http_plugin! {
        config = Deepseek,
        factory = DeepseekFactory,
        name   = "deepseek",
    }
}
