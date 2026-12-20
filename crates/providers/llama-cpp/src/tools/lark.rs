//! Lark grammars for what follows each tool-call trigger.
//!
//! One generator per tool-call format, each in two tiers (design D1):
//!
//! * [`Tier::Schema`] restricts every call to a declared tool and its
//!   arguments to that tool's JSON schema.
//! * [`Tier::Generic`] checks call structure and tool names only and accepts
//!   the same language as the GBNF grammar of the format.
//!
//! The trigger itself (`<tool_call>`, `[TOOL_CALLS]`, ...) is consumed by
//! [`crate::tools::llg::LlgToolGrammar`] before the matcher starts, so every
//! grammar here begins right after it. Delimiters go through a [`Tag`]
//! closure that knows which of them are single special tokens in the
//! model's vocabulary (design D3).

use crate::chat_format::required_params;
use crate::common_chat::inkling;
use querymt::chat::Tool;
use serde_json::Value;
use std::fmt::Write as _;

/// How closely a grammar follows the tools' JSON schemas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tier {
    /// Parameter names, types, enums and required parameters follow the
    /// schema; array and object values follow their own schema.
    Schema,
    /// Call structure and tool names only.
    Generic,
}

/// A format delimiter as a Lark expression.
pub(crate) struct Delim {
    expr: String,
    /// One special token in the vocabulary. llguidance spells those as
    /// `0xFF`-prefixed bytes, which a text lexeme can never consume.
    special: bool,
}

impl Delim {
    /// Delimiter spelled out as text.
    pub(crate) fn literal(text: &str) -> Self {
        Self {
            expr: lark_string(text),
            special: false,
        }
    }

    /// Delimiter that is the single special token `id` (or its spelling).
    pub(crate) fn special(id: u32, text: &str) -> Self {
        Self {
            expr: format!("(<[{id}]> | {})", lark_string(text)),
            special: true,
        }
    }
}

/// Maps a delimiter's text to its Lark expression.
pub(crate) type Tag<'a> = &'a dyn Fn(&str) -> Delim;

/// Lark string literal (JSON string syntax).
pub(crate) fn lark_string(text: &str) -> String {
    serde_json::to_string(text).expect("string serializes")
}

/// Escape `text` for use inside a Lark `/regex/`.
fn lark_regex_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
            | '/' | '-' | '&' | '~' | '#' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out
}

/// Terminal matching any text that does not contain `terminator`; the
/// same language as [`crate::gbnf::ExclusionDfa`], as one regex lexeme.
fn exclusion_terminal(name: &str, terminator: &str) -> String {
    format!(
        "{name}: /(?s:.*)/ & ~/(?s:.*){}(?s:.*)/\n",
        lark_regex_escape(terminator)
    )
}

/// Terminals every grammar may use.
const TERMINALS: &str = r"WS: /[ \t\n\r]+/
NUMBER: /-?([0-9]|[1-9][0-9]*)(\.[0-9]+)?([eE][+\-]?[0-9]+)?/
IDENT: /[A-Za-z_][A-Za-z0-9_\-]*/
";

/// JSON rules for the generic tier, the same language as `json_gbnf_rules`
/// in `chat_format`. They are not `%json`: that follows the JSON spec and
/// forbids raw control characters in strings, which the GBNF rule
/// `[^"\\]` accepts.
const GENERIC_JSON: &str = r#"JSTRING: /"([^"\\]|\\(["\\\/bfnrt]|u[0-9a-fA-F]{4}))*"/
jvalue: jobject | jarray | JSTRING | NUMBER | "true" | "false" | "null"
jobject: "{" WS? (jmember (WS? "," WS? jmember)*)? WS? "}"
jmember: JSTRING WS? ":" WS? jvalue
jarray: "[" WS? (jvalue (WS? "," WS? jvalue)*)? WS? "]"
"#;

/// Terminals, plus the GBNF-equivalent JSON rules for the generic tier.
fn push_terminals(out: &mut String, tier: Tier, json: bool) {
    out.push_str(TERMINALS);
    if json && tier == Tier::Generic {
        out.push_str(GENERIC_JSON);
    }
}

/// Rule `name` for text that ends with `close`, containing `exclude` nowhere.
///
/// A special-token terminator is a separate item after the text lexeme. An
/// ordinary-text one is attached to the lexeme as its `suffix`, which makes
/// the lexeme end at the first occurrence (design D3).
fn text_rule(out: &mut String, name: &str, exclude: &str, close: &Delim, suffix: &str) {
    let terminal = name.to_ascii_uppercase();
    if close.special {
        let _ = writeln!(out, "{name}: {terminal} {}", close.expr);
    } else {
        let _ = writeln!(out, "{name}[suffix={}]: {terminal}", lark_string(suffix));
    }
    out.push_str(&exclusion_terminal(&terminal, exclude));
}

/// `%json` expression for `schema`, compiled leniently: `oneOf` is treated
/// as `anyOf` and unsupported keywords are ignored. The options travel in
/// the schema itself (`x-guidance`), as `%json` has no option syntax.
pub(crate) fn json_schema_expr(schema: &Value) -> String {
    let mut schema = schema.clone();
    if let Some(object) = schema.as_object_mut() {
        object.insert(
            "x-guidance".into(),
            serde_json::json!({"coerce_one_of": true, "lenient": true}),
        );
    }
    format!("%json {schema}")
}

/// `%json` expression for one value: its schema, or any JSON.
fn json_value_expr(schema: &Value, tier: Tier) -> String {
    if tier == Tier::Schema && schema.is_object() {
        json_schema_expr(schema)
    } else {
        "%json {}".to_string()
    }
}

/// The arguments schema of `tool` as an object schema.
fn object_schema(tool: &Tool) -> Value {
    let mut schema = tool.function.parameters.clone();
    match schema.as_object_mut() {
        Some(object) => {
            object.entry("type").or_insert_with(|| "object".into());
        }
        None => schema = serde_json::json!({"type": "object"}),
    }
    schema
}

/// `"a" | "b"` over the tool names.
fn name_alternatives(tools: &[Tool]) -> String {
    tools
        .iter()
        .map(|tool| lark_string(&tool.function.name))
        .collect::<Vec<_>>()
        .join(" | ")
}

fn alternatives(count: usize) -> String {
    (0..count)
        .map(|i| format!("c{i}"))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// A parameter a tool declares.
struct Declared<'a> {
    name: &'a str,
    schema: &'a Value,
    required: bool,
}

