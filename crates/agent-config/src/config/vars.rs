//! User-declared template variables (`[agent.vars]`, `[[delegates]] vars`).
//!
//! A var is read by system prompt templates as `{{ vars.<name> }}`. The
//! declarations are parsed and checked here; values are resolved per session
//! by [`crate::template::resolve_template_vars`].

use super::*;
use std::collections::BTreeMap;

/// Longest accepted var name, in characters.
pub const MAX_VAR_NAME_LEN: usize = 64;
/// Default `timeout_sec` of a `command` var.
pub const DEFAULT_VAR_TIMEOUT_SEC: u64 = 5;
/// Accepted `timeout_sec` range of a `command` var.
pub const VAR_TIMEOUT_SEC_RANGE: std::ops::RangeInclusive<u64> = 1..=60;

/// Where the value of a template variable comes from.
///
/// `Debug` does not print literal text or an `env` default: they may hold a
/// secret filled in by `${VAR}` interpolation at load.
#[derive(Clone, PartialEq, Eq)]
pub enum VarSource {
    /// Literal text.
    Literal(String),
    /// An environment variable read at session creation.
    Env {
        env: String,
        default: Option<String>,
    },
    /// A file read at session creation. Relative paths are anchored at the
    /// config file's folder when the config is loaded.
    File { file: PathBuf },
    /// A shell command run at session creation in the session's directory.
    Command {
        command: String,
        timeout_sec: Option<u64>,
    },
}

impl std::fmt::Debug for VarSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Literal(_) => f.write_str("Literal(<redacted>)"),
            Self::Env { env, default } => f
                .debug_struct("Env")
                .field("env", env)
                .field("default", &default.as_ref().map(|_| "<redacted>"))
                .finish(),
            Self::File { file } => f.debug_struct("File").field("file", file).finish(),
            Self::Command {
                command,
                timeout_sec,
            } => f
                .debug_struct("Command")
                .field("command", command)
                .field("timeout_sec", timeout_sec)
                .finish(),
        }
    }
}

impl VarSource {
    /// The `timeout_sec` of a `command` source, with the default applied.
    pub fn effective_timeout_sec(timeout_sec: Option<u64>) -> u64 {
        timeout_sec.unwrap_or(DEFAULT_VAR_TIMEOUT_SEC)
    }
}

/// Checks the names and the `timeout_sec` ranges of a set of var declarations.
///
/// Shared by `deserialize_vars` and `TemplateVars::new`, because the Rust
/// builders can fill `vars` without deserializing.
pub fn validate_vars(vars: &BTreeMap<String, VarSource>) -> Result<()> {
    for (name, source) in vars {
        validate_var_name(name)?;
        if let VarSource::Command {
            timeout_sec: Some(timeout),
            ..
        } = source
            && !VAR_TIMEOUT_SEC_RANGE.contains(timeout)
        {
            return Err(anyhow!(
                "var '{name}': `timeout_sec` must be between {} and {}, got {timeout}",
                VAR_TIMEOUT_SEC_RANGE.start(),
                VAR_TIMEOUT_SEC_RANGE.end()
            ));
        }
    }
    Ok(())
}

/// Makes every relative `file` path absolute under `base_path` (the folder of
/// the config file) and expands a leading `~`, so a path never depends on the
/// process's working directory.
pub(crate) fn anchor_vars(
    vars: &mut BTreeMap<String, VarSource>,
    base_path: &Path,
    context: &str,
) -> Result<()> {
    let base = if base_path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        base_path
    };
    let base = std::path::absolute(base).unwrap_or_else(|_| base.to_path_buf());
    for (name, source) in vars.iter_mut() {
        if let VarSource::File { file } = source {
            let raw = file.to_string_lossy().into_owned();
            let expanded = querymt_agent_core::path::expand_tilde(&raw).map_err(|_| {
                anyhow!("{context} var '{name}': cannot expand `~` in '{raw}': no home directory")
            })?;
            *file = base.join(expanded.as_ref());
        }
    }
    Ok(())
}

/// Fails when a `file` var is declared in a config that has no folder to
/// resolve it against (an inline TOML config).
pub(crate) fn reject_file_vars(vars: &BTreeMap<String, VarSource>, context: &str) -> Result<()> {
    if let Some((name, _)) = vars
        .iter()
        .find(|(_, source)| matches!(source, VarSource::File { .. }))
    {
        return Err(anyhow!(
            "{context} var '{name}' uses a `file` source, which is not supported in an inline TOML config: \
             there is no config folder to resolve the path against"
        ));
    }
    Ok(())
}

/// The vars a delegate sees: the agent's vars overlaid with the delegate's
/// own, which win on a name clash.
pub fn merge_vars(
    agent: &BTreeMap<String, VarSource>,
    delegate: &BTreeMap<String, VarSource>,
) -> BTreeMap<String, VarSource> {
    let mut merged = agent.clone();
    merged.extend(delegate.iter().map(|(k, v)| (k.clone(), v.clone())));
    merged
}

