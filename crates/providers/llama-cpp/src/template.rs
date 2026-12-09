use crate::chat_format::ToolFormat;
use crate::common_chat::{ChatTemplateResult, ReasoningFormat, prompt_starts_in_thinking};
use crate::config::LlamaCppConfig;
use crate::messages;
use llama_cpp_2::model::LlamaModel;
use minijinja::Environment;
use minijinja::value::Serde;
use querymt::chat::{ChatMessage, ReasoningEffort, Tool};
use querymt::error::LLMError;
use querymt_utils::str_utils::truncate_str_tail;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::sync::{Arc, LazyLock};

static MINIJINJA_ENV: LazyLock<Environment<'static>> = LazyLock::new(|| {
    let mut env = Environment::new();
    env.add_function(
        "raise_exception",
        |msg: String| -> Result<(), minijinja::Error> {
            Err(minijinja::Error::new(
                minijinja::ErrorKind::InvalidOperation,
                msg,
            ))
        },
    );
    env.add_function("strftime_now", strftime_now);
    env.add_filter("tojson", tojson);
    env.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
    env
});

fn strftime_now(format: String) -> String {
    chrono::Local::now().format(&format).to_string()
}

/// `tojson` as chat templates call it. They are written for Hugging Face's Jinja, whose
/// `tojson` takes the arguments of Python's `json.dumps`; minijinja's takes only `indent` and
/// rejects the rest (`unknown keyword argument 'ensure_ascii'`), which failed every prompt of a
/// model whose template passes one.
///
/// `ensure_ascii=true` escapes non-ASCII characters; Hugging Face's filter defaults to `false`,
/// so does this one. `sort_keys` and `separators` are accepted and ignored: the key order is
/// the order of the context, and the separators are minijinja's.
fn tojson(
    value: &minijinja::Value,
    indent: Option<minijinja::Value>,
    kwargs: minijinja::value::Kwargs,
) -> Result<minijinja::Value, minijinja::Error> {
    let ensure_ascii: Option<bool> = kwargs.get("ensure_ascii")?;
    let _sort_keys: Option<bool> = kwargs.get("sort_keys")?;
    let _separators: Option<minijinja::Value> = kwargs.get("separators")?;
    let indent = match indent {
        Some(indent) => Some(indent),
        None => kwargs.get::<Option<minijinja::Value>>("indent")?,
    };
    kwargs.assert_all_used()?;
    let forwarded: Vec<(&str, minijinja::Value)> = indent
        .map(|indent| ("indent", indent))
        .into_iter()
        .collect();
    let json =
        minijinja::filters::tojson(value, None, minijinja::value::Kwargs::from_iter(forwarded))?;
    if ensure_ascii != Some(true) {
        return Ok(json);
    }
    Ok(minijinja::Value::from_safe_string(escape_non_ascii(
        json.as_str().unwrap_or_default(),
    )))
}

/// `text` with every non-ASCII character written as `\uXXXX` (a surrogate pair above the BMP),
/// as `json.dumps(ensure_ascii=True)` does.
fn escape_non_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else {
            let mut units = [0u16; 2];
            for unit in ch.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TemplateReasoningScale {
    Unsupported,
    LowMediumXHigh,
    LowMediumHighXHigh,
}

#[derive(Serialize)]
struct ChatTemplateContext {
    messages: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Value>,
    add_generation_prompt: bool,
    bos_token: String,
    eos_token: String,
    enable_thinking: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'static str>,
    #[serde(flatten)]
    reasoning_preservation: ReasoningPreservationContext,
}

#[derive(Serialize)]
struct ReasoningPreservationContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    preserve_reasoning: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preserve_thinking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    clear_thinking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncate_history_thinking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    drop_thinking: Option<bool>,
}

impl ReasoningPreservationContext {
    fn new(preserve: Option<bool>) -> Self {
        Self {
            preserve_reasoning: preserve,
            preserve_thinking: preserve,
            clear_thinking: preserve.map(|value| !value),
            truncate_history_thinking: preserve.map(|value| !value),
            drop_thinking: preserve.map(|value| !value),
        }
    }
}

