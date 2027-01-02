//! Rewrite tool schemas that Anthropic rejects at the root.
//!
//! Custom tools cannot use `oneOf`, `anyOf` or `allOf` at the top level of
//! `input_schema`. Nested uses stay unchanged. Rewrites work on a copy.
//!
//! Only exact shapes are rewritten. A closed discriminated union becomes an
//! object with the same argument names and a root `if`/`then` chain. Whether
//! the live Anthropic API accepts root `if`/`then` has not been verified.
//! Every other top-level combinator returns a compatibility error.

use querymt::error::LLMError;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::BTreeSet;

const COMBINATORS: [&str; 3] = ["oneOf", "anyOf", "allOf"];
const ANNOTATIONS: [&str; 5] = ["title", "description", "$comment", "default", "examples"];

/// Returns a schema Anthropic can accept, borrowing `schema` when no rewrite
/// is needed.
pub(crate) fn normalize_tool_schema<'a>(
    tool_name: &str,
    schema: &'a Value,
) -> Result<Cow<'a, Value>, LLMError> {
    if !has_combinator(schema) {
        return Ok(Cow::Borrowed(schema));
    }
    rewrite(tool_name, schema).map(Cow::Owned)
}

fn err(tool: &str, detail: impl AsRef<str>) -> LLMError {
    LLMError::InvalidRequest(format!(
        "Anthropic cannot represent tool `{tool}` schema: {}",
        detail.as_ref()
    ))
}

fn has_combinator(schema: &Value) -> bool {
    schema
        .as_object()
        .is_some_and(|obj| COMBINATORS.iter().any(|key| obj.contains_key(*key)))
}

fn rewrite(tool: &str, schema: &Value) -> Result<Value, LLMError> {
    let Some(obj) = schema.as_object() else {
        return Err(err(tool, "top-level combinator is not on an object schema"));
    };
    required_names(tool, obj)?;
    let mut root = obj.clone();
    if root.contains_key("allOf") {
        merge_all_of(tool, schema, &mut root)?;
    }
    match (root.contains_key("oneOf"), root.contains_key("anyOf")) {
        (true, true) => Err(err(tool, "top-level oneOf and anyOf cannot be combined")),
        (true, false) => rewrite_union(tool, schema, root, "oneOf"),
        (false, true) => rewrite_union(tool, schema, root, "anyOf"),
        (false, false) => Ok(Value::Object(root)),
    }
}

fn reject_keys(
    tool: &str,
    obj: &Map<String, Value>,
    extra: &[&str],
    why: &str,
) -> Result<(), LLMError> {
    if let Some(key) = obj
        .keys()
        .find(|key| !extra.contains(&key.as_str()) && !ANNOTATIONS.contains(&key.as_str()))
    {
        return Err(err(tool, format!("{why} `{key}`")));
    }
    if obj.get("type").is_some_and(|ty| ty != "object") {
        return Err(err(tool, format!("{why} a non-object type")));
    }
    required_names(tool, obj).map(|_| ())
}

fn merge_all_of(
    tool: &str,
    root_schema: &Value,
    root: &mut Map<String, Value>,
) -> Result<(), LLMError> {
    const ROOT: [&str; 7] = [
        "type",
        "properties",
        "required",
        "$defs",
        "definitions",
        "$schema",
        "allOf",
    ];
    const BRANCH: [&str; 3] = ["type", "properties", "required"];
    let Some(Value::Array(branches)) = root.remove("allOf") else {
        return Err(err(tool, "top-level allOf must be an array"));
    };
    if branches.is_empty() {
        return Err(err(tool, "top-level allOf is empty"));
    }
    reject_keys(tool, root, &ROOT, "allOf merge is not exact with")?;
    for (index, branch) in branches.iter().enumerate() {
        let branch = resolve(tool, root_schema, branch, "allOf", index)?;
        reject_keys(tool, &branch, &BRANCH, "allOf merge is not exact with")?;
        merge_map(tool, root, &branch)?;
    }
    // Tool arguments are objects; Anthropic requires root `type: object`.
    root.entry("type").or_insert_with(|| "object".into());
    Ok(())
}

