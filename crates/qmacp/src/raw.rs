//! Raw RPC input: the PARAMS argument of `call` and `notify` (inline JSON, `@PATH`, `-`, or
//! `--param` flags). Everything here runs before a connection is made, so a bad value sends
//! nothing.

use std::io::Read;

use serde_json::{Map, Value};

use qmacp::error::CliError;

fn usage(message: impl Into<String>) -> CliError {
    CliError::Usage(message.into())
}

/// Read all of stdin.
pub fn read_stdin() -> Result<String, CliError> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|error| usage(format!("cannot read stdin: {error}")))?;
    Ok(text)
}

/// Whether PARAMS asks for stdin.
pub fn params_read_stdin(params: Option<&str>, flags: &[String]) -> bool {
    flags.is_empty() && params == Some("-")
}

/// Build the params value. `read_stdin` is only called for the `-` form.
///
/// No PARAMS and no `--param` gives `{}`. PARAMS together with `--param` is a usage error.
pub fn parse_params(
    params: Option<&str>,
    flags: &[String],
    read_stdin: impl FnOnce() -> Result<String, CliError>,
) -> Result<Value, CliError> {
    match (params, flags.is_empty()) {
        (Some(_), false) => Err(usage(
            "give PARAMS or --param flags, not both (nothing was sent)",
        )),
        (None, true) => Ok(Value::Object(Map::new())),
        (None, false) => param_flags(flags),
        (Some(params), true) => {
            let text = if params == "-" {
                read_stdin()?
            } else if let Some(path) = params.strip_prefix('@') {
                std::fs::read_to_string(path)
                    .map_err(|error| usage(format!("cannot read params file {path}: {error}")))?
            } else {
                params.to_owned()
            };
            serde_json::from_str(&text)
                .map_err(|error| usage(format!("PARAMS is not JSON: {error}")))
        }
    }
}

/// A node of the tree `--param` flags build. A leaf holds a value; a branch holds children.
enum Node {
    Leaf(Value),
    Branch(Vec<(String, Node)>),
}

impl Node {
    fn into_value(self) -> Value {
        match self {
            Node::Leaf(value) => value,
            Node::Branch(children) => Value::Object(
                children
                    .into_iter()
                    .map(|(key, node)| (key, node.into_value()))
                    .collect(),
            ),
        }
    }
}

fn param_flags(flags: &[String]) -> Result<Value, CliError> {
    let mut root: Vec<(String, Node)> = Vec::new();
    for flag in flags {
        let (key, value) = split_flag(flag)?;
        let path = key_path(key)?;
        insert(&mut root, &path, value, key)?;
    }
    Ok(Node::Branch(root).into_value())
}

/// `KEY=VALUE` is a string, `KEY:=JSON` a typed value.
fn split_flag(flag: &str) -> Result<(&str, Value), CliError> {
    let Some(at) = flag.find('=') else {
        return Err(usage(format!(
            "--param `{flag}` needs KEY=VALUE or KEY:=JSON"
        )));
    };
    let (head, value) = (&flag[..at], &flag[at + 1..]);
    match head.strip_suffix(':') {
        Some(key) => {
            let value = serde_json::from_str(value)
                .map_err(|error| usage(format!("--param `{key}` value is not JSON: {error}")))?;
            Ok((key, value))
        }
        None => Ok((head, Value::String(value.to_owned()))),
    }
}

/// `a[b][c]` is `["a", "b", "c"]`. Dots and slashes are ordinary characters.
fn key_path(key: &str) -> Result<Vec<String>, CliError> {
    let bad = || usage(format!("--param key `{key}` is not valid (use a[b][c])"));
    let (head, mut rest) = match key.find('[') {
        Some(at) => (&key[..at], &key[at..]),
        None => (key, ""),
    };
    if head.is_empty() || head.contains(']') {
        return Err(bad());
    }
    let mut path = vec![head.to_owned()];
    while !rest.is_empty() {
        let inner = rest.strip_prefix('[').ok_or_else(bad)?;
        let end = inner.find(']').ok_or_else(bad)?;
        let segment = &inner[..end];
        if segment.is_empty() || segment.contains('[') {
            return Err(bad());
        }
        path.push(segment.to_owned());
        rest = &inner[end + 1..];
    }
    Ok(path)
}

