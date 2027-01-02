//! Unit tests: Anthropic tool schemas with top-level combinators.

use crate::schema_compat::normalize_tool_schema;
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

fn rewritten(schema: &Value) -> Value {
    normalize_tool_schema("tool", schema)
        .expect("schema rewrites")
        .into_owned()
}

fn assert_compat_error(schema: &Value) {
    let err = normalize_tool_schema("tool", schema).expect_err("schema must be rejected");
    match err {
        LLMError::InvalidRequest(message) => {
            assert!(
                message.contains("tool") && message.contains("represent"),
                "{message}"
            );
        }
        other => panic!("expected compatibility error, got {other:?}"),
    }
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

fn assert_equivalent(original: &Value, rewritten: &Value, instances: &[Value]) {
    let original_validator = jsonschema::validator_for(original).expect("original compiles");
    let rewritten_validator = jsonschema::validator_for(rewritten).expect("rewritten compiles");
    for instance in instances {
        assert_eq!(
            original_validator.is_valid(instance),
            rewritten_validator.is_valid(instance),
            "original and rewritten disagree on {instance}\noriginal: {original}\nrewritten: {rewritten}"
        );
    }
}

fn closed_read() -> Value {
    json!({"properties": {"action": {"const": "read"}}, "required": ["action"], "additionalProperties": false})
}

fn closed_write() -> Value {
    json!({"properties": {"action": {"const": "write"}, "text": {"type": "string"}}, "required": ["action", "text"], "additionalProperties": false})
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
        "anyOf": [closed_read(), closed_write()]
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
    assert_equivalent(
        &original,
        schema,
        &[
            json!({}),
            json!({"path": "a"}),
            json!({"limit": 2}),
            json!({"path": "a", "limit": 2}),
            json!({"path": "a", "limit": 0}),
        ],
    );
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

#[test]
fn review_root_conditional_is_not_overwritten() {
    let read = json!({
        "properties": {
            "action": {"const": "read"},
            "flag": {"type": "boolean"},
            "note": {"type": "string"}
        },
        "required": ["action"],
        "additionalProperties": false
    });
    let original = json!({
        "type": "object",
        "if": {"required": ["flag"]},
        "then": {"required": ["note"]},
        "oneOf": [read.clone(), closed_write()]
    });
    let merged = json!({
        "allOf": [{
            "if": {"required": ["flag"]},
            "then": {"required": ["note"]}
        }],
        "oneOf": [read, closed_write()]
    });
    for original in [original, merged] {
        assert_compat_error(&original);
        let validator = jsonschema::validator_for(&original).expect("original compiles");
        assert!(!validator.is_valid(&json!({"action": "read", "flag": true})));
        assert!(validator.is_valid(&json!({"action": "read"})));
    }
}

#[test]
fn review_root_properties_apply_together_with_the_union() {
    let original = json!({
        "type": "object",
        "properties": {"action": {"const": "read"}},
        "oneOf": [closed_read(), closed_write()]
    });
    assert_compat_error(&original);
    let validator = jsonschema::validator_for(&original).expect("original compiles");
    assert!(validator.is_valid(&json!({"action": "read"})));
    assert!(!validator.is_valid(&json!({"action": "write", "text": "hello"})));
}

#[test]
fn review_root_additional_properties_still_applies() {
    let original = json!({
        "type": "object",
        "additionalProperties": false,
        "oneOf": [closed_read(), closed_write()]
    });
    assert_compat_error(&original);
    let validator = jsonschema::validator_for(&original).expect("original compiles");
    assert!(!validator.is_valid(&json!({"action": "read"})));
}

#[test]
fn review_open_branch_keeps_unlisted_property_types() {
    let original = json!({
        "type": "object",
        "oneOf": [
            {"properties": {"action": {"const": "read"}}, "required": ["action"]},
            closed_write()
        ]
    });
    assert_compat_error(&original);
    let validator = jsonschema::validator_for(&original).expect("original compiles");
    assert!(validator.is_valid(&json!({"action": "read", "text": 123})));
}

#[test]
fn review_root_type_is_preserved() {
    let original = json!({
        "type": "string",
        "oneOf": [closed_read(), closed_write()]
    });
    assert_compat_error(&original);
    let validator = jsonschema::validator_for(&original).expect("original compiles");
    assert!(!validator.is_valid(&json!({"action": "read"})));
    assert!(!validator.is_valid(&json!("read")));
}

#[test]
fn review_all_of_closed_branch_still_forbids_foreign_properties() {
    let original = json!({
        "allOf": [
            {"properties": {"path": {"type": "string"}}, "additionalProperties": false},
            {"properties": {"limit": {"type": "integer"}}}
        ]
    });
    assert_compat_error(&original);
    let validator = jsonschema::validator_for(&original).expect("original compiles");
    assert!(!validator.is_valid(&json!({"path": "a", "limit": 1})));
}

#[test]
fn review_all_of_does_not_join_if_with_then() {
    let original = json!({
        "allOf": [
            {"if": {"required": ["a"]}, "properties": {"a": {"type": "string"}, "b": {"type": "string"}}},
            {"then": {"required": ["b"]}, "properties": {"a": {"type": "string"}, "b": {"type": "string"}}}
        ]
    });
    assert_compat_error(&original);
    let validator = jsonschema::validator_for(&original).expect("original compiles");
    assert!(validator.is_valid(&json!({"a": "x"})));
}

#[test]
fn review_numeric_discriminators_one_and_one_point_zero_are_equal() {
    let original = json!({
        "type": "object",
        "oneOf": [
            {"properties": {"n": {"const": 1}}, "required": ["n"], "additionalProperties": false},
            {"properties": {"n": {"const": 1.0}, "extra": {"type": "string"}}, "required": ["n", "extra"], "additionalProperties": false}
        ]
    });
    assert_compat_error(&original);
    let validator = jsonschema::validator_for(&original).expect("original compiles");
    assert!(validator.is_valid(&json!({"n": 1, "extra": "x"})));
    assert!(validator.is_valid(&json!({"n": 1.0, "extra": "x"})));
}

#[test]
fn review_malformed_required_is_not_dropped() {
    let original = json!({
        "type": "object",
        "required": ["action", 1],
        "oneOf": [closed_read(), closed_write()]
    });
    let err = normalize_tool_schema("tool", &original)
        .expect_err("malformed required must not be rewritten");
    match err {
        LLMError::InvalidRequest(message) => {
            assert!(
                message.contains("required") || message.contains("represent"),
                "{message}"
            );
        }
        other => panic!("expected compatibility error, got {other:?}"),
    }
}

#[test]
fn review_local_defs_refs_rewrite() {
    let original = json!({
        "type": "object",
        "$defs": {
            "Read": closed_read(),
            "Write": closed_write()
        },
        "oneOf": [
            {"$ref": "#/$defs/Read"},
            {"$ref": "#/$defs/Write"}
        ]
    });
    let rewritten = rewritten(&original);
    assert_no_top_level_combinators(&rewritten);
    assert_equivalent(
        &original,
        &rewritten,
        &[
            json!({"action": "read"}),
            json!({"action": "write"}),
            json!({"action": "write", "text": "hello"}),
            json!({"action": "read", "text": "hello"}),
        ],
    );
}

#[test]
fn review_disjoint_enum_discriminators_rewrite() {
    let original = json!({
        "type": "object",
        "oneOf": [
            {"properties": {"action": {"enum": ["read", "list"]}}, "required": ["action"], "additionalProperties": false},
            closed_write()
        ]
    });
    let rewritten = rewritten(&original);
    assert_no_top_level_combinators(&rewritten);
    assert_equivalent(
        &original,
        &rewritten,
        &[
            json!({"action": "read"}),
            json!({"action": "list"}),
            json!({"action": "write"}),
            json!({"action": "write", "text": "hello"}),
            json!({"action": "read", "text": "hello"}),
        ],
    );
}

#[test]
fn rewritten_union_matches_original_on_small_inputs() {
    let original = discriminated_union();
    let rewritten = rewritten(&original);
    assert_equivalent(
        &original,
        &rewritten,
        &small_union_inputs(&["read", "write"]),
    );
}

fn small_union_inputs(actions: &[&str]) -> Vec<Value> {
    let mut instances = vec![
        json!({}),
        json!({"text": "hello"}),
        json!({"action": 1}),
        json!({"action": "read", "extra": true}),
        json!("read"),
        json!(null),
    ];
    let mut labels: Vec<&str> = actions.to_vec();
    labels.push("other");
    for action in labels {
        instances.push(json!({"action": action}));
        for text in [Value::Null, json!("x"), json!(1), json!(true)] {
            instances.push(json!({"action": action, "text": text}));
        }
    }
    instances
}

#[test]
fn rewritten_enum_and_ref_unions_match_original_on_small_inputs() {
    let enum_union = json!({
        "type": "object",
        "oneOf": [
            {"properties": {"action": {"enum": ["read", "list"]}}, "required": ["action"], "additionalProperties": false},
            closed_write()
        ]
    });
    let ref_union = json!({
        "type": "object",
        "$defs": {"Read": closed_read(), "Write": closed_write()},
        "oneOf": [{"$ref": "#/$defs/Read"}, {"$ref": "#/$defs/Write"}]
    });
    for original in [enum_union, ref_union] {
        let rewritten = rewritten(&original);
        assert_no_top_level_combinators(&rewritten);
        assert_equivalent(
            &original,
            &rewritten,
            &small_union_inputs(&["read", "list", "write"]),
        );
    }
}

#[test]
fn review2_non_object_ref_target_does_not_panic() {
    for target in [json!(true), json!(false), json!("object"), json!(1)] {
        let schema = json!({
            "allOf": [{"$ref": "#/$defs/A"}],
            "$defs": {"A": target}
        });
        let tools = vec![schema_tool("scan", schema.clone(), None)];
        let err = request_tools(&tools).expect_err("non-object ref target must fail the request");
        match err {
            LLMError::InvalidRequest(message) => {
                assert!(message.contains("scan"), "{message}");
            }
            other => panic!("expected compatibility error, got {other:?}"),
        }
        assert_eq!(tools[0].function.parameters, schema);
    }
}

#[test]
fn review2_json_pointer_escape_selects_the_decoded_definition() {
    let original = json!({
        "type": "object",
        "$defs": {
            "a/b": closed_read(),
            "a~1b": {
                "properties": {"action": {"const": "other"}},
                "required": ["action"],
                "additionalProperties": false
            }
        },
        "oneOf": [
            {"$ref": "#/$defs/a~1b"},
            closed_write()
        ]
    });
    assert_compat_error(&original);
    let validator = jsonschema::validator_for(&original).expect("original compiles");
    assert!(validator.is_valid(&json!({"action": "read"})));
    assert!(!validator.is_valid(&json!({"action": "other"})));
}

#[test]
fn review2_branch_local_defs_are_not_lifted() {
    let original = json!({
        "type": "object",
        "allOf": [
            {
                "properties": {"path": {"$ref": "#/allOf/0/$defs/Name"}},
                "required": ["path"],
                "$defs": {"Name": {"type": "string"}}
            },
            {"properties": {"limit": {"type": "integer"}}, "required": ["limit"]}
        ]
    });
    assert_compat_error(&original);
    let validator = jsonschema::validator_for(&original).expect("original compiles");
    assert!(validator.is_valid(&json!({"path": "a", "limit": 1})));
    assert!(!validator.is_valid(&json!({"path": 1, "limit": 1})));
}

#[test]
fn review2_branch_schema_id_and_anchor_are_not_lifted() {
    for key in ["$schema", "$id", "$anchor"] {
        let mut branch = json!({"properties": {"path": {"type": "string"}}, "required": ["path"]});
        branch[key] = json!("https://example.invalid/schema");
        let original = json!({
            "type": "object",
            "allOf": [branch, {"properties": {"limit": {"type": "integer"}}, "required": ["limit"]}]
        });
        assert_compat_error(&original);
    }
}

#[test]
fn review2_all_of_result_has_object_type() {
    let original = json!({
        "allOf": [{"properties": {"a": {"type": "string"}}}]
    });
    let rewritten = rewritten(&original);
    assert_eq!(rewritten["type"], "object", "{rewritten}");
    assert_no_top_level_combinators(&rewritten);
    assert_equivalent(
        &original,
        &rewritten,
        &[json!({}), json!({"a": "x"}), json!({"a": 1})],
    );
}

#[test]
fn review2_all_of_duplicate_property_names_are_conjoined() {
    let original = json!({
        "type": "object",
        "allOf": [
            {"properties": {"path": {"type": "string"}}, "required": ["path"]},
            {"properties": {"path": {"minLength": 1}}}
        ]
    });
    let rewritten = rewritten(&original);
    assert_equivalent(
        &original,
        &rewritten,
        &[
            json!({"path": "a"}),
            json!({"path": ""}),
            json!({"path": 1}),
            json!({}),
        ],
    );
}

#[test]
fn review2_ref_siblings_chains_recursion_and_external_refs_are_rejected() {
    let sibling = json!({
        "type": "object",
        "$defs": {"Read": closed_read(), "Write": closed_write()},
        "oneOf": [
            {"$ref": "#/$defs/Read", "description": "read"},
            {"$ref": "#/$defs/Write"}
        ]
    });
    let chain = json!({
        "type": "object",
        "$defs": {
            "Read": {"$ref": "#/$defs/Inner"},
            "Inner": closed_read(),
            "Write": closed_write()
        },
        "oneOf": [{"$ref": "#/$defs/Read"}, {"$ref": "#/$defs/Write"}]
    });
    let recursive = json!({
        "type": "object",
        "$defs": {
            "Read": {"$ref": "#/$defs/Read"},
            "Write": closed_write()
        },
        "oneOf": [{"$ref": "#/$defs/Read"}, {"$ref": "#/$defs/Write"}]
    });
    let external = json!({
        "type": "object",
        "oneOf": [
            {"$ref": "https://example.invalid/read.json"},
            closed_write()
        ]
    });
    for original in [sibling, chain, recursive, external] {
        assert_compat_error(&original);
    }
}

#[test]
fn review2_discriminator_with_type_or_description_is_rejected() {
    for extra in [json!({"type": "string"}), json!({"description": "kind"})] {
        let mut action = json!({"const": "read"});
        for (key, value) in extra.as_object().unwrap() {
            action[key] = value.clone();
        }
        let original = json!({
            "type": "object",
            "oneOf": [
                {"properties": {"action": action}, "required": ["action"], "additionalProperties": false},
                closed_write()
            ]
        });
        assert_compat_error(&original);
    }
}

#[test]
fn review2_one_incompatible_tool_fails_the_request() {
    let good = schema_tool("clipboard", discriminated_union(), None);
    let bad = schema_tool(
        "mixed",
        json!({
            "oneOf": [
                {"type": "string"},
                {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}
            ]
        }),
        None,
    );
    let tools = vec![good.clone(), bad.clone()];
    let err = request_tools(&tools).expect_err("one incompatible tool fails the request");
    match err {
        LLMError::InvalidRequest(message) => {
            assert!(message.contains("mixed"), "{message}");
        }
        other => panic!("expected compatibility error, got {other:?}"),
    }
    assert_eq!(tools[0].function.parameters, good.function.parameters);
    assert_eq!(tools[1].function.parameters, bad.function.parameters);
}
