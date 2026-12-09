//! JSON Schema -> schema IR (design D6). Swift maps the IR one to one onto
//! `DynamicGenerationSchema`, so the supported subset is testable without a Mac.

use serde::Serialize;
use serde_json::Value;

/// Structural keywords that cannot be expressed; they fail conversion.
pub const REJECTED_KEYWORDS: [&str; 8] = [
    "oneOf",
    "allOf",
    "not",
    "if",
    "then",
    "else",
    "patternProperties",
    "prefixItems",
];

/// Validation-only keywords; they are dropped (and logged at debug level).
pub const IGNORED_KEYWORDS: [&str; 10] = [
    "pattern",
    "format",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "multipleOf",
    "uniqueItems",
    "default",
    "examples",
];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SchemaIr {
    pub root: Node,
    pub defs: Vec<Def>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Def {
    pub name: String,
    pub node: Node,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Property {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub optional: bool,
    pub schema: Node,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Node {
    Object {
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        properties: Vec<Property>,
    },
    Array {
        items: Box<Node>,
        #[serde(skip_serializing_if = "Option::is_none")]
        min: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        max: Option<u64>,
    },
    String {
        #[serde(rename = "enum", skip_serializing_if = "Option::is_none")]
        enum_values: Option<Vec<String>>,
    },
    Number,
    Integer,
    Boolean,
    AnyOf {
        choices: Vec<Node>,
    },
    Ref {
        name: String,
    },
}

/// Converts a tool's parameter schema. Errors name the tool and the keyword.
pub fn convert_tool(tool_name: &str, parameters: &Value) -> Result<SchemaIr, String> {
    convert(parameters, tool_name, &format!("tool `{tool_name}`"))
}

/// Converts `json_schema.schema`. Errors name `json_schema` and the keyword.
pub fn convert_output(schema: &Value) -> Result<SchemaIr, String> {
    convert(schema, "output", "json_schema")
}

fn convert(schema: &Value, root_name: &str, who: &str) -> Result<SchemaIr, String> {
    let obj = schema
        .as_object()
        .ok_or_else(|| format!("{who}: the schema must be a JSON object"))?;
    let mut cx = Cx {
        who,
        known: Vec::new(),
    };
    let mut raw_defs: Vec<(String, &Value)> = Vec::new();
    for key in ["$defs", "definitions"] {
        if let Some(defs) = obj.get(key).and_then(Value::as_object) {
            for (name, def) in defs {
                // References are resolved by name alone, so `$defs/X` and
                // `definitions/X` could not be told apart.
                if cx.known.contains(name) {
                    return Err(format!(
                        "{who}: definition {name:?} appears in both `$defs` and `definitions`"
                    ));
                }
                raw_defs.push((name.clone(), def));
                cx.known.push(name.clone());
            }
        }
    }
    let root = cx.node(schema, root_name)?;
    let mut defs = Vec::new();
    for (name, def) in raw_defs {
        defs.push(Def {
            node: cx.node(def, &name)?,
            name,
        });
    }
    inline_unnamed_defs(root, defs, who)
}

/// Whether Swift can register the node under a definition name. `DynamicGenerationSchema`
/// names only objects, string enums and `anyOf`; a `$ref` to any other definition (plain
/// string, number, array, another `$ref`) would point at an undefined type, so such
/// definitions are inlined at every reference and dropped from `defs`.
fn nameable(node: &Node) -> bool {
    matches!(
        node,
        Node::Object { .. }
            | Node::String {
                enum_values: Some(_)
            }
            | Node::AnyOf { .. }
    )
}

/// Upper bound on `$ref` inlinings per schema (see [`inline_unnamed_defs`]).
const MAX_INLINED_REFS: usize = 1024;

fn inline_unnamed_defs(root: Node, defs: Vec<Def>, who: &str) -> Result<SchemaIr, String> {
    let (named, unnamed): (Vec<Def>, Vec<Def>) = defs.into_iter().partition(|d| nameable(&d.node));
    if unnamed.is_empty() {
        return Ok(SchemaIr { root, defs: named });
    }
    let table: std::collections::HashMap<String, Node> =
        unnamed.into_iter().map(|d| (d.name, d.node)).collect();
    struct Walk<'a> {
        table: std::collections::HashMap<String, Node>,
        stack: Vec<String>,
        /// Inlinings left. Two references to the same definition at every level would
        /// otherwise double the output per level.
        budget: usize,
        who: &'a str,
    }
    fn walk(node: Node, w: &mut Walk<'_>) -> Result<Node, String> {
        Ok(match node {
            Node::Ref { name } => match w.table.get(&name).cloned() {
                None => Node::Ref { name },
                Some(target) => {
                    let who = w.who;
                    if w.stack.contains(&name) {
                        return Err(format!(
                            "{who}: recursive `$ref` to {name:?} through a definition that is \
                             not an object is not supported"
                        ));
                    }
                    if w.budget == 0 {
                        return Err(format!(
                            "{who}: the schema expands to more than {MAX_INLINED_REFS} inlined \
                             `$ref`s to definitions that are not objects"
                        ));
                    }
                    w.budget -= 1;
                    w.stack.push(name);
                    let inlined = walk(target, w)?;
                    w.stack.pop();
                    inlined
                }
            },
            Node::Object {
                name,
                description,
                properties,
            } => Node::Object {
                name,
                description,
                properties: properties
                    .into_iter()
                    .map(|p| {
                        Ok(Property {
                            schema: walk(p.schema, w)?,
                            ..p
                        })
                    })
                    .collect::<Result<_, String>>()?,
            },
            Node::Array { items, min, max } => Node::Array {
                items: Box::new(walk(*items, w)?),
                min,
                max,
            },
            Node::AnyOf { choices } => Node::AnyOf {
                choices: choices
                    .into_iter()
                    .map(|c| walk(c, w))
                    .collect::<Result<_, String>>()?,
            },
            other => other,
        })
    }
    let mut w = Walk {
        table,
        stack: Vec::new(),
        budget: MAX_INLINED_REFS,
        who,
    };
    let root = walk(root, &mut w)?;
    let defs = named
        .into_iter()
        .map(|d| {
            Ok(Def {
                node: walk(d.node, &mut w)?,
                name: d.name,
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(SchemaIr { root, defs })
}

struct Cx<'a> {
    who: &'a str,
    /// Names of the definitions a `$ref` may point to.
    known: Vec<String>,
}

fn is_null_schema(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("null")
}

impl Cx<'_> {
    fn fail(&self, msg: impl std::fmt::Display) -> String {
        format!("{}: {msg}", self.who)
    }

    fn keyword(&self, keyword: &str) -> String {
        self.fail(format_args!("unsupported JSON Schema keyword `{keyword}`"))
    }

    /// Converts one schema. A `null` alternative is dropped here; callers that can
    /// make a property optional use [`Self::nullable`] first.
    fn node(&mut self, schema: &Value, name: &str) -> Result<Node, String> {
        let obj = match schema {
            Value::Object(obj) => obj,
            Value::Bool(_) => {
                return Err(self.fail("boolean schemas are not supported"));
            }
            _ => return Err(self.fail("a schema must be a JSON object")),
        };

        for key in REJECTED_KEYWORDS {
            if obj.contains_key(key) {
                return Err(self.keyword(key));
            }
        }
        if let Some(extra) = obj.get("additionalProperties")
            && extra.is_object()
        {
            return Err(self.keyword("additionalProperties"));
        }
        for key in IGNORED_KEYWORDS {
            if obj.contains_key(key) {
                log::debug!(
                    "apple_fm: {}: dropping validation keyword `{key}`",
                    self.who
                );
            }
        }

        if let Some(reference) = obj.get("$ref").and_then(Value::as_str) {
            let target = reference
                .strip_prefix("#/$defs/")
                .or_else(|| reference.strip_prefix("#/definitions/"))
                .ok_or_else(|| self.fail(format_args!("unsupported `$ref` {reference:?}")))?;
            if !self.known.iter().any(|k| k == target) {
                return Err(self.fail(format_args!("`$ref` to unknown definition {target:?}")));
            }
            return Ok(Node::Ref {
                name: target.to_owned(),
            });
        }

        if let Some(choices) = obj.get("anyOf") {
            let list = choices
                .as_array()
                .ok_or_else(|| self.fail("`anyOf` must be an array"))?;
            let mut nodes = Vec::new();
            for (i, choice) in list.iter().filter(|c| !is_null_schema(c)).enumerate() {
                nodes.push(self.node(choice, &format!("{name}_{i}"))?);
            }
            return match nodes.len() {
                0 => Err(self.fail("`anyOf` has no usable alternative")),
                1 => Ok(nodes.remove(0)),
                _ => Ok(Node::AnyOf { choices: nodes }),
            };
        }

        if let Some(value) = obj.get("const") {
            return match value.as_str() {
                Some(s) => Ok(Node::String {
                    enum_values: Some(vec![s.to_owned()]),
                }),
                None => Err(self.fail("`const` must be a string")),
            };
        }

        let ty = self.type_of(obj)?;
        let ty = match ty {
            Some(t) => t,
            None if obj.contains_key("properties") => "object".to_owned(),
            None if obj.contains_key("items") => "array".to_owned(),
            None if obj.contains_key("enum") => "string".to_owned(),
            None => return Err(self.fail("the schema has no `type`")),
        };

        match ty.as_str() {
            "object" => {
                let required: Vec<&str> = obj
                    .get("required")
                    .and_then(Value::as_array)
                    .map(|r| r.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let mut properties = Vec::new();
                if let Some(props) = obj.get("properties").and_then(Value::as_object) {
                    for (prop, sub) in props {
                        let nullable = self.nullable(sub);
                        let schema = self.node(sub, &format!("{name}_{prop}"))?;
                        properties.push(Property {
                            name: prop.clone(),
                            description: sub
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            optional: nullable || !required.contains(&prop.as_str()),
                            schema,
                        });
                    }
                }
                Ok(Node::Object {
                    name: obj
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or(name)
                        .to_owned(),
                    description: obj
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    properties,
                })
            }
            "array" => {
                let items = obj
                    .get("items")
                    .ok_or_else(|| self.fail("an array schema needs `items`"))?;
                Ok(Node::Array {
                    items: Box::new(self.node(items, &format!("{name}_item"))?),
                    min: obj.get("minItems").and_then(Value::as_u64),
                    max: obj.get("maxItems").and_then(Value::as_u64),
                })
            }
            "string" => {
                let enum_values = match obj.get("enum") {
                    None => None,
                    Some(Value::Array(values)) => Some(
                        values
                            .iter()
                            .map(|v| {
                                v.as_str()
                                    .map(str::to_owned)
                                    .ok_or_else(|| self.fail("`enum` values must all be strings"))
                            })
                            .collect::<Result<Vec<_>, _>>()?,
                    ),
                    Some(_) => return Err(self.fail("`enum` must be an array")),
                };
                Ok(Node::String { enum_values })
            }
            // The IR has no enum for these types; dropping it would let the model
            // produce values the schema forbids (as for a non-string `const`).
            "number" | "integer" | "boolean" if obj.contains_key("enum") => Err(self.fail(
                format_args!("`enum` is supported only on strings, not on `{ty}`"),
            )),
            "number" => Ok(Node::Number),
            "integer" => Ok(Node::Integer),
            "boolean" => Ok(Node::Boolean),
            other => Err(self.fail(format_args!("unsupported type `{other}`"))),
        }
    }

    /// The single non-null `type`: `"T"` or `["T", "null"]`. Other arrays are rejected.
    fn type_of(&self, obj: &serde_json::Map<String, Value>) -> Result<Option<String>, String> {
        match obj.get("type") {
            None => Ok(None),
            Some(Value::String(t)) => Ok(Some(t.clone())),
            Some(Value::Array(types)) => {
                let non_null: Vec<&str> = types
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|t| *t != "null")
                    .collect();
                if non_null.len() == 1 && types.len() <= 2 {
                    Ok(Some(non_null[0].to_owned()))
                } else {
                    Err(self.fail(
                        "multi-type arrays other than [T, \"null\"] are not supported (`type`)",
                    ))
                }
            }
            Some(_) => Err(self.fail("`type` must be a string or an array")),
        }
    }

    /// Whether a property schema admits `null`: `["T","null"]` or `anyOf` with a null branch.
    fn nullable(&self, schema: &Value) -> bool {
        let has_null_type = schema
            .get("type")
            .and_then(Value::as_array)
            .is_some_and(|t| t.iter().any(|v| v.as_str() == Some("null")));
        let has_null_branch = schema
            .get("anyOf")
            .and_then(Value::as_array)
            .is_some_and(|c| c.iter().any(is_null_schema));
        has_null_type || has_null_branch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[allow(clippy::needless_pass_by_value)]
    fn tool(params: Value) -> Result<SchemaIr, String> {
        convert_tool("edit", &params)
    }

    fn props(ir: &SchemaIr) -> &Vec<Property> {
        match &ir.root {
            Node::Object { properties, .. } => properties,
            other => panic!("not an object: {other:?}"),
        }
    }

    #[test]
    fn rejected_keywords_name_the_tool_and_keyword() {
        for keyword in REJECTED_KEYWORDS {
            let msg = tool(json!({"type": "object", "properties": {}, keyword: []})).unwrap_err();
            assert!(
                msg.contains("tool `edit`") && msg.contains(&format!("`{keyword}`")),
                "{msg}"
            );
        }
    }

    #[test]
    fn unsupported_schema_keyword_rejected() {
        let msg = tool(json!({
            "type": "object",
            "properties": {"x": {"oneOf": [{"type": "string"}, {"type": "integer"}]}}
        }))
        .unwrap_err();
        assert!(
            msg.contains("tool `edit`") && msg.contains("`oneOf`"),
            "{msg}"
        );
    }

    #[test]
    fn schema_valued_additional_properties_rejected() {
        let msg = tool(json!({"type": "object", "additionalProperties": {"type": "string"}}))
            .unwrap_err();
        assert!(msg.contains("`additionalProperties`"), "{msg}");
        assert!(tool(json!({"type": "object", "additionalProperties": false})).is_ok());
    }

    #[test]
    fn multi_type_arrays_rejected() {
        let msg =
            tool(json!({"type": "object", "properties": {"x": {"type": ["string", "integer"]}}}))
                .unwrap_err();
        assert!(
            msg.contains("multi-type") && msg.contains("`type`"),
            "{msg}"
        );
    }

    #[test]
    fn validation_only_keyword_ignored() {
        for keyword in IGNORED_KEYWORDS {
            let ir = tool(json!({
                "type": "object",
                "properties": {"s": {"type": "string", keyword: "^[a-z]+$"}},
                "required": ["s"]
            }))
            .unwrap();
            assert_eq!(
                props(&ir)[0].schema,
                Node::String { enum_values: None },
                "{keyword}"
            );
        }
    }

    #[test]
    fn optional_property_may_be_omitted() {
        let ir = tool(json!({
            "type": "object",
            "properties": {"path": {"type": "string"}, "limit": {"type": "integer"}},
            "required": ["path"]
        }))
        .unwrap();
        let p = props(&ir);
        assert!(!p.iter().find(|p| p.name == "path").unwrap().optional);
        assert!(p.iter().find(|p| p.name == "limit").unwrap().optional);
    }

    #[test]
    fn nullable_property_becomes_optional() {
        let ir = tool(json!({
            "type": "object",
            "properties": {
                "a": {"type": ["string", "null"]},
                "b": {"anyOf": [{"type": "integer"}, {"type": "null"}]}
            },
            "required": ["a", "b"]
        }))
        .unwrap();
        let p = props(&ir);
        assert!(p[0].optional && p[0].schema == Node::String { enum_values: None });
        assert!(p[1].optional && p[1].schema == Node::Integer);
    }

    #[test]
    fn const_becomes_one_value_enum() {
        let ir =
            tool(json!({"type": "object", "properties": {"k": {"const": "x"}}, "required": ["k"]}))
                .unwrap();
        assert_eq!(
            props(&ir)[0].schema,
            Node::String {
                enum_values: Some(vec!["x".into()])
            }
        );
    }

    #[test]
    fn every_supported_node_kind_converts() {
        let ir = convert_output(&json!({
            "type": "object",
            "description": "root",
            "properties": {
                "title": {"type": "string", "description": "the title"},
                "kind": {"type": "string", "enum": ["a", "b"]},
                "n": {"type": "number"},
                "i": {"type": "integer"},
                "b": {"type": "boolean"},
                "tags": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 3},
                "either": {"anyOf": [{"type": "string"}, {"type": "integer"}]},
                "child": {"$ref": "#/$defs/Child"}
            },
            "required": ["title"],
            "$defs": {"Child": {"type": "object", "properties": {"x": {"type": "string"}}, "required": ["x"]}}
        }))
        .unwrap();
        let p = props(&ir);
        assert_eq!(p.len(), 8);
        assert_eq!(p[0].description.as_deref(), Some("the title"));
        assert!(matches!(
            p[5].schema,
            Node::Array {
                min: Some(1),
                max: Some(3),
                ..
            }
        ));
        assert!(matches!(&p[6].schema, Node::AnyOf { choices } if choices.len() == 2));
        assert_eq!(
            p[7].schema,
            Node::Ref {
                name: "Child".into()
            }
        );
        assert_eq!(ir.defs.len(), 1);
        assert_eq!(ir.defs[0].name, "Child");
    }

    #[test]
    fn unknown_ref_rejected() {
        let msg = tool(json!({"type": "object", "properties": {"x": {"$ref": "#/$defs/Nope"}}}))
            .unwrap_err();
        assert!(msg.contains("Nope"), "{msg}");
    }

    #[test]
    fn refs_to_unnamed_defs_are_inlined() {
        let ir = tool(json!({
            "type": "object",
            "properties": {
                "id": {"$ref": "#/$defs/UserId"},
                "ids": {"$ref": "#/$defs/Ids"},
                "kind": {"$ref": "#/$defs/Kind"}
            },
            "$defs": {
                "UserId": {"type": "string"},
                "Ids": {"type": "array", "items": {"$ref": "#/$defs/UserId"}},
                "Kind": {"enum": ["a", "b"]}
            }
        }))
        .unwrap();
        let p = props(&ir);
        assert_eq!(p[0].schema, Node::String { enum_values: None });
        assert!(
            matches!(&p[1].schema, Node::Array { items, .. } if **items == Node::String { enum_values: None })
        );
        assert_eq!(
            p[2].schema,
            Node::Ref {
                name: "Kind".into()
            }
        );
        let names: Vec<_> = ir.defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Kind"]);
    }

    #[test]
    fn recursive_unnamed_def_rejected() {
        let msg = tool(json!({
            "type": "object",
            "properties": {"x": {"$ref": "#/$defs/L"}},
            "$defs": {"L": {"type": "array", "items": {"$ref": "#/$defs/L"}}}
        }))
        .unwrap_err();
        assert!(
            msg.contains("tool `edit`") && msg.contains("recursive"),
            "{msg}"
        );
    }

    #[test]
    fn exponential_inlining_rejected() {
        // Each array definition holds an inline object referencing the next one twice:
        // 2^12 inlinings from a schema of 13 definitions.
        let mut defs = serde_json::Map::new();
        for i in 0..12 {
            let next = format!("#/$defs/L{}", i + 1);
            defs.insert(
                format!("L{i}"),
                json!({"type": "array", "items": {"type": "object", "properties": {
                    "a": {"$ref": next}, "b": {"$ref": next}
                }}}),
            );
        }
        defs.insert("L12".into(), json!({"type": "string"}));
        let msg = tool(json!({
            "type": "object",
            "properties": {"x": {"$ref": "#/$defs/L0"}},
            "$defs": defs
        }))
        .unwrap_err();
        assert!(
            msg.contains("tool `edit`") && msg.contains("inlined"),
            "{msg}"
        );
    }

    #[test]
    fn definition_in_both_namespaces_rejected() {
        let msg = tool(json!({
            "type": "object",
            "properties": {"x": {"$ref": "#/$defs/X"}},
            "$defs": {"X": {"type": "string"}},
            "definitions": {"X": {"type": "integer"}}
        }))
        .unwrap_err();
        assert!(
            msg.contains("tool `edit`") && msg.contains("\"X\""),
            "{msg}"
        );
    }

    #[test]
    fn non_string_enum_rejected() {
        for ty in ["integer", "number", "boolean"] {
            let msg = tool(json!({
                "type": "object",
                "properties": {"n": {"type": ty, "enum": [1, 2]}}
            }))
            .unwrap_err();
            assert!(
                msg.contains("tool `edit`") && msg.contains("`enum`") && msg.contains(ty),
                "{msg}"
            );
        }
    }

    #[test]
    fn empty_object_parameters_are_accepted() {
        assert!(props(&tool(json!({"type": "object"})).unwrap()).is_empty());
        assert!(props(&tool(json!({"type": "object", "properties": {}})).unwrap()).is_empty());
    }

    #[test]
    fn ir_serializes_with_the_keys_swift_reads() {
        let ir = tool(json!({
            "type": "object",
            "properties": {"k": {"type": "string", "enum": ["a"]}, "xs": {"type": "array", "items": {"anyOf": [{"type": "string"}, {"type": "number"}]}}},
            "required": ["k"]
        }))
        .unwrap();
        let v = serde_json::to_value(&ir).unwrap();
        assert_eq!(v["root"]["kind"], "object");
        assert_eq!(v["root"]["properties"][0]["schema"]["enum"], json!(["a"]));
        assert_eq!(
            v["root"]["properties"][1]["schema"]["items"]["kind"],
            "any_of"
        );
        assert_eq!(v["defs"], json!([]));
    }
}