fn template_mentions_quoted_value(template: &str, value: &str) -> bool {
    template.contains(&format!("'{value}'")) || template.contains(&format!("\"{value}\""))
}

fn detect_reasoning_scale(template: &str) -> TemplateReasoningScale {
    if !template.contains("reasoning_effort") {
        return TemplateReasoningScale::Unsupported;
    }

    let has_low = template_mentions_quoted_value(template, "low");
    let has_medium = template_mentions_quoted_value(template, "medium");
    let has_high = template_mentions_quoted_value(template, "high");
    let has_xhigh = template_mentions_quoted_value(template, "xhigh");

    match (has_low, has_medium, has_high, has_xhigh) {
        (true, true, false, true) => TemplateReasoningScale::LowMediumXHigh,
        (true, true, true, true) => TemplateReasoningScale::LowMediumHighXHigh,
        _ => TemplateReasoningScale::Unsupported,
    }
}

fn map_reasoning_effort(
    effort: ReasoningEffort,
    scale: TemplateReasoningScale,
) -> Option<&'static str> {
    match scale {
        TemplateReasoningScale::Unsupported => None,
        TemplateReasoningScale::LowMediumXHigh => Some(match effort {
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High | ReasoningEffort::Max => "xhigh",
        }),
        TemplateReasoningScale::LowMediumHighXHigh => Some(match effort {
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::Max => "xhigh",
        }),
    }
}

fn resolve_reasoning_effort(
    configured: Option<ReasoningEffort>,
    enable_thinking: bool,
    scale: TemplateReasoningScale,
) -> Option<&'static str> {
    configured
        .filter(|_| enable_thinking)
        .and_then(|effort| map_reasoning_effort(effort, scale))
}

fn render_template_source(
    template: &str,
    context: &ChatTemplateContext,
) -> Result<String, LLMError> {
    MINIJINJA_ENV
        .template_from_str(template)
        .map_err(|e| LLMError::ProviderError(format!("Failed to compile chat template: {e}")))?
        .render(Serde(context))
        .map_err(|e| LLMError::ProviderError(format!("Failed to render chat template: {e}")))
}

fn message_shape_summary(messages: &Value) -> String {
    let Some(messages) = messages.as_array() else {
        return "invalid".to_string();
    };

    messages
        .iter()
        .enumerate()
        .map(|(index, message)| {
            let role = message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let content_type = match message.get("content") {
                Some(Value::String(_)) => "string",
                Some(Value::Null) => "null",
                Some(Value::Array(_)) => "array",
                Some(Value::Object(_)) => "object",
                Some(Value::Bool(_)) => "bool",
                Some(Value::Number(_)) => "number",
                None => "missing",
            };
            let tool_calls = message
                .get("tool_calls")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            format!("{index}:{role}(content={content_type},tool_calls={tool_calls})")
        })
        .collect::<Vec<_>>()
        .join(",")
}

pub(crate) fn apply_template_for_thinking(
    model: &Arc<LlamaModel>,
    cfg: &LlamaCppConfig,
    messages: &[ChatMessage],
    media_marker: Option<&str>,
) -> Result<ChatTemplateResult, LLMError> {
    render_template(model, cfg, messages, None, media_marker)
}

pub(crate) fn apply_template_with_tools(
    model: &Arc<LlamaModel>,
    cfg: &LlamaCppConfig,
    messages: &[ChatMessage],
    tools: &[Tool],
    media_marker: Option<&str>,
) -> Result<ChatTemplateResult, LLMError> {
    render_template(model, cfg, messages, Some(tools), media_marker)
}

