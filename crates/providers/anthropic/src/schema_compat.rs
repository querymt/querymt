//! Rewrite tool schemas that Anthropic rejects at the root.
//!
//! Custom tools cannot use `oneOf`, `anyOf` or `allOf` at the top level of
//! `input_schema`. Nested uses of those keywords are left unchanged. A rewrite
//! works on a copy: the caller's tool definition is never mutated. When a
//! combinator cannot be expressed without changing argument names or dropping
//! constraints, the request fails with a compatibility error instead of sending
//! a schema Anthropic will reject or a weaker schema.

use querymt::error::LLMError;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::BTreeMap;

const COMBINATORS: [&str; 3] = ["oneOf", "anyOf", "allOf"];
const MAX_DEPTH: usize = 32;

/// Returns a schema Anthropic can accept, borrowing `schema` when no rewrite
/// is needed.
pub(crate) fn normalize_tool_schema<'a>(
    tool_name: &str,
    schema: &'a Value,
) -> Result<Cow<'a, Value>, LLMError> {
    if !has_top_level_combinator(schema) {
        return Ok(Cow::Borrowed(schema));
    }
    let rewritten = rewrite(tool_name, schema, 0)?;
    if has_top_level_combinator(&rewritten) {
        return Err(compat_error(
            tool_name,
            "rewritten schema still has a top-level combinator",
        ));
    }
    Ok(Cow::Owned(rewritten))
}

fn compat_error(tool_name: &str, detail: impl AsRef<str>) -> LLMError {
    LLMError::InvalidRequest(format!(
        "Anthropic cannot represent tool `{tool_name}` schema: {}",
        detail.as_ref()
    ))
}

fn has_top_level_combinator(schema: &Value) -> bool {
    schema
        .as_object()
        .is_some_and(|obj| COMBINATORS.iter().any(|key| obj.contains_key(*key)))
}

fn rewrite(tool_name: &str, schema: &Value, depth: usize) -> Result<Value, LLMError> {
    if depth > MAX_DEPTH {
        return Err(compat_error(tool_name, "schema nesting is too deep"));
    }
    let Some(obj) = schema.as_object() else {
        return Err(compat_error(
            tool_name,
            "top-level combinator is not on an object schema",
        ));
    };

    let mut root = obj.clone();
    if root.contains_key("allOf") {
        merge_all_of(tool_name, &mut root, depth)?;
    }

    let union_key = match (root.contains_key("oneOf"), root.contains_key("anyOf")) {
        (true, true) => {
            return Err(compat_error(
                tool_name,
                "top-level oneOf and anyOf cannot be combined faithfully",
            ));
        }
        (true, false) => Some("oneOf"),
        (false, true) => Some("anyOf"),
        (false, false) => None,
    };
    if let Some(key) = union_key {
        rewrite_union(tool_name, &mut root, key, depth)?;
    }
    Ok(Value::Object(root))
}

fn merge_all_of(
    tool_name: &str,
    root: &mut Map<String, Value>,
    depth: usize,
) -> Result<(), LLMError> {
    let Some(Value::Array(branches)) = root.remove("allOf") else {
        return Err(compat_error(tool_name, "top-level allOf must be an array"));
    };
    if branches.is_empty() {
        return Err(compat_error(tool_name, "top-level allOf is empty"));
    }
    for (index, branch) in branches.iter().enumerate() {
        let branch = normalize_branch(tool_name, branch, depth, "allOf", index)?;
        merge_object(tool_name, root, &branch)?;
    }
    Ok(())
}

fn rewrite_union(
    tool_name: &str,
    root: &mut Map<String, Value>,
    key: &str,
    depth: usize,
) -> Result<(), LLMError> {
    let Some(Value::Array(raw_branches)) = root.remove(key) else {
        return Err(compat_error(
            tool_name,
            format!("top-level {key} must be an array"),
        ));
    };
    if raw_branches.is_empty() {
        return Err(compat_error(tool_name, format!("top-level {key} is empty")));
    }

    let mut branches = Vec::with_capacity(raw_branches.len());
    for (index, branch) in raw_branches.iter().enumerate() {
        let branch = normalize_branch(tool_name, branch, depth, key, index)?;
        if !is_object_schema(&branch) {
            return Err(compat_error(
                tool_name,
                format!("top-level {key} branch {index} is not an object schema"),
            ));
        }
        branches.push(branch);
    }

    let discriminator = find_discriminator(&branches).ok_or_else(|| {
        compat_error(
            tool_name,
            format!("top-level {key} is not a discriminated object union"),
        )
    })?;

    union_properties(tool_name, root, &branches)?;
    root.insert("type".into(), Value::String("object".into()));
    if branches.iter().all(closes_additional_properties) {
        root.insert("additionalProperties".into(), Value::Bool(false));
    }
    if let Some(required) = intersect_required(root, &branches) {
        root.insert("required".into(), required);
    }

    let chain = discriminator_chain(&branches, &discriminator);
    for (chain_key, value) in chain {
        root.insert(chain_key, value);
    }
    Ok(())
}

