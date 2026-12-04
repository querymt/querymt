//! The rule engine shared by `serve` scripts, responders and manifest replies (D5): method
//! patterns, `match` tables, and exact-placeholder substitution.

use serde_json::{Map, Value};

/// An exact method name, or a prefix ending in `*`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pattern {
    Exact(String),
    Prefix(String),
}

impl Pattern {
    /// Parse a pattern. A `*` is only allowed as the last character; the bare `*` matches
    /// every method.
    pub fn parse(value: &str) -> Result<Self, String> {
        if value.is_empty() {
            return Err("method pattern is empty".into());
        }
        match value.find('*') {
            None => Ok(Self::Exact(value.to_owned())),
            Some(index) if index == value.len() - 1 => Ok(Self::Prefix(value[..index].to_owned())),
            Some(_) => Err(format!(
                "method pattern `{value}`: `*` is only allowed at the end"
            )),
        }
    }

    pub fn matches(&self, method: &str) -> bool {
        match self {
            Self::Exact(name) => name == method,
            Self::Prefix(prefix) => method.starts_with(prefix.as_str()),
        }
    }

    /// Selection key: an exact name beats a prefix, a longer prefix beats a shorter one.
    pub fn specificity(&self) -> (u8, usize) {
        match self {
            Self::Exact(name) => (1, name.len()),
            Self::Prefix(prefix) => (0, prefix.len()),
        }
    }
}

/// Whether every `pointer: value` entry of `table` equals the value at that JSON pointer in
/// `params`. An empty table always fits.
pub fn match_fits(table: &Map<String, Value>, params: &Value) -> bool {
    table
        .iter()
        .all(|(pointer, expected)| params.pointer(pointer) == Some(expected))
}

/// Replace a string that is exactly `"{params:POINTER}"` by the value at that pointer in
/// `params` (`null` if absent) and a string exactly `"{id}"` by `id`. No other interpolation.
pub fn substitute(value: &Value, params: &Value, id: &Value) -> Value {
    match value {
        Value::String(text) => {
            if text == "{id}" {
                return id.clone();
            }
            if let Some(pointer) = text
                .strip_prefix("{params:")
                .and_then(|rest| rest.strip_suffix('}'))
            {
                return params.pointer(pointer).cloned().unwrap_or(Value::Null);
            }
            value.clone()
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| substitute(item, params, id))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), substitute(item, params, id)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn patterns_are_exact_or_a_trailing_prefix() {
        let exact = Pattern::parse("session/new").unwrap();
        assert!(exact.matches("session/new") && !exact.matches("session/new2"));
        let prefix = Pattern::parse("_querymt/*").unwrap();
        assert!(prefix.matches("_querymt/profiles") && !prefix.matches("querymt/profiles"));
        assert!(Pattern::parse("a*b").is_err());
        assert!(Pattern::parse("").is_err());
        assert!(exact.specificity() > prefix.specificity());
        assert!(
            Pattern::parse("_a/b*").unwrap().specificity()
                > Pattern::parse("_a/*").unwrap().specificity()
        );
    }

    #[test]
    fn match_tables_compare_values_at_json_pointers() {
        let params = json!({"sessionId": "s2", "nested": {"a": 1}});
        let mut table = Map::new();
        assert!(match_fits(&table, &params));
        table.insert("/sessionId".into(), json!("s2"));
        table.insert("/nested/a".into(), json!(1));
        assert!(match_fits(&table, &params));
        table.insert("/sessionId".into(), json!("s3"));
        assert!(!match_fits(&table, &params));
    }

    #[test]
    fn only_exact_placeholders_are_substituted() {
        let params = json!({"sessionId": "s9", "n": [1, 2]});
        let id = json!("r1");
        let template = json!({
            "a": "{params:/sessionId}",
            "b": ["{id}", "{params:/missing}", "{params:/n}"],
            "c": "prefix {id}",
            "d": 3,
        });
        assert_eq!(
            substitute(&template, &params, &id),
            json!({"a": "s9", "b": ["r1", null, [1, 2]], "c": "prefix {id}", "d": 3})
        );
    }
}