fn render_template(
    model: &Arc<LlamaModel>,
    cfg: &LlamaCppConfig,
    messages: &[ChatMessage],
    tools: Option<&[Tool]>,
    media_marker: Option<&str>,
) -> Result<ChatTemplateResult, LLMError> {
    let (messages_json, _) = messages::messages_to_json(cfg, messages, media_marker)?;
    let messages_value = serde_json::from_str(&messages_json)
        .map_err(|e| LLMError::ProviderError(format!("Failed to parse messages JSON: {e}")))?;
    let tools_value = tools
        .map(serde_json::to_value)
        .transpose()
        .map_err(|e| LLMError::ProviderError(format!("Failed to serialize tools: {e}")))?;

    let template = select_template(model, cfg, tools.is_some())?;
    let architecture = model.meta_val_str("general.architecture").ok();
    let model_name = model.meta_val_str("general.name").ok();
    let tool_format = tools.and_then(|_| {
        ToolFormat::detect(&template, architecture.as_deref(), model_name.as_deref())
    });
    let grammar = tool_format.and_then(|format| tools.and_then(|tools| format.grammar(tools)));
    log::debug!(
        "render_template: tools_count={}, tool_format={:?}, has_grammar={}, architecture={:?}, model_name={:?}",
        tools.map_or(0, |t| t.len()),
        tool_format,
        grammar.is_some(),
        architecture,
        model_name
    );

    let has_schema = cfg
        .json_schema
        .as_ref()
        .and_then(|s| s.schema.as_ref())
        .is_some();
    let enable_thinking = !has_schema && cfg.enable_thinking.unwrap_or(true);
    let reasoning_scale = detect_reasoning_scale(&template);
    let reasoning_effort =
        resolve_reasoning_effort(cfg.reasoning_effort, enable_thinking, reasoning_scale);
    if cfg.reasoning_effort.is_some()
        && enable_thinking
        && reasoning_scale == TemplateReasoningScale::Unsupported
    {
        log::warn!(
            "The selected chat template does not expose a supported reasoning_effort scale; ignoring configured effort"
        );
    }
    log::debug!(
        "render_template: has_schema={}, enable_thinking={} (cfg explicit: {:?}), reasoning_scale={:?}, reasoning_effort={:?}",
        has_schema,
        enable_thinking,
        cfg.enable_thinking,
        reasoning_scale,
        reasoning_effort
    );
    let add_generation_prompt = messages
        .last()
        .is_none_or(|msg| msg.role == querymt::chat::ChatRole::User || msg.has_tool_result());
    let context = ChatTemplateContext {
        messages: messages_value,
        tools: tools_value,
        add_generation_prompt,
        bos_token: token_piece(model, model.vocab().bos()),
        eos_token: token_piece(model, model.vocab().eos()),
        enable_thinking,
        reasoning_effort,
        reasoning_preservation: ReasoningPreservationContext::new(cfg.preserve_reasoning),
    };
    let template = rewrite_generation_tags(&template);
    let prompt = render_template_source(&template, &context).map_err(|error| {
        LLMError::ProviderError(format!(
            "Chat template rendering failed (messages=[{}], tools={}): {error}",
            message_shape_summary(&context.messages),
            tools.map_or(0, <[Tool]>::len),
        ))
    })?;

    let reasoning_format = ReasoningFormat::detect(&prompt);
    let starts_in_thinking = prompt_starts_in_thinking(&prompt, reasoning_format);

    let prompt_tail = truncate_str_tail(&prompt, 1200);
    let tools_in_prompt = tools.is_some() && prompt.contains("tools");
    log::debug!(
        "render_template: prompt_len={}, starts_in_thinking={}, reasoning_format={:?}, tools_section_in_prompt={}, prompt_tail=<<<{}>>>",
        prompt.len(),
        starts_in_thinking,
        reasoning_format,
        tools_in_prompt,
        prompt_tail
    );

    Ok(ChatTemplateResult {
        prompt,
        grammar,
        preserved_tokens: known_preserved_tokens(),
        additional_stops: known_stop_sequences(),
        starts_in_thinking,
        reasoning_format,
        tools: tools.map(<[Tool]>::to_vec).unwrap_or_default(),
    })
}

/// Whether `token` is an id of a vocabulary with `n_tokens` entries.
///
/// Special-token getters such as `bos()` return `LLAMA_TOKEN_NULL` (-1) when
/// the model does not define that token. llama.cpp looks token ids up with
/// `std::vector::at`, so passing a null or out-of-range id to
/// `token_to_piece` throws a C++ exception. Rust cannot unwind through it and
/// the process aborts, so such ids must never reach llama.cpp.
pub(crate) fn token_in_vocab(token: llama_cpp_2::token::LlamaToken, n_tokens: i32) -> bool {
    (0..n_tokens).contains(&token.0)
}