fn normalize_branch(
    tool_name: &str,
    branch: &Value,
    depth: usize,
    key: &str,
    index: usize,
) -> Result<Value, LLMError> {
    match branch {
        Value::Bool(true) => Ok(serde_json::json!({})),
        Value::Bool(false) => Err(compat_error(
            tool_name,
            format!("top-level {key} branch {index} rejects every value"),
        )),
        Value::Object(_) if has_top_level_combinator(branch) => {
            rewrite(tool_name, branch, depth + 1)
        }
        Value::Object(_) => Ok(branch.clone()),
        _ => Err(compat_error(
            tool_name,
            format!("top-level {key} branch {index} is not an object schema"),
        )),
    }
}

fn merge_object(
    tool_name: &str,
    root: &mut Map<String, Value>,
    branch: &Value,
) -> Result<(), LLMError> {
    if !is_object_schema(branch) {
        return Err(compat_error(
            tool_name,
            "allOf branch is not an object schema",
        ));
    }
    let Some(branch) = branch.as_object() else {
        return Err(compat_error(
            tool_name,
            "allOf branch is not an object schema",
        ));
    };

    for (key, value) in branch {
        match key.as_str() {
            "properties" => merge_properties(tool_name, root, value)?,
            "required" => merge_required(tool_name, root, value)?,
            "additionalProperties" => merge_additional_properties(tool_name, root, value)?,
            "type" => merge_type(tool_name, root, value)?,
            "description" | "title" | "$schema" | "$comment" | "default" | "examples" => {
                root.entry(key.clone()).or_insert_with(|| value.clone());
            }
            other if COMBINATORS.contains(&other) => {
                return Err(compat_error(
                    tool_name,
                    format!("allOf branch still contains {other}"),
                ));
            }
            other => match root.get(other) {
                None => {
                    root.insert(other.to_string(), value.clone());
                }
                Some(existing) if existing == value => {}
                Some(_) => {
                    return Err(compat_error(
                        tool_name,
                        format!("allOf branches conflict on `{other}`"),
                    ));
                }
            },
        }
    }
    Ok(())
}

fn merge_properties(
    tool_name: &str,
    root: &mut Map<String, Value>,
    value: &Value,
) -> Result<(), LLMError> {
    let Some(incoming) = value.as_object() else {
        return Err(compat_error(
            tool_name,
            "allOf properties must be an object",
        ));
    };
    let props = root
        .entry("properties")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(props) = props.as_object_mut() else {
        return Err(compat_error(tool_name, "properties must be an object"));
    };
    for (name, schema) in incoming {
        match props.get(name) {
            None => {
                props.insert(name.clone(), schema.clone());
            }
            Some(existing) if existing == schema => {}
            Some(existing) => {
                let merged = json_all_of(existing, schema);
                props.insert(name.clone(), merged);
            }
        }
    }
    Ok(())
}

fn json_all_of(left: &Value, right: &Value) -> Value {
    let mut parts = Vec::new();
    push_all_of(&mut parts, left);
    push_all_of(&mut parts, right);
    parts.dedup();
    match parts.len() {
        1 => parts.pop().expect("one schema"),
        _ => serde_json::json!({ "allOf": parts }),
    }
}

fn push_all_of(parts: &mut Vec<Value>, schema: &Value) {
    if let Some(items) = schema.get("allOf").and_then(Value::as_array)
        && schema.as_object().is_some_and(|obj| obj.len() == 1)
    {
        parts.extend(items.iter().cloned());
    } else {
        parts.push(schema.clone());
    }
}

fn merge_required(
    tool_name: &str,
    root: &mut Map<String, Value>,
    value: &Value,
) -> Result<(), LLMError> {
    let Some(incoming) = string_list(value) else {
        return Err(compat_error(
            tool_name,
            "allOf required must be a string array",
        ));
    };
    let mut required = root
        .get("required")
        .and_then(string_list)
        .unwrap_or_default();
    for name in incoming {
        if !required.iter().any(|existing| existing == &name) {
            required.push(name);
        }
    }
    root.insert(
        "required".into(),
        Value::Array(required.into_iter().map(Value::String).collect()),
    );
    Ok(())
}

fn merge_additional_properties(
    tool_name: &str,
    root: &mut Map<String, Value>,
    value: &Value,
) -> Result<(), LLMError> {
    match root.get("additionalProperties") {
        None => {
            root.insert("additionalProperties".into(), value.clone());
            Ok(())
        }
        Some(existing) if existing == value => Ok(()),
        Some(Value::Bool(false)) | Some(_) if value == &Value::Bool(false) => {
            root.insert("additionalProperties".into(), Value::Bool(false));
            Ok(())
        }
        Some(_) => Err(compat_error(
            tool_name,
            "allOf branches conflict on additionalProperties",
        )),
    }
}