fn merge_map(
    tool: &str,
    root: &mut Map<String, Value>,
    branch: &Map<String, Value>,
) -> Result<(), LLMError> {
    if let Some(props) = branch.get("properties") {
        let Some(incoming) = props.as_object() else {
            return Err(err(tool, "allOf properties must be an object"));
        };
        let props = root
            .entry("properties")
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(props) = props.as_object_mut() else {
            return Err(err(tool, "properties must be an object"));
        };
        for (name, schema) in incoming {
            match props.get(name) {
                None => {
                    props.insert(name.clone(), schema.clone());
                }
                Some(existing) if existing == schema => {}
                Some(existing) => {
                    props.insert(
                        name.clone(),
                        serde_json::json!({ "allOf": [existing, schema] }),
                    );
                }
            }
        }
    }
    if branch.contains_key("required") {
        let mut required = required_names(tool, root)?;
        for name in required_names(tool, branch)? {
            if !required.contains(&name) {
                required.push(name);
            }
        }
        root.insert(
            "required".into(),
            Value::Array(required.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(ty) = branch.get("type") {
        match root.get("type") {
            None => {
                root.insert("type".into(), ty.clone());
            }
            Some(existing) if existing == ty => {}
            Some(_) => return Err(err(tool, "allOf branches conflict on type")),
        }
    }
    for key in ANNOTATIONS {
        if let Some(value) = branch.get(key) {
            root.entry(key).or_insert_with(|| value.clone());
        }
    }
    Ok(())
}

fn rewrite_union(
    tool: &str,
    root_schema: &Value,
    mut root: Map<String, Value>,
    key: &str,
) -> Result<Value, LLMError> {
    const KEYS: [&str; 6] = ["type", "oneOf", "anyOf", "$defs", "definitions", "$schema"];
    reject_keys(
        tool,
        &root,
        &KEYS,
        &format!("top-level {key} cannot be combined with root"),
    )?;
    if root.get("type") != Some(&Value::String("object".into())) {
        return Err(err(tool, format!("top-level {key} requires type object")));
    }
    let Some(Value::Array(raw)) = root.remove(key) else {
        return Err(err(tool, format!("top-level {key} must be an array")));
    };
    if raw.len() < 2 {
        return Err(err(
            tool,
            format!("top-level {key} needs at least two branches"),
        ));
    }
    let mut branches = Vec::with_capacity(raw.len());
    for (index, branch) in raw.iter().enumerate() {
        let resolved = resolve(tool, root_schema, branch, key, index)?;
        if !closed_object(tool, &resolved)? {
            return Err(err(
                tool,
                format!("top-level {key} branch {index} is not a closed object schema"),
            ));
        }
        branches.push(resolved);
    }
    let discriminator = find_discriminator(tool, &branches)?.ok_or_else(|| {
        err(
            tool,
            format!("top-level {key} is not a discriminated object union"),
        )
    })?;

    let mut properties = Map::new();
    let mut values = Vec::new();
    for branch in &branches {
        for value in disc_strings(branch, &discriminator) {
            if !values.contains(&value) {
                values.push(value);
            }
        }
        let Some(props) = branch.get("properties").and_then(Value::as_object) else {
            return Err(err(tool, "union branch properties must be an object"));
        };
        for (name, schema) in props {
            match properties.get(name) {
                None => {
                    properties.insert(name.clone(), schema.clone());
                }
                Some(existing) if existing == schema => {}
                Some(existing) => {
                    properties.insert(
                        name.clone(),
                        serde_json::json!({ "anyOf": [existing, schema] }),
                    );
                }
            }
        }
    }
    properties.insert(discriminator.clone(), serde_json::json!({ "enum": values }));
    root.insert("properties".into(), Value::Object(properties));
    root.insert("additionalProperties".into(), Value::Bool(false));
    root.insert("required".into(), serde_json::json!([&discriminator]));
    root.extend(chain(&branches, &discriminator, 0));
    Ok(Value::Object(root))
}

fn resolve(
    tool: &str,
    root_schema: &Value,
    branch: &Value,
    key: &str,
    index: usize,
) -> Result<Map<String, Value>, LLMError> {
    let Some(obj) = branch.as_object() else {
        return Err(err(
            tool,
            format!("top-level {key} branch {index} is not an object schema"),
        ));
    };
    if let Some(reference) = obj.get("$ref") {
        if obj.len() != 1 {
            return Err(err(
                tool,
                format!("top-level {key} branch {index} has keywords next to $ref"),
            ));
        }
        let Some(reference) = reference.as_str() else {
            return Err(err(
                tool,
                format!("top-level {key} branch {index} has a non-string $ref"),
            ));
        };
        return local_ref(tool, root_schema, reference);
    }
    if has_combinator(branch) {
        return Err(err(
            tool,
            format!("top-level {key} branch {index} still contains a combinator"),
        ));
    }
    Ok(obj.clone())
}

fn local_ref(
    tool: &str,
    root_schema: &Value,
    reference: &str,
) -> Result<Map<String, Value>, LLMError> {
    if reference.contains(['~', '%']) {
        return Err(err(
            tool,
            format!("reference `{reference}` uses an encoded JSON Pointer"),
        ));
    }
    let target = ["#/$defs/", "#/definitions/"]
        .into_iter()
        .find_map(|prefix| {
            let name = reference.strip_prefix(prefix)?;
            if name.is_empty() || name.contains('/') {
                return None;
            }
            root_schema.get(&prefix[2..prefix.len() - 1])?.get(name)
        });
    let Some(target) = target.and_then(Value::as_object) else {
        return Err(err(tool, format!("unresolvable reference `{reference}`")));
    };
    if COMBINATORS.iter().any(|key| target.contains_key(*key)) || target.contains_key("$ref") {
        return Err(err(
            tool,
            format!("reference `{reference}` is not a plain object"),
        ));
    }
    Ok(target.clone())
}

fn closed_object(tool: &str, schema: &Map<String, Value>) -> Result<bool, LLMError> {
    const KEYS: [&str; 4] = ["type", "properties", "required", "additionalProperties"];
    reject_keys(tool, schema, &KEYS, "union branch cannot use")?;
    Ok(
        schema.get("additionalProperties") == Some(&Value::Bool(false))
            && schema.get("properties").is_some_and(Value::is_object)
            && !COMBINATORS.iter().any(|key| schema.contains_key(*key)),
    )
}

fn find_discriminator(
    tool: &str,
    branches: &[Map<String, Value>],
) -> Result<Option<String>, LLMError> {
    let Some(first) = branches[0].get("properties").and_then(Value::as_object) else {
        return Ok(None);
    };
    let mut names: Vec<_> = first.keys().cloned().collect();
    names.sort();
    for name in names {
        let mut seen = BTreeSet::new();
        let mut ok = true;
        for branch in branches {
            let required = required_names(tool, branch)?;
            let values = disc_strings(branch, &name);
            if !required.iter().any(|item| item == &name)
                || values.is_empty()
                || values.iter().any(|value| !seen.insert(value.clone()))
            {
                ok = false;
                break;
            }
        }
        if ok {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

fn disc_strings(branch: &Map<String, Value>, name: &str) -> Vec<String> {
    let Some(schema) = branch.get("properties").and_then(|props| props.get(name)) else {
        return Vec::new();
    };
    if schema.as_object().is_some_and(|obj| obj.len() != 1) {
        return Vec::new();
    }
    if let Some(Value::String(value)) = schema.get("const") {
        return vec![value.clone()];
    }
    schema
        .get("enum")
        .and_then(Value::as_array)
        .filter(|values| !values.is_empty() && values.iter().all(Value::is_string))
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn chain(branches: &[Map<String, Value>], discriminator: &str, start: usize) -> Map<String, Value> {
    let values = disc_strings(&branches[start], discriminator);
    let matcher = if values.len() == 1 {
        serde_json::json!({ "const": values[0] })
    } else {
        serde_json::json!({ "enum": values })
    };
    let mut node = Map::new();
    node.insert(
        "if".into(),
        serde_json::json!({"properties": {discriminator: matcher}, "required": [discriminator]}),
    );
    node.insert("then".into(), Value::Object(branches[start].clone()));
    if start + 1 < branches.len() {
        node.insert(
            "else".into(),
            Value::Object(chain(branches, discriminator, start + 1)),
        );
    }
    node
}

fn required_names(tool: &str, obj: &Map<String, Value>) -> Result<Vec<String>, LLMError> {
    match obj.get("required") {
        None => Ok(Vec::new()),
        Some(value) => value
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .ok_or_else(|| err(tool, "required must be a string array")),
    }
}
