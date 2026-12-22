use crate::chat_format::ToolFormat;
use crate::common_chat::{
    ChatTemplateResult, ReasoningFormat, inkling, mistral, prompt_starts_in_thinking,
};
use crate::config::LlamaCppConfig;
use crate::messages;
use llama_cpp_2::model::LlamaModel;
use minijinja::Environment;
use minijinja::value::Serde;
use querymt::chat::{ChatMessage, ReasoningEffort, ReasoningEffortLevels, Tool};
use querymt::error::LLMError;
use querymt_utils::str_utils::truncate_str_tail;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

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

/// The reasoning-effort levels llama.cpp probes a chat template for, lowest first
/// (`common/jinja/caps.cpp`).
const EFFORT_CANDIDATES: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// The effort a probe renders to see the template's fallback for a level it does not know.
const UNKNOWN_EFFORT: &str = "REASONING_EFFORT_UNKNOWN";

/// The reasoning-effort levels a chat template honours, lowest first (see
/// [`probe_reasoning_levels`]). Templates differ: Qwen3.8 has low, medium and xhigh (some add
/// high), Qwen4 low, high and xhigh, GLM-5.3 low, high and max, DeepSeek-V4 high and max;
/// Gemma 4 and Flint have none.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct TemplateReasoningLevels(Vec<&'static str>);

impl TemplateReasoningLevels {
    fn has(&self, level: &str) -> bool {
        self.0.contains(&level)
    }

    /// Whether the template takes a reasoning effort at all.
    #[cfg(test)]
    fn is_supported(&self) -> bool {
        !self.0.is_empty()
    }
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
    /// The same level under the name some templates read (Muse Glimmer), as llama.cpp sets both.
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_strength: Option<&'static str>,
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

/// The context of a probe render: one user turn, thinking on, `effort` under both names.
fn probe_context(effort: &'static str) -> ChatTemplateContext {
    ChatTemplateContext {
        messages: serde_json::json!([{"role": "user", "content": "User message"}]),
        tools: Some(serde_json::json!([])),
        add_generation_prompt: true,
        bos_token: String::new(),
        eos_token: String::new(),
        enable_thinking: true,
        reasoning_effort: Some(effort),
        reasoning_strength: Some(effort),
        reasoning_preservation: ReasoningPreservationContext::new(None),
    }
}

/// The effort levels `template` honours, found as llama.cpp's `caps.cpp` does: a level whose
/// render equals the render of an unknown level falls back to the template default and is not
/// honoured, levels sharing a render are aliases of which the highest is kept, and a level the
/// template raises on is not a level. Probed once per template.
fn probe_reasoning_levels(template: &str) -> TemplateReasoningLevels {
    static PROBED: LazyLock<Mutex<HashMap<String, TemplateReasoningLevels>>> =
        LazyLock::new(Mutex::default);
    if let Some(levels) = PROBED
        .lock()
        .ok()
        .and_then(|map| map.get(template).cloned())
    {
        return levels;
    }
    let render = |effort| render_template_source(template, &probe_context(effort)).ok();
    let unknown = render(UNKNOWN_EFFORT);
    let mut renders: Vec<String> = Vec::new();
    let mut levels = Vec::new();
    for level in EFFORT_CANDIDATES {
        let Some(rendered) = render(level) else {
            continue;
        };
        if Some(&rendered) == unknown.as_ref() {
            continue;
        }
        match renders.iter().position(|seen| *seen == rendered) {
            Some(index) => levels[index] = level,
            None => {
                renders.push(rendered);
                levels.push(level);
            }
        }
    }
    let levels = TemplateReasoningLevels(levels);
    if let Ok(mut map) = PROBED.lock() {
        map.insert(template.to_string(), levels.clone());
    }
    levels
}

/// The template level for `effort`: its own level when the template has it, else the nearest
/// higher one, else the nearest lower one; `None` when the template has no levels.
///
/// `Max` starts at `xhigh`, so it takes `xhigh` before `max`: in a template with both, `max` may
/// not be an effort level (as before, the highest of the low/medium/high/xhigh templates is kept).
fn map_reasoning_effort(
    effort: ReasoningEffort,
    levels: &TemplateReasoningLevels,
) -> Option<&'static str> {
    // The candidates QueryMT's levels can map to: all but `none`.
    let scale = &EFFORT_CANDIDATES[1..];
    let start = match effort {
        // `none` turns thinking off instead (see `resolve_thinking`).
        ReasoningEffort::None => return None,
        ReasoningEffort::Low => 1,
        ReasoningEffort::Medium => 2,
        ReasoningEffort::High => 3,
        ReasoningEffort::Max => 4,
    };
    (start..scale.len())
        .chain((0..start).rev())
        .map(|index| scale[index])
        .find(|level| levels.has(level))
}