/// Declared parameters in schema order, which is also the order models are
/// trained to write them in (design D2).
fn declared(schema: &Value) -> Vec<Declared<'_>> {
    let required = required_params(schema);
    schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|props| {
            props
                .iter()
                .map(|(name, schema)| Declared {
                    name,
                    schema,
                    required: required.contains(name.as_str()),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// JSON Schema allows undeclared properties unless told otherwise.
fn extras_allowed(schema: &Value) -> bool {
    schema.get("additionalProperties") != Some(&Value::Bool(false))
}

/// What a parameter's schema asks for, independent of the format.
/// What a parameter's schema asks for, independent of the format.
#[derive(Debug, PartialEq)]
enum Kind<'a> {
    Text,
    Enum(Vec<&'a str>),
    /// An enum with a value that is not a string: exactly these JSON values.
    Values(Vec<&'a Value>),
    Number,
    Bool,
    Null,
    Array,
    Object,
    /// A `type` list that allows no string: a value of any of these kinds.
    Union(Vec<Kind<'a>>),
    /// No usable type.
    Any,
}

fn classify(schema: &Value) -> Kind<'_> {
    let values = schema.get("enum").and_then(Value::as_array);
    // An enum lists every value the schema allows, whatever its type says, as in llama.cpp's
    // schema builder (`common/json-schema.cpp`). An enum of strings only is handled below.
    if let Some(values) = values.filter(|values| values.iter().any(|v| !v.is_string())) {
        return Kind::Values(values.iter().collect());
    }
    let string_enum = values.is_some_and(|values| !values.is_empty());
    if let Some(types) = schema.get("type").and_then(Value::as_array)
        && !string_enum
        && let Some(kind) = type_union(types)
    {
        return kind;
    }
    let ty = schema.get("type").and_then(Value::as_str);
    match ty {
        Some("string") | None => {
            let values: Vec<&str> = schema
                .get("enum")
                .and_then(Value::as_array)
                .map(|values| values.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if !values.is_empty() {
                Kind::Enum(values)
            } else if ty.is_some() {
                Kind::Text
            } else {
                Kind::Any
            }
        }
        Some("integer" | "number") => Kind::Number,
        Some("boolean") => Kind::Bool,
        Some("null") => Kind::Null,
        Some("array") => Kind::Array,
        Some("object") => Kind::Object,
        Some(_) => Kind::Any,
    }
}

/// A `type` list that allows no string, as llama.cpp reads it: `{"type": [A, B]}` is
/// `{"anyOf": [{"type": A}, {"type": B}]}`. `None` for a list that allows a string (a value
/// that may be a string is free text), is empty or names an unknown type; such a list keeps
/// the free text it had before.
fn type_union(types: &[Value]) -> Option<Kind<'static>> {
    let mut kinds = Vec::new();
    for ty in types {
        let kind = match ty.as_str()? {
            "integer" | "number" => Kind::Number,
            "boolean" => Kind::Bool,
            "null" => Kind::Null,
            "array" => Kind::Array,
            "object" => Kind::Object,
            _ => return None,
        };
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    match kinds.len() {
        0 => None,
        1 => kinds.pop(),
        _ => Some(Kind::Union(kinds)),
    }
}

/// `("a" | "b")` over `values`, each wrapped by `wrap`.
fn enum_expr<'a>(values: &[&'a str], wrap: impl Fn(&'a str) -> String) -> String {
    let alts = values.iter().map(|v| wrap(v)).collect::<Vec<_>>();
    format!("({})", alts.join(" | "))
}

/// `(v1 | v2)` over the values of an enum, each spelled by `spell`.
fn values_expr(values: &[&Value], spell: impl Fn(&Value) -> String) -> String {
    let alts = values.iter().map(|v| spell(v)).collect::<Vec<_>>();
    format!("({})", alts.join(" | "))
}

/// A value as written where values are raw text: a string as it is, any other value as its
/// JSON, which is how the parsers read it back (`coerce_param_value`).
fn raw_literal(value: &Value) -> String {
    match value {
        Value::String(text) => lark_string(text),
        other => lark_string(&other.to_string()),
    }
}

/// `(a | b)` over the kinds of a type union, each rendered by `each`.
fn union_expr<'a>(kinds: &[Kind<'a>], each: impl Fn(&Kind<'a>) -> String) -> String {
    let alts = kinds.iter().map(each).collect::<Vec<_>>();
    format!("({})", alts.join(" | "))
}

/// One member of a type union in the generic JSON rules ([`GENERIC_JSON`]).
fn generic_json(kind: &Kind<'_>) -> String {
    match kind {
        Kind::Number => "NUMBER".to_string(),
        Kind::Bool => "(\"true\" | \"false\")".to_string(),
        Kind::Null => "\"null\"".to_string(),
        Kind::Array => "jarray".to_string(),
        Kind::Object => "jobject".to_string(),
        // A union holds the kinds above only (`type_union`).
        _ => "jvalue".to_string(),
    }
}

/// One parameter of a list: its complete Lark item and whether it must be present.
struct Param {
    expr: String,
    required: bool,
}

fn skippable(required: bool, take: String, skip: &Option<String>) -> String {
    match (required, skip) {
        (true, _) => take,
        (false, Some(skip)) => format!("{take} | {skip}"),
        (false, None) => format!("({take})?"),
    }
}

fn then(head: String, tail: &Option<String>) -> String {
    match tail {
        Some(tail) => format!("{head} {tail}"),
        None => head,
    }
}

/// Emit rules for `params` in order, `sep` between present ones, required
/// ones mandatory and optional ones skippable. With `extra`, any number of
/// further members of that shape may follow. Returns the Lark expression for
/// the whole list, or `None` when no parameter can appear.
///
/// `_sN` means "nothing written yet" and `_rN` "something written, so a
/// separator comes first"; both start at parameter N.
fn param_list(
    out: &mut String,
    prefix: &str,
    params: &[Param],
    sep: &str,
    extra: Option<&str>,
) -> Option<String> {
    let with_sep = |expr: &str| {
        if sep.is_empty() {
            expr.to_string()
        } else {
            format!("{sep} {expr}")
        }
    };
    let (mut rest, mut seq) = (None, None);
    if let Some(extra) = extra {
        let _ = writeln!(out, "{prefix}_more: ({})*", with_sep(extra));
        let _ = writeln!(out, "{prefix}_first: {extra} {prefix}_more");
        rest = Some(format!("{prefix}_more"));
        seq = Some(format!("{prefix}_first?"));
    }
    for (k, param) in params.iter().enumerate().rev() {
        let take = then(with_sep(&param.expr), &rest);
        let _ = writeln!(
            out,
            "{prefix}_r{k}: {}",
            skippable(param.required, take, &rest)
        );
        let take = then(param.expr.clone(), &rest);
        let _ = writeln!(
            out,
            "{prefix}_s{k}: {}",
            skippable(param.required, take, &seq)
        );
        rest = Some(format!("{prefix}_r{k}"));
        seq = Some(format!("{prefix}_s{k}"));
    }
    seq
}

/// Terminal for the name of an undeclared parameter of tool `i`: any
/// identifier except the declared ones, which must follow their own rule.
fn extra_name(out: &mut String, i: usize, schema: &Value) -> String {
    let names = declared(schema)
        .iter()
        .map(|d| lark_regex_escape(d.name))
        .collect::<Vec<_>>();
    let rule = format!("XN{i}");
    let ident = r"/[A-Za-z_][A-Za-z0-9_\-]*/";
    if names.is_empty() {
        let _ = writeln!(out, "{rule}: {ident}");
    } else {
        let _ = writeln!(out, "{rule}: {ident} & ~/({})/", names.join("|"));
    }
    rule
}

fn slot(list: Option<String>) -> String {
    list.map(|list| format!("{list} ")).unwrap_or_default()
}

/// Qwen XML-function format, after `<tool_call>`.
/// Mirrors `qwen_function_tool_grammar`:
///
/// ```text
/// toolcall ::= "<tool_call>\n" tool-alt "</tool_call>"   (one or more)
/// call     ::= "<function=NAME>\n" param* "</function>\n"
/// param    ::= "<parameter=K>\n" value "\n</parameter>\n"
/// ```
///
/// String values end at the first `\n</parameter>\n` and may not contain
/// `</parameter>` at all, exactly like the GBNF `value-text` exclusion.
pub(crate) fn qwen_function_lark(tools: &[Tool], tag: Tag<'_>, tier: Tier) -> Option<String> {
    if tools.is_empty() {
        return None;
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "start: \"\\n\" alt close_t (open_t \"\\n\" alt close_t)*"
    );
    let _ = writeln!(out, "open_t: {}", tag("<tool_call>").expr);
    let _ = writeln!(out, "close_t: {}", tag("</tool_call>").expr);
    let _ = writeln!(out, "alt: {}", alternatives(tools.len()).replace('c', "f"));
    let close = lark_string("\n</parameter>\n");
    text_rule(
        &mut out,
        "text_value",
        "</parameter>",
        &Delim::literal("\n</parameter>\n"),
        "\n</parameter>\n",
    );
    push_terminals(&mut out, tier, true);

    for (i, tool) in tools.iter().enumerate() {
        let schema = &tool.function.parameters;
        let params: Vec<Param> = declared(schema)
            .into_iter()
            .map(|d| {
                let open = lark_string(&format!("<parameter={}>\n", d.name));
                let value = match classify(d.schema) {
                    Kind::Text | Kind::Any => None,
                    Kind::Enum(values) => Some(enum_expr(&values, lark_string)),
                    Kind::Number => Some("NUMBER".to_string()),
                    Kind::Bool => Some("(\"true\" | \"false\")".to_string()),
                    Kind::Null => Some("\"null\"".to_string()),
                    Kind::Array => Some(match tier {
                        Tier::Schema => json_schema_expr(d.schema),
                        Tier::Generic => "jarray".to_string(),
                    }),
                    Kind::Object => Some(match tier {
                        Tier::Schema => json_schema_expr(d.schema),
                        Tier::Generic => "jobject".to_string(),
                    }),
                    Kind::Values(values) => Some(values_expr(&values, raw_literal)),
                    // JSON of the schema, as llama.cpp's Qwen3-Coder parser writes a value
                    // that may not be a string.
                    Kind::Union(kinds) => Some(match tier {
                        Tier::Schema => json_schema_expr(d.schema),
                        Tier::Generic => union_expr(&kinds, generic_json),
                    }),
                };
                Param {
                    expr: match value {
                        None => format!("{open} text_value"),
                        Some(value) => format!("{open} {value} {close}"),
                    },
                    required: d.required,
                }
            })
            .collect();
        let extra = (tier == Tier::Schema && extras_allowed(schema)).then(|| {
            let name = extra_name(&mut out, i, schema);
            format!("\"<parameter=\" {name} \">\\n\" text_value")
        });
        let list = param_list(&mut out, &format!("f{i}"), &params, "", extra.as_deref());
        let _ = writeln!(
            out,
            "f{i}: {} {}{}",
            lark_string(&format!("<function={}>\n", tool.function.name)),
            slot(list),
            lark_string("</function>\n"),
        );
    }
    Some(out)
}

/// Ministral format, after `[TOOL_CALLS]`: `tool-name "[ARGS]" object ws`,
/// one or more calls. The schema tier constrains each tool's arguments to
/// its own parameter schema.
pub(crate) fn ministral_lark(tools: &[Tool], tag: Tag<'_>, tier: Tier) -> Option<String> {
    if tools.is_empty() {
        return None;
    }
    let mut out = String::new();
    let _ = writeln!(out, "start: call (open_t call)*");
    let _ = writeln!(out, "open_t: {}", tag("[TOOL_CALLS]").expr);
    let _ = writeln!(out, "args_t: {}", tag("[ARGS]").expr);
    push_terminals(&mut out, tier, true);
    match tier {
        Tier::Generic => {
            let _ = writeln!(out, "call: name args_t jobject WS?");
            let _ = writeln!(out, "name: {}", name_alternatives(tools));
        }
        Tier::Schema => {
            let _ = writeln!(out, "call: {}", alternatives(tools.len()));
            for (i, tool) in tools.iter().enumerate() {
                let _ = writeln!(
                    out,
                    "c{i}: {} args_t {} WS?",
                    lark_string(&tool.function.name),
                    json_schema_expr(&object_schema(tool))
                );
            }
        }
    }
    Some(out)
}

/// Qwen3 JSON format, after `<tool_call>`:
/// `{"name": NAME, "arguments": ARGS}` then `</tool_call>`, repeatable.
pub(crate) fn qwen3_lark(tools: &[Tool], tag: Tag<'_>, tier: Tier) -> Option<String> {
    if tools.is_empty() {
        return None;
    }
    let mut out = String::new();
    let _ = writeln!(out, "start: call (open_t call)*");
    let _ = writeln!(out, "open_t: {}", tag("<tool_call>").expr);
    let _ = writeln!(out, "close_t: {}", tag("</tool_call>").expr);
    push_terminals(&mut out, tier, true);
    let name_key = lark_string("\"name\"");
    let args_key = lark_string("\"arguments\"");
    let _ = writeln!(out, "head: WS? \"{{\" WS? {name_key} WS? \":\" WS?");
    let _ = writeln!(out, "mid: WS? \",\" WS? {args_key} WS? \":\" WS?");
    let _ = writeln!(out, "tail: WS? \"}}\" WS? close_t WS?");
    let quoted = |name: &str| lark_string(&serde_json::to_string(name).expect("name serializes"));
    match tier {
        Tier::Generic => {
            let names = tools
                .iter()
                .map(|tool| quoted(&tool.function.name))
                .collect::<Vec<_>>()
                .join(" | ");
            let _ = writeln!(out, "call: head name mid jobject tail");
            let _ = writeln!(out, "name: {names}");
        }
        Tier::Schema => {
            let _ = writeln!(out, "call: {}", alternatives(tools.len()));
            for (i, tool) in tools.iter().enumerate() {
                let _ = writeln!(
                    out,
                    "c{i}: head {} mid {} tail",
                    quoted(&tool.function.name),
                    json_schema_expr(&object_schema(tool))
                );
            }
        }
    }
    Some(out)
}

/// LFM2 format, after `<|tool_call_start|>`:
/// `[name(k=v, ...)]<|tool_call_end|>`. Values are JSON.
pub(crate) fn lfm2_lark(tools: &[Tool], tag: Tag<'_>, tier: Tier) -> Option<String> {
    if tools.is_empty() {
        return None;
    }
    let mut out = String::new();
    let _ = writeln!(out, "start: \"[\" call (\",\" WS? call)* \"]\" end_t WS?");
    let _ = writeln!(out, "end_t: {}", tag("<|tool_call_end|>").expr);
    push_terminals(&mut out, tier, true);
    match tier {
        Tier::Generic => {
            let _ = writeln!(out, "call: name \"(\" WS? kwargs? WS? \")\"");
            let _ = writeln!(out, "kwargs: kwarg (\",\" WS? kwarg)*");
            let _ = writeln!(out, "kwarg: IDENT WS? \"=\" WS? jvalue");
            let _ = writeln!(out, "name: {}", name_alternatives(tools));
        }
        Tier::Schema => {
            let _ = writeln!(out, "call: {}", alternatives(tools.len()));
            for (i, tool) in tools.iter().enumerate() {
                let schema = &tool.function.parameters;
                let params: Vec<Param> = declared(schema)
                    .into_iter()
                    .map(|d| Param {
                        expr: format!(
                            "{} WS? \"=\" WS? {}",
                            lark_string(d.name),
                            json_value_expr(d.schema, tier)
                        ),
                        required: d.required,
                    })
                    .collect();
                let extra = extras_allowed(schema).then(|| {
                    let name = extra_name(&mut out, i, schema);
                    format!("{name} WS? \"=\" WS? %json {{}}")
                });
                let list = param_list(
                    &mut out,
                    &format!("c{i}"),
                    &params,
                    "\",\" WS?",
                    extra.as_deref(),
                );
                let _ = writeln!(
                    out,
                    "c{i}: {} \"(\" WS? {}WS? \")\"",
                    lark_string(&tool.function.name),
                    slot(list)
                );
            }
        }
    }
    Some(out)
}

/// FunctionGemma format, after `<start_function_call>`:
/// `call:NAME{k:<escape>TEXT<escape>,...}<end_function_call>`.
pub(crate) fn function_gemma_lark(tools: &[Tool], tag: Tag<'_>, tier: Tier) -> Option<String> {
    if tools.is_empty() {
        return None;
    }
    let escape = tag("<escape>");
    let mut out = String::new();
    let _ = writeln!(out, "start: call (open_t call)*");
    let _ = writeln!(out, "open_t: {}", tag("<start_function_call>").expr);
    let _ = writeln!(out, "end_t: {}", tag("<end_function_call>").expr);
    let _ = writeln!(out, "esc_t: {}", escape.expr);
    text_rule(&mut out, "esc_text", "<escape>", &escape, "<escape>");
    push_terminals(&mut out, tier, false);
    let text_member = "WS? \":\" WS? esc_t esc_text";
    match tier {
        Tier::Generic => {
            let _ = writeln!(
                out,
                "call: \"call:\" name \"{{\" WS? members? WS? \"}}\" end_t WS?"
            );
            let _ = writeln!(out, "members: member (\",\" WS? member)*");
            let _ = writeln!(out, "member: IDENT {text_member}");
            let _ = writeln!(out, "name: {}", name_alternatives(tools));
        }
        Tier::Schema => {
            let _ = writeln!(out, "call: {}", alternatives(tools.len()));
            for (i, tool) in tools.iter().enumerate() {
                let schema = &tool.function.parameters;
                let params: Vec<Param> = declared(schema)
                    .into_iter()
                    .map(|d| {
                        let value = match classify(d.schema) {
                            Kind::Text | Kind::Any => "esc_t esc_text".to_string(),
                            Kind::Enum(values) => {
                                format!("esc_t {} esc_t", enum_expr(&values, lark_string))
                            }
                            Kind::Number => "esc_t NUMBER esc_t".to_string(),
                            Kind::Bool => "esc_t (\"true\" | \"false\") esc_t".to_string(),
                            Kind::Null => "esc_t \"null\" esc_t".to_string(),
                            Kind::Array | Kind::Object => {
                                format!("esc_t {} esc_t", json_value_expr(d.schema, tier))
                            }
                            Kind::Values(values) => {
                                format!("esc_t {} esc_t", values_expr(&values, raw_literal))
                            }
                            Kind::Union(kinds) => {
                                let union = match tier {
                                    Tier::Schema => json_schema_expr(d.schema),
                                    Tier::Generic => union_expr(&kinds, |kind| match kind {
                                        Kind::Number => "NUMBER".to_string(),
                                        Kind::Bool => "(\"true\" | \"false\")".to_string(),
                                        Kind::Null => "\"null\"".to_string(),
                                        _ => json_value_expr(d.schema, tier),
                                    }),
                                };
                                format!("esc_t {union} esc_t")
                            }
                        };
                        Param {
                            expr: format!("{} WS? \":\" WS? {value}", lark_string(d.name)),
                            required: d.required,
                        }
                    })
                    .collect();
                let extra = extras_allowed(schema).then(|| {
                    let name = extra_name(&mut out, i, schema);
                    format!("{name} {text_member}")
                });
                let list = param_list(
                    &mut out,
                    &format!("c{i}"),
                    &params,
                    "\",\" WS?",
                    extra.as_deref(),
                );
                let _ = writeln!(
                    out,
                    "c{i}: \"call:\" {} \"{{\" WS? {}WS? \"}}\" end_t WS?",
                    lark_string(&tool.function.name),
                    slot(list)
                );
            }
        }
    }
    Some(out)
}

/// Gemma 4 format, after `<|tool_call>`:
/// `call:NAME{k:V,...}<tool_call|>` with `<|"|>` delimited strings and
/// recursive objects and arrays. The schema tier types the top-level
/// parameters; nested values stay structural (proposal, non-goals).
pub(crate) fn gemma4_lark(tools: &[Tool], tag: Tag<'_>, tier: Tier) -> Option<String> {
    const QUOTE: &str = "<|\"|>";
    if tools.is_empty() {
        return None;
    }
    let quote = tag(QUOTE);
    let mut out = String::new();
    let _ = writeln!(out, "start: one (open_t one)*");
    let _ = writeln!(out, "one: \"call:\" call end_t WS?");
    let _ = writeln!(out, "open_t: {}", tag("<|tool_call>").expr);
    let _ = writeln!(out, "end_t: {}", tag("<tool_call|>").expr);
    let _ = writeln!(out, "q_t: {}", quote.expr);
    text_rule(&mut out, "gtext", QUOTE, &quote, QUOTE);
    push_terminals(&mut out, tier, false);
    out.push_str(
        "gvalue: gobject | garray | gstring | NUMBER | \"true\" | \"false\" | \"null\"\n\
         gstring: q_t gtext\n\
         gobject: \"{\" WS? (gmember (\",\" WS? gmember)*)? WS? \"}\"\n\
         gmember: IDENT WS? \":\" WS? gvalue\n\
         garray: \"[\" WS? (gvalue (\",\" WS? gvalue)*)? WS? \"]\"\n",
    );
    match tier {
        Tier::Generic => {
            let _ = writeln!(out, "call: name gobject");
            let _ = writeln!(out, "name: {}", name_alternatives(tools));
        }
        Tier::Schema => {
            let _ = writeln!(out, "call: {}", alternatives(tools.len()));
            for (i, tool) in tools.iter().enumerate() {
                let schema = &tool.function.parameters;
                let params: Vec<Param> = declared(schema)
                    .into_iter()
                    .map(|d| {
                        let value = match classify(d.schema) {
                            Kind::Text => "gstring".to_string(),
                            Kind::Any => "gvalue".to_string(),
                            Kind::Enum(values) => {
                                enum_expr(&values, |v| format!("q_t {} q_t", lark_string(v)))
                            }
                            Kind::Number => "NUMBER".to_string(),
                            Kind::Bool => "(\"true\" | \"false\")".to_string(),
                            Kind::Null => "\"null\"".to_string(),
                            Kind::Array => "garray".to_string(),
                            Kind::Object => "gobject".to_string(),
                            Kind::Values(values) => values_expr(&values, gemma4_literal),
                            Kind::Union(kinds) => union_expr(&kinds, |kind| match kind {
                                Kind::Number => "NUMBER".to_string(),
                                Kind::Bool => "(\"true\" | \"false\")".to_string(),
                                Kind::Null => "\"null\"".to_string(),
                                Kind::Array => "garray".to_string(),
                                Kind::Object => "gobject".to_string(),
                                _ => "gvalue".to_string(),
                            }),
                        };
                        Param {
                            expr: format!("{} WS? \":\" WS? {value}", lark_string(d.name)),
                            required: d.required,
                        }
                    })
                    .collect();
                let extra = extras_allowed(schema).then(|| {
                    let name = extra_name(&mut out, i, schema);
                    format!("{name} WS? \":\" WS? gvalue")
                });
                let list = param_list(
                    &mut out,
                    &format!("c{i}"),
                    &params,
                    "\",\" WS?",
                    extra.as_deref(),
                );
                let _ = writeln!(
                    out,
                    "c{i}: {} \"{{\" WS? {}WS? \"}}\"",
                    lark_string(&tool.function.name),
                    slot(list)
                );
            }
        }
    }
    Some(out)
}

/// One enum value in Gemma 4's syntax, written compactly: strings in the string delimiters,
/// keys bare. An object with a key that is not an identifier, which [`gemma4_lark`]'s `gmember`
/// cannot spell, is any object.
fn gemma4_literal(value: &Value) -> String {
    let seq = |open: &str, items: Vec<String>, close: &str| {
        let mut parts = vec![lark_string(open)];
        parts.push(items.join(" \",\" "));
        parts.push(lark_string(close));
        parts.retain(|part| !part.is_empty());
        parts.join(" ")
    };
    let ident = |key: &str| {
        let mut chars = key.chars();
        chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    };
    match value {
        Value::String(text) => format!("q_t {} q_t", lark_string(text)),
        Value::Array(items) => seq("[", items.iter().map(gemma4_literal).collect(), "]"),
        Value::Object(map) if map.keys().all(|key| ident(key)) => seq(
            "{",
            map.iter()
                .map(|(key, value)| format!("{} \":\" {}", lark_string(key), gemma4_literal(value)))
                .collect(),
            "}",
        ),
        Value::Object(_) => "gobject".to_string(),
        other => lark_string(&other.to_string()),
    }
}

/// Inkling format, after `<|content_invoke_tool_json|>`:
/// `{"name":"NAME","args":{...}}<|end_message|>`, then for each further call
/// `<|message_model|>[NAME]<|content_invoke_tool_json|>` and the JSON again.
///
/// The name before the trigger is free in the model's own grammar (llama.cpp's Inkling
/// parser reads it with `until`), and some models write none, so it is optional here; the
/// name in the JSON is the one that counts. The turn may end with `<|content_model_end_sampling|>`.
pub(crate) fn inkling_lark(tools: &[Tool], tag: Tag<'_>, tier: Tier) -> Option<String> {
    if tools.is_empty() {
        return None;
    }
    let mut out = String::new();
    let _ = writeln!(out, "start: call (more call)* stop_t?");
    let _ = writeln!(out, "more: header_t name_t? json_t");
    let _ = writeln!(out, "header_t: {}", tag(inkling::HEADER).expr);
    let _ = writeln!(out, "json_t: {}", tag(inkling::TOOL_JSON).expr);
    let _ = writeln!(out, "end_t: {}", tag(inkling::END).expr);
    let _ = writeln!(out, "stop_t: {}", tag(inkling::STOP).expr);
    let _ = writeln!(out, "name_t: {}", name_alternatives(tools));
    push_terminals(&mut out, tier, true);
    let _ = writeln!(out, "head: {}", lark_string("{\"name\":"));
    let _ = writeln!(out, "mid: {}", lark_string(",\"args\":"));
    let _ = writeln!(out, "tail: \"}}\" end_t");
    let quoted = |name: &str| lark_string(&serde_json::to_string(name).expect("name serializes"));
    match tier {
        Tier::Generic => {
            let names = tools
                .iter()
                .map(|tool| quoted(&tool.function.name))
                .collect::<Vec<_>>()
                .join(" | ");
            let _ = writeln!(out, "call: head name mid jobject tail");
            let _ = writeln!(out, "name: {names}");
        }
        Tier::Schema => {
            let _ = writeln!(out, "call: {}", alternatives(tools.len()));
            for (i, tool) in tools.iter().enumerate() {
                let _ = writeln!(
                    out,
                    "c{i}: head {} mid {} tail",
                    quoted(&tool.function.name),
                    json_schema_expr(&object_schema(tool))
                );
            }
        }
    }
    Some(out)
}

/// Flint format, after `<tool_call>`:
/// `NAME<arg_key>K</arg_key><arg_value>V</arg_value>...</tool_call>`, then for each further
/// call the trigger again. Mirrors `flint_tool_grammar` and llama.cpp's tagged-argument
/// autoparser (`build_tool_parser_tag_tagged`): required parameters in schema order, then
/// optional ones in any order and number; a value that may be a string is raw text up to
/// `</arg_value>`, any other value is JSON of its type.
pub(crate) fn flint_lark(tools: &[Tool], tag: Tag<'_>, tier: Tier) -> Option<String> {
    use crate::chat_format::flint::*;
    if tools.is_empty() {
        return None;
    }
    let mut out = String::new();
    let _ = writeln!(out, "start: one (WS? open_t one)* WS?");
    let _ = writeln!(out, "one: WS? call WS? close_t");
    let _ = writeln!(out, "open_t: {}", tag(CALL_OPEN).expr);
    let _ = writeln!(out, "close_t: {}", tag(CALL_CLOSE).expr);
    let _ = writeln!(out, "ko_t: {}", tag(KEY_OPEN).expr);
    let _ = writeln!(out, "kc_t: {}", tag(KEY_CLOSE).expr);
    let _ = writeln!(out, "vo_t: {}", tag(VALUE_OPEN).expr);
    let value_close = tag(VALUE_CLOSE);
    let _ = writeln!(out, "vc_t: {}", value_close.expr);
    let _ = writeln!(out, "call: {}", alternatives(tools.len()));
    text_rule(
        &mut out,
        "text_value",
        VALUE_CLOSE,
        &value_close,
        VALUE_CLOSE,
    );
    push_terminals(&mut out, tier, true);

    for (i, tool) in tools.iter().enumerate() {
        let schema = &tool.function.parameters;
        let (mut required, mut optional) = (Vec::new(), Vec::new());
        for d in declared(schema) {
            let value = tagged_value(d.schema, tier, "vc_t");
            let param = format!("ko_t {} kc_t WS? vo_t {value}", lark_string(d.name));
            if d.required {
                required.push(param);
            } else {
                optional.push(param);
            }
        }
        if tier == Tier::Schema && extras_allowed(schema) {
            let name = extra_name(&mut out, i, schema);
            optional.push(format!("ko_t {name} kc_t WS? vo_t text_value"));
        }
        let mut body = lark_string(&tool.function.name);
        if !required.is_empty() {
            let _ = write!(body, " {}", required.join(" WS? "));
        }
        if !optional.is_empty() {
            let _ = writeln!(out, "c{i}_opt: {}", optional.join(" | "));
            let _ = write!(body, " (WS? c{i}_opt)*");
        }
        let _ = writeln!(out, "c{i}: {body}");
    }
    Some(out)
}

/// Lark value of one tagged argument whose raw text ends at `close` (`text_value` holds the
/// close itself): a value that may be a string is raw text, any other is JSON of its type.
fn tagged_value(schema: &Value, tier: Tier, close: &str) -> String {
    match classify(schema) {
        Kind::Text | Kind::Any => "text_value".to_string(),
        Kind::Enum(values) => format!("{} {close}", enum_expr(&values, lark_string)),
        Kind::Number => format!("NUMBER {close}"),
        Kind::Bool => format!("(\"true\" | \"false\") {close}"),
        Kind::Null => format!("\"null\" {close}"),
        Kind::Array => match tier {
            Tier::Schema => format!("{} {close}", json_schema_expr(schema)),
            Tier::Generic => format!("jarray {close}"),
        },
        Kind::Object => match tier {
            Tier::Schema => format!("{} {close}", json_schema_expr(schema)),
            Tier::Generic => format!("jobject {close}"),
        },
        Kind::Values(values) => format!("{} {close}", values_expr(&values, raw_literal)),
        Kind::Union(kinds) => match tier {
            Tier::Schema => format!("{} {close}", json_schema_expr(schema)),
            Tier::Generic => format!("{} {close}", union_expr(&kinds, generic_json)),
        },
    }
}

/// Muse Glimmer's ATEM format, after `<atem:function_calls>`: one
/// `<atem:invoke name="NAME">` holding `<atem:parameter name="K">V</atem:parameter>` arguments,
/// then `</atem:invoke></atem:function_calls>`; each further call is a new message
/// `<|eom|><|start|>assistant to=NAME<|message|>` whose block invokes NAME. Mirrors
/// `muse_tool_grammar` and llama.cpp's `common/parsers/muse-glimmer.cpp`: arguments in any
/// order and number, none required; a value that may be a string is raw text up to
/// `</atem:parameter>`, any other value is JSON of its type.
pub(crate) fn muse_glimmer_lark(tools: &[Tool], tag: Tag<'_>, tier: Tier) -> Option<String> {
    use crate::chat_format::muse::*;
    if tools.is_empty() {
        return None;
    }
    let mut out = String::new();
    let _ = writeln!(out, "start: WS? call WS? close_t more*");
    let _ = writeln!(out, "open_t: {}", tag(CALLS_OPEN).expr);
    let _ = writeln!(out, "close_t: {}", tag(CALLS_CLOSE).expr);
    let _ = writeln!(out, "eom_t: {}", tag(EOM).expr);
    let _ = writeln!(out, "start_t: {}", tag(START).expr);
    let _ = writeln!(out, "message_t: {}", tag(MESSAGE).expr);
    let _ = writeln!(out, "invoke_close_t: {}", tag(INVOKE_CLOSE).expr);
    let param_close = tag(PARAM_CLOSE);
    let _ = writeln!(out, "pc_t: {}", param_close.expr);
    let _ = writeln!(out, "call: {}", alternatives(tools.len()));
    let more = (0..tools.len())
        .map(|i| format!("m{i}"))
        .collect::<Vec<_>>()
        .join(" | ");
    let _ = writeln!(out, "more: {more}");
    text_rule(
        &mut out,
        "text_value",
        PARAM_CLOSE,
        &param_close,
        PARAM_CLOSE,
    );
    push_terminals(&mut out, tier, true);

    for (i, tool) in tools.iter().enumerate() {
        let schema = &tool.function.parameters;
        let name = &tool.function.name;
        let mut args: Vec<String> = declared(schema)
            .into_iter()
            .map(|d| {
                let open = lark_string(&format!("{PARAM_OPEN}{}\">", d.name));
                format!("{open} {}", tagged_value(d.schema, tier, "pc_t"))
            })
            .collect();
        if tier == Tier::Schema && extras_allowed(schema) {
            let extra = extra_name(&mut out, i, schema);
            args.push(format!(
                "{} {extra} \"\\\">\" text_value",
                lark_string(PARAM_OPEN)
            ));
        }
        let args = if args.is_empty() {
            String::new()
        } else {
            let _ = writeln!(out, "c{i}_arg: {}", args.join(" | "));
            format!(" (c{i}_arg WS?)*")
        };
        let _ = writeln!(
            out,
            "c{i}: {} WS?{args} invoke_close_t",
            lark_string(&format!("{INVOKE_OPEN}{name}\">"))
        );
        let _ = writeln!(
            out,
            "m{i}: eom_t start_t {} message_t open_t WS? c{i} WS? close_t",
            lark_string(&format!("assistant to={name}"))
        );
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_format::{ToolFormat, parse_assistant_format_with_tools};
    use crate::common_chat::ReasoningFormat;
    use llguidance::api::TopLevelGrammar;
    use llguidance::{Matcher, ParserFactory};
    use querymt::chat::FunctionTool;
    use serde_json::json;
    use toktrie::{ApproximateTokEnv, TokEnv, TokRxInfo, TokTrie};

    fn tool(name: &str, parameters: Value) -> Tool {
        Tool {
            tool_type: "function".to_string(),
            function: FunctionTool {
                name: name.to_string(),
                description: String::new(),
                parameters,
                strict: None,
            },
        }
    }

    fn tools() -> Vec<Tool> {
        vec![
            tool(
                "write_file",
                json!({
                    "type": "object",
                    "properties": {"path": {"type": "string"}, "content": {"type": "string"}},
                    "required": ["path", "content"]
                }),
            ),
            tool(
                "glob",
                json!({
                    "type": "object",
                    "properties": {
                        "pattern": {"type": "string"},
                        "limit": {"type": "integer"},
                        "hidden": {"type": "boolean"},
                        "mode": {"type": "string", "enum": ["fast", "full"]}
                    },
                    "required": ["pattern"]
                }),
            ),
        ]
    }

    /// `glob`-like tool that forbids undeclared parameters.
    fn closed_tools() -> Vec<Tool> {
        vec![tool(
            "glob",
            json!({
                "type": "object",
                "properties": {"pattern": {"type": "string"}},
                "required": ["pattern"],
                "additionalProperties": false
            }),
        )]
    }

    /// Byte-level vocabulary: one token per byte, plus the given special
    /// tokens (`0xFF`-prefixed in the trie, like a real vocabulary).
    struct Vocab {
        env: TokEnv,
        specials: &'static [&'static str],
    }

    impl Vocab {
        fn new(specials: &'static [&'static str]) -> Self {
            let mut words: Vec<Vec<u8>> = (0..=255u8).map(|b| vec![b]).collect();
            words.extend(
                specials
                    .iter()
                    .map(|s| [&[0xFF][..], s.as_bytes()].concat()),
            );
            words.push(b"\xFF<|eos|>".to_vec());
            let info = TokRxInfo::new(words.len() as u32, words.len() as u32 - 1);
            let env: TokEnv =
                std::sync::Arc::new(ApproximateTokEnv::new(TokTrie::from(&info, &words)));
            Self { env, specials }
        }

        fn tag(&self) -> impl Fn(&str) -> Delim + '_ {
            move |text| match self.specials.iter().position(|s| *s == text) {
                Some(i) => Delim::special(256 + i as u32, text),
                None => Delim::literal(text),
            }
        }

        /// Special tokens are recognised by their spelling.
        fn tokens(&self, text: &str) -> Vec<u32> {
            let bytes = text.as_bytes();
            let mut out = Vec::new();
            let mut i = 0;
            'next: while i < bytes.len() {
                for (k, special) in self.specials.iter().enumerate() {
                    if bytes[i..].starts_with(special.as_bytes()) {
                        out.push(256 + k as u32);
                        i += special.len();
                        continue 'next;
                    }
                }
                out.push(u32::from(bytes[i]));
                i += 1;
            }
            out
        }

        /// True when the whole text is accepted and the grammar can end there.
        fn accepts(&self, lark: &str, text: &str) -> bool {
            let mut factory = ParserFactory::new_simple(&self.env).unwrap();
            factory.quiet();
            let mut m =
                Matcher::new(factory.create_parser(TopLevelGrammar::from_lark(lark.to_string())));
            assert!(m.get_error().is_none(), "{:?}\n{lark}", m.get_error());
            let tokens = self.tokens(text);
            let n = m.try_consume_tokens(&tokens).unwrap_or(0);
            n == tokens.len() && m.is_accepting().unwrap_or(false)
        }
    }

    /// One tool-call format with how its calls are written.
    struct Case {
        format: ToolFormat,
        trigger: &'static str,
        /// What starts the next call after a complete one (the trigger, or for Inkling the
        /// header and then the trigger).
        next: &'static str,
        specials: &'static [&'static str],
    }

    const CASES: [Case; 9] = [
        Case {
            format: ToolFormat::Qwen3,
            trigger: "<tool_call>",
            next: "<tool_call>",
            specials: &[],
        },
        Case {
            format: ToolFormat::QwenFunction,
            trigger: "<tool_call>",
            next: "<tool_call>",
            specials: &[],
        },
        Case {
            format: ToolFormat::Ministral3,
            trigger: "[TOOL_CALLS]",
            next: "[TOOL_CALLS]",
            specials: &[],
        },
        Case {
            format: ToolFormat::Lfm2,
            trigger: "<|tool_call_start|>",
            next: "<|tool_call_start|>",
            specials: &["<|tool_call_end|>"],
        },
        Case {
            format: ToolFormat::FunctionGemma,
            trigger: "<start_function_call>",
            next: "<start_function_call>",
            specials: &["<end_function_call>", "<escape>", "<start_function_call>"],
        },
        Case {
            format: ToolFormat::Gemma4,
            trigger: "<|tool_call>",
            next: "<|tool_call>",
            specials: &["<tool_call|>", "<|\"|>", "<|tool_call>"],
        },
        Case {
            format: ToolFormat::Inkling,
            trigger: "<|content_invoke_tool_json|>",
            // No name between the header and the trigger: the optional case.
            next: "<|message_model|><|content_invoke_tool_json|>",
            specials: &[
                "<|message_model|>",
                "<|content_invoke_tool_json|>",
                "<|end_message|>",
                "<|content_model_end_sampling|>",
            ],
        },
        Case {
            format: ToolFormat::Flint,
            trigger: "<tool_call>",
            next: "<tool_call>",
            // Flint's markers are user-defined tokens that render as text, which llguidance
            // does not treat as special.
            specials: &[],
        },
        Case {
            format: ToolFormat::MuseGlimmer,
            trigger: "<atem:function_calls>",
            // A new message to the tool the next block invokes (`write_file` in the tests).
            next: "<|eom|><|start|>assistant to=write_file<|message|><atem:function_calls>",
            specials: &["<|eom|>", "<|start|>", "<|message|>"],
        },
    ];

    fn raw(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        }
    }

    impl Case {
        fn lark(&self, vocab: &Vocab, tools: &[Tool], tier: Tier) -> String {
            let tag = vocab.tag();
            let lark = match self.format {
                ToolFormat::Qwen3 => qwen3_lark(tools, &tag, tier),
                ToolFormat::QwenFunction => qwen_function_lark(tools, &tag, tier),
                ToolFormat::Ministral3 => ministral_lark(tools, &tag, tier),
                ToolFormat::Lfm2 => lfm2_lark(tools, &tag, tier),
                ToolFormat::FunctionGemma => function_gemma_lark(tools, &tag, tier),
                ToolFormat::Gemma4 => gemma4_lark(tools, &tag, tier),
                ToolFormat::Inkling => inkling_lark(tools, &tag, tier),
                ToolFormat::Flint => flint_lark(tools, &tag, tier),
                ToolFormat::MuseGlimmer => muse_glimmer_lark(tools, &tag, tier),
            };
            lark.expect("grammar")
        }

        /// The text after the trigger for one call.
        fn call(&self, name: &str, args: &[(&str, Value)]) -> String {
            let object = |args: &[(&str, Value)]| {
                Value::Object(
                    args.iter()
                        .map(|(k, v)| (k.to_string(), v.clone()))
                        .collect(),
                )
            };
            let join = |f: &dyn Fn(&str, &Value) -> String, sep: &str| {
                args.iter()
                    .map(|(k, v)| f(k, v))
                    .collect::<Vec<_>>()
                    .join(sep)
            };
            match self.format {
                ToolFormat::Inkling => format!(
                    "{{\"name\":\"{name}\",\"args\":{}}}<|end_message|>",
                    object(args)
                ),
                ToolFormat::Qwen3 => format!(
                    "\n{{\"name\": \"{name}\", \"arguments\": {}}}\n</tool_call>",
                    object(args)
                ),
                ToolFormat::QwenFunction => format!(
                    "\n<function={name}>\n{}</function>\n</tool_call>",
                    join(
                        &|k, v| format!("<parameter={k}>\n{}\n</parameter>\n", raw(v)),
                        ""
                    )
                ),
                ToolFormat::Ministral3 => format!("{name}[ARGS]{}", object(args)),
                ToolFormat::Lfm2 => format!(
                    "[{name}({})]<|tool_call_end|>",
                    join(&|k, v| format!("{k}={v}"), ", ")
                ),
                ToolFormat::FunctionGemma => format!(
                    "call:{name}{{{}}}<end_function_call>",
                    join(&|k, v| format!("{k}:<escape>{}<escape>", raw(v)), ",")
                ),
                ToolFormat::Gemma4 => format!(
                    "call:{name}{{{}}}<tool_call|>",
                    join(
                        &|k, v| match v {
                            Value::String(s) => format!("{k}:<|\"|>{s}<|\"|>"),
                            other => format!("{k}:{other}"),
                        },
                        ","
                    )
                ),
                ToolFormat::Flint => format!(
                    "{name}{}</tool_call>",
                    join(
                        &|k, v| format!("<arg_key>{k}</arg_key><arg_value>{}</arg_value>", raw(v)),
                        ""
                    )
                ),
                ToolFormat::MuseGlimmer => format!(
                    "\n<atem:invoke name=\"{name}\">\n{}</atem:invoke>\n</atem:function_calls>",
                    join(
                        &|k, v| format!(
                            "<atem:parameter name=\"{k}\">{}</atem:parameter>\n",
                            raw(v)
                        ),
                        ""
                    )
                ),
            }
        }

        /// Arguments the provider parses out of `trigger + body`.
        fn parsed(&self, tools: &[Tool], body: &str) -> Option<Value> {
            if self.format == ToolFormat::Flint {
                let text = format!("{}{body}", self.trigger);
                let calls = crate::chat_format::parse_flint_reply(&text, false, tools).tool_calls?;
                return serde_json::from_str(&calls.first()?.function.arguments).ok();
            }
            // Inkling's and Muse Glimmer's blocks start at a header; the others are read from
            // the trigger.
            let (text, reasoning) = if self.format == ToolFormat::Inkling {
                (
                    format!("{}{}{body}", inkling::HEADER, self.trigger),
                    ReasoningFormat::Inkling,
                )
            } else if self.format == ToolFormat::MuseGlimmer {
                (
                    format!(
                        "<|start|>assistant to=tool<|message|>{}{body}",
                        self.trigger
                    ),
                    ReasoningFormat::MuseGlimmer,
                )
            } else {
                (
                    format!("{}{body}", self.trigger),
                    ReasoningFormat::ThinkTags,
                )
            };
            let parsed = parse_assistant_format_with_tools(&text, reasoning, false, tools);
            let calls = parsed.tool_calls?;
            serde_json::from_str(&calls.first()?.function.arguments).ok()
        }
    }

    fn each_case(mut check: impl FnMut(&Case, &Vocab)) {
        for case in &CASES {
            check(case, &Vocab::new(case.specials));
        }
    }

    fn glob_args() -> Vec<(&'static str, Value)> {
        vec![
            ("pattern", json!("*.rs")),
            ("limit", json!(10)),
            ("hidden", json!(true)),
            ("mode", json!("fast")),
        ]
    }

    #[test]
    fn every_format_accepts_a_valid_call_in_both_tiers() {
        let tools = tools();
        each_case(|case, vocab| {
            for tier in [Tier::Schema, Tier::Generic] {
                let lark = case.lark(vocab, &tools, tier);
                for (name, args) in [
                    ("glob", glob_args()),
                    ("glob", vec![("pattern", json!("*"))]),
                    (
                        "write_file",
                        vec![("path", json!("a")), ("content", json!("b"))],
                    ),
                ] {
                    let body = case.call(name, &args);
                    assert!(
                        vocab.accepts(&lark, &body),
                        "{:?} {tier:?} rejects {body:?}\n{lark}",
                        case.format
                    );
                    let expected = Value::Object(
                        args.iter()
                            .map(|(k, v)| (k.to_string(), v.clone()))
                            .collect(),
                    );
                    assert_eq!(
                        case.parsed(&tools, &body),
                        Some(expected),
                        "{:?}: {body:?}",
                        case.format
                    );
                }
            }
        });
    }

    #[test]
    fn every_format_accepts_several_calls() {
        let tools = tools();
        each_case(|case, vocab| {
            let a = case.call("glob", &[("pattern", json!("*"))]);
            let b = case.call(
                "write_file",
                &[("path", json!("a")), ("content", json!("b"))],
            );
            // Between calls the trigger is written again.
            let body = format!("{a}{}{b}", case.next);
            for tier in [Tier::Schema, Tier::Generic] {
                let lark = case.lark(vocab, &tools, tier);
                let multi = !matches!(case.format, ToolFormat::Lfm2);
                assert_eq!(
                    vocab.accepts(&lark, &body),
                    multi,
                    "{:?} {tier:?}",
                    case.format
                );
            }
        });
    }

    #[test]
    fn schema_rejects_wrong_value_type() {
        let tools = tools();
        each_case(|case, vocab| {
            let mut bad = glob_args();
            bad[1] = ("limit", json!("ten"));
            let (ok, bad) = (case.call("glob", &glob_args()), case.call("glob", &bad));
            let schema = case.lark(vocab, &tools, Tier::Schema);
            assert!(vocab.accepts(&schema, &ok), "{:?}", case.format);
            assert!(!vocab.accepts(&schema, &bad), "{:?}: {bad:?}", case.format);
            // The generic tier does not know types (the GBNF of Qwen
            // XML-function and Flint already does), so this test fails without
            // the schema tier.
            if !matches!(
                case.format,
                ToolFormat::QwenFunction | ToolFormat::Flint | ToolFormat::MuseGlimmer
            ) {
                let generic = case.lark(vocab, &tools, Tier::Generic);
                assert!(vocab.accepts(&generic, &bad), "{:?}", case.format);
            }
        });
    }

    #[test]
    fn schema_rejects_value_outside_enum() {
        let tools = tools();
        each_case(|case, vocab| {
            let with =
                |mode: &str| case.call("glob", &[("pattern", json!("*")), ("mode", json!(mode))]);
            let schema = case.lark(vocab, &tools, Tier::Schema);
            for ok in ["fast", "full"] {
                assert!(vocab.accepts(&schema, &with(ok)), "{:?} {ok}", case.format);
            }
            for bad in ["slow", "fas", "fastfull", ""] {
                assert!(
                    !vocab.accepts(&schema, &with(bad)),
                    "{:?} {bad:?}",
                    case.format
                );
            }
        });
    }

    #[test]
    fn schema_requires_required_parameters() {
        let tools = tools();
        each_case(|case, vocab| {
            // llama.cpp's Muse Glimmer grammar takes any arguments in any order, none required.
            if case.format == ToolFormat::MuseGlimmer {
                return;
            }
            let schema = case.lark(vocab, &tools, Tier::Schema);
            for missing in [
                vec![],
                vec![("limit", json!(1))],
                vec![("mode", json!("fast"))],
            ] {
                let body = case.call("glob", &missing);
                assert!(
                    !vocab.accepts(&schema, &body),
                    "{:?}: {body:?}",
                    case.format
                );
            }
            // Optional parameters may be skipped.
            for present in [
                vec![("pattern", json!("*"))],
                vec![("pattern", json!("*")), ("mode", json!("full"))],
                vec![("pattern", json!("*")), ("hidden", json!(false))],
                vec![
                    ("pattern", json!("*")),
                    ("limit", json!(3)),
                    ("mode", json!("fast")),
                ],
            ] {
                let body = case.call("glob", &present);
                assert!(vocab.accepts(&schema, &body), "{:?}: {body:?}", case.format);
            }
        });
    }

    #[test]
    fn schema_rejects_undeclared_parameter_when_additional_properties_are_forbidden() {
        let extra = [("pattern", json!("*")), ("zzz", json!("1"))];
        each_case(|case, vocab| {
            let body = case.call("glob", &extra);
            let closed = case.lark(vocab, &closed_tools(), Tier::Schema);
            assert!(
                !vocab.accepts(&closed, &body),
                "{:?}: {body:?}",
                case.format
            );
            // Control: without the restriction undeclared names are allowed.
            let open = case.lark(vocab, &tools(), Tier::Schema);
            assert!(vocab.accepts(&open, &body), "{:?}: {body:?}", case.format);
        });
    }

    #[test]
    fn schema_rejects_unknown_tool_name() {
        let tools = tools();
        each_case(|case, vocab| {
            let body = case.call("nope", &[("pattern", json!("*"))]);
            for tier in [Tier::Schema, Tier::Generic] {
                let lark = case.lark(vocab, &tools, tier);
                assert!(!vocab.accepts(&lark, &body), "{:?} {tier:?}", case.format);
            }
        });
    }

    #[test]
    fn value_accepts_less_than_and_markup() {
        let tools = tools();
        each_case(|case, vocab| {
            // Formats whose strings carry raw text.
            if !matches!(
                case.format,
                ToolFormat::QwenFunction
                    | ToolFormat::FunctionGemma
                    | ToolFormat::Gemma4
                    | ToolFormat::Flint
                    | ToolFormat::MuseGlimmer
            ) {
                return;
            }
            let lark = case.lark(vocab, &tools, Tier::Schema);
            for content in [
                "if row[j] < best_d:\n    pass",
                "a <= b and c<d",
                "<div></div>",
                "</param",
                "x\n</parameter",
                "<escape",
                "<|\"|",
                "",
            ] {
                let body = case.call(
                    "write_file",
                    &[("path", json!("a.py")), ("content", json!(content))],
                );
                assert!(
                    vocab.accepts(&lark, &body),
                    "{:?}: {content:?}\n{lark}",
                    case.format
                );
            }
        });
    }

    #[test]
    fn value_cannot_contain_its_terminator() {
        let tools = tools();
        each_case(|case, vocab| {
            let terminator = match case.format {
                ToolFormat::QwenFunction => "</parameter>",
                ToolFormat::FunctionGemma => "<escape>",
                ToolFormat::Gemma4 => "<|\"|>",
                ToolFormat::Flint => "</arg_value>",
                ToolFormat::MuseGlimmer => "</atem:parameter>",
                _ => return,
            };
            let lark = case.lark(vocab, &tools, Tier::Schema);
            let body = case.call(
                "write_file",
                &[
                    ("path", json!("a")),
                    ("content", json!(format!("x{terminator}y"))),
                ],
            );
            assert!(!vocab.accepts(&lark, &body), "{:?}", case.format);
        });
    }

    #[test]
    fn qwen_function_enforces_schema_and_required_params() {
        let vocab = Vocab::new(&[]);
        let lark = CASES[1].lark(&vocab, &tools(), Tier::Schema);
        let ok = "\n<function=glob>\n<parameter=pattern>\n*.rs\n</parameter>\n<parameter=limit>\n10\n</parameter>\n<parameter=mode>\nfast\n</parameter>\n</function>\n</tool_call>";
        assert!(vocab.accepts(&lark, ok));
        for bad in [
            ok.replace("\n10\n", "\nten\n"),
            ok.replace("\nfast\n", "\nslow\n"),
            "\n<function=glob>\n</function>\n</tool_call>".to_string(),
            "\n<function=nope>\n</function>\n</tool_call>".to_string(),
        ] {
            assert!(!vocab.accepts(&lark, &bad), "{bad:?}");
        }
        assert!(vocab.accepts(&lark, &format!("{ok}<tool_call>{ok}")));
    }

    #[test]
    fn ministral_grammar_compiles_and_matches() {
        let vocab = Vocab::new(&[]);
        let lark = CASES[2].lark(&vocab, &tools(), Tier::Schema);
        assert!(vocab.accepts(&lark, "glob[ARGS]{\"pattern\": \"*.rs\"}"));
        assert!(vocab.accepts(
            &lark,
            "glob[ARGS]{\"pattern\": \"*\"}[TOOL_CALLS]write_file[ARGS]{\"path\": \"a\", \"content\": \"b\"}"
        ));
        assert!(!vocab.accepts(&lark, "nope[ARGS]{}"));
        assert!(!vocab.accepts(&lark, "write_file[ARGS]{}"));
        assert!(!vocab.accepts(&lark, "glob[ARGS]{\"pattern\": \"*\", \"limit\": \"ten\"}"));
        assert!(!vocab.accepts(&lark, "glob[ARGS]{\"pattern\": \"*\", \"mode\": \"slow\"}"));
        let generic = CASES[2].lark(&vocab, &tools(), Tier::Generic);
        assert!(vocab.accepts(&generic, "write_file[ARGS]{}"));
    }

    #[test]
    fn regex_escape_covers_terminators() {
        let vocab = Vocab::new(&[]);
        for terminator in ["</parameter>", "<escape>", "<|\"|>", "a.b*c"] {
            let lark = format!("start: X\n{}", exclusion_terminal("X", terminator));
            assert!(vocab.accepts(&lark, "plain text"), "{lark}");
            assert!(!vocab.accepts(&lark, &format!("a{terminator}b")), "{lark}");
        }
    }

    #[test]
    fn flint_takes_required_arguments_in_order_and_optional_ones_in_any_order() {
        let vocab = Vocab::new(&[]);
        let case = &CASES[7];
        assert_eq!(case.format, ToolFormat::Flint);
        let arg = |k: &str, v: &str| format!("<arg_key>{k}</arg_key><arg_value>{v}</arg_value>");
        let call = |args: &[String]| format!("glob{}</tool_call>", args.concat());
        for tier in [Tier::Schema, Tier::Generic] {
            let lark = case.lark(&vocab, &tools(), tier);
            for ok in [
                call(&[arg("pattern", "*"), arg("mode", "full"), arg("limit", "3")]),
                call(&[
                    arg("pattern", "*"),
                    arg("hidden", "true"),
                    arg("limit", "1"),
                ]),
                // Whitespace between the tags, as the GBNF allows.
                " glob<arg_key>pattern</arg_key>\n<arg_value>*</arg_value>\n<arg_key>limit</arg_key><arg_value>2</arg_value>\n</tool_call>\n"
                    .to_string(),
            ] {
                assert!(vocab.accepts(&lark, &ok), "{tier:?}: {ok:?}\n{lark}");
            }
            // An optional argument may not come before the required one.
            let early = call(&[arg("limit", "3"), arg("pattern", "*")]);
            assert!(!vocab.accepts(&lark, &early), "{tier:?}: {early:?}");
        }
    }

    #[test]
    fn muse_glimmer_further_calls_are_messages_to_the_invoked_tool() {
        let case = &CASES[8];
        assert_eq!(case.format, ToolFormat::MuseGlimmer);
        let vocab = Vocab::new(case.specials);
        let glob = case.call("glob", &[("limit", json!(2)), ("pattern", json!("*"))]);
        let write = case.call(
            "write_file",
            &[("content", json!("b")), ("path", json!("a"))],
        );
        let header = |to: &str| {
            format!(
                "<|eom|><|start|>assistant to={to}<|message|>{}",
                case.trigger
            )
        };
        for tier in [Tier::Schema, Tier::Generic] {
            let lark = case.lark(&vocab, &tools(), tier);
            // Arguments in any order; a further call is a message to the tool it invokes.
            let ok = format!("{glob}{}{write}", header("write_file"));
            assert!(vocab.accepts(&lark, &ok), "{tier:?}: {ok:?}\n{lark}");
            let wrong = format!("{glob}{}{write}", header("glob"));
            assert!(!vocab.accepts(&lark, &wrong), "{tier:?}: {wrong:?}");
            let stranger = format!("{glob}{}{write}", header("user"));
            assert!(!vocab.accepts(&lark, &stranger), "{tier:?}: {stranger:?}");
        }
    }

    /// Schemas the grammars supported before type unions and enums of other than strings: every
    /// kind of parameter, and the union with `"string"` that already was free text.
    fn existing_tools() -> Vec<Tool> {
        let mut tools = tools();
        tools.push(tool(
            "every_kind",
            json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string"},
                    "choice": {"type": "string", "enum": ["a", "b c", "<x>"]},
                    "untyped_choice": {"enum": ["on", "off"]},
                    "int": {"type": "integer"},
                    "num": {"type": "number"},
                    "flag": {"type": "boolean"},
                    "nothing": {"type": "null"},
                    "list": {"type": "array", "items": {"type": "string"}},
                    "map": {"type": "object", "properties": {"k": {"type": "integer"}}},
                    "any": {},
                    "odd": {"type": "foo"},
                    "maybe_text": {"type": ["string", "null"]},
                    "maybe_choice": {"type": ["string", "null"], "enum": ["x", "y"]}
                },
                "required": ["text", "int"]
            }),
        ));
        tools
    }

    /// Every grammar the schemas of [`existing_tools`] and [`closed_tools`] produce: each Lark
    /// format in both tiers, and the GBNF of each format.
    fn existing_grammars() -> String {
        let mut out = String::new();
        for set in [existing_tools(), closed_tools()] {
            each_case(|case, vocab| {
                for tier in [Tier::Schema, Tier::Generic] {
                    let lark = case.lark(vocab, &set, tier);
                    let _ = writeln!(out, "## lark {:?} {tier:?}\n{lark}", case.format);
                }
                let gbnf = case.format.grammar(&set).expect("gbnf grammar");
                let _ = writeln!(out, "## gbnf {:?}\n{}", case.format, gbnf.grammar);
            });
        }
        out
    }

    /// The grammars of schemas that worked before stay byte for byte what they were. The file
    /// was written by the code before type unions and enums of other than strings were handled;
    /// `QMT_UPDATE_GRAMMAR_FIXTURE=1` rewrites it.
    #[test]
    fn existing_schemas_keep_their_grammars() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/tools/testdata/existing_grammars.txt"
        );
        let now = existing_grammars();
        if std::env::var_os("QMT_UPDATE_GRAMMAR_FIXTURE").is_some() {
            std::fs::write(path, &now).expect("write fixture");
        }
        let pinned = std::fs::read_to_string(path).expect("read fixture");
        if let Some((i, (a, b))) = pinned
            .lines()
            .zip(now.lines())
            .enumerate()
            .find(|(_, (a, b))| a != b)
        {
            panic!("line {}: was\n{a}\nis now\n{b}", i + 1);
        }
        assert_eq!(pinned.lines().count(), now.lines().count());
    }

    #[test]
    fn classify_reads_type_unions_and_enums_of_other_values() {
        let (one, three, t, f, null, auto) = (
            json!(1),
            json!(3),
            json!(true),
            json!(false),
            Value::Null,
            json!("auto"),
        );
        for (schema, kind) in [
            (
                json!({"type": ["integer", "null"]}),
                Kind::Union(vec![Kind::Number, Kind::Null]),
            ),
            (
                json!({"type": ["integer", "number", "null"]}),
                Kind::Union(vec![Kind::Number, Kind::Null]),
            ),
            (
                json!({"type": ["array", "object", "boolean"]}),
                Kind::Union(vec![Kind::Array, Kind::Object, Kind::Bool]),
            ),
            (json!({"type": ["integer"]}), Kind::Number),
            (
                json!({"type": "integer", "enum": [1, 3]}),
                Kind::Values(vec![&one, &three]),
            ),
            // The enum decides, as in llama.cpp: null is not one of its values.
            (
                json!({"type": ["integer", "null"], "enum": [1, 3]}),
                Kind::Values(vec![&one, &three]),
            ),
            (json!({"enum": [true, false]}), Kind::Values(vec![&t, &f])),
            (
                json!({"enum": ["auto", 1, null]}),
                Kind::Values(vec![&auto, &one, &null]),
            ),
            // As before: a union with a string is free text, a string enum stays one.
            (json!({"type": ["string", "null"]}), Kind::Any),
            (
                json!({"type": ["integer", "null"], "enum": ["a"]}),
                Kind::Enum(vec!["a"]),
            ),
            (json!({"type": "integer", "enum": ["1"]}), Kind::Number),
            // Lists llama.cpp refuses (empty, unknown or non-string types) keep free text.
            (json!({"type": []}), Kind::Any),
            (json!({"type": ["integer", "foo"]}), Kind::Any),
            (json!({"type": ["integer", 7]}), Kind::Any),
            (json!({"type": "integer", "enum": []}), Kind::Number),
        ] {
            assert_eq!(classify(&schema), kind, "{schema}");
        }
    }

    /// A tool with every new case: a nullable integer, an integer enum, a boolean enum, a mixed
    /// enum and a nullable array.
    fn union_tools() -> Vec<Tool> {
        vec![tool(
            "pick",
            json!({
                "type": "object",
                "properties": {
                    "count": {"type": ["integer", "null"]},
                    "level": {"type": "integer", "enum": [1, 2, 3]},
                    "flag": {"enum": [true, false]},
                    "mixed": {"enum": ["auto", 0, null]},
                    "list": {"type": ["array", "null"], "items": {"type": "integer"}},
                    // What schemars writes for an `Option<u32>` argument of a Rust tool.
                    "limit": {"type": ["integer", "null"], "format": "uint32", "minimum": 0}
                },
                "required": ["count"],
                "additionalProperties": false
            }),
        )]
    }

    fn pick(arg: Option<(&'static str, Value)>, count: Value) -> Vec<(&'static str, Value)> {
        let mut args = vec![("count", count)];
        args.extend(arg);
        args
    }

    /// Valid calls of [`union_tools`]: accepted by the schema tier of every format (and the
    /// generic one), and parsed back to the same arguments.
    fn valid_union_calls() -> Vec<Vec<(&'static str, Value)>> {
        vec![
            pick(None, json!(5)),
            pick(None, json!(-12)),
            pick(None, Value::Null),
            pick(Some(("level", json!(1))), json!(0)),
            pick(Some(("level", json!(3))), Value::Null),
            pick(Some(("flag", json!(true))), json!(1)),
            pick(Some(("flag", json!(false))), json!(1)),
            pick(Some(("mixed", json!("auto"))), json!(1)),
            pick(Some(("mixed", json!(0))), json!(1)),
            pick(Some(("mixed", Value::Null)), json!(1)),
            pick(Some(("list", json!([1, 2]))), json!(1)),
            pick(Some(("list", Value::Null)), json!(1)),
            pick(Some(("limit", json!(30))), json!(1)),
            pick(Some(("limit", Value::Null)), json!(1)),
        ]
    }

    /// Calls of [`union_tools`] the schema does not allow, in a way every format can see.
    fn invalid_union_calls() -> Vec<Vec<(&'static str, Value)>> {
        vec![
            pick(None, json!("five")),
            pick(None, json!(true)),
            pick(None, json!([1])),
            pick(Some(("level", json!(4))), json!(1)),
            pick(Some(("level", json!(0))), json!(1)),
            pick(Some(("level", Value::Null)), json!(1)),
            pick(Some(("flag", json!("yes"))), json!(1)),
            pick(Some(("flag", Value::Null)), json!(1)),
            pick(Some(("mixed", json!("manual"))), json!(1)),
            pick(Some(("mixed", json!(1))), json!(1)),
            pick(Some(("list", json!("none"))), json!(1)),
            pick(Some(("limit", json!("all"))), json!(1)),
        ]
    }

    #[test]
    fn type_unions_and_enums_of_other_values_follow_the_schema() {
        let tools = union_tools();
        each_case(|case, vocab| {
            let schema = case.lark(vocab, &tools, Tier::Schema);
            for args in valid_union_calls() {
                let body = case.call("pick", &args);
                assert!(
                    vocab.accepts(&schema, &body),
                    "{:?} refuses {body:?}\n{schema}",
                    case.format
                );
                let expected = Value::Object(
                    args.iter()
                        .map(|(k, v)| (k.to_string(), v.clone()))
                        .collect(),
                );
                assert_eq!(
                    case.parsed(&tools, &body),
                    Some(expected),
                    "{:?}: {body:?}",
                    case.format
                );
            }
            for args in invalid_union_calls() {
                let body = case.call("pick", &args);
                assert!(
                    !vocab.accepts(&schema, &body),
                    "{:?} accepts {body:?}\n{schema}",
                    case.format
                );
            }
            // The generic tier accepts every valid call. It types values where the GBNF does
            // (Qwen XML-function, Flint, Muse Glimmer), and refuses the same invalid calls there.
            let generic = case.lark(vocab, &tools, Tier::Generic);
            for args in valid_union_calls() {
                let body = case.call("pick", &args);
                assert!(
                    vocab.accepts(&generic, &body),
                    "{:?} generic refuses {body:?}\n{generic}",
                    case.format
                );
            }
            if matches!(
                case.format,
                ToolFormat::QwenFunction | ToolFormat::Flint | ToolFormat::MuseGlimmer
            ) {
                for args in invalid_union_calls() {
                    let body = case.call("pick", &args);
                    assert!(
                        !vocab.accepts(&generic, &body),
                        "{:?} generic accepts {body:?}\n{generic}",
                        case.format
                    );
                }
            }
        });
    }

    /// An enum value that is not a string comes back as that value, also where the type allows
    /// a string, and a composite enum value allows that value only.
    #[test]
    fn mixed_and_composite_enum_values_round_trip() {
        let tools = vec![tool(
            "opt",
            json!({
                "type": "object",
                "properties": {
                    "m": {"type": ["string", "integer"], "enum": ["auto", 0]},
                    "shape": {"enum": ["none", [1, 2], {"k": true}]}
                }
            }),
        )];
        each_case(|case, vocab| {
            let schema = case.lark(vocab, &tools, Tier::Schema);
            // Gemma 4 writes objects with bare keys; its object literal is checked below.
            let gemma4 = case.format == ToolFormat::Gemma4;
            let mut valid = vec![
                ("m", json!("auto")),
                ("m", json!(0)),
                ("shape", json!("none")),
                ("shape", json!([1, 2])),
            ];
            if !gemma4 {
                valid.push(("shape", json!({"k": true})));
            }
            for arg in valid {
                let body = case.call("opt", std::slice::from_ref(&arg));
                assert!(
                    vocab.accepts(&schema, &body),
                    "{:?} refuses {body:?}\n{schema}",
                    case.format
                );
                assert_eq!(
                    case.parsed(&tools, &body),
                    Some(json!({arg.0: arg.1})),
                    "{:?}: {body:?}",
                    case.format
                );
            }
            let mut invalid = vec![
                ("m", json!(1)),
                ("shape", json!([2])),
                ("shape", json!([])),
                ("shape", json!([1, 2, 3])),
            ];
            if !gemma4 {
                invalid.push(("shape", json!({"k": false})));
            }
            for arg in invalid {
                let body = case.call("opt", &[arg]);
                assert!(
                    !vocab.accepts(&schema, &body),
                    "{:?} accepts {body:?}\n{schema}",
                    case.format
                );
            }
        });
        let vocab = Vocab::new(CASES[5].specials);
        let lark = CASES[5].lark(&vocab, &tools, Tier::Schema);
        assert!(vocab.accepts(&lark, "call:opt{shape:{k:true}}<tool_call|>"));
        assert!(!vocab.accepts(&lark, "call:opt{shape:{k:false}}<tool_call|>"));
        assert!(!vocab.accepts(&lark, "call:opt{shape:{j:true}}<tool_call|>"));
    }

    /// Where a value is JSON of its schema (the schema tier of every format but Gemma 4, whose
    /// scalars have their own syntax), `integer` is an integer.
    #[test]
    fn schema_tier_keeps_integer_unions_integral() {
        let tools = union_tools();
        each_case(|case, vocab| {
            let schema = case.lark(vocab, &tools, Tier::Schema);
            let body = case.call("pick", &pick(None, json!(1.5)));
            let refused = !vocab.accepts(&schema, &body);
            assert_eq!(
                refused,
                case.format != ToolFormat::Gemma4,
                "{:?}: {body:?}",
                case.format
            );
        });
    }

    /// Schemas llama.cpp refuses (an empty or unknown `type` list) come from tools that worked
    /// with older versions: they keep a grammar, with free text for the value as before.
    #[test]
    fn type_lists_llama_cpp_refuses_stay_free_text() {
        let tools = vec![tool(
            "legacy",
            json!({
                "type": "object",
                "properties": {
                    "a": {"type": []},
                    "b": {"type": ["integer", "foo"]},
                    "c": {"type": ["string", "null"]}
                },
                "required": ["a", "b", "c"]
            }),
        )];
        each_case(|case, vocab| {
            // Free text in the formats that write raw values; any JSON in the others.
            let value = match case.format {
                ToolFormat::QwenFunction | ToolFormat::Flint | ToolFormat::MuseGlimmer => {
                    json!("not a number")
                }
                _ => json!("x"),
            };
            let args = [
                ("a", value.clone()),
                ("b", value.clone()),
                ("c", value.clone()),
            ];
            let body = case.call("legacy", &args);
            // The JSON formats give the whole schema to llguidance's `%json`, which refuses an
            // unknown type when the grammar is compiled; the provider then uses the generic tier
            // (`uncompilable_schema_falls_back_to_generic_grammar` in the sampler).
            let json_schema = matches!(
                case.format,
                ToolFormat::Qwen3 | ToolFormat::Ministral3 | ToolFormat::Lfm2 | ToolFormat::Inkling
            );
            let tiers: &[Tier] = if json_schema {
                &[Tier::Generic]
            } else {
                &[Tier::Schema, Tier::Generic]
            };
            for &tier in tiers {
                let lark = case.lark(vocab, &tools, tier);
                assert!(
                    vocab.accepts(&lark, &body),
                    "{:?} {tier:?} refuses {body:?}\n{lark}",
                    case.format
                );
            }
        });
    }

    #[test]
    fn gemma4_nested_values_stay_structural() {
        let vocab = Vocab::new(&["<tool_call|>", "<|\"|>"]);
        let tools = vec![tool(
            "run",
            json!({
                "type": "object",
                "properties": {"opts": {"type": "object"}, "xs": {"type": "array"}},
                "required": ["opts"]
            }),
        )];
        let lark = CASES[5].lark(&vocab, &tools, Tier::Schema);
        for ok in [
            "call:run{opts:{a:<|\"|>x<|\"|>,b:[1,2,{c:true}]}}<tool_call|>",
            "call:run{opts:{},xs:[<|\"|>a<|\"|>]}<tool_call|>",
        ] {
            assert!(vocab.accepts(&lark, ok), "{ok}");
        }
        for bad in [
            "call:run{opts:<|\"|>s<|\"|>}<tool_call|>",
            "call:run{xs:[]}<tool_call|>",
        ] {
            assert!(!vocab.accepts(&lark, bad), "{bad}");
        }
    }
}