/// The text of a special token, or an empty string when the model does not
/// define it (as Hugging Face tooling renders a missing `bos_token`).
fn token_piece(model: &LlamaModel, token: llama_cpp_2::token::LlamaToken) -> String {
    if !token_in_vocab(token, model.vocab().n_tokens()) {
        return String::new();
    }
    let bytes = model.vocab().token_to_piece(token, true, None);
    crate::generation::decode_piece(&mut encoding_rs::UTF_8.new_decoder(), &bytes)
        .unwrap_or_default()
}

fn select_template(
    model: &Arc<LlamaModel>,
    cfg: &LlamaCppConfig,
    with_tools: bool,
) -> Result<String, LLMError> {
    if let Some(configured) = cfg.chat_template.as_deref() {
        log::debug!(
            "select_template: using configured chat_template (with_tools={}, len={})",
            with_tools,
            configured.len()
        );
        return Ok(configured.to_string());
    }

    if with_tools {
        match model.chat_template(Some("tool_use")) {
            Ok(template) => {
                let s = template.to_string().map_err(|e| {
                    LLMError::ProviderError(format!("Invalid tool_use template: {e}"))
                })?;
                let has_tools = s.contains("tools");
                log::debug!(
                    "select_template: using model 'tool_use' template (len={}, has_tools_keyword={})",
                    s.len(),
                    has_tools
                );
                return Ok(s);
            }
            Err(e) => {
                log::warn!(
                    "select_template: model has no 'tool_use' chat template ({}); falling back to default template",
                    e
                );
            }
        }
    }

    let default = model
        .chat_template(None)
        .and_then(|t| t.to_string().map_err(Into::into))
        .map_err(|e| LLMError::ProviderError(format!("Failed to get chat template: {e}")))?;
    let has_tools = default.contains("tools");
    log::debug!(
        "select_template: using model default template (len={}, with_tools={}, has_tools_keyword={})",
        default.len(),
        with_tools,
        has_tools
    );
    if with_tools && !has_tools {
        log::warn!(
            "select_template: tools requested but the default chat template does not mention 'tools' — the model will not see tool definitions"
        );
    }
    Ok(default)
}

fn rewrite_generation_tags(template: &str) -> String {
    static GENERATION_TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\{%(-?)\s*(end)?generation\s*(-?)%\}")
            .expect("generation-tag regex should compile")
    });
    GENERATION_TAG
        .replace_all(template, |captures: &regex::Captures<'_>| {
            let keyword = if captures.get(2).is_some() {
                "endif"
            } else {
                "if true"
            };
            format!("{{%{} {keyword} {}%}}", &captures[1], &captures[3])
        })
        .into_owned()
}