/// `enable_thinking` and the `reasoning_effort` a render gets, as llama.cpp's server passes
/// them (`tools/server/server-common.cpp`): `enable_thinking = false`, effort `none` (over an
/// explicit `enable_thinking`) or a JSON schema turns thinking off, and no effort is passed
/// except `none` to a template that has that level; otherwise the effort is passed on as the
/// template's nearest level, or as itself when the template has no levels.
fn resolve_thinking(
    cfg: &LlamaCppConfig,
    has_schema: bool,
    inkling_model: bool,
    levels: &TemplateReasoningLevels,
) -> (bool, Option<&'static str>) {
    let effort_none = cfg.reasoning_effort == Some(ReasoningEffort::None);
    let enable_thinking = !has_schema && !effort_none && cfg.enable_thinking.unwrap_or(true);
    if !enable_thinking {
        // The Inkling template always asks for some reasoning (default effort 0.9) unless the
        // effort is `none`, so turning thinking off there must say so. Other templates get
        // `none` only when it is one of their levels, as llama.cpp does: some raise on it.
        let none = inkling_model || (effort_none && levels.has("none"));
        return (false, none.then_some("none"));
    }
    let Some(effort) = cfg.reasoning_effort else {
        return (true, None);
    };
    let level = match map_reasoning_effort(effort, levels) {
        Some(level) if level != effort.to_string() => {
            log::debug!(
                "The chat template has no `{effort}` reasoning effort; using its nearest level `{level}`"
            );
            level
        }
        Some(level) => level,
        None => {
            log::warn!(
                "The selected chat template has no reasoning-effort levels, so effort `{effort}` has no effect; use effort `none` (or enable_thinking = false) to turn thinking off"
            );
            effort_name(effort)
        }
    };
    (true, Some(level))
}

fn effort_name(effort: ReasoningEffort) -> &'static str {
    effort.as_str()
}

/// The portable levels that change what `template` renders, for the client's picker (llama.cpp
/// reports the template's own `reasoning_effort_levels`; QueryMT's picker has portable levels).
///
/// `none` is in it when the template has that level or reacts to `enable_thinking`, which `none`
/// turns off. Each other portable level maps to its nearest template level
/// ([`map_reasoning_effort`]); levels mapping to the same template level are aliases, of which
/// the highest is kept, as `caps.cpp` keeps the highest of template levels that render alike. A
/// template without levels (Gemma 4, Flint) has only `none`.
pub(crate) fn portable_reasoning_levels(template: &str) -> ReasoningEffortLevels {
    let levels = probe_reasoning_levels(template);
    let mut portable = ReasoningEffortLevels::EMPTY;
    if levels.has("none") || reacts_to_enable_thinking(template) {
        portable = portable.with(ReasoningEffort::None);
    }
    let mut seen: Vec<(&'static str, ReasoningEffort)> = Vec::new();
    for effort in ReasoningEffort::ALL {
        let Some(level) = map_reasoning_effort(effort, &levels) else {
            continue;
        };
        match seen.iter_mut().find(|(seen_level, _)| *seen_level == level) {
            Some(entry) => entry.1 = effort,
            None => seen.push((level, effort)),
        }
    }
    seen.into_iter()
        .fold(portable, |portable, (_, effort)| portable.with(effort))
}

/// Whether a one-turn render with thinking off differs from one with thinking on.
fn reacts_to_enable_thinking(template: &str) -> bool {
    let render = |enable_thinking| {
        let mut context = probe_context(UNKNOWN_EFFORT);
        context.enable_thinking = enable_thinking;
        context.reasoning_effort = None;
        context.reasoning_strength = None;
        render_template_source(template, &context).ok()
    };
    let (on, off) = (render(true), render(false));
    on.is_some() && off.is_some() && on != off
}

/// The portable reasoning-effort levels of the template `model` is chatted with (the tool-use
/// template when the model has one, as llama.cpp's `common_chat_templates_get_caps` takes the
/// more expressive one), or `None` when the model has no template.
pub(crate) fn reasoning_effort_levels(
    model: &LlamaModel,
    cfg: &LlamaCppConfig,
) -> Option<ReasoningEffortLevels> {
    let template = match cfg.chat_template.as_deref() {
        Some(configured) => configured.to_string(),
        None => model
            .chat_template(Some("tool_use"))
            .or_else(|_| model.chat_template(None))
            .ok()?
            .to_string()
            .ok()?,
    };
    let levels = portable_reasoning_levels(&rewrite_generation_tags(&template));
    log::debug!("reasoning effort levels reported to the client: {levels:?}");
    Some(levels)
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
    // One decision for the sampler and the parser: with tools, the tool format chosen for the
    // grammar also says whether the reply is read as Inkling.
    let inkling_model = replies_in_inkling(
        &template,
        tool_format,
        architecture.as_deref(),
        model_name.as_deref(),
    );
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
    let template = rewrite_generation_tags(&template);
    let reasoning_levels = probe_reasoning_levels(&template);
    let (enable_thinking, reasoning_effort) =
        resolve_thinking(cfg, has_schema, inkling_model, &reasoning_levels);
    log::debug!(
        "render_template: has_schema={}, enable_thinking={} (cfg explicit: {:?}), reasoning_levels={:?}, reasoning_effort={:?}",
        has_schema,
        enable_thinking,
        cfg.enable_thinking,
        reasoning_levels,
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
        reasoning_strength: reasoning_effort,
        reasoning_preservation: ReasoningPreservationContext::new(cfg.preserve_reasoning),
    };
    let prompt = render_template_source(&template, &context).map_err(|error| {
        LLMError::ProviderError(format!(
            "Chat template rendering failed (messages=[{}], tools={}): {error}",
            message_shape_summary(&context.messages),
            tools.map_or(0, <[Tool]>::len),
        ))
    })?;

    let reasoning_format = reply_format(&template, &prompt, inkling_model);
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
        preserved_tokens: reply_preserved_tokens(reasoning_format, tool_format),
        additional_stops: known_stop_sequences(),
        starts_in_thinking,
        reasoning_format,
        tools: tools.map(<[Tool]>::to_vec).unwrap_or_default(),
    })
}