fn insert(
    level: &mut Vec<(String, Node)>,
    path: &[String],
    value: Value,
    key: &str,
) -> Result<(), CliError> {
    let conflict = |what: &str| usage(format!("--param key `{key}`: {what}"));
    let (name, rest) = path.split_first().expect("a key path is never empty");
    let existing = level.iter().position(|(known, _)| known == name);
    if rest.is_empty() {
        return match existing {
            Some(_) => Err(conflict("given more than once, or also used as a parent")),
            None => {
                level.push((name.clone(), Node::Leaf(value)));
                Ok(())
            }
        };
    }
    let at = match existing {
        Some(at) => at,
        None => {
            level.push((name.clone(), Node::Branch(Vec::new())));
            level.len() - 1
        }
    };
    match &mut level[at].1 {
        Node::Branch(children) => insert(children, rest, value, key),
        Node::Leaf(_) => Err(conflict("used both as a value and as a parent")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn flags(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    fn no_stdin() -> Result<String, CliError> {
        panic!("stdin must not be read")
    }

    #[test]
    fn flags_build_typed_nested_objects() {
        let params = parse_params(
            None,
            &flags(&[
                "session_id=s1",
                "limit:=5",
                "filter[pinned]:=true",
                "a[b][c]=x",
            ]),
            no_stdin,
        )
        .unwrap();
        assert_eq!(
            params,
            json!({"session_id":"s1","limit":5,"filter":{"pinned":true},"a":{"b":{"c":"x"}}})
        );
        assert_eq!(
            params.as_object().unwrap().keys().next().unwrap(),
            "session_id",
            "flag order is kept"
        );
    }

    #[test]
    fn dotted_and_slashed_keys_stay_one_key() {
        let params =
            parse_params(None, &flags(&["com.example/workspace:=true"]), no_stdin).unwrap();
        assert_eq!(params, json!({"com.example/workspace": true}));
    }

    #[test]
    fn a_value_may_contain_equals_signs_and_colons() {
        let params = parse_params(None, &flags(&["q=a=b:=c"]), no_stdin).unwrap();
        assert_eq!(params, json!({"q": "a=b:=c"}));
    }

    #[test]
    fn no_input_is_an_empty_object() {
        assert_eq!(parse_params(None, &[], no_stdin).unwrap(), json!({}));
    }

    #[test]
    fn inline_json_of_any_type_is_accepted() {
        assert_eq!(
            parse_params(Some("[1,2]"), &[], no_stdin).unwrap(),
            json!([1, 2])
        );
        assert_eq!(
            parse_params(Some("null"), &[], no_stdin).unwrap(),
            Value::Null
        );
    }

    #[test]
    fn stdin_is_read_only_for_a_dash() {
        let params = parse_params(Some("-"), &[], || Ok("{\"a\":1}".into())).unwrap();
        assert_eq!(params, json!({"a": 1}));
        assert!(params_read_stdin(Some("-"), &[]));
        assert!(!params_read_stdin(Some("{}"), &[]));
    }

    #[test]
    fn rejected_inputs() {
        for (params, flag_list) in [
            (Some("{bad"), vec![]),
            (Some("{}"), vec!["a=1"]),
            (None, vec!["a=1", "a=2"]),
            (None, vec!["a=1", "a[b]=2"]),
            (None, vec!["a[b]=2", "a=1"]),
            (None, vec!["noequals"]),
            (None, vec!["k:=notjson"]),
            (None, vec!["a[=1"]),
            (None, vec!["a[]=1"]),
            (None, vec!["[a]=1"]),
            (None, vec!["a[b]c=1"]),
            (Some("@/definitely/not/here.json"), vec![]),
        ] {
            let result = parse_params(params, &flags(&flag_list), no_stdin);
            assert!(
                matches!(result, Err(CliError::Usage(_))),
                "{params:?} {flag_list:?} gave {result:?}"
            );
        }
    }

    #[test]
    fn params_come_from_a_file() {
        let path = std::env::temp_dir().join(format!("qmacp-raw-{}.json", std::process::id()));
        std::fs::write(&path, "[1,2]").unwrap();
        let at = format!("@{}", path.display());
        assert_eq!(
            parse_params(Some(&at), &[], no_stdin).unwrap(),
            json!([1, 2])
        );
        let _ = std::fs::remove_file(path);
    }
}
