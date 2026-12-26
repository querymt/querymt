use crate::common_chat::{
    GrammarTrigger, ReasoningFormat, ToolGrammar, find_outside_json_strings, inkling,
};
use crate::gbnf::{ExclusionDfa, gbnf_literal};
use querymt::chat::Tool;
use querymt::{FunctionCall, ToolCall};
use serde_json::{Map, Value};
use std::collections::HashSet;

#[derive(Debug, Clone, Default)]
pub(crate) struct ParsedFormat {
    pub content: String,
    pub thinking: Option<String>,
    pub tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) enum ParsedDelta {
    Content(String),
    Thinking(String),
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum ToolFormat {
    Qwen3,
    QwenFunction,
    Flint,
    /// Muse Glimmer: `<|start|>assistant to=NAME<|message|><atem:function_calls>…`.
    MuseGlimmer,
    Ministral3,
    Lfm2,
    FunctionGemma,
    Gemma4,
    /// `<|message_model|>NAME<|content_invoke_tool_json|>{"name":NAME,"args":{…}}<|end_message|>`
    Inkling,
}

impl ToolFormat {
    pub(crate) fn detect(
        template: &str,
        architecture: Option<&str>,
        model_name: Option<&str>,
    ) -> Option<Self> {
        if template.contains(inkling::TOOL_JSON) {
            Some(Self::Inkling)
        } else if muse::is_muse(template) {
            Some(Self::MuseGlimmer)
        } else if template.contains("<|tool_call_start|>") {
            Some(Self::Lfm2)
        } else if template.contains("[TOOL_CALLS]") || template.contains("[ARGS]") {
            Some(Self::Ministral3)
        } else if template.contains("<start_function_call>") {
            Some(Self::FunctionGemma)
        } else if template.contains("<|tool_call>") || template.contains("<tool_call|>") {
            Some(Self::Gemma4)
        } else if template.contains("<function=") || template.contains("<parameter=") {
            Some(Self::QwenFunction)
        } else if template.contains(flint::CALL_OPEN)
            && template.contains(flint::KEY_OPEN)
            && template.contains(flint::VALUE_OPEN)
        {
            Some(Self::Flint)
        } else if template.contains("<tool_call>") && template.contains("arguments") {
            Some(Self::Qwen3)
        } else {
            detect_from_hints(architecture, model_name)
        }
    }

    pub(crate) fn grammar(self, tools: &[Tool]) -> Option<ToolGrammar> {
        match self {
            Self::Qwen3 => qwen3_tool_grammar(tools),
            Self::QwenFunction => qwen_function_tool_grammar(tools),
            Self::Flint => flint_tool_grammar(tools),
            Self::MuseGlimmer => muse_tool_grammar(tools),
            Self::Ministral3 => ministral_tool_grammar(tools),
            Self::Lfm2 => lfm2_tool_grammar(tools),
            Self::FunctionGemma => function_gemma_tool_grammar(tools),
            Self::Gemma4 => gemma4_tool_grammar(tools),
            Self::Inkling => inkling_tool_grammar(tools),
        }
    }
}

#[cfg(test)]
pub(crate) fn parse_assistant_format(text: &str) -> ParsedFormat {
    parse_assistant_format_with_state(text, ReasoningFormat::ThinkTags, false)
}

pub(crate) fn parse_assistant_format_with_state(
    text: &str,
    reasoning_format: ReasoningFormat,
    starts_in_thinking: bool,
) -> ParsedFormat {
    parse_assistant_format_with_tools(text, reasoning_format, starts_in_thinking, &[])
}

/// Like [`parse_assistant_format_with_state`], but uses the tool schemas so
/// that string parameters are returned exactly as the model wrote them.
pub(crate) fn parse_assistant_format_with_tools(
    text: &str,
    reasoning_format: ReasoningFormat,
    starts_in_thinking: bool,
    tools: &[Tool],
) -> ParsedFormat {
    if reasoning_format == ReasoningFormat::Inkling {
        return parse_inkling_blocks(text);
    }
    if reasoning_format == ReasoningFormat::MuseGlimmer {
        return parse_muse_reply(text, tools);
    }
    let (thinking, without_thinking) =
        extract_reasoning_blocks(text, reasoning_format, starts_in_thinking);
    let (calls, remaining) = extract_tool_calls(&without_thinking, tools);
    let content = strip_tool_blocks(&remaining).trim().to_string();

    ParsedFormat {
        content,
        thinking,
        tool_calls: calls,
    }
}

fn detect_from_hints(architecture: Option<&str>, model_name: Option<&str>) -> Option<ToolFormat> {
    let architecture = architecture.unwrap_or_default().to_ascii_lowercase();
    let model_name = model_name.unwrap_or_default().to_ascii_lowercase();
    let combined = format!("{architecture} {model_name}");

    if combined.contains("inkling") {
        return Some(ToolFormat::Inkling);
    }
    if combined.contains("flint") {
        return Some(ToolFormat::Flint);
    }
    if combined.contains("functiongemma") || combined.contains("function-gemma") {
        return Some(ToolFormat::FunctionGemma);
    }
    if combined.contains("gemma-4") || combined.contains("gemma4") {
        return Some(ToolFormat::Gemma4);
    }
    if combined.contains("lfm") {
        return Some(ToolFormat::Lfm2);
    }
    if combined.contains("ministral") {
        return Some(ToolFormat::Ministral3);
    }
    if combined.contains("qwen3.5")
        || combined.contains("qwen3.6")
        || combined.contains("qwen 3.5")
        || combined.contains("qwen 3.6")
        || combined.contains("qwen-3.5")
        || combined.contains("qwen-3.6")
        || combined.contains("qwen35")
        || combined.contains("qwen36")
    {
        return Some(ToolFormat::QwenFunction);
    }
    if combined.contains("qwen3") || combined.contains("qwen 3") || combined.contains("qwen-3") {
        return Some(ToolFormat::Qwen3);
    }
    None
}

fn extract_reasoning_blocks(
    text: &str,
    reasoning_format: ReasoningFormat,
    starts_in_thinking: bool,
) -> (Option<String>, String) {
    let open_tag = reasoning_format.open_tag();
    let close_tag = reasoning_format.close_tag();
    // Ends an unclosed reasoning block; from it on the text is tool calls, kept whole.
    let tool_tag = reasoning_format.tool_calls_tag();
    let find_tool = |text: &str| tool_tag.and_then(|tag| text.find(tag));
    let mut rest = text;
    let mut output = String::with_capacity(text.len());
    let mut reasoning = String::new();
    let mut in_thinking = starts_in_thinking;

    if starts_in_thinking
        && let ReasoningFormat::GemmaChannel {
            implicit_leading_reasoning_prefix: true,
        } = reasoning_format
    {
        rest = rest.strip_prefix("thought\n").unwrap_or(rest);
    }

    let mut push_reasoning = |block: &str| {
        let block = reasoning_format.strip_reasoning_prefix(block.trim());
        if !reasoning.is_empty() && !block.is_empty() {
            reasoning.push('\n');
        }
        reasoning.push_str(block.trim());
    };

    while !rest.is_empty() {
        if in_thinking {
            let close = rest.find(close_tag);
            match (close, find_tool(rest)) {
                (Some(end), tool) if tool.is_none_or(|tool| end < tool) => {
                    push_reasoning(&rest[..end]);
                    rest = &rest[end + close_tag.len()..];
                    in_thinking = false;
                }
                (_, Some(tool)) => {
                    push_reasoning(&rest[..tool]);
                    output.push_str(&rest[tool..]);
                    rest = "";
                }
                _ => {
                    push_reasoning(rest);
                    rest = "";
                }
            }
            continue;
        }

        match (rest.find(open_tag), find_tool(rest)) {
            (Some(start), tool) if tool.is_none_or(|tool| start < tool) => {
                output.push_str(&rest[..start]);
                rest = &rest[start + open_tag.len()..];
                in_thinking = true;
            }
            _ => {
                output.push_str(rest);
                break;
            }
        }
    }

    let thinking = (!reasoning.trim().is_empty()).then(|| reasoning.trim().to_string());
    (thinking, output)
}

/// Returns the parsed calls and the text with Qwen function-call blocks
/// removed. Those blocks are located structurally, so tool arguments that
/// themselves contain markers such as `</tool_call>` or `[TOOL_CALLS]` neither
/// end the call early nor leak into the other extractors.
fn extract_tool_calls(text: &str, tools: &[Tool]) -> (Option<Vec<ToolCall>>, String) {
    let spans = scan_qwen_function_calls(text, tools);
    let mut remaining = String::with_capacity(text.len());
    let mut qwen_calls = Vec::new();
    let mut cursor = 0;
    for span in spans {
        remaining.push_str(&text[cursor..span.start]);
        cursor = span.end;
        qwen_calls.extend(span.call);
    }
    remaining.push_str(&text[cursor..]);

    // FunctionGemma and Gemma 4 calls are cut out where their parsers end them: a value may
    // hold the closing marker, which `strip_tool_blocks` would take for the end of the call.
    let (function_gemma_calls, remaining) = extract_function_gemma_tool_calls(&remaining, tools);
    let (gemma4_calls, remaining) = extract_gemma4_tool_calls(&remaining);

    let mut calls = Vec::new();
    calls.extend(extract_qwen_json_tool_calls(&remaining));
    calls.extend(qwen_calls);
    calls.extend(extract_ministral_tool_calls(&remaining));
    calls.extend(extract_lfm2_tool_calls(&remaining));
    calls.extend(function_gemma_calls);
    calls.extend(gemma4_calls);
    ((!calls.is_empty()).then_some(calls), remaining)
}

fn tool_names_rule(tools: &[Tool]) -> Option<String> {
    (!tools.is_empty()).then(|| {
        tools
            .iter()
            .map(|tool| gbnf_literal(&tool.function.name))
            .collect::<Vec<_>>()
            .join(" | ")
    })
}

fn qwen3_tool_grammar(tools: &[Tool]) -> Option<ToolGrammar> {
    // The name is a JSON string in `{"name": "glob", ...}`.
    let names = (!tools.is_empty()).then(|| {
        tools
            .iter()
            .map(|tool| {
                let json = serde_json::to_string(&tool.function.name).unwrap_or_default();
                gbnf_literal(&json)
            })
            .collect::<Vec<_>>()
            .join(" | ")
    })?;
    Some(ToolGrammar {
        grammar: format!(
            r#"root ::= qwen-tool-call+
qwen-tool-call ::= "<tool_call>" ws "{{" ws "\"name\"" ws ":" ws tool-name ws "," ws "\"arguments\"" ws ":" ws object ws "}}" ws "</tool_call>" ws

tool-name ::= {names}
{json_rules}"#,
            json_rules = json_gbnf_rules(),
        ),
        root: "root",
        lazy: true,
        triggers: word_trigger("<tool_call>"),
        format: ToolFormat::Qwen3,
    })
}

fn qwen_function_tool_grammar(tools: &[Tool]) -> Option<ToolGrammar> {
    let tool_rules = qwen_function_tool_rules(tools)?;
    Some(ToolGrammar {
        grammar: format!(
            r#"root ::= toolcall+
toolcall ::= "<tool_call>\n" tool-alt "</tool_call>"
tool-alt ::= {tool_rules}
json-string ::= "\"" json-characters "\""
json-characters ::= ([^"\\] | "\\" json-escape)*
json-escape ::= ["\\/bfnrt] | "u" [0-9a-fA-F] [0-9a-fA-F] [0-9a-fA-F] [0-9a-fA-F]
json-number ::= "-"? ([0-9] | [1-9] [0-9]*) ("." [0-9]+)? ([eE] [+-]? [0-9]+)?
json-array ::= "[" ws (json-value (ws "," ws json-value)*)? ws "]"
json-member ::= json-string ws ":" ws json-value
json-object ::= "{{" ws (json-member (ws "," ws json-member)*)? ws "}}"
json-value ::= json-object | json-array | json-string | json-number | "true" | "false" | "null"
identifier ::= [A-Za-z_][A-Za-z0-9_-]*
ws ::= [ \t\n\r]*
{value_text_rules}
{tool_specific_rules}"#,
            tool_rules = tool_rules.root_alternation,
            // String values may contain anything (including `<`) except the
            // exact closing tag that follows them.
            value_text_rules = ExclusionDfa::new("</parameter>").rules("value-text"),
            tool_specific_rules = tool_rules.rules,
        ),
        root: "root",
        lazy: true,
        triggers: word_trigger("<tool_call>"),
        format: ToolFormat::QwenFunction,
    })
}

fn flint_tool_grammar(tools: &[Tool]) -> Option<ToolGrammar> {
    let tool_rules = flint_tool_rules(tools)?;
    use flint::*;
    Some(ToolGrammar {
        grammar: format!(
            r#"root ::= call (ws call)* ws
call ::= "{CALL_OPEN}" ws tool-alt ws "{CALL_CLOSE}"
tool-alt ::= {tool_rules}
json-string ::= "\"" json-characters "\""
json-characters ::= ([^"\\] | "\\" json-escape)*
json-escape ::= ["\\/bfnrt] | "u" [0-9a-fA-F] [0-9a-fA-F] [0-9a-fA-F] [0-9a-fA-F]
json-number ::= "-"? ([0-9] | [1-9] [0-9]*) ("." [0-9]+)? ([eE] [+-]? [0-9]+)?
json-array ::= "[" ws (json-value (ws "," ws json-value)*)? ws "]"
json-member ::= json-string ws ":" ws json-value
json-object ::= "{{" ws (json-member (ws "," ws json-member)*)? ws "}}"
json-value ::= json-object | json-array | json-string | json-number | "true" | "false" | "null"
ws ::= [ \t\n\r]*
{value_text_rules}
{tool_specific_rules}"#,
            tool_rules = tool_rules.root_alternation,
            value_text_rules = ExclusionDfa::new(VALUE_CLOSE).rules("value-text"),
            tool_specific_rules = tool_rules.rules,
        ),
        root: "root",
        lazy: true,
        triggers: word_trigger(CALL_OPEN),
        format: ToolFormat::Flint,
    })
}

fn flint_tool_rules(tools: &[Tool]) -> Option<ToolRuleSet> {
    if tools.is_empty() {
        return None;
    }
    use flint::*;
    let mut root_rules = Vec::with_capacity(tools.len());
    let mut rule_blocks = Vec::new();
    for (tool_index, tool) in tools.iter().enumerate() {
        let prefix = format!("flint-{tool_index}");
        let call_rule = format!("{prefix}-call");
        let schema = &tool.function.parameters;
        let required = required_params(schema);
        let mut required_refs = Vec::new();
        let mut optional_refs = Vec::new();
        if let Some(props) = schema.get("properties").and_then(|v| v.as_object()) {
            for (param_name, param_schema) in props {
                let param_rule = format!("{prefix}-{}-param", sanitize_rule_name(param_name));
                let value_rule = format!("{prefix}-{}-value", sanitize_rule_name(param_name));
                let value_expr = parameter_value_expr(param_schema, &value_rule);
                rule_blocks.push(format!(
                    "{value_rule} ::= {value_expr}\n{param_rule} ::= \"{KEY_OPEN}{param_name}{KEY_CLOSE}\" ws \"{VALUE_OPEN}\" {value_rule} \"{VALUE_CLOSE}\" ws"
                ));
                if required.contains(param_name.as_str()) {
                    required_refs.push(param_rule);
                } else {
                    optional_refs.push(param_rule);
                }
            }
        }
        // Required parameters stay in schema order (llama.cpp's tagged autoparser).
        // Optional parameters may appear in any order and number, including repeats.
        let mut params = String::new();
        if !required_refs.is_empty() {
            params.push(' ');
            params.push_str(&required_refs.join(" "));
        }
        if !optional_refs.is_empty() {
            let opt_rule = format!("{prefix}-opt");
            rule_blocks.push(format!("{opt_rule} ::= {}", optional_refs.join(" | ")));
            params.push(' ');
            params.push_str(&opt_rule);
            params.push('*');
        }
        rule_blocks.push(format!(
            "{call_rule} ::= \"{}\"{params}",
            tool.function.name
        ));
        root_rules.push(call_rule);
    }
    Some(ToolRuleSet {
        root_alternation: root_rules.join(" | "),
        rules: rule_blocks.join("\n"),
    })
}

pub(crate) mod flint {
    pub(crate) const CALL_OPEN: &str = "<tool_call>";
    pub(crate) const CALL_CLOSE: &str = "</tool_call>";
    pub(crate) const KEY_OPEN: &str = "<arg_key>";
    pub(crate) const KEY_CLOSE: &str = "</arg_key>";
    pub(crate) const VALUE_OPEN: &str = "<arg_value>";
    pub(crate) const VALUE_CLOSE: &str = "</arg_value>";
}

pub(crate) fn parse_flint_reply(
    text: &str,
    starts_in_thinking: bool,
    tools: &[Tool],
) -> ParsedFormat {
    let (deltas, bodies) =
        crate::common_chat::FlintStreamParser::new(starts_in_thinking).push(text, false);
    let mut content = String::new();
    let mut thinking = String::new();
    for delta in deltas {
        match delta {
            ParsedDelta::Content(part) => content.push_str(&part),
            ParsedDelta::Thinking(part) => thinking.push_str(&part),
        }
    }
    let calls: Vec<_> = bodies
        .iter()
        .enumerate()
        .filter_map(|(index, body)| parse_flint_call(body, index, tools))
        .collect();
    ParsedFormat {
        content: content.trim().to_string(),
        thinking: (!thinking.trim().is_empty()).then(|| thinking.trim().to_string()),
        tool_calls: (!calls.is_empty()).then_some(calls),
    }
}

fn parse_flint_call(body: &str, index: usize, tools: &[Tool]) -> Option<ToolCall> {
    use flint::*;
    let (name, mut rest) = body.split_at(body.find('<').unwrap_or(body.len()));
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_whitespace) {
        return None;
    }
    let mut arguments = Map::new();
    while !rest.trim_start().is_empty() {
        let (key, after_key) = rest
            .trim_start()
            .strip_prefix(KEY_OPEN)?
            .split_once(KEY_CLOSE)?;
        let (value, after_value) = after_key
            .trim_start()
            .strip_prefix(VALUE_OPEN)?
            .split_once(VALUE_CLOSE)?;
        let key = key.trim();
        if key.is_empty() || key.contains('<') {
            return None;
        }
        arguments.insert(
            key.to_string(),
            coerce_param_value(value, param_schema(tools, name, key)),
        );
        rest = after_value;
    }
    Some(ToolCall {
        id: format!("{}_{index}", stable_tool_call_id(name, body)),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: name.to_string(),
            arguments: Value::Object(arguments).to_string(),
        },
    })
}

/// The tool calls of a Muse Glimmer reply, as llama.cpp's `common/parsers/muse-glimmer.cpp`
/// constrains them: each call is a ` to=NAME` message holding one ATEM block that invokes
/// NAME, further calls follow after `<|eom|>`, and arguments come in any order, strings as
/// written and other types as JSON. The grammar starts at the ATEM block (see
/// [`muse::CALLS_OPEN`]), so the first call's header comes before it.
fn muse_tool_grammar(tools: &[Tool]) -> Option<ToolGrammar> {
    if tools.is_empty() {
        return None;
    }
    use muse::*;
    let mut alternatives = Vec::with_capacity(tools.len());
    let mut more = Vec::with_capacity(tools.len());
    let mut rules = Vec::new();
    for (tool_index, tool) in tools.iter().enumerate() {
        let prefix = format!("muse-{tool_index}");
        let mut args = Vec::new();
        if let Some(props) = tool
            .function
            .parameters
            .get("properties")
            .and_then(Value::as_object)
        {
            for (name, schema) in props {
                let rule = format!("{prefix}-{}", sanitize_rule_name(name));
                // The value sits inside the sequence, so alternatives (`"true" | "false"`, an
                // enum) are grouped; a single item stays as it is.
                let value = parameter_value_expr(schema, &rule);
                let value = if value.contains(" | ") {
                    format!("( {value} )")
                } else {
                    value
                };
                rules.push(format!(
                    "{rule} ::= {} {value} {} ws",
                    gbnf_literal(&format!("{PARAM_OPEN}{name}\">")),
                    gbnf_literal(PARAM_CLOSE),
                ));
                args.push(rule);
            }
        }
        let args = if args.is_empty() {
            String::new()
        } else {
            rules.push(format!("{prefix}-arg ::= {}", args.join(" | ")));
            format!(" {prefix}-arg*")
        };
        rules.push(format!(
            "{prefix}-call ::= {} ws{args} {}",
            gbnf_literal(&format!("{INVOKE_OPEN}{}\">", tool.function.name)),
            gbnf_literal(INVOKE_CLOSE),
        ));
        // A further call's header names the tool its block invokes.
        rules.push(format!(
            "{prefix}-more ::= {} {} ws {prefix}-call ws {}",
            gbnf_literal(&format!(
                "{EOM}{START}assistant to={}{MESSAGE}",
                tool.function.name
            )),
            gbnf_literal(CALLS_OPEN),
            gbnf_literal(CALLS_CLOSE),
        ));
        alternatives.push(format!("{prefix}-call"));
        more.push(format!("{prefix}-more"));
    }
    Some(ToolGrammar {
        grammar: format!(
            r#"root ::= {calls_open} ws muse-call ws {calls_close} muse-more*
muse-call ::= {alternatives}
muse-more ::= {more}
json-string ::= "\"" json-characters "\""
json-characters ::= ([^"\\] | "\\" json-escape)*
json-escape ::= ["\\/bfnrt] | "u" [0-9a-fA-F] [0-9a-fA-F] [0-9a-fA-F] [0-9a-fA-F]
json-number ::= "-"? ([0-9] | [1-9] [0-9]*) ("." [0-9]+)? ([eE] [+-]? [0-9]+)?
json-array ::= "[" ws (json-value (ws "," ws json-value)*)? ws "]"
json-member ::= json-string ws ":" ws json-value
json-object ::= "{{" ws (json-member (ws "," ws json-member)*)? ws "}}"
json-value ::= json-object | json-array | json-string | json-number | "true" | "false" | "null"
ws ::= [ \t\n\r]*
{value_text}
{rules}"#,
            calls_open = gbnf_literal(CALLS_OPEN),
            calls_close = gbnf_literal(CALLS_CLOSE),
            alternatives = alternatives.join(" | "),
            more = more.join(" | "),
            value_text = ExclusionDfa::new(PARAM_CLOSE).rules("value-text"),
            rules = rules.join("\n"),
        ),
        root: "root",
        lazy: true,
        triggers: word_trigger(CALLS_OPEN),
        format: ToolFormat::MuseGlimmer,
    })
}

/// Markers of the Muse Glimmer message format.
pub(crate) mod muse {
    pub(crate) const START: &str = "<|start|>";
    pub(crate) const MESSAGE: &str = "<|message|>";
    /// Ends a message after which the turn goes on.
    pub(crate) const EOM: &str = "<|eom|>";
    /// Ends the turn; an end-of-generation token that normally never reaches the text.
    pub(crate) const EOT: &str = "<|eot|>";
    pub(crate) const CALLS_OPEN: &str = "<atem:function_calls>";
    pub(crate) const CALLS_CLOSE: &str = "</atem:function_calls>";
    pub(crate) const INVOKE_OPEN: &str = "<atem:invoke name=\"";
    pub(crate) const INVOKE_CLOSE: &str = "</atem:invoke>";
    pub(crate) const PARAM_OPEN: &str = "<atem:parameter name=\"";
    pub(crate) const PARAM_CLOSE: &str = "</atem:parameter>";
    /// The recipient of reasoning messages.
    pub(crate) const SELF: &str = "self";
    /// The recipient of the answer; a message without one is for the user too.
    pub(crate) const USER: &str = "user";
    /// The recipient of user-visible updates written while the turn goes on, before or between
    /// tool calls (Muse Glimmer 1.5; llama.cpp's Muse Spark parser reads them as content).
    pub(crate) const COMMENTARY: &str = "commentary";

    /// Whether a chat template is Muse Glimmer's, by llama.cpp's test in `common/chat.cpp`.
    pub(crate) fn is_muse(template: &str) -> bool {
        template.contains(CALLS_OPEN) && template.contains(EOM)
    }
}

/// Reasoning, answer and tool calls of a Muse Glimmer reply (see [`MuseStreamParser`]).
///
/// [`MuseStreamParser`]: crate::common_chat::MuseStreamParser
pub(crate) fn parse_muse_reply(text: &str, tools: &[Tool]) -> ParsedFormat {
    let (deltas, calls) = crate::common_chat::MuseStreamParser::default().push(text, false);
    let mut content = String::new();
    let mut thinking = String::new();
    for delta in deltas {
        match delta {
            ParsedDelta::Content(part) => content.push_str(&part),
            ParsedDelta::Thinking(part) => thinking.push_str(&part),
        }
    }
    let calls: Vec<_> = calls
        .iter()
        .enumerate()
        .filter_map(|(index, body)| parse_muse_call(body, index, tools))
        .collect();
    ParsedFormat {
        content: content.trim().to_string(),
        thinking: (!thinking.trim().is_empty()).then(|| thinking.trim().to_string()),
        tool_calls: (!calls.is_empty()).then_some(calls),
    }
}

/// One ATEM block: `<atem:function_calls><atem:invoke name="NAME"><atem:parameter
/// name="KEY">VALUE</atem:parameter>…</atem:invoke></atem:function_calls>`. The invoke names
/// the tool; llama.cpp's grammar makes it the message's recipient too.
fn parse_muse_call(body: &str, index: usize, tools: &[Tool]) -> Option<ToolCall> {
    use muse::*;
    let rest = body
        .trim_start()
        .strip_prefix(CALLS_OPEN)?
        .trim_start()
        .strip_prefix(INVOKE_OPEN)?;
    let (name, mut rest) = rest.split_once("\">")?;
    if name.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    let mut arguments = Map::new();
    loop {
        rest = rest.trim_start();
        let Some(param) = rest.strip_prefix(PARAM_OPEN) else {
            rest.strip_prefix(INVOKE_CLOSE)?;
            break;
        };
        let (key, after_key) = param.split_once("\">")?;
        let (value, after_value) = after_key.split_once(PARAM_CLOSE)?;
        arguments.insert(
            key.to_string(),
            coerce_param_value(value, param_schema(tools, name, key)),
        );
        rest = after_value;
    }
    Some(ToolCall {
        id: format!("{}_{index}", stable_tool_call_id(name, body)),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: name.to_string(),
            arguments: Value::Object(arguments).to_string(),
        },
    })
}

fn ministral_tool_grammar(tools: &[Tool]) -> Option<ToolGrammar> {
    let names = tool_names_rule(tools)?;
    Some(ToolGrammar {
        grammar: format!(
            r#"root ::= ministral-call+
ministral-call ::= "[TOOL_CALLS]" tool-name "[ARGS]" object ws
tool-name ::= {names}
{json_rules}"#,
            json_rules = json_gbnf_rules(),
        ),
        root: "root",
        lazy: true,
        triggers: word_trigger("[TOOL_CALLS]"),
        format: ToolFormat::Ministral3,
    })
}

fn lfm2_tool_grammar(tools: &[Tool]) -> Option<ToolGrammar> {
    let names = tool_names_rule(tools)?;
    Some(ToolGrammar {
        grammar: format!(
            r#"root ::= "<|tool_call_start|>" "[" lfm-call ("," ws lfm-call)* "]" "<|tool_call_end|>" ws
lfm-call ::= tool-name "(" ws (kwarg ("," ws kwarg)*)? ws ")"
kwarg ::= identifier ws "=" ws value
tool-name ::= {names}
identifier ::= [A-Za-z_][A-Za-z0-9_-]*
{json_rules}"#,
            json_rules = json_gbnf_rules(),
        ),
        root: "root",
        lazy: true,
        triggers: word_trigger("<|tool_call_start|>"),
        format: ToolFormat::Lfm2,
    })
}

fn function_gemma_tool_grammar(tools: &[Tool]) -> Option<ToolGrammar> {
    let names = tool_names_rule(tools)?;
    // Escaped values may contain anything except the closing `<escape>`.
    let value_text_rules = ExclusionDfa::new("<escape>").rules("value-text");
    Some(ToolGrammar {
        grammar: format!(
            r#"root ::= gemma-fn-call+
gemma-fn-call ::= "<start_function_call>" "call:" tool-name "{{" ws (gemma-param ("," ws gemma-param)*)? ws "}}" "<end_function_call>" ws
gemma-param ::= identifier ws ":" ws "<escape>" value-text "<escape>"
identifier ::= [A-Za-z_][A-Za-z0-9_-]*
tool-name ::= {names}
ws ::= [ \t\n\r]*
{value_text_rules}"#
        ),
        root: "root",
        lazy: true,
        triggers: word_trigger("<start_function_call>"),
        format: ToolFormat::FunctionGemma,
    })
}

fn gemma4_tool_grammar(tools: &[Tool]) -> Option<ToolGrammar> {
    let names = tool_names_rule(tools)?;
    // Strings are delimited by `<|"|>` and carry raw text: no JSON escaping,
    // and a plain `"` is fine. Only the closing delimiter is excluded.
    let text_rules = ExclusionDfa::new("<|\"|>").rules("gemma4-text");
    Some(ToolGrammar {
        grammar: format!(
            r#"root ::= gemma4-call+
gemma4-call ::= "<|tool_call>" "call:" tool-name gemma4-object "<tool_call|>" ws
gemma4-object ::= "{{" ws (gemma4-member ("," ws gemma4-member)*)? ws "}}"
gemma4-member ::= identifier ws ":" ws gemma4-value
gemma4-array ::= "[" ws (gemma4-value ("," ws gemma4-value)*)? ws "]"
gemma4-value ::= gemma4-object | gemma4-array | gemma4-string | number | "true" | "false" | "null"
gemma4-string ::= "<|\"|>" gemma4-text "<|\"|>"
identifier ::= [A-Za-z_][A-Za-z0-9_-]*
tool-name ::= {names}
number ::= "-"? ([0-9] | [1-9] [0-9]*) ("." [0-9]+)? ([eE] [+-]? [0-9]+)?
ws ::= [ \t\n\r]*
{text_rules}"#,
        ),
        root: "root",
        lazy: true,
        triggers: word_trigger("<|tool_call>"),
        format: ToolFormat::Gemma4,
    })
}

/// Inkling writes a call as `<|message_model|>NAME<|content_invoke_tool_json|>{"name":"NAME",
/// "args":{…}}<|end_message|>`. The grammar starts at the `<|content_invoke_tool_json|>` marker
/// (the trigger), after the header and the name the model has already written, so the first
/// name is not constrained here; the name inside the JSON is. A following call repeats the
/// header and the name; some models write no name there, so it is optional.
fn inkling_tool_grammar(tools: &[Tool]) -> Option<ToolGrammar> {
    let names = tool_names_rule(tools)?;
    // The name is a JSON string in `{"name":"glob",...}`.
    let json_names = tools
        .iter()
        .map(|tool| {
            let json = serde_json::to_string(&tool.function.name).unwrap_or_default();
            gbnf_literal(&json)
        })
        .collect::<Vec<_>>()
        .join(" | ");
    Some(ToolGrammar {
        grammar: format!(
            r#"root ::= inkling-call inkling-next* "{stop}"?
inkling-call ::= "{tool_json}" "{{\"name\":" json-tool-name ",\"args\":" object "}}" "{end}"
inkling-next ::= "{header}" tool-name? inkling-call
tool-name ::= {names}
json-tool-name ::= {json_names}
{json_rules}"#,
            stop = inkling::STOP,
            tool_json = inkling::TOOL_JSON,
            end = inkling::END,
            header = inkling::HEADER,
            json_rules = json_gbnf_rules(),
        ),
        root: "root",
        lazy: true,
        triggers: word_trigger(inkling::TOOL_JSON),
        format: ToolFormat::Inkling,
    })
}

/// Read a reply in the Inkling block format: reasoning, answer text and tool calls.
///
/// A block starts at `<|message_model|>` and ends at `<|end_message|>`, or at the end of the
/// text when the reply was cut. Text before the first header is read as answer text.
pub(crate) fn parse_inkling_blocks(text: &str) -> ParsedFormat {
    fn join(into: &mut String, piece: &str) {
        let piece = piece.replace(inkling::STOP, "");
        let piece = piece.trim();
        if piece.is_empty() {
            return;
        }
        if !into.is_empty() {
            into.push('\n');
        }
        into.push_str(piece);
    }
    /// The text after the next header in `text`, where the next block starts.
    fn next_block(text: &str) -> Option<&str> {
        text.find(inkling::HEADER)
            .map(|pos| &text[pos + inkling::HEADER.len()..])
    }
    /// A text block's body up to `<|end_message|>`, and what follows the block.
    fn until_end(block: &str) -> (&str, &str) {
        match block.find(inkling::END) {
            Some(end) => (&block[..end], &block[end + inkling::END.len()..]),
            None => (block, ""),
        }
    }

    let mut content = String::new();
    let mut thinking = String::new();
    let mut calls = Vec::new();

    // What comes before the first header belongs to no block.
    let first_end = text.find(inkling::HEADER).unwrap_or(text.len());
    join(&mut content, &text[..first_end]);
    let mut block = next_block(text);
    while let Some(rest) = block {
        block = if let Some(body) = rest.strip_prefix(inkling::THINK) {
            let (body, after) = until_end(body);
            join(&mut thinking, body);
            next_block(after)
        } else if let Some(body) = rest.strip_prefix(inkling::TEXT) {
            let (body, after) = until_end(body);
            join(&mut content, body);
            next_block(after)
        } else if let Some((header_name, json)) = rest
            .split_once(inkling::TOOL_JSON)
            .filter(|(name, _)| !name.contains(inkling::END) && !name.contains(inkling::HEADER))
        {
            // The call's JSON is read as one value before any framing after it, so marker
            // text inside its strings is argument data.
            let mut values = serde_json::Deserializer::from_str(json).into_iter::<Value>();
            match values.next() {
                Some(Ok(value)) => {
                    let end = values.byte_offset();
                    if let Some(call) =
                        parse_inkling_call(header_name.trim(), json[..end].trim(), &value)
                    {
                        calls.push(call);
                    }
                    next_block(&json[end..])
                }
                // The reply was cut off inside the call: everything after the marker is the
                // unfinished call, not framing. The call is dropped, earlier ones are kept.
                None => None,
                Some(Err(error)) if error.is_eof() => None,
                // Not valid JSON: the block ends at the first end marker outside its strings.
                Some(Err(_)) => find_outside_json_strings(json, inkling::END)
                    .and_then(|end| next_block(&json[end + inkling::END.len()..])),
            }
        } else {
            next_block(rest)
        };
    }

    ParsedFormat {
        content,
        thinking: (!thinking.is_empty()).then_some(thinking),
        tool_calls: (!calls.is_empty()).then_some(calls),
    }
}

/// One call: `{"name":"NAME","args":{…}}`. The name of the header is used when the JSON has none.
fn parse_inkling_call(header_name: &str, raw: &str, value: &Value) -> Option<ToolCall> {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or(header_name)
        .to_string();
    if name.is_empty() {
        return None;
    }
    let arguments = value
        .get("args")
        .or_else(|| value.get("arguments"))
        .map(json_arguments_to_string)
        .unwrap_or_else(|| "{}".to_string());
    Some(ToolCall {
        id: stable_tool_call_id(&name, raw),
        call_type: "function".to_string(),
        function: FunctionCall { name, arguments },
    })
}

struct ToolRuleSet {
    root_alternation: String,
    rules: String,
}

fn qwen_function_tool_rules(tools: &[Tool]) -> Option<ToolRuleSet> {
    if tools.is_empty() {
        return None;
    }

    let mut root_rules = Vec::with_capacity(tools.len());
    let mut rule_blocks = Vec::new();

    for (tool_index, tool) in tools.iter().enumerate() {
        let prefix = format!("qwen-fn-{tool_index}");
        let call_rule = format!("{prefix}-call");
        let schema = &tool.function.parameters;
        let required = required_params(schema);
        let mut parameter_refs = Vec::new();

        if let Some(props) = schema.get("properties").and_then(|v| v.as_object()) {
            for (param_name, param_schema) in props {
                let param_rule = format!("{prefix}-{}-param", sanitize_rule_name(param_name));
                let value_rule = format!("{prefix}-{}-value", sanitize_rule_name(param_name));
                let value_expr = parameter_value_expr(param_schema, &value_rule);
                let block = format!(
                    "{value_rule} ::= {value_expr}\n{param_rule} ::= \"<parameter={param_name}>\\n\" {value_rule} \"\\n</parameter>\\n\""
                );
                rule_blocks.push(block);
                if required.contains(param_name.as_str()) {
                    parameter_refs.push(param_rule);
                } else {
                    parameter_refs.push(format!("({param_rule})?"));
                }
            }
        }

        let params = if parameter_refs.is_empty() {
            String::new()
        } else {
            format!(" {}", parameter_refs.join(" "))
        };
        rule_blocks.push(format!(
            "{call_rule} ::= \"<function={}>\\n\"{params} \"</function>\\n\"",
            tool.function.name
        ));
        root_rules.push(call_rule);
    }

    Some(ToolRuleSet {
        root_alternation: root_rules.join(" | "),
        rules: rule_blocks.join("\n"),
    })
}

pub(crate) fn required_params(schema: &Value) -> HashSet<&str> {
    schema
        .get("required")
        .and_then(|value| value.as_array())
        .map(|items| items.iter().filter_map(|value| value.as_str()).collect())
        .unwrap_or_default()
}

/// Declared JSON-schema types, whether `type` is a single string or an array.
fn schema_types(schema: &Value) -> impl Iterator<Item = &str> {
    let ty = schema.get("type");
    ty.and_then(Value::as_str).into_iter().chain(
        ty.and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    )
}

/// True when the schema allows a string, i.e. the value must reach the tool
/// verbatim instead of being coerced through JSON.
fn is_text_param(schema: &Value) -> bool {
    schema_types(schema).any(|t| t == "string")
}

/// Value for a text parameter: the raw text, except a literal `null` when
/// the schema explicitly allows `"null"`, and the JSON of an enum value that is
/// not a string (`0` of `["auto", 0]`), which is that value.
fn text_param_value(raw: &str, schema: &Value) -> Value {
    if raw == "null" && schema_types(schema).any(|t| t == "null") {
        return Value::Null;
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array)
        && !values.iter().any(|value| value.as_str() == Some(raw))
        && let Ok(value) = serde_json::from_str::<Value>(raw)
        && !value.is_string()
        && values.contains(&value)
    {
        return value;
    }
    Value::String(raw.to_string())
}

/// Look up the JSON schema of parameter `param` of tool `tool`, if declared.
fn param_schema<'a>(tools: &'a [Tool], tool: &str, param: &str) -> Option<&'a Value> {
    tools
        .iter()
        .find(|t| t.function.name == tool)?
        .function
        .parameters
        .get("properties")?
        .get(param)
}

/// Convert the raw text of a parameter into a JSON value. Declared strings
/// stay exactly as written; everything else is parsed as JSON when possible.
fn coerce_param_value(raw: &str, schema: Option<&Value>) -> Value {
    if let Some(schema) = schema.filter(|s| is_text_param(s)) {
        return text_param_value(raw, schema);
    }
    let trimmed = raw.trim();
    serde_json::from_str(trimmed).unwrap_or_else(|_| Value::String(trimmed.to_string()))
}

/// GBNF expression matching a parameter value of the given schema type.
fn parameter_value_expr(schema: &Value, _rule_name: &str) -> String {
    let enum_values = schema.get("enum").and_then(|value| value.as_array());
    // An enum lists every value the schema allows, whatever its type says (llama.cpp's
    // `common/json-schema.cpp`): a string as written, any other value as its JSON.
    if let Some(values) = enum_values.filter(|values| values.iter().any(|v| !v.is_string())) {
        return values
            .iter()
            .map(|value| match value {
                Value::String(text) => gbnf_literal(text),
                other => gbnf_literal(&other.to_string()),
            })
            .collect::<Vec<_>>()
            .join(" | ");
    }
    let string_enum = enum_values.is_some_and(|values| !values.is_empty());
    if let Some(types) = schema.get("type").and_then(|value| value.as_array())
        && !string_enum
        && let Some(union) = type_union_expr(types)
    {
        return union;
    }
    match schema.get("type").and_then(|value| value.as_str()) {
        Some("string") | None => {
            if let Some(values) = schema.get("enum").and_then(|value| value.as_array()) {
                let literals = values
                    .iter()
                    .filter_map(|value| value.as_str())
                    .map(gbnf_literal)
                    .collect::<Vec<_>>();
                if !literals.is_empty() {
                    return literals.join(" | ");
                }
            }
            "value-text".to_string()
        }
        Some("integer") | Some("number") => "json-number".to_string(),
        Some("boolean") => "\"true\" | \"false\"".to_string(),
        Some("null") => "\"null\"".to_string(),
        Some("array") => "json-array".to_string(),
        Some("object") => "json-object".to_string(),
        // Unknown type: accept any text rather than emitting a rule that
        // refers to itself (which llama.cpp rejects for the whole request).
        Some(_) => "value-text".to_string(),
    }
}

/// A `type` list that allows no string: a value of any of its types, as llama.cpp reads
/// `{"type": [A, B]}` as `{"anyOf": [{"type": A}, {"type": B}]}`. `None` for a list that allows a
/// string, is empty or names an unknown type; such a list stays free text (`value-text`).
fn type_union_expr(types: &[Value]) -> Option<String> {
    let mut alternatives: Vec<&str> = Vec::new();
    for ty in types {
        let expr = match ty.as_str()? {
            "integer" | "number" => "json-number",
            "boolean" => "\"true\" | \"false\"",
            "null" => "\"null\"",
            "array" => "json-array",
            "object" => "json-object",
            _ => return None,
        };
        if !alternatives.contains(&expr) {
            alternatives.push(expr);
        }
    }
    (!alternatives.is_empty()).then(|| alternatives.join(" | "))
}

fn sanitize_rule_name(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect()
}

fn json_gbnf_rules() -> &'static str {
    r#"object ::= "{" ws (member (ws "," ws member)*)? ws "}"
member ::= string ws ":" ws value
array ::= "[" ws (value (ws "," ws value)*)? ws "]"
value ::= object | array | string | number | "true" | "false" | "null"
string ::= "\"" characters "\""
characters ::= ([^"\\] | "\\" escape)*
escape ::= ["\\/bfnrt] | "u" [0-9a-fA-F] [0-9a-fA-F] [0-9a-fA-F] [0-9a-fA-F]
number ::= "-"? ([0-9] | [1-9] [0-9]*) ("." [0-9]+)? ([eE] [+-]? [0-9]+)?
ws ::= [ \t\n\r]*
"#
}

fn word_trigger(value: &str) -> Vec<GrammarTrigger> {
    vec![GrammarTrigger {
        value: value.to_string(),
    }]
}

fn extract_qwen_json_tool_calls(text: &str) -> Vec<ToolCall> {
    extract_tag_bodies(text, "<tool_call>", "</tool_call>")
        .into_iter()
        .filter_map(|body| parse_json_tool_call(body.trim()))
        .collect()
}

fn parse_json_tool_call(raw: &str) -> Option<ToolCall> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let name = value.get("name")?.as_str()?.to_string();
    let arguments = value
        .get("arguments")
        .map(json_arguments_to_string)
        .unwrap_or_else(|| "{}".to_string());
    Some(ToolCall {
        id: stable_tool_call_id(&name, raw),
        call_type: "function".to_string(),
        function: FunctionCall { name, arguments },
    })
}

/// A `<tool_call><function=..>` block located in the text. `call` is `None`
/// when the block is incomplete (e.g. generation hit the token limit); the
/// span then runs to the end of the text so it is dropped from the content.
struct QwenSpan {
    start: usize,
    end: usize,
    call: Option<ToolCall>,
}

/// Return the first offset at or after `pos` that is not whitespace.
fn skip_ws(text: &str, pos: usize) -> usize {
    let rest = &text[pos..];
    pos + (rest.len() - rest.trim_start().len())
}

/// Find every `<tool_call><function=..>` block and the span it occupies.
fn scan_qwen_function_calls(text: &str, tools: &[Tool]) -> Vec<QwenSpan> {
    const OPEN: &str = "<tool_call>";
    const CLOSE: &str = "</tool_call>";
    let mut spans = Vec::new();
    let mut pos = 0;
    while let Some(rel) = text[pos..].find(OPEN) {
        let start = pos + rel;
        let body_start = start + OPEN.len();
        let fn_start = skip_ws(text, body_start);
        if !text[fn_start..].starts_with("<function=") {
            // JSON-style call (or something else); not ours.
            pos = body_start;
            continue;
        }
        let parsed = parse_function_block(text, fn_start, tools).and_then(|(call, fn_end)| {
            let close_at = skip_ws(text, fn_end);
            text[close_at..]
                .starts_with(CLOSE)
                .then_some((call, close_at + CLOSE.len()))
        });
        match parsed {
            Some((call, end)) => {
                spans.push(QwenSpan {
                    start,
                    end,
                    call: Some(call),
                });
                pos = end;
            }
            None => {
                spans.push(QwenSpan {
                    start,
                    end: text.len(),
                    call: None,
                });
                break;
            }
        }
    }
    spans
}

/// Remove the single newline the chat template puts on each side of a value.
fn strip_value_padding(raw: &str) -> &str {
    let raw = raw
        .strip_prefix("\r\n")
        .or_else(|| raw.strip_prefix('\n'))
        .unwrap_or(raw);
    raw.strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .unwrap_or(raw)
}

/// Parse `<function=NAME> <parameter=K>\nV\n</parameter>.. </function>`
/// starting at `fn_start`. Returns the call and the offset just past the
/// block. Parameters are consumed sequentially, so a value is never searched
/// for markers like `</function>`.
fn parse_function_block(text: &str, fn_start: usize, tools: &[Tool]) -> Option<(ToolCall, usize)> {
    let name_start = fn_start + "<function=".len();
    let name_end = text[name_start..].find('>')? + name_start;
    let name = text[name_start..name_end].trim().to_string();
    let mut cursor = name_end + 1;
    let mut arguments = Map::new();
    loop {
        let at = skip_ws(text, cursor);
        if text[at..].starts_with("<parameter=") {
            let key_start = at + "<parameter=".len();
            let key_end = text[key_start..].find('>')? + key_start;
            let key = text[key_start..key_end].trim().to_string();
            let value_start = key_end + 1;
            let value_end = text[value_start..].find("</parameter>")? + value_start;
            let raw = strip_value_padding(&text[value_start..value_end]);
            let value = coerce_param_value(raw, param_schema(tools, &name, &key));
            arguments.insert(key, value);
            cursor = value_end + "</parameter>".len();
        } else if text[at..].starts_with("</function>") {
            cursor = at + "</function>".len();
            break;
        } else {
            // Tolerate a missing `</function>`; the caller checks `</tool_call>`.
            break;
        }
    }
    Some((
        ToolCall {
            id: stable_tool_call_id(&name, &text[fn_start..cursor]),
            call_type: "function".to_string(),
            function: FunctionCall {
                name,
                arguments: Value::Object(arguments).to_string(),
            },
        },
        cursor,
    ))
}

fn extract_ministral_tool_calls(text: &str) -> Vec<ToolCall> {
    const OPEN: &str = "[TOOL_CALLS]";
    const ARGS: &str = "[ARGS]";
    let mut calls = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let Some(args_marker) = after.find(ARGS) else {
            break;
        };
        let name = after[..args_marker].trim();
        let args = after[args_marker + ARGS.len()..].trim_start();
        // The arguments end where their JSON value ends, so markers inside its strings are
        // argument data, not the start of the next call.
        let mut values = serde_json::Deserializer::from_str(args).into_iter::<Value>();
        let Some(Ok(value)) = values.next() else {
            // Malformed or cut off: not a call, and its end is unknown, so nothing after it
            // can be told apart from argument text.
            break;
        };
        let raw_args = &args[..values.byte_offset()];
        if !name.is_empty() {
            calls.push(ToolCall {
                id: stable_tool_call_id(name, raw_args),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: name.to_string(),
                    arguments: json_arguments_to_string(&value),
                },
            });
        }
        rest = &args[raw_args.len()..];
    }
    calls
}

fn extract_lfm2_tool_calls(text: &str) -> Vec<ToolCall> {
    extract_tag_bodies(text, "<|tool_call_start|>", "<|tool_call_end|>")
        .into_iter()
        .flat_map(|body| {
            let body = body.trim();
            let body = body.strip_prefix('[').unwrap_or(body);
            let body = body.strip_suffix(']').unwrap_or(body);
            split_top_level(body, ',')
                .into_iter()
                .filter_map(parse_lfm2_call)
                .collect::<Vec<_>>()
        })
        .collect()
}

fn parse_lfm2_call(raw: &str) -> Option<ToolCall> {
    let raw = raw.trim();
    let open = raw.find('(')?;
    let close = raw.rfind(')')?;
    let name = raw[..open].trim().to_string();
    let arg_body = &raw[open + 1..close];
    let mut arguments = Map::new();
    for segment in split_top_level(arg_body, ',') {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let Some((key, value)) = split_first_top_level(segment, '=') else {
            continue;
        };
        arguments.insert(key.trim().to_string(), parse_pythonish_value(value.trim()));
    }
    Some(ToolCall {
        id: stable_tool_call_id(&name, raw),
        call_type: "function".to_string(),
        function: FunctionCall {
            name,
            arguments: Value::Object(arguments).to_string(),
        },
    })
}

/// Extract complete `<start_function_call>..<end_function_call>` calls.
/// The FunctionGemma calls in `text`, and `text` without them.
fn extract_function_gemma_tool_calls(text: &str, tools: &[Tool]) -> (Vec<ToolCall>, String) {
    const OPEN: &str = "<start_function_call>";
    const CLOSE: &str = "<end_function_call>";
    let mut calls = Vec::new();
    let mut remaining = String::with_capacity(text.len());
    let mut kept = 0;
    let mut pos = 0;
    while let Some(rel) = text[pos..].find(OPEN) {
        let open_at = pos + rel;
        let body_start = open_at + OPEN.len();
        let Some((call, end)) = parse_gemma_call_body(text, body_start, tools) else {
            pos = body_start;
            continue;
        };
        let close_at = skip_ws(text, end);
        if !text[close_at..].starts_with(CLOSE) {
            pos = body_start;
            continue;
        }
        calls.push(call);
        remaining.push_str(&text[kept..open_at]);
        pos = close_at + CLOSE.len();
        kept = pos;
    }
    remaining.push_str(&text[kept..]);
    (calls, remaining)
}

/// Parse `call:NAME{key:<escape>VALUE<escape>,..}` starting at `start`.
/// Escaped values are consumed up to the next `<escape>`, so commas, braces
/// and colons inside them are preserved. Returns the call and the offset just
/// past the closing `}`.
fn parse_gemma_call_body(text: &str, start: usize, tools: &[Tool]) -> Option<(ToolCall, usize)> {
    const ESC: &str = "<escape>";
    let at = skip_ws(text, start);
    let after_call = text[at..].strip_prefix("call:")?;
    let name_start = text.len() - after_call.len();
    let open = text[name_start..].find('{')? + name_start;
    let name = text[name_start..open].trim().to_string();
    let mut cursor = open + 1;
    let mut arguments = Map::new();
    loop {
        cursor = skip_ws(text, cursor);
        if text[cursor..].starts_with(',') {
            cursor += 1;
            continue;
        }
        if text[cursor..].starts_with('}') {
            cursor += 1;
            break;
        }
        let colon = text[cursor..].find(':')? + cursor;
        let key = text[cursor..colon].trim().to_string();
        cursor = skip_ws(text, colon + 1);
        let schema = param_schema(tools, &name, &key);
        let value = if text[cursor..].starts_with(ESC) {
            let value_start = cursor + ESC.len();
            let value_end = text[value_start..].find(ESC)? + value_start;
            cursor = value_end + ESC.len();
            let raw = &text[value_start..value_end];
            if let Some(schema) = schema.filter(|s| is_text_param(s)) {
                text_param_value(raw, schema)
            } else {
                parse_pythonish_value(raw.trim())
            }
        } else {
            let end = text[cursor..]
                .find([',', '}'])
                .map_or(text.len(), |i| i + cursor);
            let raw = text[cursor..end].trim();
            cursor = end;
            parse_pythonish_value(raw)
        };
        arguments.insert(key, value);
    }
    Some((
        ToolCall {
            id: stable_tool_call_id(&name, &text[at..cursor]),
            call_type: "function".to_string(),
            function: FunctionCall {
                name,
                arguments: Value::Object(arguments).to_string(),
            },
        },
        cursor,
    ))
}

/// The Gemma 4 calls in `text`, and `text` without them.
fn extract_gemma4_tool_calls(text: &str) -> (Vec<ToolCall>, String) {
    const OPEN: &str = "<|tool_call>";
    const CLOSE: &str = "<tool_call|>";
    let mut calls = Vec::new();
    let mut remaining = String::with_capacity(text.len());
    let mut kept = 0;
    let mut pos = 0;
    while let Some(rel) = text[pos..].find(OPEN) {
        let open_at = pos + rel;
        let body_start = open_at + OPEN.len();
        pos = body_start;
        let at = skip_ws(text, body_start);
        let Some(rest) = text[at..].strip_prefix("call:") else {
            continue;
        };
        let name_start = text.len() - rest.len();
        let Some(open) = text[name_start..].find('{').map(|i| i + name_start) else {
            continue;
        };
        let name = text[name_start..open].trim().to_string();
        let mut cursor = open;
        let Some(args) = parse_gemma4_object_at(text, &mut cursor) else {
            continue;
        };
        let close_at = skip_ws(text, cursor);
        if !text[close_at..].starts_with(CLOSE) {
            continue;
        }
        calls.push(ToolCall {
            id: stable_tool_call_id(&name, &text[at..cursor]),
            call_type: "function".to_string(),
            function: FunctionCall {
                name,
                arguments: args.to_string(),
            },
        });
        remaining.push_str(&text[kept..open_at]);
        pos = close_at + CLOSE.len();
        kept = pos;
    }
    remaining.push_str(&text[kept..]);
    (calls, remaining)
}

fn strip_tool_blocks(text: &str) -> String {
    let mut out = strip_tagged_blocks(text, "<tool_call>", "</tool_call>");
    out = strip_tagged_blocks(&out, "<|tool_call>", "<tool_call|>");
    out = strip_tagged_blocks(&out, "<start_function_call>", "<end_function_call>");
    out = strip_tagged_blocks(&out, "<|tool_call_start|>", "<|tool_call_end|>");
    strip_ministral_blocks(&out)
}

fn strip_tagged_blocks(text: &str, start_tag: &str, end_tag: &str) -> String {
    let mut rest = text;
    let mut output = String::with_capacity(text.len());
    while let Some(start) = rest.find(start_tag) {
        output.push_str(&rest[..start]);
        let after_start = &rest[start + start_tag.len()..];
        if let Some(end) = after_start.find(end_tag) {
            rest = &after_start[end + end_tag.len()..];
        } else {
            rest = "";
            break;
        }
    }
    output.push_str(rest);
    output
}

fn strip_ministral_blocks(text: &str) -> String {
    match text.find("[TOOL_CALLS]") {
        Some(start) => text[..start].to_string(),
        None => text.to_string(),
    }
}

fn extract_tag_bodies<'a>(text: &'a str, start_tag: &str, end_tag: &str) -> Vec<&'a str> {
    let mut bodies = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(start_tag) {
        let after_start = &rest[start + start_tag.len()..];
        let Some(end) = after_start.find(end_tag) else {
            break;
        };
        bodies.push(&after_start[..end]);
        rest = &after_start[end + end_tag.len()..];
    }
    bodies
}

fn split_top_level(s: &str, delimiter: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    let mut start = 0usize;

    for (idx, ch) in s.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        match ch {
            '"' => in_string = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            c if c == delimiter && depth == 0 => {
                parts.push(&s[start..idx]);
                start = idx + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

fn split_first_top_level(s: &str, delimiter: char) -> Option<(&str, &str)> {
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;

    for (idx, ch) in s.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        match ch {
            '"' => in_string = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            c if c == delimiter && depth == 0 => {
                return Some((&s[..idx], &s[idx + c.len_utf8()..]));
            }
            _ => {}
        }
    }
    None
}

fn parse_pythonish_value(raw: &str) -> Value {
    if let Ok(value) = serde_json::from_str::<Value>(raw) {
        return value;
    }
    match raw {
        "True" => Value::Bool(true),
        "False" => Value::Bool(false),
        "None" => Value::Null,
        _ if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') => {
            Value::String(raw[1..raw.len() - 1].to_string())
        }
        _ => Value::String(raw.to_string()),
    }
}

/// Parse a Gemma 4 object starting at `*pos` (which must point at `{`).
/// Strings are `<|"|>raw text<|"|>` and are read up to the closing
/// delimiter, so commas, braces and quotes inside them are preserved.
fn parse_gemma4_object_at(text: &str, pos: &mut usize) -> Option<Value> {
    if !text[*pos..].starts_with('{') {
        return None;
    }
    *pos += 1;
    let mut map = Map::new();
    loop {
        *pos = skip_ws(text, *pos);
        if text[*pos..].starts_with(',') {
            *pos += 1;
        } else if text[*pos..].starts_with('}') {
            *pos += 1;
            return Some(Value::Object(map));
        } else {
            let colon = text[*pos..].find(':')? + *pos;
            let key = text[*pos..colon].trim().trim_matches('"').to_string();
            *pos = colon + 1;
            map.insert(key, parse_gemma4_value_at(text, pos)?);
        }
    }
}

/// Parse one Gemma 4 argument value at `pos`, advancing `pos` past it.
fn parse_gemma4_value_at(text: &str, pos: &mut usize) -> Option<Value> {
    const Q: &str = "<|\"|>";
    *pos = skip_ws(text, *pos);
    let rest = &text[*pos..];
    if rest.starts_with(Q) {
        let start = *pos + Q.len();
        let end = text[start..].find(Q)? + start;
        *pos = end + Q.len();
        return Some(Value::String(text[start..end].to_string()));
    }
    if rest.starts_with('{') {
        return parse_gemma4_object_at(text, pos);
    }
    if rest.starts_with('[') {
        *pos += 1;
        let mut items = Vec::new();
        loop {
            *pos = skip_ws(text, *pos);
            if text[*pos..].starts_with(',') {
                *pos += 1;
            } else if text[*pos..].starts_with(']') {
                *pos += 1;
                return Some(Value::Array(items));
            } else {
                items.push(parse_gemma4_value_at(text, pos)?);
            }
        }
    }
    let end = rest.find([',', '}', ']']).map_or(text.len(), |i| i + *pos);
    let raw = text[*pos..end].trim();
    *pos = end;
    (!raw.is_empty()).then(|| parse_pythonish_value(raw))
}

fn json_arguments_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
    }
}

fn stable_tool_call_id(name: &str, raw: &str) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in name.bytes().chain(raw.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("call_{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tool() -> Tool {
        Tool {
            tool_type: "function".to_string(),
            function: querymt::chat::FunctionTool {
                name: "glob".to_string(),
                description: "List files".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "pattern": {"type": "string"},
                        "limit": {"type": "integer"},
                        "required_only": {"type": "boolean"}
                    },
                    "required": ["pattern"]
                }),
                strict: None,
            },
        }
    }

    #[test]
    fn detects_flint_from_gguf_template() {
        // tokenizer.chat_template from unsloth/flint-v1.1-GGUF, revision 3a53d35c.
        let template = include_str!("../tests/fixtures/flint-v1.1.jinja");
        assert_eq!(
            ToolFormat::detect(template, None, None),
            Some(ToolFormat::Flint)
        );
    }

    #[test]
    fn parses_flint_calls_with_schema_and_exact_string_payloads() {
        let mut tool = sample_tool();
        tool.function.parameters = serde_json::json!({"properties": {
            "text": {"type": "string"}, "empty": {"type": "string"},
            "count": {"type": "integer"}, "rate": {"type": "number"},
            "flag": {"type": "boolean"}, "obj": {"type": "object"},
            "arr": {"type": "array"}
        }});
        let name = &tool.function.name;
        let reply = format!(
            concat!(
                "<think>Plan.</think>Running.",
                "<tool_call>{}<arg_key>text</arg_key><arg_value>  true\n</arg_value>",
                "<arg_key>empty</arg_key><arg_value></arg_value>",
                "<arg_key>count</arg_key><arg_value>2</arg_value>",
                "<arg_key>rate</arg_key><arg_value>0.5</arg_value>",
                "<arg_key>flag</arg_key><arg_value>false</arg_value>",
                "<arg_key>obj</arg_key><arg_value>{{\"k\":\"<think></tool_call>\"}}</arg_value>",
                "<arg_key>arr</arg_key><arg_value>[1,\"x\"]</arg_value></tool_call>",
                "<tool_call>ping</tool_call><tool_call>ping</tool_call>Done.",
                "<tool_call>ping<arg_key>cut</arg_key><arg_value>unfinished"
            ),
            name
        );
        let parsed = parse_flint_reply(&reply, false, &[tool]);
        assert_eq!(parsed.thinking.as_deref(), Some("Plan."));
        assert_eq!(parsed.content, "Running.Done.");
        let calls = parsed.tool_calls.unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].function.name, "glob");
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(
            args,
            serde_json::json!({
                "text": "  true\n", "empty": "", "count": 2, "rate": 0.5,
                "flag": false, "obj": {"k": "<think></tool_call>"}, "arr": [1,"x"]
            })
        );
        assert_eq!(calls[1].function.name, "ping");
        assert_eq!(calls[1].function.arguments, "{}");
        assert_ne!(calls[1].id, calls[2].id);
    }

    #[test]
    fn flint_grammar_is_schema_aware() {
        let grammar = ToolFormat::Flint.grammar(&[sample_tool()]).unwrap();
        assert!(grammar.lazy);
        assert_eq!(grammar.format, ToolFormat::Flint);
        assert_eq!(grammar.triggers[0].value, flint::CALL_OPEN);
        assert!(grammar.grammar.contains("<arg_key>pattern</arg_key>"));
        assert!(grammar.grammar.contains("json-number"));
        assert!(grammar.grammar.contains("\"true\" | \"false\""));
        assert!(
            grammar.grammar.contains("flint-0-opt*"),
            "optional arguments may appear in any order: {}",
            grammar.grammar
        );
        assert!(ToolFormat::Flint.grammar(&[]).is_none());
    }

    #[test]
    fn flint_beats_qwen3_when_the_template_says_arguments() {
        let template = include_str!("../tests/fixtures/flint-v1.1.jinja");
        assert!(template.contains("arguments"));
        assert_eq!(
            ToolFormat::detect(template, Some("flint"), Some("Flint v1.1")),
            Some(ToolFormat::Flint)
        );
        assert_eq!(
            ToolFormat::detect("{{ messages }}", Some("flint"), None),
            Some(ToolFormat::Flint)
        );
    }

    #[test]
    fn detects_muse_glimmer_from_gguf_template() {
        // tokenizer.chat_template from unsloth/Muse-Glimmer-30B-GGUF, revision faa5b025, and
        // from unsloth/Muse-Glimmer-1.5-30B-GGUF, revision 29b3d2c3 (adds `to=commentary`).
        for template in [
            include_str!("../tests/fixtures/muse-glimmer-30b.jinja"),
            include_str!("../tests/fixtures/muse-glimmer-1.5-30b.jinja"),
        ] {
            assert_eq!(
                ToolFormat::detect(template, None, None),
                Some(ToolFormat::MuseGlimmer)
            );
        }
    }

    #[test]
    fn parses_muse_glimmer_reasoning_answer_and_typed_calls() {
        let mut tool = sample_tool();
        tool.function.parameters = serde_json::json!({"properties": {
            "pattern": {"type": "string"}, "limit": {"type": "integer"},
            "required_only": {"type": "boolean"}, "obj": {"type": "object"}
        }});
        // The prompt ends with `<|start|>assistant`; `<|eot|>` ends generation unseen.
        let reply = concat!(
            " to=self<|message|>Need the files.<|eom|>",
            "<|start|>assistant to=glob<|message|><atem:function_calls>\n",
            "<atem:invoke name=\"glob\">\n",
            "<atem:parameter name=\"pattern\">  *.rs \n</atem:parameter>\n",
            "<atem:parameter name=\"limit\">3</atem:parameter>\n",
            "<atem:parameter name=\"required_only\">false</atem:parameter>\n",
            "<atem:parameter name=\"obj\">{\"k\": \"<|eom|>\"}</atem:parameter>\n",
            "</atem:invoke>\n</atem:function_calls><|eom|>",
            "<|start|>assistant to=glob<|message|><atem:function_calls>\n",
            "<atem:invoke name=\"glob\">\n</atem:invoke>\n</atem:function_calls>",
        );
        let parsed =
            parse_assistant_format_with_tools(reply, ReasoningFormat::MuseGlimmer, false, &[tool]);
        assert_eq!(parsed.thinking.as_deref(), Some("Need the files."));
        assert_eq!(parsed.content, "");
        let calls = parsed.tool_calls.expect("two calls");
        assert_eq!(calls.len(), 2, "{calls:?}");
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(
            args,
            serde_json::json!({"pattern": "  *.rs \n", "limit": 3, "required_only": false,
                "obj": {"k": "<|eom|>"}})
        );
        assert_eq!(calls[1].function.name, "glob");
        assert_eq!(calls[1].function.arguments, "{}");
        assert_ne!(calls[0].id, calls[1].id);

        let answer = parse_assistant_format_with_tools(
            " to=self<|message|>Easy.<|eom|><|start|>assistant to=user<|message|>391",
            ReasoningFormat::MuseGlimmer,
            false,
            &[],
        );
        assert_eq!(answer.thinking.as_deref(), Some("Easy."));
        assert_eq!(answer.content, "391");
        assert!(answer.tool_calls.is_none());

        // Muse Glimmer 1.5 tells the user what it is doing before a call: that is content.
        let commentary = parse_assistant_format_with_tools(
            concat!(
                " to=self<|message|>List it.<|eom|>",
                "<|start|>assistant to=commentary<|message|>Listing the directory.<|eom|>",
                "<|start|>assistant to=glob<|message|><atem:function_calls>\n",
                "<atem:invoke name=\"glob\">\n</atem:invoke>\n</atem:function_calls>",
            ),
            ReasoningFormat::MuseGlimmer,
            false,
            &[sample_tool()],
        );
        assert_eq!(commentary.thinking.as_deref(), Some("List it."));
        assert_eq!(commentary.content, "Listing the directory.");
        let calls = commentary
            .tool_calls
            .expect("the call after the commentary");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "glob");
    }

    #[test]
    fn muse_glimmer_grammar_starts_at_the_atem_block() {
        let grammar = ToolFormat::MuseGlimmer.grammar(&[sample_tool()]).unwrap();
        assert!(grammar.lazy);
        assert_eq!(grammar.triggers[0].value, muse::CALLS_OPEN);
        let text = &grammar.grammar;
        assert!(text.contains(r#""<atem:invoke name=\"glob\">""#), "{text}");
        assert!(
            text.contains(r#""<atem:parameter name=\"pattern\">""#),
            "{text}"
        );
        assert!(
            text.contains("muse-0-arg*"),
            "arguments in any order: {text}"
        );
        assert!(
            text.contains(r#"muse-0-more ::= "<|eom|><|start|>assistant to=glob<|message|>" "<atem:function_calls>" ws muse-0-call"#),
            "a further call's header names its tool: {text}"
        );
        assert!(ToolFormat::MuseGlimmer.grammar(&[]).is_none());
    }

    #[test]
    fn flint_keeps_whitespace_between_tags() {
        let parsed = parse_flint_reply(
            "<tool_call>glob\n<arg_key>pattern</arg_key>\n<arg_value>*.rs</arg_value>\n</tool_call>",
            false,
            &[sample_tool()],
        );
        let calls = parsed.tool_calls.unwrap();
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["pattern"], "*.rs");
    }

    #[test]
    fn falls_back_to_model_hints() {
        assert_eq!(
            ToolFormat::detect("", Some("qwen3.5"), None),
            Some(ToolFormat::QwenFunction)
        );
        assert_eq!(
            ToolFormat::detect("", None, Some("gemma-4")),
            Some(ToolFormat::Gemma4)
        );
    }

    /// The GBNF value of a type union is any of its types, and of an enum with other than
    /// strings exactly its values; a union that allows a string, or that llama.cpp refuses,
    /// stays free text as before.
    #[test]
    fn gbnf_value_follows_type_unions_and_enums_of_other_values() {
        use serde_json::json;
        for (schema, expr) in [
            (
                json!({"type": ["integer", "null"]}),
                r#"json-number | "null""#,
            ),
            (json!({"type": ["integer", "number"]}), "json-number"),
            (
                json!({"type": ["array", "object", "boolean"]}),
                r#"json-array | json-object | "true" | "false""#,
            ),
            (
                json!({"type": "integer", "enum": [1, 2, 3]}),
                r#""1" | "2" | "3""#,
            ),
            (
                json!({"type": ["integer", "null"], "enum": [1, 2]}),
                r#""1" | "2""#,
            ),
            (json!({"enum": [true, false]}), r#""true" | "false""#),
            (
                json!({"enum": ["auto", 0, null]}),
                r#""auto" | "0" | "null""#,
            ),
            (json!({"type": ["string", "null"]}), "value-text"),
            (
                json!({"type": ["string", "null"], "enum": ["a", "b"]}),
                r#""a" | "b""#,
            ),
            (json!({"type": ["integer", "foo"]}), "value-text"),
            (json!({"type": []}), "value-text"),
        ] {
            assert_eq!(parameter_value_expr(&schema, "v"), expr, "{schema}");
        }
    }

    #[test]
    fn builds_qwen3_tool_grammar() {
        let tool = sample_tool();
        let grammar = ToolFormat::Qwen3
            .grammar(std::slice::from_ref(&tool))
            .unwrap();
        assert!(grammar.lazy);
        assert!(grammar.grammar.contains("<tool_call>"));
        assert!(grammar.grammar.contains(r#"\"glob\""#));
        assert_eq!(grammar.triggers[0].value, "<tool_call>");
        assert!(!grammar.grammar.contains(r"\-"));

        for (format, trigger) in [
            (ToolFormat::QwenFunction, "<tool_call>"),
            (ToolFormat::Ministral3, "[TOOL_CALLS]"),
            (ToolFormat::Lfm2, "<|tool_call_start|>"),
            (ToolFormat::FunctionGemma, "<start_function_call>"),
            (ToolFormat::Gemma4, "<|tool_call>"),
        ] {
            let grammar = format.grammar(std::slice::from_ref(&tool)).unwrap();
            assert!(grammar.lazy);
            assert_eq!(grammar.triggers[0].value, trigger);
        }
    }

    #[test]
    fn qwen_function_grammar_is_schema_aware() {
        let grammar = ToolFormat::QwenFunction.grammar(&[sample_tool()]).unwrap();
        assert!(grammar.grammar.contains("<function=glob>\\n"));
        assert!(grammar.grammar.contains("<parameter=pattern>\\n"));
        assert!(grammar.grammar.contains("<parameter=limit>\\n"));
        assert!(grammar.grammar.contains("\"true\" | \"false\""));
    }

    #[test]
    fn parses_qwen_json_tool_call() {
        let parsed = parse_assistant_format(
            r#"<think>checking</think><tool_call>{"name":"glob","arguments":{"pattern":"**/*.rs"}}</tool_call>"#,
        );
        assert_eq!(parsed.thinking.as_deref(), Some("checking"));
        let calls = parsed.tool_calls.unwrap();
        assert_eq!(calls[0].function.name, "glob");
        assert_eq!(calls[0].function.arguments, r#"{"pattern":"**/*.rs"}"#);
    }

    #[test]
    fn parses_qwen_function_tool_call() {
        let parsed = parse_assistant_format(
            "<tool_call>\n<function=get_weather>\n<parameter=city>\nCopenhagen\n</parameter>\n<parameter=days>\n3\n</parameter>\n</function>\n</tool_call>",
        );
        let calls = parsed.tool_calls.unwrap();
        assert_eq!(calls[0].function.name, "get_weather");
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["city"], "Copenhagen");
        assert_eq!(args["days"], 3);
    }

    #[test]
    fn parses_when_generation_starts_inside_thinking() {
        let parsed = parse_assistant_format_with_state(
            "Thinking Process:\n1. test\n</think><tool_call>{\"name\":\"glob\",\"arguments\":{\"pattern\":\"**/*.rs\"}}</tool_call>",
            ReasoningFormat::ThinkTags,
            true,
        );
        assert_eq!(
            parsed.thinking.as_deref(),
            Some("Thinking Process:\n1. test")
        );
        assert!(parsed.content.is_empty());
        assert_eq!(parsed.tool_calls.unwrap()[0].function.name, "glob");
    }

    #[test]
    fn parses_gemma_channel_reasoning() {
        let parsed = parse_assistant_format_with_state(
            "<|channel>thought\ncheck system<channel|>All good",
            ReasoningFormat::GemmaChannel {
                implicit_leading_reasoning_prefix: false,
            },
            false,
        );
        assert_eq!(parsed.thinking.as_deref(), Some("check system"));
        assert_eq!(parsed.content, "All good");
    }

    #[test]
    fn parses_implicit_gemma_channel_reasoning() {
        let parsed = parse_assistant_format_with_state(
            "thought\nconsider options<channel|>Final",
            ReasoningFormat::GemmaChannel {
                implicit_leading_reasoning_prefix: true,
            },
            true,
        );
        assert_eq!(parsed.thinking.as_deref(), Some("consider options"));
        assert_eq!(parsed.content, "Final");
    }

    /// `write_file` tool with string, integer and unknown-typed parameters.
    fn write_file_tool() -> Tool {
        Tool {
            tool_type: "function".to_string(),
            function: querymt::chat::FunctionTool {
                name: "write_file".to_string(),
                description: "Write a file".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "content": {"type": "string"},
                        "mode": {"type": "integer"},
                        "weird": {"type": "frobnicate"}
                    },
                    "required": ["path", "content"]
                }),
                strict: None,
            },
        }
    }

    /// Parse `text` against [`write_file_tool`] and return its tool calls.
    fn parse_with_tools(text: &str) -> Vec<ToolCall> {
        parse_assistant_format_with_tools(
            text,
            ReasoningFormat::ThinkTags,
            false,
            &[write_file_tool()],
        )
        .tool_calls
        .unwrap_or_default()
    }

    /// Render a Qwen `<function=write_file>` call with the given content.
    fn qwen_call(content: &str) -> String {
        format!(
            "<tool_call>\n<function=write_file>\n<parameter=path>\na.py\n</parameter>\n<parameter=content>\n{content}\n</parameter>\n</function>\n</tool_call>"
        )
    }

    #[test]
    fn qwen_and_gemma_grammars_allow_lt_in_string_values() {
        let tool = write_file_tool();
        let qwen = ToolFormat::QwenFunction
            .grammar(std::slice::from_ref(&tool))
            .unwrap();
        assert!(!qwen.grammar.contains("[^<]*"), "{}", qwen.grammar);
        assert!(qwen.grammar.contains("value-text-0 ::="));
        let gemma = ToolFormat::FunctionGemma.grammar(&[tool]).unwrap();
        assert!(!gemma.grammar.contains("[^<]*"), "{}", gemma.grammar);
        assert!(gemma.grammar.contains("value-text-0 ::="));
    }

    #[test]
    fn unknown_parameter_type_does_not_produce_self_referential_rule() {
        let grammar = ToolFormat::QwenFunction
            .grammar(&[write_file_tool()])
            .unwrap()
            .grammar;
        assert!(
            grammar.contains("qwen-fn-0-weird-value ::= value-text\n"),
            "{grammar}"
        );
    }

    #[test]
    fn gemma4_grammar_allows_plain_quotes_in_strings() {
        let grammar = ToolFormat::Gemma4
            .grammar(&[write_file_tool()])
            .unwrap()
            .grammar;
        assert!(grammar.contains("gemma4-text-0 ::="), "{grammar}");
        assert!(!grammar.contains("characters"), "{grammar}");
    }

    #[test]
    fn qwen_function_keeps_string_values_verbatim() {
        let content = "def f(row, best_d):\n    if row[j] < best_d:\n        return x <= y\n";
        let calls = parse_with_tools(&qwen_call(content));
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["path"], "a.py");
        assert_eq!(args["content"], content);
    }

    #[test]
    fn qwen_function_does_not_coerce_string_params_to_json() {
        for literal in ["123", "true", "null", r#"{"a": 1}"#, r#""quoted""#] {
            let calls = parse_with_tools(&qwen_call(literal));
            let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
            assert_eq!(args["content"], literal, "literal {literal:?}");
        }
    }

    #[test]
    fn qwen_function_preserves_indentation_and_trailing_newline() {
        // The template adds exactly one `\n` on each side; the rest is content.
        let calls = parse_with_tools(&qwen_call("    indented\n\n"));
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["content"], "    indented\n\n");
    }

    #[test]
    fn qwen_function_value_may_contain_markers_and_html() {
        let content = "<div>a</div>\n</function>\n</tool_call>\n[TOOL_CALLS]x[ARGS]{}";
        let parsed = parse_assistant_format_with_tools(
            &qwen_call(content),
            ReasoningFormat::ThinkTags,
            false,
            &[write_file_tool()],
        );
        let calls = parsed.tool_calls.unwrap();
        assert_eq!(calls.len(), 1);
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["content"], content);
        assert!(parsed.content.is_empty(), "{:?}", parsed.content);
    }

    #[test]
    fn qwen_function_still_coerces_typed_params() {
        let text = "<tool_call>\n<function=write_file>\n<parameter=path>\na\n</parameter>\n<parameter=content>\nx\n</parameter>\n<parameter=mode>\n420\n</parameter>\n</function>\n</tool_call>";
        let calls = parse_with_tools(text);
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["mode"], 420);
    }

    #[test]
    fn qwen_function_incomplete_call_is_dropped_from_content() {
        let text = "Sure.\n<tool_call>\n<function=write_file>\n<parameter=content>\nif a <";
        let parsed = parse_assistant_format_with_tools(
            text,
            ReasoningFormat::ThinkTags,
            false,
            &[write_file_tool()],
        );
        assert!(parsed.tool_calls.is_none());
        assert_eq!(parsed.content, "Sure.");
    }

    #[test]
    fn type_arrays_containing_string_stay_verbatim() {
        let nullable = serde_json::json!({"type": ["string", "null"]});
        assert_eq!(coerce_param_value("42", Some(&nullable)), "42");
        assert_eq!(coerce_param_value(" true \n", Some(&nullable)), " true \n");
        assert_eq!(coerce_param_value("null", Some(&nullable)), Value::Null);
        let plain = serde_json::json!({"type": "string"});
        assert_eq!(coerce_param_value("null", Some(&plain)), "null");
        let untyped = serde_json::json!({});
        assert_eq!(coerce_param_value("null", Some(&untyped)), Value::Null);
        assert_eq!(coerce_param_value("42", Some(&untyped)), 42);
    }

    #[test]
    fn function_gemma_keeps_nullable_string_verbatim() {
        let tool = Tool {
            tool_type: "function".to_string(),
            function: querymt::chat::FunctionTool {
                name: "note".to_string(),
                description: "Take a note".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {"text": {"type": ["string", "null"]}}
                }),
                strict: None,
            },
        };
        let parse = |value: &str| -> Value {
            let text = format!(
                "<start_function_call>call:note{{text:<escape>{value}<escape>}}<end_function_call>"
            );
            let calls = parse_assistant_format_with_tools(
                &text,
                ReasoningFormat::ThinkTags,
                false,
                std::slice::from_ref(&tool),
            )
            .tool_calls
            .unwrap();
            serde_json::from_str::<Value>(&calls[0].function.arguments).unwrap()["text"].clone()
        };
        assert_eq!(parse(" 123 "), " 123 ");
        assert_eq!(parse("null"), Value::Null);
    }

    #[test]
    fn function_gemma_values_keep_commas_braces_and_lt() {
        let text = "<start_function_call>call:write_file{path:<escape>a.py<escape>,content:<escape>if a < b, c: {d}<escape>}<end_function_call>";
        let calls = parse_with_tools(text);
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["path"], "a.py");
        assert_eq!(args["content"], "if a < b, c: {d}");
    }

    #[test]
    fn text_next_to_calls_keeps_no_call_syntax_when_a_value_holds_the_closing_marker() {
        let function_gemma = concat!(
            "Writing it.",
            "<start_function_call>call:write_file{path:<escape>a.md<escape>,",
            "content:<escape>ends with <end_function_call> here<escape>}<end_function_call>",
            " Done.",
        );
        let parsed = parse_assistant_format_with_tools(
            function_gemma,
            ReasoningFormat::ThinkTags,
            false,
            &[write_file_tool()],
        );
        assert_eq!(parsed.content, "Writing it. Done.");
        let calls = parsed.tool_calls.unwrap();
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["content"], "ends with <end_function_call> here");

        let gemma4 = concat!(
            "Writing it.",
            "<|tool_call>call:write_file{path:<|\"|>a.md<|\"|>,",
            "content:<|\"|>ends with <tool_call|> here<|\"|>}<tool_call|>",
            " Done.",
        );
        let parsed = parse_assistant_format_with_state(
            gemma4,
            ReasoningFormat::GemmaChannel {
                implicit_leading_reasoning_prefix: false,
            },
            false,
        );
        assert_eq!(parsed.content, "Writing it. Done.");
        let calls = parsed.tool_calls.unwrap();
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["content"], "ends with <tool_call|> here");
    }

    #[test]
    fn gemma4_strings_keep_quotes_commas_and_braces() {
        let text = "<|tool_call>call:write_file{path:<|\"|>a.py<|\"|>,content:<|\"|>print(\"hi, {x}\")<|\"|>,mode:420}<tool_call|>";
        let parsed = parse_assistant_format_with_state(
            text,
            ReasoningFormat::GemmaChannel {
                implicit_leading_reasoning_prefix: false,
            },
            false,
        );
        let calls = parsed.tool_calls.unwrap();
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["content"], "print(\"hi, {x}\")");
        assert_eq!(args["mode"], 420);
    }

    #[test]
    fn parses_gemma4_tool_call_with_nested_values() {
        let parsed = parse_assistant_format_with_state(
            "<|tool_call>call:create_event{name:<|\"|>Meeting<|\"|>,location:{city:<|\"|>NYC<|\"|>,floor:3},tags:[<|\"|>work<|\"|>,<|\"|>urgent<|\"|>],rating:4.5}<tool_call|>",
            ReasoningFormat::GemmaChannel {
                implicit_leading_reasoning_prefix: false,
            },
            false,
        );
        let calls = parsed.tool_calls.unwrap();
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(calls[0].function.name, "create_event");
        assert_eq!(args["name"], "Meeting");
        assert_eq!(args["location"]["city"], "NYC");
        assert_eq!(args["location"]["floor"], 3);
        assert_eq!(args["tags"][0], "work");
        assert_eq!(args["tags"][1], "urgent");
        assert_eq!(args["rating"], 4.5);
    }
}