fn known_preserved_tokens() -> Vec<String> {
    [
        "<tool_call>",
        "</tool_call>",
        "<|tool_call>",
        "<tool_call|>",
        "<|tool_call_start|>",
        "<|tool_call_end|>",
        "<start_function_call>",
        "<end_function_call>",
        "<think>",
        "</think>",
        "<|channel>",
        "<channel|>",
        "<|think|>",
        "<|\"|>",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn known_stop_sequences() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    const QWEN_TEMPLATE: &str = r#"
{%- if enable_thinking %}
    {%- set effort = reasoning_effort|default('xhigh') %}
    {%- if effort not in ('low', 'medium', 'xhigh') %}
        {{- raise_exception('unsupported effort') }}
    {%- endif %}
    {{- 'effort=' + effort }}
{%- else %}
    {{- 'thinking=disabled' }}
{%- endif %}
{%- if tools is defined %}{{- ';tools=' + (tools|length|string) }}{% endif -%}
"#;

    const FOUR_LEVEL_TEMPLATE: &str = r#"
{%- if reasoning_effort in ('low', 'medium', 'high', 'xhigh') -%}
{{- reasoning_effort -}}
{%- endif -%}
"#;

    const PRESERVE_REASONING_TEMPLATE: &str = r#"
{{- preserve_reasoning|default('unset') }}|
{{- preserve_thinking|default('unset') }}|
{{- clear_thinking|default('unset') }}|
{{- truncate_history_thinking|default('unset') }}|
{{- drop_thinking|default('unset') }}
"#;

    fn context(
        enable_thinking: bool,
        reasoning_effort: Option<&'static str>,
        tools: Option<Value>,
        preserve_reasoning: Option<bool>,
    ) -> ChatTemplateContext {
        ChatTemplateContext {
            messages: serde_json::json!([]),
            tools,
            add_generation_prompt: true,
            bos_token: String::new(),
            eos_token: String::new(),
            enable_thinking,
            reasoning_effort,
            reasoning_preservation: ReasoningPreservationContext::new(preserve_reasoning),
        }
    }

    fn render_tools(template: &str, tools: Value) -> String {
        render_template_source(template, &context(true, None, Some(tools), None)).unwrap()
    }

    #[test]
    fn tojson_accepts_the_arguments_of_python_json_dumps() {
        // The MiMo template: it failed with "unknown keyword argument 'ensure_ascii'".
        let tools = serde_json::json!([{"name": "grüße"}]);
        let out = render_tools(
            "{{ tools[0]|tojson(ensure_ascii=False) }}|{{ tools[0]|tojson(ensure_ascii=False, \
             sort_keys=True, separators=(',', ':')) }}",
            tools,
        );
        assert_eq!(
            out, "{\"name\": \"grüße\"}|{\"name\": \"grüße\"}",
            "non-ASCII stays as written"
        );
    }

    #[test]
    fn tojson_escapes_non_ascii_only_when_asked() {
        let tools = serde_json::json!([{"name": "é😀"}]);
        let out = render_tools(
            "{{ tools[0]|tojson(ensure_ascii=True) }}|{{ tools[0]|tojson }}",
            tools,
        );
        assert_eq!(
            out,
            "{\"name\": \"\\u00e9\\ud83d\\ude00\"}|{\"name\": \"é😀\"}"
        );
    }

    #[test]
    fn tojson_keeps_indent_as_an_argument_or_a_keyword() {
        let tools = serde_json::json!([{"a": 1}]);
        let positional = render_tools("{{ tools[0]|tojson(2) }}", tools.clone());
        let keyword = render_tools("{{ tools[0]|tojson(indent=2, ensure_ascii=False) }}", tools);
        assert_eq!(positional, "{\n  \"a\": 1\n}");
        assert_eq!(keyword, positional);
    }

    #[test]
    fn tojson_still_rejects_an_unknown_argument() {
        let err = render_template_source(
            "{{ tools|tojson(nonsense=1) }}",
            &context(true, None, Some(serde_json::json!([])), None),
        )
        .unwrap_err();
        assert!(err.to_string().contains("nonsense"), "{err}");
    }

    #[test]
    fn message_shape_summary_does_not_include_message_content() {
        let messages = serde_json::json!([
            {"role": "user", "content": "secret prompt"},
            {
                "role": "assistant",
                "content": "",
                "tool_calls": [{"id": "call_1"}]
            },
            {"role": "tool", "content": "secret result"}
        ]);

        let summary = message_shape_summary(&messages);

        assert_eq!(
            summary,
            "0:user(content=string,tool_calls=0),1:assistant(content=string,tool_calls=1),2:tool(content=string,tool_calls=0)"
        );
        assert!(!summary.contains("secret"));
    }

    #[test]
    fn detects_supported_reasoning_scales() {
        assert_eq!(
            detect_reasoning_scale(QWEN_TEMPLATE),
            TemplateReasoningScale::LowMediumXHigh
        );
        assert_eq!(
            detect_reasoning_scale(FOUR_LEVEL_TEMPLATE),
            TemplateReasoningScale::LowMediumHighXHigh
        );
        assert_eq!(
            detect_reasoning_scale("{{ messages }}"),
            TemplateReasoningScale::Unsupported
        );
    }

    #[test]
    fn maps_portable_effort_to_template_scale() {
        let qwen = TemplateReasoningScale::LowMediumXHigh;
        assert_eq!(
            map_reasoning_effort(ReasoningEffort::Low, qwen),
            Some("low")
        );
        assert_eq!(
            map_reasoning_effort(ReasoningEffort::Medium, qwen),
            Some("medium")
        );
        assert_eq!(
            map_reasoning_effort(ReasoningEffort::High, qwen),
            Some("xhigh")
        );
        assert_eq!(
            map_reasoning_effort(ReasoningEffort::Max, qwen),
            Some("xhigh")
        );

        let four_level = TemplateReasoningScale::LowMediumHighXHigh;
        assert_eq!(
            map_reasoning_effort(ReasoningEffort::High, four_level),
            Some("high")
        );
        assert_eq!(
            map_reasoning_effort(ReasoningEffort::Max, four_level),
            Some("xhigh")
        );
    }

    #[test]
    fn omitted_effort_remains_undefined_and_uses_template_default() {
        let rendered =
            render_template_source(QWEN_TEMPLATE, &context(true, None, None, None)).unwrap();
        assert_eq!(rendered, "effort=xhigh");
    }

    #[test]
    fn explicit_effort_and_tools_share_the_same_context() {
        let rendered = render_template_source(
            QWEN_TEMPLATE,
            &context(
                true,
                Some("low"),
                Some(serde_json::json!([{"name": "tool"}])),
                None,
            ),
        )
        .unwrap();
        assert_eq!(rendered, "effort=low;tools=1");
    }

    #[test]
    fn preserve_reasoning_sets_llama_cpp_compatibility_variables() {
        let enabled = render_template_source(
            PRESERVE_REASONING_TEMPLATE,
            &context(true, None, None, Some(true)),
        )
        .unwrap();
        assert_eq!(enabled, "True|True|False|False|False");

        let disabled = render_template_source(
            PRESERVE_REASONING_TEMPLATE,
            &context(true, None, None, Some(false)),
        )
        .unwrap();
        assert_eq!(disabled, "False|False|True|True|True");
    }

    #[test]
    fn omitted_preserve_reasoning_keeps_template_variables_undefined() {
        let rendered = render_template_source(
            PRESERVE_REASONING_TEMPLATE,
            &context(true, None, None, None),
        )
        .unwrap();
        assert_eq!(rendered, "unset|unset|unset|unset|unset");
    }

    #[test]
    fn disabled_thinking_suppresses_reasoning_effort() {
        let effort = resolve_reasoning_effort(
            Some(ReasoningEffort::Max),
            false,
            TemplateReasoningScale::LowMediumXHigh,
        );
        let rendered =
            render_template_source(QWEN_TEMPLATE, &context(false, effort, None, None)).unwrap();
        assert_eq!(rendered, "thinking=disabled");
    }

    #[test]
    fn null_and_out_of_range_tokens_are_not_in_vocab() {
        use llama_cpp_2::token::LlamaToken;

        // LLAMA_TOKEN_NULL, as returned by `bos()` for a model without BOS.
        assert!(!token_in_vocab(LlamaToken(-1), 100));
        assert!(!token_in_vocab(LlamaToken(i32::MIN), 100));
        assert!(!token_in_vocab(LlamaToken(100), 100));
        assert!(!token_in_vocab(LlamaToken(0), 0));
        assert!(token_in_vocab(LlamaToken(0), 100));
        assert!(token_in_vocab(LlamaToken(99), 100));
    }

    /// llama.cpp throws a C++ exception for a null token id, which aborts the
    /// process; this must come back as an empty string instead.
    #[cfg(feature = "common")]
    #[test]
    fn token_piece_of_a_missing_special_token_is_empty() {
        use crate::test_vocab::{self, Vocab};
        use llama_cpp_2::token::LlamaToken;

        let Some(model) = test_vocab::vocab_model(Vocab::Qwen35) else {
            return;
        };
        let n = model.vocab().n_tokens();
        assert_eq!(token_piece(&model, LlamaToken(-1)), "");
        assert_eq!(token_piece(&model, LlamaToken(n)), "");
        assert_eq!(token_piece(&model, LlamaToken(i32::MAX)), "");
        // What `bos()` reports, whether or not this vocabulary defines it.
        let _ = token_piece(&model, model.vocab().bos());
        let eos = model.vocab().eos();
        if token_in_vocab(eos, n) {
            assert!(!token_piece(&model, eos).is_empty());
        }
    }
}
