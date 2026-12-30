//! Unit tests: Anthropic tool schemas with top-level combinators.

use crate::tests::support::{anthropic_for, user_msgs};
use querymt::chat::Tool;
use querymt::error::LLMError;
use serde_json::{Value, json};

fn schema_tool(name: &str, schema: Value, strict: Option<bool>) -> Tool {
    Tool {
        tool_type: "function".to_string(),
        function: querymt::chat::FunctionTool {
            name: name.to_string(),
            description: "d".to_string(),
            parameters: schema,
            strict,
        },
    }
}

fn request_tools(tools: &[Tool]) -> Result<Vec<Value>, LLMError> {
    let a = anthropic_for("claude-opus-5-6", None, 4096);
    let req = a.build_chat_request(&user_msgs(), Some(tools))?;
    let body: Value = serde_json::from_slice(req.body()).unwrap();
    Ok(body["tools"].as_array().cloned().unwrap_or_default())
}

fn discriminated_union() -> Value {
    json!({
        "type": "object",
        "oneOf": [
            {"properties": {"action": {"const": "read"}}, "required": ["action"], "additionalProperties": false},
            {"properties": {"action": {"const": "write"}, "text": {"type": "string"}}, "required": ["action", "text"], "additionalProperties": false}
        ]
    })
}

fn nested_union() -> Value {
    json!({
        "type": "object",
        "properties": {
            "target": {
                "oneOf": [
                    {"type": "string"},
                    {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}
                ]
            }
        },
        "required": ["target"]
    })
}

fn assert_no_top_level_combinators(schema: &Value) {
    for key in ["oneOf", "anyOf", "allOf"] {
        assert!(
            schema.get(key).is_none(),
            "Anthropic rejects {key} at the top level: {schema}"
        );
    }
}

fn assert_valid(schema: &Value, instance: &Value) {
    let validator = jsonschema::validator_for(schema).expect("schema compiles");
    assert!(
        validator.is_valid(instance),
        "expected {instance} to match {schema}"
    );
}

fn assert_invalid(schema: &Value, instance: &Value) {
    let validator = jsonschema::validator_for(schema).expect("schema compiles");
    assert!(
        !validator.is_valid(instance),
        "expected {instance} to be rejected by {schema}"
    );
}

#[test]
fn discriminated_union_keeps_argument_shape_and_constraints() {
    let original = discriminated_union();
    let tools = vec![schema_tool("clipboard", original.clone(), None)];
    let before = tools.clone();
    let sent = request_tools(&tools).expect("representable union builds");
    let schema = &sent[0]["input_schema"];

    assert_no_top_level_combinators(schema);
    assert_eq!(schema["type"], "object");
    assert!(schema["properties"]["action"].is_object(), "{schema}");
    assert!(schema["properties"]["text"].is_object(), "{schema}");

    assert_valid(schema, &json!({"action": "read"}));
    assert_valid(schema, &json!({"action": "write", "text": "hello"}));
    assert_invalid(schema, &json!({"action": "write"}));
    assert_invalid(schema, &json!({"action": "read", "text": "hello"}));

    assert_eq!(tools[0].function.parameters, before[0].function.parameters);
    assert_eq!(tools[0].function.parameters, original);
}

#[test]
fn any_of_discriminated_union_is_normalized() {
    let original = json!({
        "type": "object",
        "anyOf": [
            {"properties": {"action": {"const": "read"}}, "required": ["action"], "additionalProperties": false},
            {"properties": {"action": {"const": "write"}, "text": {"type": "string"}}, "required": ["action", "text"], "additionalProperties": false}
        ]
    });
    let tools = vec![schema_tool("clipboard", original.clone(), None)];
    let sent = request_tools(&tools).expect("representable anyOf builds");
    let schema = &sent[0]["input_schema"];
    assert_no_top_level_combinators(schema);
    assert_valid(schema, &json!({"action": "write", "text": "hello"}));
    assert_invalid(schema, &json!({"action": "write"}));
    assert_eq!(tools[0].function.parameters, original);
}

#[test]
fn nested_combinators_are_left_in_place() {
    let original = nested_union();
    let tools = vec![schema_tool("lookup", original.clone(), None)];
    let sent = request_tools(&tools).expect("nested combinators are accepted");
    assert_eq!(sent[0]["input_schema"], original);
    assert_eq!(tools[0].function.parameters, original);
}

#[test]
fn strict_fallback_sends_the_normalized_schema() {
    let original = discriminated_union();
    let tools = vec![schema_tool("clipboard", original.clone(), Some(true))];
    let sent = request_tools(&tools).expect("strict fallback still builds");
    assert!(sent[0].get("strict").is_none(), "{}", sent[0]);
    assert_no_top_level_combinators(&sent[0]["input_schema"]);
    assert_invalid(&sent[0]["input_schema"], &json!({"action": "write"}));
    assert_eq!(tools[0].function.parameters, original);
}

#[test]
fn all_of_object_branches_are_merged() {
    let original = json!({
        "type": "object",
        "allOf": [
            {"properties": {"path": {"type": "string"}}, "required": ["path"]},
            {"properties": {"limit": {"type": "integer", "minimum": 1}}, "required": ["limit"]}
        ]
    });
    let tools = vec![schema_tool("scan", original.clone(), None)];
    let sent = request_tools(&tools).expect("allOf merge builds");
    let schema = &sent[0]["input_schema"];
    assert_no_top_level_combinators(schema);
    assert_valid(schema, &json!({"path": "a", "limit": 2}));
    assert_invalid(schema, &json!({"path": "a"}));
    assert_eq!(tools[0].function.parameters, original);
}

#[test]
fn unrepresentable_union_returns_a_compatibility_error() {
    let schema = json!({
        "oneOf": [
            {"type": "string"},
            {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}
        ]
    });
    let tools = vec![schema_tool("mixed", schema.clone(), None)];
    let err = request_tools(&tools).expect_err("non-object union cannot keep argument shape");
    match err {
        LLMError::InvalidRequest(message) => {
            assert!(message.contains("mixed"), "{message}");
            assert!(
                message.contains("oneOf") || message.contains("represent"),
                "{message}"
            );
        }
        other => panic!("expected compatibility error, got {other:?}"),
    }
    assert_eq!(tools[0].function.parameters, schema);
}