/// The special tokens a reply is decoded with as text, so the parsers see them: the known
/// markers, plus those of the reply's reasoning format and tool format that are control tokens
/// (and would otherwise decode to nothing).
fn reply_preserved_tokens(
    reasoning_format: ReasoningFormat,
    tool_format: Option<ToolFormat>,
) -> Vec<String> {
    let mut preserved_tokens = known_preserved_tokens();
    if tool_format == Some(ToolFormat::Flint) {
        use crate::chat_format::flint::*;
        preserved_tokens.extend([KEY_OPEN, KEY_CLOSE, VALUE_OPEN, VALUE_CLOSE].map(str::to_string));
    }
    if tool_format == Some(ToolFormat::Ministral3) {
        // Control tokens in Mistral's tokenizer; the tool-call parser reads them as text.
        preserved_tokens.extend([mistral::TOOL_CALLS, mistral::ARGS].map(str::to_string));
    }
    if reasoning_format == ReasoningFormat::MuseGlimmer {
        // The message framing is in control tokens; the parser reads it as text.
        use crate::chat_format::muse::*;
        preserved_tokens.extend([START, MESSAGE, EOM].map(str::to_string));
    }
    if reasoning_format == ReasoningFormat::MistralThink {
        preserved_tokens.extend([mistral::THINK, mistral::END_THINK].map(str::to_string));
    }
    preserved_tokens
}

/// The format the model replies in: Muse Glimmer when the chat template is Muse Glimmer's (as
/// llama.cpp tells it), Mistral's `[THINK]` blocks when the template writes them, else as
/// [`ReasoningFormat::detect`] finds it. Like Inkling's, Mistral's markers are read from the
/// template, not from the prompt, which holds the user's messages verbatim.
fn reply_format(template: &str, prompt: &str, inkling_model: bool) -> ReasoningFormat {
    if crate::chat_format::muse::is_muse(template) {
        ReasoningFormat::MuseGlimmer
    } else if !inkling_model && mistral::is_mistral_think(template) {
        ReasoningFormat::MistralThink
    } else {
        ReasoningFormat::detect(prompt, inkling_model)
    }
}

/// Whether the reply is read as Inkling. With tools, `tool_format` (the grammar's format) decides,
/// so the sampler and the parser never disagree: a template that selects a legacy tool format
/// but also holds Inkling's markers (in a comment or an unused branch) is read in the legacy
/// format. Without tools, [`is_inkling_model`] decides.
fn replies_in_inkling(
    template: &str,
    tool_format: Option<ToolFormat>,
    architecture: Option<&str>,
    model_name: Option<&str>,
) -> bool {
    match tool_format {
        Some(format) => format == ToolFormat::Inkling,
        None => is_inkling_model(template, architecture, model_name),
    }
}

/// Whether the model writes Inkling replies: the chat template holds Inkling's markers, or the
/// format detection ([`ToolFormat::detect`]) selects Inkling, from the template or, when it
/// names no other format, from the model's metadata. The rendered prompt has no say.
fn is_inkling_model(template: &str, architecture: Option<&str>, model_name: Option<&str>) -> bool {
    inkling::is_inkling(template)
        || ToolFormat::detect(template, architecture, model_name) == Some(ToolFormat::Inkling)
}