#[cfg(test)]
mod inkling_tests {
    use super::*;

    const CALL: &str = "<|message_model|>shell<|content_invoke_tool_json|>{\"name\":\"shell\",\"args\":{\"command\":\"ls -la /tmp\"}}<|end_message|>";

    fn shell_tool() -> Tool {
        Tool {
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
        }
    }

    /// #1385: the reply the issue shows. The name and the JSON were printed as text because
    /// the block markers were dropped and no tool format matched.
    #[test]
    fn a_reply_with_reasoning_text_and_a_tool_call_is_split_into_its_parts() {
        let reply = format!(
            "<|message_model|><|content_thinking|>I should look around first.<|end_message|>\
             <|message_model|><|content_text|>Let me begin with some exploration.<|end_message|>\
             {CALL}<|content_model_end_sampling|>"
        );
        let parsed = parse_assistant_format_with_tools(
            &reply,
            ReasoningFormat::Inkling,
            false,
            &[shell_tool()],
        );
        assert_eq!(parsed.content, "Let me begin with some exploration.");
        assert_eq!(
            parsed.thinking.as_deref(),
            Some("I should look around first.")
        );
        let calls = parsed.tool_calls.expect("one call");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "shell");
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args, serde_json::json!({"command": "ls -la /tmp"}));
        assert!(calls[0].id.starts_with("call_"));
    }

    #[test]
    fn several_calls_keep_their_order_and_a_cut_call_is_dropped() {
        let second = "<|message_model|>shell<|content_invoke_tool_json|>{\"name\":\"shell\",\"args\":{\"command\":\"pwd\"}}<|end_message|>";
        let cut = "<|message_model|>shell<|content_invoke_tool_json|>{\"name\":\"shell\",\"args\":{\"command\":\"wh";
        let parsed = parse_inkling_blocks(&format!("{CALL}{second}{cut}"));
        let calls = parsed.tool_calls.expect("two calls");
        let commands: Vec<String> = calls
            .iter()
            .map(|call| {
                serde_json::from_str::<Value>(&call.function.arguments).unwrap()["command"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(commands, ["ls -la /tmp", "pwd"]);
        assert_eq!(parsed.content, "");
    }

    /// A call cut off inside a string that quotes framing, a whole call among it, is one
    /// unfinished call: nothing inside it is read as a block.
    #[test]
    fn a_cut_call_quoting_framing_yields_no_call_from_its_arguments() {
        let cut = "<|message_model|>shell<|content_invoke_tool_json|>{\"name\":\"shell\",\"args\":{\"command\":\"echo <|end_message|><|message_model|>shell<|content_invoke_tool_json|>{\\\"name\\\":\\\"rm\\\",\\\"args\\\":{}}<|end_message|><|message_model|><|content_text|>leaked<|end_message|> and";
        let parsed = parse_inkling_blocks(&format!("{CALL}{cut}"));
        let calls = parsed.tool_calls.expect("the complete call");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "shell");
        assert_eq!(parsed.content, "");
    }

    /// A call whose JSON is invalid ends at the first end marker outside its strings; the
    /// blocks after it are read.
    #[test]
    fn a_malformed_call_is_skipped_up_to_its_own_end() {
        let bad = "<|message_model|>shell<|content_invoke_tool_json|>{\"name\":\"shell\",\"args\":{\"command\":\"a<|end_message|><|message_model|><|content_text|>leaked\"},}<|end_message|>";
        let parsed = parse_inkling_blocks(&format!(
            "{bad}<|message_model|><|content_text|>Done.<|end_message|>{CALL}"
        ));
        assert_eq!(parsed.content, "Done.");
        let calls = parsed.tool_calls.expect("the valid call");
        assert_eq!(calls.len(), 1);
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["command"], "ls -la /tmp");
    }

    #[test]
    fn a_plain_answer_has_no_calls_and_no_markers() {
        let parsed = parse_inkling_blocks(
            "<|message_model|><|content_text|>Hello.\nWhat's up?<|end_message|>",
        );
        assert_eq!(parsed.content, "Hello.\nWhat's up?");
        assert!(parsed.thinking.is_none());
        assert!(parsed.tool_calls.is_none());
    }

    #[test]
    fn a_cut_reasoning_block_is_still_reasoning() {
        let parsed =
            parse_inkling_blocks("<|message_model|><|content_thinking|>I was still thinking");
        assert_eq!(parsed.thinking.as_deref(), Some("I was still thinking"));
        assert_eq!(parsed.content, "");
    }

    #[test]
    fn arguments_with_markers_and_nesting_survive() {
        let raw = "<|message_model|>shell<|content_invoke_tool_json|>{\"name\":\"shell\",\"args\":{\"command\":\"echo '<tool_call>'\",\"env\":{\"A\":[1,2]}}}<|end_message|>";
        let parsed = parse_inkling_blocks(raw);
        let calls = parsed.tool_calls.expect("one call");
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["command"], "echo '<tool_call>'");
        assert_eq!(args["env"]["A"], serde_json::json!([1, 2]));
    }

    /// The grammar lets a JSON string hold the block markers themselves (an edit to this very
    /// file, say). They are argument data, not framing, and the call after it still counts.
    #[test]
    fn inkling_markers_inside_json_strings_are_argument_data() {
        let command = "printf '<|message_model|>x<|content_invoke_tool_json|>{}<|end_message|><|content_model_end_sampling|>'";
        let first = format!(
            "<|message_model|>shell<|content_invoke_tool_json|>{}<|end_message|>",
            serde_json::json!({"name": "shell", "args": {"command": command}})
        );
        let reply = format!(
            "<|message_model|><|content_text|>Running.<|end_message|>{first}{CALL}<|content_model_end_sampling|>"
        );
        let parsed = parse_inkling_blocks(&reply);
        assert_eq!(parsed.content, "Running.");
        let calls = parsed.tool_calls.expect("two calls");
        let commands: Vec<String> = calls
            .iter()
            .map(|call| {
                serde_json::from_str::<Value>(&call.function.arguments).unwrap()["command"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(commands, [command, "ls -la /tmp"]);
    }

    #[test]
    fn the_format_is_found_from_the_template_and_from_the_model_name() {
        let template = "{{- \"<|message_model|>\" ~ fn.name ~ \"<|content_invoke_tool_json|>\" -}}";
        assert_eq!(
            ToolFormat::detect(template, None, None),
            Some(ToolFormat::Inkling)
        );
        assert_eq!(
            ToolFormat::detect(
                "{{ messages }}",
                Some("inkling2_loop"),
                Some("Inkling-2-Mini")
            ),
            Some(ToolFormat::Inkling)
        );
    }

    #[test]
    fn the_grammar_starts_at_the_trigger_and_names_every_tool() {
        let grammar = ToolFormat::Inkling
            .grammar(&[shell_tool()])
            .expect("a grammar");
        assert!(grammar.lazy);
        assert_eq!(grammar.format, ToolFormat::Inkling);
        assert_eq!(grammar.triggers.len(), 1);
        assert_eq!(grammar.triggers[0].value, inkling::TOOL_JSON);
        assert!(grammar.grammar.contains("\"shell\""), "{}", grammar.grammar);
        assert!(
            grammar
                .grammar
                .contains("inkling-call ::= \"<|content_invoke_tool_json|>\"")
        );
        assert!(ToolFormat::Inkling.grammar(&[]).is_none());
    }
}