fn validate_var_name(name: &str) -> Result<()> {
    let mut chars = name.chars();
    let valid_start = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let valid_rest = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid_start || !valid_rest {
        return Err(anyhow!(
            "invalid var name '{name}': a name must match [A-Za-z_][A-Za-z0-9_]*"
        ));
    }
    if name.chars().count() > MAX_VAR_NAME_LEN {
        return Err(anyhow!(
            "invalid var name '{name}': a name is at most {MAX_VAR_NAME_LEN} characters"
        ));
    }
    Ok(())
}

fn source_from_value(name: &str, value: Value) -> std::result::Result<VarSource, String> {
    let table = match value {
        Value::String(text) => return Ok(VarSource::Literal(text)),
        Value::Object(table) => table,
        other => {
            return Err(format!(
                "var '{name}': expected a string or a table with one of `env`, `file`, `command`, got {}",
                json_type(&other)
            ));
        }
    };

    for key in table.keys() {
        if !matches!(
            key.as_str(),
            "env" | "file" | "command" | "default" | "timeout_sec"
        ) {
            return Err(format!(
                "var '{name}': unknown key `{key}` (allowed: env, default, file, command, timeout_sec)"
            ));
        }
    }
    let sources: Vec<&str> = ["env", "file", "command"]
        .into_iter()
        .filter(|key| table.contains_key(*key))
        .collect();
    let string_key = |key: &str| -> std::result::Result<Option<String>, String> {
        match table.get(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(other) => Err(format!(
                "var '{name}': `{key}` must be a string, got {}",
                json_type(other)
            )),
        }
    };

    let source = match sources.as_slice() {
        [] => {
            return Err(format!(
                "var '{name}' has no source: set one of `env`, `file` or `command`"
            ));
        }
        [one] => *one,
        several => {
            return Err(format!(
                "var '{name}' has several sources ({}): set exactly one of `env`, `file`, `command`",
                several.join(", ")
            ));
        }
    };

    if table.contains_key("default") && source != "env" {
        return Err(format!("var '{name}': `default` is only valid with `env`"));
    }
    if table.contains_key("timeout_sec") && source != "command" {
        return Err(format!(
            "var '{name}': `timeout_sec` is only valid with `command`"
        ));
    }

    Ok(match source {
        "env" => VarSource::Env {
            env: string_key("env")?.unwrap_or_default(),
            default: string_key("default")?,
        },
        "file" => VarSource::File {
            file: PathBuf::from(string_key("file")?.unwrap_or_default()),
        },
        _ => {
            let timeout_sec = match table.get("timeout_sec") {
                None => None,
                Some(Value::Number(n)) => Some(n.as_u64().ok_or_else(|| {
                    format!(
                        "var '{name}': `timeout_sec` must be an integer from {} to {}, got {n}",
                        VAR_TIMEOUT_SEC_RANGE.start(),
                        VAR_TIMEOUT_SEC_RANGE.end()
                    )
                })?),
                Some(other) => {
                    return Err(format!(
                        "var '{name}': `timeout_sec` must be an integer, got {}",
                        json_type(other)
                    ));
                }
            };
            VarSource::Command {
                command: string_key("command")?.unwrap_or_default(),
                timeout_sec,
            }
        }
    })
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "a table",
    }
}

/// Deserializes the `vars` field: a table from var name to a string (literal)
/// or a one-source table (`env`, `file`, `command`). Every error names the
/// var and, where one applies, the key.
pub(crate) fn deserialize_vars<'de, D>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, VarSource>, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de::Error;
    let raw = BTreeMap::<String, Value>::deserialize(deserializer)?;
    let mut vars = BTreeMap::new();
    for (name, value) in raw {
        let source = source_from_value(&name, value).map_err(D::Error::custom)?;
        vars.insert(name, source);
    }
    validate_vars(&vars).map_err(|e| D::Error::custom(format!("{e}")))?;
    Ok(vars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_rules() {
        assert!(validate_var_name("team_2").is_ok());
        assert!(validate_var_name("_x").is_ok());
        assert!(validate_var_name("2x").is_err());
        assert!(validate_var_name("").is_err());
        assert!(validate_var_name("my-team").is_err());
        assert!(validate_var_name(&"a".repeat(64)).is_ok());
        assert!(validate_var_name(&"a".repeat(65)).is_err());
    }

    #[test]
    fn debug_output_redacts_literal_and_default_values() {
        let literal = VarSource::Literal("sk-secret-literal".into());
        let env = VarSource::Env {
            env: "TOKEN".into(),
            default: Some("sk-secret-default".into()),
        };
        let printed = format!("{literal:?} {env:?}");
        assert!(!printed.contains("sk-secret"), "{printed}");
        assert!(printed.contains("TOKEN"), "{printed}");
    }
}