/// The reply of a plain-text `prompt` (no chat template) for `model`, without tools. The model
/// still writes its own format (Inkling's blocks, say), so the format is chosen as
/// [`apply_template_for_thinking`] would choose it, from the same template; the reply does not
/// start inside reasoning.
pub(crate) fn plain_text_reply(
    model: &Arc<LlamaModel>,
    cfg: &LlamaCppConfig,
    prompt: String,
) -> ChatTemplateResult {
    let architecture = model.meta_val_str("general.architecture").ok();
    let model_name = model.meta_val_str("general.name").ok();
    let template = select_template(model, cfg, false).unwrap_or_default();
    let reasoning_format = reply_format(
        &template,
        &prompt,
        is_inkling_model(&template, architecture.as_deref(), model_name.as_deref()),
    );
    ChatTemplateResult {
        prompt,
        grammar: None,
        preserved_tokens: reply_preserved_tokens(reasoning_format, None),
        additional_stops: known_stop_sequences(),
        starts_in_thinking: false,
        reasoning_format,
        tools: Vec::new(),
    }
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

pub(crate) fn known_preserved_tokens() -> Vec<String> {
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
        inkling::HEADER,
        inkling::THINK,
        inkling::TEXT,
        inkling::TOOL_JSON,
        inkling::END,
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
            reasoning_strength: reasoning_effort,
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

    /// Qwen4: low, high and xhigh, no medium.
    const QWEN4_TEMPLATE: &str = r#"{%- if reasoning_effort in ('low', 'high', 'xhigh') -%}{{- reasoning_effort -}}{%- endif -%}"#;
    /// GLM-5.3: low, high and max.
    const GLM_TEMPLATE: &str = r#"{%- if reasoning_effort in ["low", "high", "max"] -%}{{- reasoning_effort -}}{%- endif -%}"#;
    /// DeepSeek-V4: high and max.
    const DEEPSEEK_TEMPLATE: &str = r#"{%- if reasoning_effort == 'max' or reasoning_effort == 'high' -%}{{- reasoning_effort -}}{%- endif -%}"#;

    /// The level each portable effort (low, medium, high, max) becomes in `template`.
    fn mapped(template: &str) -> [Option<&'static str>; 4] {
        let levels = probe_reasoning_levels(template);
        [
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Max,
        ]
        .map(|effort| map_reasoning_effort(effort, &levels))
    }

    fn cfg(enable_thinking: Option<bool>, effort: Option<ReasoningEffort>) -> LlamaCppConfig {
        LlamaCppConfig {
            enable_thinking,
            reasoning_effort: effort,
            ..LlamaCppConfig::default()
        }
    }

    #[test]
    fn probes_the_levels_a_template_honours() {
        // A level the template raises on (Qwen's `high`) is not a level.
        let levels = probe_reasoning_levels(QWEN_TEMPLATE);
        assert_eq!(levels.0, ["low", "medium", "xhigh"]);
        let levels = probe_reasoning_levels(DEEPSEEK_TEMPLATE);
        assert_eq!(levels.0, ["high", "max"]);
        assert!(!probe_reasoning_levels("{{ messages }}").is_supported());
        // Quoted levels the template does not branch on are some other string.
        assert!(!probe_reasoning_levels("{{ 'low' }} {{ 'high' }}").is_supported());
        // A level that renders as the template default is not honoured either.
        let defaulted =
            r#"{{- reasoning_effort if reasoning_effort in ('low', 'high') else 'high' -}}"#;
        assert_eq!(probe_reasoning_levels(defaulted).0, ["low"]);
    }

    #[test]
    fn levels_that_render_alike_are_aliases_and_keep_the_highest_name() {
        let template = r#"{%- if reasoning_effort in ('xhigh', 'max') -%}deep{%- elif reasoning_effort == 'low' -%}shallow{%- endif -%}"#;
        assert_eq!(probe_reasoning_levels(template).0, ["low", "max"]);
    }

    #[test]
    fn probes_reasoning_strength_like_reasoning_effort() {
        let template = r#"{%- if reasoning_strength in ('low', 'high') -%}{{ reasoning_strength }}{%- endif -%}"#;
        assert_eq!(probe_reasoning_levels(template).0, ["low", "high"]);
    }

    #[test]
    fn maps_portable_effort_to_template_levels() {
        let some = |levels: [&'static str; 4]| levels.map(Some);
        // Unchanged for the scales supported before.
        assert_eq!(
            mapped(QWEN_TEMPLATE),
            some(["low", "medium", "xhigh", "xhigh"])
        );
        assert_eq!(
            mapped(FOUR_LEVEL_TEMPLATE),
            some(["low", "medium", "high", "xhigh"])
        );
        // A missing level becomes the next higher one.
        assert_eq!(
            mapped(QWEN4_TEMPLATE),
            some(["low", "high", "high", "xhigh"])
        );
        assert_eq!(mapped(GLM_TEMPLATE), some(["low", "high", "high", "max"]));
        assert_eq!(
            mapped(DEEPSEEK_TEMPLATE),
            some(["high", "high", "high", "max"])
        );
        assert_eq!(mapped("{{ messages }}"), [None; 4]);
    }

    #[test]
    fn mapped_effort_renders_in_templates_with_other_levels() {
        for (template, effort, expected) in [
            (QWEN4_TEMPLATE, ReasoningEffort::Medium, "high"),
            (GLM_TEMPLATE, ReasoningEffort::Max, "max"),
            (DEEPSEEK_TEMPLATE, ReasoningEffort::Low, "high"),
        ] {
            let (_, level) = resolve_thinking(
                &cfg(None, Some(effort)),
                false,
                false,
                &probe_reasoning_levels(template),
            );
            let rendered =
                render_template_source(template, &context(true, level, None, None)).unwrap();
            assert_eq!(rendered, expected);
        }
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
        let (thinking, effort) = resolve_thinking(
            &cfg(Some(false), Some(ReasoningEffort::Max)),
            false,
            false,
            &probe_reasoning_levels(QWEN_TEMPLATE),
        );
        let rendered =
            render_template_source(QWEN_TEMPLATE, &context(thinking, effort, None, None)).unwrap();
        assert_eq!(rendered, "thinking=disabled");
    }

    #[test]
    fn enable_thinking_false_turns_thinking_off_in_a_template_without_levels() {
        // Gemma 4 (unsloth/gemma-4-26B-A4B-it-GGUF, revision c099eb48) reads only
        // `enable_thinking`, not an effort.
        let gemma = include_str!("../tests/fixtures/gemma-4-26b-a4b-it.jinja");
        let levels = probe_reasoning_levels(gemma);
        assert!(!levels.is_supported());
        let (thinking, effort) = resolve_thinking(
            &cfg(Some(false), Some(ReasoningEffort::High)),
            false,
            false,
            &levels,
        );
        assert_eq!((thinking, effort), (false, None));

        let render = |enable_thinking, effort| {
            let mut ctx = context(enable_thinking, effort, None, None);
            ctx.messages = serde_json::json!([{"role": "user", "content": "Hi"}]);
            render_template_source(gemma, &ctx).unwrap()
        };
        let thinking_on = render(true, None);
        assert!(thinking_on.contains("<|think|>"), "{thinking_on}");
        assert!(!render(thinking, effort).contains("<|think|>"));
    }

    #[test]
    fn effort_without_template_levels_is_passed_on_and_keeps_thinking() {
        // llama.cpp passes the level as a kwarg; Gemma 4 ignores it, so thinking stays as set.
        let gemma = include_str!("../tests/fixtures/gemma-4-26b-a4b-it.jinja");
        let (thinking, effort) = resolve_thinking(
            &cfg(Some(true), Some(ReasoningEffort::High)),
            false,
            false,
            &probe_reasoning_levels(gemma),
        );
        assert_eq!((thinking, effort), (true, Some("high")));
        // Without an effort nothing is passed and the template default applies.
        let (thinking, effort) = resolve_thinking(
            &cfg(None, None),
            false,
            false,
            &probe_reasoning_levels(gemma),
        );
        assert_eq!((thinking, effort), (true, None));
    }

    #[test]
    fn effort_none_turns_thinking_off_like_enable_thinking_false() {
        // Gemma 4 has no effort levels: `none` turns thinking off and passes no effort,
        // as llama.cpp's server does for a template without a `none` level.
        let gemma = include_str!("../tests/fixtures/gemma-4-26b-a4b-it.jinja");
        let levels = probe_reasoning_levels(gemma);
        let (thinking, effort) = resolve_thinking(
            &cfg(None, Some(ReasoningEffort::None)),
            false,
            false,
            &levels,
        );
        assert_eq!((thinking, effort), (false, None));
        // `none` wins over an explicit `enable_thinking = true`, as in llama.cpp.
        let (thinking, effort) = resolve_thinking(
            &cfg(Some(true), Some(ReasoningEffort::None)),
            false,
            false,
            &levels,
        );
        assert_eq!((thinking, effort), (false, None));
        let mut ctx = context(thinking, effort, None, None);
        ctx.messages = serde_json::json!([{"role": "user", "content": "Hi"}]);
        assert!(
            !render_template_source(gemma, &ctx)
                .unwrap()
                .contains("<|think|>")
        );

        // A template that raises on `none` is not passed it.
        let (thinking, effort) = resolve_thinking(
            &cfg(None, Some(ReasoningEffort::None)),
            false,
            false,
            &probe_reasoning_levels(QWEN_TEMPLATE),
        );
        let rendered =
            render_template_source(QWEN_TEMPLATE, &context(thinking, effort, None, None)).unwrap();
        assert_eq!(rendered, "thinking=disabled");
    }

    #[test]
    fn effort_none_is_passed_to_a_template_with_a_none_level() {
        let template = r#"{%- if not enable_thinking -%}off:{%- endif -%}{%- if reasoning_effort in ('none', 'low', 'high') -%}{{ reasoning_effort }}{%- endif -%}"#;
        let levels = probe_reasoning_levels(template);
        assert_eq!(levels.0, ["none", "low", "high"]);
        let (thinking, effort) = resolve_thinking(
            &cfg(None, Some(ReasoningEffort::None)),
            false,
            false,
            &levels,
        );
        assert_eq!((thinking, effort), (false, Some("none")));
        assert_eq!(
            render_template_source(template, &context(thinking, effort, None, None)).unwrap(),
            "off:none"
        );
    }

    #[test]
    fn portable_levels_hide_the_levels_a_template_ignores() {
        use ReasoningEffort::{High, Low, Max, Medium, None as Off};
        let levels = |template: &str| {
            portable_reasoning_levels(template)
                .iter()
                .collect::<Vec<_>>()
        };
        // Gemma 4 and Flint read no effort: only `none` (thinking off) changes them.
        let gemma = include_str!("../tests/fixtures/gemma-4-26b-a4b-it.jinja");
        assert_eq!(levels(gemma), [Off]);
        let flint = include_str!("../tests/fixtures/flint-v1.1.jinja");
        assert!(!probe_reasoning_levels(flint).is_supported());
        assert!(
            levels(flint).iter().all(|level| *level == Off),
            "{:?}",
            levels(flint)
        );
        // Qwen3.8: high and max both map to xhigh; the higher name is kept.
        assert_eq!(levels(QWEN_TEMPLATE), [Off, Low, Medium, Max]);
        assert_eq!(levels(GLM_TEMPLATE), [Low, High, Max]);
        assert_eq!(levels(DEEPSEEK_TEMPLATE), [High, Max]);
        // Muse Glimmer echoes any `reasoning_strength`.
        let muse = include_str!("../tests/fixtures/muse-glimmer-30b.jinja");
        assert_eq!(levels(muse), [Off, Low, Medium, High, Max]);
        // A template that neither reads an effort nor `enable_thinking` has no levels.
        assert!(levels("{{ messages }}").is_empty());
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

    /// A legacy tool template that also holds Inkling's text, end and user markers (here in a
    /// comment) keeps the legacy grammar, and its reply is read in the same format.
    #[test]
    fn the_grammar_format_decides_the_reply_format_when_tools_are_used() {
        let template = "{# <|message_user|><|content_text|>...<|end_message|> #}\
            {%- for tool in tools %}<tool_call>{\"name\": ..., \"arguments\": ...}</tool_call>{% endfor %}";
        assert!(inkling::is_inkling(template));
        let tool_format = ToolFormat::detect(template, None, None);
        assert_eq!(tool_format, Some(ToolFormat::Qwen3));
        assert!(!replies_in_inkling(template, tool_format, None, None));
        // Without tools the template's markers still select Inkling.
        assert!(replies_in_inkling(template, None, None, None));
        // An Inkling tool format selects it.
        assert!(replies_in_inkling(
            "{{ messages }}",
            Some(ToolFormat::Inkling),
            None,
            None
        ));
    }

    /// #1385 with the real template of Inkling 2 (its pinned vocabulary file holds the template).
    #[test]
    fn the_inkling_template_declares_tools_and_turns_thinking_off() {
        let Some(model) = crate::test_vocab::vocab_model(crate::test_vocab::Vocab::Inkling) else {
            return;
        };
        let messages = [ChatMessage::user().text("List /tmp").build()];
        let tools = [Tool {
            tool_type: "function".to_string(),
            function: querymt::chat::FunctionTool {
                name: "shell".to_string(),
                description: "Run a command".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {"command": {"type": "string"}},
                    "required": ["command"]
                }),
                strict: None,
            },
        }];
        let config = |extra: serde_json::Value| -> LlamaCppConfig {
            let mut value = serde_json::json!({ "model": "vocab-only" });
            value
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            serde_json::from_value(value).unwrap()
        };

        let result = apply_template_with_tools(
            &model,
            &config(serde_json::json!({})),
            &messages,
            &tools,
            None,
        )
        .expect("renders");
        assert!(
            result
                .prompt
                .contains("<|message_system|>tool_declare<|content_xml|>"),
            "{}",
            result.prompt
        );
        assert!(result.prompt.contains("Thinking effort level: 0.9"));
        assert_eq!(result.reasoning_format, ReasoningFormat::Inkling);
        assert!(!result.starts_in_thinking);
        let grammar = result.grammar.expect("a tool grammar");
        assert_eq!(grammar.format, ToolFormat::Inkling);
        for token in [
            "<|message_model|>",
            "<|content_invoke_tool_json|>",
            "<|end_message|>",
        ] {
            assert!(
                result.preserved_tokens.iter().any(|t| t == token),
                "{token}"
            );
        }

        let off = apply_template_with_tools(
            &model,
            &config(serde_json::json!({ "enable_thinking": false })),
            &messages,
            &tools,
            None,
        )
        .expect("renders");
        assert!(
            off.prompt
                .contains("Thinking effort level: 0<|end_message|>"),
            "{}",
            off.prompt
        );
    }

    /// NemoChonk's template (Mistral's tokenizer, in its pinned vocabulary file): `[THINK]`
    /// reasoning, `[TOOL_CALLS]name[ARGS]{…}` calls, the markers kept in the decoded reply, and
    /// JSON written in the order the template and the caller gave it, as Python's Jinja does.
    #[test]
    fn the_nemochonk_template_replays_reasoning_and_calls_in_order() {
        use querymt::chat::ToolResultPart;
        let Some(model) = crate::test_vocab::vocab_model(crate::test_vocab::Vocab::NemoChonk)
        else {
            return;
        };
        let tools = [Tool {
            tool_type: "function".to_string(),
            function: querymt::chat::FunctionTool {
                name: "glob".to_string(),
                description: "Find files".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {"pattern": {"type": "string"}, "limit": {"type": "integer"}},
                    "required": ["pattern"]
                }),
                strict: None,
            },
        }];
        let messages = [
            ChatMessage::user().text("List rust files").build(),
            ChatMessage::assistant()
                .thinking("Need glob.")
                .tool_use(
                    "call_1",
                    "glob",
                    serde_json::json!({"pattern": "**/*.rs", "limit": 10}),
                )
                .build(),
            ChatMessage::user()
                .tool_result(
                    "call_1".to_string(),
                    Some("glob".to_string()),
                    false,
                    vec![ToolResultPart::text("a.rs")],
                )
                .build(),
            ChatMessage::assistant().text("One file.").build(),
            ChatMessage::user().text("thanks").build(),
        ];
        let cfg: LlamaCppConfig = serde_json::from_value(serde_json::json!({
            "model": "vocab-only",
            "reasoning_effort": "medium"
        }))
        .unwrap();

        let result =
            apply_template_with_tools(&model, &cfg, &messages, &tools, None).expect("renders");
        let prompt = &result.prompt;
        for expected in [
            "[AVAILABLE_TOOLS][{\"type\": \"function\", \"function\": {\"name\": \"glob\", \
             \"description\": \"Find files\", \"parameters\": {\"type\": \"object\", \
             \"properties\": {\"pattern\": {\"type\": \"string\"}, \"limit\": {\"type\": \
             \"integer\"}}, \"required\": [\"pattern\"]}}}][/AVAILABLE_TOOLS]",
            // The template has no `medium`; the nearest higher level is used.
            "[MODEL_SETTINGS]{\"reasoning_effort\": \"high\"}[/MODEL_SETTINGS]",
            "[INST]List rust files[/INST][THINK]Need glob.[/THINK]\
             [TOOL_CALLS]glob[ARGS]{\"pattern\": \"**/*.rs\", \"limit\": 10}</s>\
             [TOOL_RESULTS]a.rs[/TOOL_RESULTS]One file.</s>[INST]thanks[/INST]",
        ] {
            assert!(prompt.contains(expected), "{expected}\n---\n{prompt}");
        }
        assert!(prompt.ends_with("[INST]thanks[/INST]"), "{prompt}");

        assert_eq!(
            probe_reasoning_levels(&select_template(&model, &cfg, true).unwrap()).0,
            ["low", "high", "max"]
        );
        assert_eq!(result.reasoning_format, ReasoningFormat::MistralThink);
        assert!(!result.starts_in_thinking);
        assert_eq!(
            result.grammar.as_ref().map(|grammar| grammar.format),
            Some(ToolFormat::Ministral3)
        );
        // The markers are control tokens: decoded as text only when preserved.
        let preserved = crate::generation::preserved_token_set(&model, &result.preserved_tokens);
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        for marker in ["[THINK]", "[/THINK]", "[TOOL_CALLS]", "[ARGS]"] {
            let tokens = model.vocab().tokenize(marker.as_bytes(), false, true);
            assert_eq!(tokens.len(), 1, "{marker}");
            let text =
                crate::generation::decode_token_piece(&model, &mut decoder, &preserved, tokens[0])
                    .unwrap();
            assert_eq!(text, marker);
        }

        // Without tools the reasoning markers are still kept; the tool markers are not needed.
        let plain =
            apply_template_for_thinking(&model, &cfg, &messages[..1], None).expect("renders");
        assert_eq!(plain.reasoning_format, ReasoningFormat::MistralThink);
        assert!(plain.preserved_tokens.iter().any(|t| t == "[THINK]"));
    }

    #[test]
    fn flint_template_replays_calls_results_and_reasoning() {
        let template = include_str!("../tests/fixtures/flint-v1.1.jinja");
        let tools = serde_json::json!([{
            "type": "function",
            "function": {
                "name": "read_tool",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "limit": {"type": "integer"}
                    }
                }
            }
        }]);
        let messages = serde_json::json!([
            {"role": "user", "content": "Read input.txt"},
            {
                "role": "assistant",
                "content": "Opening it.",
                "reasoning_content": "Need the file.",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "read_tool",
                        "arguments": {"path": "/tmp/yorha-flint/work/input.txt", "limit": 20}
                    }
                }]
            },
            {
                "role": "tool",
                "tool_call_id": "call_1",
                "name": "read_tool",
                "content": "Flint-1390: cobalt\n"
            }
        ]);
        let rendered = render_template_source(
            template,
            &ChatTemplateContext {
                messages,
                tools: Some(tools),
                add_generation_prompt: true,
                bos_token: String::new(),
                eos_token: String::new(),
                enable_thinking: true,
                reasoning_effort: None,
                reasoning_strength: None,
                reasoning_preservation: ReasoningPreservationContext::new(None),
            },
        )
        .expect("flint template renders");
        assert!(
            rendered.contains("<tool_call>read_tool<arg_key>path</arg_key><arg_value>/tmp/yorha-flint/work/input.txt</arg_value><arg_key>limit</arg_key><arg_value>20</arg_value></tool_call>"),
            "string args stay raw, numbers are JSON, in the order the call gave them:\n{rendered}"
        );
        assert!(
            rendered.contains("<|assistant|><think>Need the file.</think>Opening it.<tool_call>"),
            "reasoning is wrapped, not mixed into content:\n{rendered}"
        );
        assert!(
            rendered.contains("<|observation|><tool_response>Flint-1390: cobalt\n</tool_response>"),
            "tool results use observation/tool_response:\n{rendered}"
        );
        assert!(
            rendered.ends_with("<|assistant|>"),
            "next turn opens the assistant:\n{rendered}"
        );
        assert!(
            !rendered.contains("Need the file.</think>Need the file"),
            "reasoning is not also dumped as content:\n{rendered}"
        );
    }

    #[test]
    fn muse_glimmer_template_replays_calls_results_and_reasoning() {
        let template = include_str!("../tests/fixtures/muse-glimmer-30b.jinja");
        let tools = serde_json::json!([{
            "type": "function",
            "function": {
                "name": "read_tool",
                "description": "Read a file",
                "parameters": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}, "limit": {"type": "integer"}}
                }
            }
        }]);
        let messages = serde_json::json!([
            {"role": "user", "content": "Read input.txt"},
            {
                "role": "assistant",
                "content": "",
                "reasoning_content": "Need the file.",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "read_tool", "arguments": {"path": "/w/input.txt", "limit": 20}}
                }]
            },
            {"role": "tool", "tool_call_id": "call_1", "name": "read_tool", "content": "cobalt"}
        ]);
        let mut ctx = context(true, Some("xhigh"), Some(tools), None);
        ctx.messages = messages;
        let rendered = render_template_source(template, &ctx).expect("muse template renders");
        assert!(
            rendered.contains("Reasoning strength: xhigh."),
            "{rendered}"
        );
        assert!(
            rendered.contains(concat!(
                "<|start|>assistant to=self<|message|>Need the file.<|eom|>",
                "<|start|>assistant to=read_tool<|message|><atem:function_calls>\n",
                "<atem:invoke name=\"read_tool\">\n",
                // In the order the call gave them, as the model wrote them.
                "<atem:parameter name=\"path\">/w/input.txt</atem:parameter>\n",
                "<atem:parameter name=\"limit\">20</atem:parameter>\n",
                "</atem:invoke>\n</atem:function_calls><|eot|>",
                "<|start|>tool read_tool<|message|><tool_output name=\"read_tool\">\ncobalt\n</tool_output><|eot|>",
            )),
            "{rendered}"
        );
        assert!(rendered.ends_with("<|start|>assistant"), "{rendered}");
    }

    #[test]
    fn muse_glimmer_1_5_replays_commentary_and_reads_it_back() {
        // tokenizer.chat_template from unsloth/Muse-Glimmer-1.5-30B-GGUF, revision 29b3d2c3.
        let template = include_str!("../tests/fixtures/muse-glimmer-1.5-30b.jinja");
        let tools = serde_json::json!([{
            "type": "function",
            "function": {
                "name": "read_tool",
                "description": "Read a file",
                "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}
            }
        }]);
        let messages = serde_json::json!([
            {"role": "user", "content": "Read input.txt"},
            {
                "role": "assistant",
                "content": "Reading the file.",
                "reasoning_content": "Need the file.",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "read_tool", "arguments": {"path": "/w/input.txt"}}
                }]
            },
            {"role": "tool", "tool_call_id": "call_1", "name": "read_tool", "content": "cobalt"}
        ]);
        let mut ctx = context(true, Some("low"), Some(tools), None);
        ctx.messages = messages;
        // As `render_template` does: the template marks the assistant turn with `{% generation %}`.
        let rendered = render_template_source(&rewrite_generation_tags(template), &ctx)
            .expect("muse 1.5 template renders");
        // An assistant message with content and tool calls goes back as commentary.
        let turn = concat!(
            "<|start|>assistant to=self<|message|>Need the file.<|eom|>",
            "<|start|>assistant to=commentary<|message|>Reading the file.<|eom|>",
            "<|start|>assistant to=read_tool<|message|><atem:function_calls>\n",
            "<atem:invoke name=\"read_tool\">\n",
            "<atem:parameter name=\"path\">/w/input.txt</atem:parameter>\n",
            "</atem:invoke>\n</atem:function_calls><|eot|>",
        );
        assert!(rendered.contains(turn), "{rendered}");
        assert!(rendered.ends_with("<|start|>assistant"), "{rendered}");

        // The reply the model writes in that shape parses back to the same message.
        let reply = turn
            .strip_prefix("<|start|>assistant")
            .and_then(|reply| reply.strip_suffix("<|eot|>"))
            .unwrap();
        let tool = querymt::chat::Tool {
            tool_type: "function".into(),
            function: querymt::chat::FunctionTool {
                name: "read_tool".into(),
                description: "Read a file".into(),
                parameters: serde_json::json!({"properties": {"path": {"type": "string"}}}),
                strict: None,
            },
        };
        let parsed = crate::chat_format::parse_assistant_format_with_tools(
            reply,
            ReasoningFormat::MuseGlimmer,
            false,
            &[tool],
        );
        assert_eq!(parsed.thinking.as_deref(), Some("Need the file."));
        assert_eq!(parsed.content, "Reading the file.");
        let calls = parsed.tool_calls.expect("the call");
        assert_eq!(calls[0].function.name, "read_tool");
        assert_eq!(calls[0].function.arguments, r#"{"path":"/w/input.txt"}"#);
    }

    #[test]
    fn muse_glimmer_effort_goes_to_reasoning_strength() {
        let template = include_str!("../tests/fixtures/muse-glimmer-30b.jinja");
        // Every level reaches the system prompt as written, so llama.cpp's probe keeps them all.
        let levels = probe_reasoning_levels(template);
        assert_eq!(levels.0, EFFORT_CANDIDATES);
        let render = |effort| {
            let (thinking, level) =
                resolve_thinking(&cfg(None, Some(effort)), false, false, &levels);
            let mut ctx = context(thinking, level, None, None);
            ctx.messages = serde_json::json!([{"role": "user", "content": "Hi"}]);
            render_template_source(template, &ctx).unwrap()
        };
        // Muse Glimmer's levels are low, medium, high and xhigh; `max` takes `xhigh`.
        assert!(render(ReasoningEffort::Max).contains("Reasoning strength: xhigh."));
        assert!(render(ReasoningEffort::Low).contains("Reasoning strength: low."));
        // With thinking off no effort is passed; the template falls back to its own default.
        let (thinking, level) = resolve_thinking(
            &cfg(Some(false), Some(ReasoningEffort::Low)),
            false,
            false,
            &levels,
        );
        assert_eq!((thinking, level), (false, None));
    }
}