fn merge_type(
    tool_name: &str,
    root: &mut Map<String, Value>,
    value: &Value,
) -> Result<(), LLMError> {
    match root.get("type") {
        None => {
            root.insert("type".into(), value.clone());
            Ok(())
        }
        Some(existing) if existing == value => Ok(()),
        Some(_) => Err(compat_error(tool_name, "allOf branches conflict on type")),
    }
}

fn union_properties(
    tool_name: &str,
    root: &mut Map<String, Value>,
    branches: &[Value],
) -> Result<(), LLMError> {
    let mut collected: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    if let Some(existing) = root.get("properties") {
        let Some(existing) = existing.as_object() else {
            return Err(compat_error(tool_name, "properties must be an object"));
        };
        for (name, schema) in existing {
            collected
                .entry(name.clone())
                .or_default()
                .push(schema.clone());
        }
    }
    for branch in branches {
        if let Some(props) = branch.get("properties").and_then(Value::as_object) {
            for (name, schema) in props {
                let slot = collected.entry(name.clone()).or_default();
                if !slot.iter().any(|existing| existing == schema) {
                    slot.push(schema.clone());
                }
            }
        }
    }
    let mut properties = Map::new();
    for (name, schemas) in collected {
        let schema = match schemas.len() {
            1 => schemas.into_iter().next().expect("one schema"),
            _ => serde_json::json!({ "anyOf": schemas }),
        };
        properties.insert(name, schema);
    }
    if !properties.is_empty() {
        root.insert("properties".into(), Value::Object(properties));
    }
    Ok(())
}

fn intersect_required(root: &Map<String, Value>, branches: &[Value]) -> Option<Value> {
    let mut required = root
        .get("required")
        .and_then(string_list)
        .unwrap_or_default();
    let mut intersection: Option<Vec<String>> = None;
    for branch in branches {
        let names = branch
            .get("required")
            .and_then(string_list)
            .unwrap_or_default();
        intersection = Some(match intersection {
            None => names,
            Some(current) => current
                .into_iter()
                .filter(|name| names.iter().any(|other| other == name))
                .collect(),
        });
    }
    for name in intersection.unwrap_or_default() {
        if !required.iter().any(|existing| existing == &name) {
            required.push(name);
        }
    }
    if required.is_empty() {
        None
    } else {
        Some(Value::Array(
            required.into_iter().map(Value::String).collect(),
        ))
    }
}

fn find_discriminator(branches: &[Value]) -> Option<String> {
    let first = branches.first()?.get("properties")?.as_object()?;
    let mut candidates: Vec<String> = first.keys().cloned().collect();
    candidates.sort();
    candidates.into_iter().find(|name| {
        let mut seen = Vec::new();
        branches.iter().all(|branch| {
            let Some(literal) = discriminator_literal(branch, name) else {
                return false;
            };
            if seen.iter().any(|existing| existing == &literal) {
                return false;
            }
            seen.push(literal);
            true
        })
    })
}

fn discriminator_literal(branch: &Value, name: &str) -> Option<Value> {
    let required = branch.get("required").and_then(string_list)?;
    if !required.iter().any(|item| item == name) {
        return None;
    }
    let schema = branch.get("properties")?.get(name)?;
    literal_constraint(schema)
}

fn literal_constraint(schema: &Value) -> Option<Value> {
    if let Some(value) = schema.get("const") {
        return is_literal(value).then(|| value.clone());
    }
    let values = schema.get("enum")?.as_array()?;
    if values.len() == 1 && is_literal(&values[0]) {
        Some(values[0].clone())
    } else {
        None
    }
}

fn is_literal(value: &Value) -> bool {
    matches!(
        value,
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null
    )
}

fn discriminator_chain(branches: &[Value], discriminator: &str) -> Map<String, Value> {
    chain_from(branches, discriminator, 0)
}

fn chain_from(branches: &[Value], discriminator: &str, start: usize) -> Map<String, Value> {
    let mut node = Map::new();
    node.insert(
        "if".into(),
        discriminator_if(&branches[start], discriminator),
    );
    node.insert("then".into(), branches[start].clone());
    if start + 1 < branches.len() {
        node.insert(
            "else".into(),
            Value::Object(chain_from(branches, discriminator, start + 1)),
        );
    }
    node
}

fn discriminator_if(branch: &Value, discriminator: &str) -> Value {
    let literal = discriminator_literal(branch, discriminator).unwrap_or(Value::Null);
    serde_json::json!({
        "properties": { discriminator: { "const": literal } },
        "required": [discriminator]
    })
}

fn closes_additional_properties(schema: &Value) -> bool {
    schema.get("additionalProperties") == Some(&Value::Bool(false))
}

fn is_object_schema(schema: &Value) -> bool {
    let Some(obj) = schema.as_object() else {
        return false;
    };
    match obj.get("type") {
        Some(Value::String(ty)) => ty == "object",
        Some(Value::Array(types)) => types.iter().any(|ty| ty == "object"),
        Some(_) => false,
        None => {
            obj.contains_key("properties")
                || obj.contains_key("required")
                || obj.contains_key("additionalProperties")
        }
    }
}

fn string_list(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_string))
        .collect()
}
