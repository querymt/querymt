//! The config file: saved settings and named agents.
//!
//! `<config dir>/config.toml` (or `--config PATH`) is TOML with `version = 1`, an optional
//! `default_agent`, a `[defaults]` table and `[agent.NAME]` tables. Unknown keys, wrong types and
//! invalid values are usage errors that name the file and the key, raised before connecting.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value};

use crate::error::CliError;

/// Name of the file inside the config directory.
pub const FILE_NAME: &str = "config.toml";

const SETTING_KEYS: &[&str] = &[
    "headers",
    "cacert",
    "permission",
    "request_timeout_secs",
    "connect_timeout_secs",
    "meta",
    "advertise",
    "client_name",
    "client_version",
    "authenticate",
    "ext",
];

/// The `permission` values a config file may hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionName {
    AllowOnce,
    RejectOnce,
    Cancel,
    Ask,
}

/// One table of settings (`[defaults]` or an `[agent.NAME]` entry). `None` means "not set here".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SettingsLayer {
    /// `"Name: value"` strings, not yet parsed.
    pub headers: Vec<String>,
    pub cacert: Option<PathBuf>,
    pub permission: Option<PermissionName>,
    pub request_timeout: Option<Duration>,
    pub connect_timeout: Option<Duration>,
    pub meta: Map<String, Value>,
    pub advertise: Map<String, Value>,
    pub client_name: Option<String>,
    pub client_version: Option<String>,
    pub authenticate: Option<String>,
    /// Manifest paths, relative ones already resolved against the config file's directory.
    pub ext: Vec<PathBuf>,
}

impl SettingsLayer {
    /// `self` is the higher source. Scalars: the first set value. `headers` are concatenated
    /// (lower first, so a later same-name header replaces it). `meta` and `advertise` merge with
    /// the higher source winning per key. `ext` paths are concatenated, lower first.
    pub fn over(&self, lower: &SettingsLayer) -> SettingsLayer {
        let merge = |high: &Map<String, Value>, low: &Map<String, Value>| {
            let mut out = low.clone();
            for (key, value) in high {
                out.insert(key.clone(), value.clone());
            }
            out
        };
        SettingsLayer {
            headers: lower.headers.iter().chain(&self.headers).cloned().collect(),
            cacert: self.cacert.clone().or_else(|| lower.cacert.clone()),
            permission: self.permission.or(lower.permission),
            request_timeout: self.request_timeout.or(lower.request_timeout),
            connect_timeout: self.connect_timeout.or(lower.connect_timeout),
            meta: merge(&self.meta, &lower.meta),
            advertise: merge(&self.advertise, &lower.advertise),
            client_name: self
                .client_name
                .clone()
                .or_else(|| lower.client_name.clone()),
            client_version: self
                .client_version
                .clone()
                .or_else(|| lower.client_version.clone()),
            authenticate: self
                .authenticate
                .clone()
                .or_else(|| lower.authenticate.clone()),
            ext: lower.ext.iter().chain(&self.ext).cloned().collect(),
        }
    }
}

/// A named agent: an address and its own settings.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentEntry {
    /// Any address form except `@NAME`.
    pub address: String,
    pub settings: SettingsLayer,
}

/// A validated config file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigFile {
    pub path: PathBuf,
    pub default_agent: Option<String>,
    pub defaults: SettingsLayer,
    pub agents: BTreeMap<String, AgentEntry>,
}

impl ConfigFile {
    /// Read and validate `path`.
    pub fn load(path: &Path) -> Result<Self, CliError> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| CliError::Usage(format!("{}: {error}", path.display())))?;
        Self::parse(&text, path)
    }

    /// Validate config text read from `path`.
    pub fn parse(text: &str, path: &Path) -> Result<Self, CliError> {
        let fail = |key: &str, problem: &str| {
            CliError::Usage(format!("{}: `{key}` {problem}", path.display()))
        };
        let table: toml::Table = toml::from_str(text)
            .map_err(|error| CliError::Usage(format!("{}: {error}", path.display())))?;
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        let mut config = ConfigFile {
            path: path.to_owned(),
            ..Default::default()
        };
        let mut version = None;
        for (key, value) in &table {
            match key.as_str() {
                "version" => {
                    version = Some(
                        value
                            .as_integer()
                            .ok_or_else(|| fail("version", "must be an integer"))?,
                    );
                }
                "default_agent" => {
                    config.default_agent = Some(
                        value
                            .as_str()
                            .ok_or_else(|| fail("default_agent", "must be a string"))?
                            .to_owned(),
                    );
                }
                "defaults" => {
                    let table = value
                        .as_table()
                        .ok_or_else(|| fail("defaults", "must be a table"))?;
                    config.defaults = settings_layer(table, "defaults", &[], base, path)?;
                }
                "agent" => {
                    let agents = value
                        .as_table()
                        .ok_or_else(|| fail("agent", "must be a table of named agents"))?;
                    for (name, entry) in agents {
                        if !valid_name(name) {
                            return Err(fail(
                                &format!("agent.{name}"),
                                "has an invalid name (1-64 characters of A-Za-z0-9_.-)",
                            ));
                        }
                        let prefix = format!("agent.{name}");
                        let entry = entry
                            .as_table()
                            .ok_or_else(|| fail(&prefix, "must be a table"))?;
                        let address = match entry.get("address") {
                            None => {
                                return Err(fail(&format!("{prefix}.address"), "is required"));
                            }
                            Some(value) => value
                                .as_str()
                                .filter(|address| !address.trim().is_empty())
                                .ok_or_else(|| {
                                    fail(&format!("{prefix}.address"), "must be a non-empty string")
                                })?,
                        };
                        if address.trim().starts_with('@') {
                            return Err(fail(
                                &format!("{prefix}.address"),
                                "must not be an @NAME reference",
                            ));
                        }
                        let settings = settings_layer(entry, &prefix, &["address"], base, path)?;
                        // As with `-H` and `--cacert` on the command line, an entry for a
                        // stdio agent cannot carry WebSocket settings. Shared `[defaults]`
                        // headers and cacert are only ignored for a stdio agent.
                        if address.trim().starts_with("stdio:") {
                            for (key, set) in [
                                ("headers", !settings.headers.is_empty()),
                                ("cacert", settings.cacert.is_some()),
                            ] {
                                if set {
                                    return Err(fail(
                                        &format!("{prefix}.{key}"),
                                        "does not apply to a stdio: address",
                                    ));
                                }
                            }
                        }
                        config.agents.insert(
                            name.clone(),
                            AgentEntry {
                                address: address.to_owned(),
                                settings,
                            },
                        );
                    }
                }
                other => return Err(fail(other, "is not a known key")),
            }
        }
        match version {
            None => return Err(fail("version", "is required")),
            Some(1) => {}
            Some(other) => {
                return Err(fail(
                    "version",
                    &format!("is {other}; only version 1 is supported"),
                ));
            }
        }
        if let Some(name) = &config.default_agent
            && !config.agents.contains_key(name)
        {
            return Err(fail(
                "default_agent",
                &format!("names `{name}`, which has no [agent.{name}] entry"),
            ));
        }
        Ok(config)
    }

    /// The entry `name` selects, or a usage error naming it.
    pub fn agent(&self, name: &str) -> Result<&AgentEntry, CliError> {
        self.agents
            .get(name)
            .ok_or_else(|| CliError::Usage(format!("unknown agent name {name}")))
    }
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn settings_layer(
    table: &toml::Table,
    prefix: &str,
    extra_keys: &[&str],
    base: &Path,
    file: &Path,
) -> Result<SettingsLayer, CliError> {
    let fail = |key: &str, problem: &str| {
        CliError::Usage(format!("{}: `{prefix}.{key}` {problem}", file.display()))
    };
    let mut layer = SettingsLayer::default();
    for (key, value) in table {
        if extra_keys.contains(&key.as_str()) {
            continue;
        }
        match key.as_str() {
            "headers" => {
                layer.headers =
                    strings(value).ok_or_else(|| fail(key, "must be an array of strings"))?
            }
            "cacert" => {
                layer.cacert = Some(PathBuf::from(
                    value
                        .as_str()
                        .ok_or_else(|| fail(key, "must be a string path"))?,
                ));
            }
            "permission" => {
                layer.permission = Some(match value.as_str() {
                    Some("allow-once") => PermissionName::AllowOnce,
                    Some("reject-once") => PermissionName::RejectOnce,
                    Some("cancel") => PermissionName::Cancel,
                    Some("ask") => PermissionName::Ask,
                    _ => {
                        return Err(fail(
                            key,
                            "must be \"allow-once\", \"reject-once\", \"cancel\" or \"ask\"",
                        ));
                    }
                });
            }
            "request_timeout_secs" => {
                layer.request_timeout = Some(
                    seconds(value, 1, 86_400)
                        .ok_or_else(|| fail(key, "must be an integer from 1 to 86400"))?,
                );
            }
            "connect_timeout_secs" => {
                layer.connect_timeout = Some(
                    seconds(value, 1, 300)
                        .ok_or_else(|| fail(key, "must be an integer from 1 to 300"))?,
                );
            }
            "meta" => {
                layer.meta = json_table(value).ok_or_else(|| fail(key, "must be a table"))?;
            }
            "advertise" => {
                layer.advertise = json_table(value).ok_or_else(|| fail(key, "must be a table"))?;
            }
            "client_name" => {
                layer.client_name =
                    Some(string(value).ok_or_else(|| fail(key, "must be a non-empty string"))?);
            }
            "client_version" => {
                layer.client_version =
                    Some(string(value).ok_or_else(|| fail(key, "must be a non-empty string"))?);
            }
            "authenticate" => {
                layer.authenticate =
                    Some(string(value).ok_or_else(|| fail(key, "must be a non-empty string"))?);
            }
            "ext" => {
                layer.ext = strings(value)
                    .ok_or_else(|| fail(key, "must be an array of paths"))?
                    .into_iter()
                    .map(|path| {
                        let path = PathBuf::from(path);
                        if path.is_absolute() {
                            path
                        } else {
                            base.join(path)
                        }
                    })
                    .collect();
            }
            _ => {
                return Err(fail(
                    key,
                    &format!(
                        "is not a known key (expected one of {})",
                        SETTING_KEYS.join(", ")
                    ),
                ));
            }
        }
    }
    Ok(layer)
}

fn strings(value: &toml::Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn string(value: &toml::Value) -> Option<String> {
    value.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

fn seconds(value: &toml::Value, min: i64, max: i64) -> Option<Duration> {
    let seconds = value.as_integer()?;
    (min..=max)
        .contains(&seconds)
        .then(|| Duration::from_secs(seconds as u64))
}

fn json_table(value: &toml::Value) -> Option<Map<String, Value>> {
    match serde_json::to_value(value.as_table()?).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// The config directory: `QMACP_CONFIG_DIR` when set, else `<user config dir>/qmacp`.
pub fn config_dir() -> Option<PathBuf> {
    match std::env::var_os("QMACP_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => dirs::config_dir().map(|dir| dir.join("qmacp")),
    }
}

/// Load the config file for one invocation.
///
/// `--no-config` skips it. `--config PATH` must exist. Otherwise `<config dir>/config.toml` is
/// read when it exists.
pub fn load(explicit: Option<&Path>, no_config: bool) -> Result<Option<ConfigFile>, CliError> {
    if no_config {
        return Ok(None);
    }
    if let Some(path) = explicit {
        if !path.exists() {
            return Err(CliError::Usage(format!(
                "--config {}: no such file",
                path.display()
            )));
        }
        return ConfigFile::load(path).map(Some);
    }
    let Some(dir) = config_dir() else {
        return Ok(None);
    };
    let path = dir.join(FILE_NAME);
    if path.exists() {
        ConfigFile::load(&path).map(Some)
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<ConfigFile, CliError> {
        ConfigFile::parse(text, Path::new("/cfg/config.toml"))
    }

    fn rejected(text: &str, key: &str) {
        let error = parse(text).expect_err(text).to_string();
        assert!(error.contains("/cfg/config.toml"), "{error}");
        assert!(error.contains(key), "{key}: {error}");
    }

    #[test]
    fn minimal_file_has_empty_defaults() {
        let config = parse("version = 1\n").unwrap();
        assert_eq!(config.default_agent, None);
        assert_eq!(config.defaults, SettingsLayer::default());
        assert!(config.agents.is_empty());
    }

    #[test]
    fn top_level_keys_default_accept_and_reject() {
        rejected("", "version");
        rejected("version = 2\n", "version");
        rejected("version = \"1\"\n", "version");
        rejected("version = 1\ncolour = \"red\"\n", "colour");
        rejected("version = 1\ndefault_agent = 3\n", "default_agent");
        rejected("version = 1\ndefault_agent = \"lab\"\n", "default_agent");
        rejected("version = 1\ndefaults = 3\n", "defaults");
        rejected("version = 1\nagent = 3\n", "agent");
        let config =
            parse("version = 1\ndefault_agent = \"lab\"\n[agent.lab]\naddress = \"127.0.0.1\"\n")
                .unwrap();
        assert_eq!(config.default_agent.as_deref(), Some("lab"));
        assert_eq!(config.agent("lab").unwrap().address, "127.0.0.1");
        assert!(
            config
                .agent("nope")
                .unwrap_err()
                .to_string()
                .contains("nope")
        );
    }

    #[test]
    fn agent_entries_need_a_valid_name_and_address() {
        rejected("version = 1\n[agent.lab]\nname = 1\n", "agent.lab.address");
        rejected(
            "version = 1\n[agent.lab]\naddress = 3\n",
            "agent.lab.address",
        );
        rejected(
            "version = 1\n[agent.lab]\naddress = \"\"\n",
            "agent.lab.address",
        );
        rejected(
            "version = 1\n[agent.lab]\naddress = \"@other\"\n",
            "agent.lab.address",
        );
        rejected(
            "version = 1\n[agent.\"a b\"]\naddress = \"x\"\n",
            "agent.a b",
        );
        let long = "x".repeat(65);
        rejected(
            &format!("version = 1\n[agent.{long}]\naddress = \"x\"\n"),
            "agent.",
        );
        assert!(parse("version = 1\n[agent.\"a.b_c-1\"]\naddress = \"stdio:x\"\n").is_ok());
    }

    #[test]
    fn stdio_agent_entry_rejects_websocket_settings() {
        rejected(
            "version = 1\n[agent.lab]\naddress = \"stdio:x\"\nheaders = [\"X-A: b\"]\n",
            "agent.lab.headers",
        );
        rejected(
            "version = 1\n[agent.lab]\naddress = \"stdio:x\"\ncacert = \"ca.pem\"\n",
            "agent.lab.cacert",
        );
        // Shared defaults stay usable with a stdio agent.
        assert!(
            parse(
                "version = 1\n[defaults]\nheaders = [\"X-A: b\"]\ncacert = \"ca.pem\"\n\
                 [agent.lab]\naddress = \"stdio:x\"\n"
            )
            .is_ok()
        );
    }

    #[test]
    fn setting_keys_default_accept_and_reject() {
        for (table, key, bad) in [
            ("defaults", "headers", "headers = [1]"),
            ("defaults", "headers", "headers = \"X: y\""),
            ("defaults", "cacert", "cacert = 3"),
            ("defaults", "permission", "permission = \"maybe\""),
            (
                "defaults",
                "request_timeout_secs",
                "request_timeout_secs = 0",
            ),
            (
                "defaults",
                "request_timeout_secs",
                "request_timeout_secs = 86401",
            ),
            (
                "defaults",
                "connect_timeout_secs",
                "connect_timeout_secs = 301",
            ),
            ("defaults", "meta", "meta = 3"),
            ("defaults", "advertise", "advertise = [1]"),
            ("defaults", "client_name", "client_name = \"\""),
            ("defaults", "client_version", "client_version = 3"),
            ("defaults", "authenticate", "authenticate = 3"),
            ("defaults", "ext", "ext = [3]"),
            ("defaults", "colour", "colour = \"red\""),
        ] {
            let text = format!("version = 1\n[{table}]\n{bad}\n");
            rejected(&text, &format!("{table}.{key}"));
        }
        let config = parse(
            "version = 1\n[defaults]\nheaders = [\"X-A: b\"]\ncacert = \"ca.pem\"\n\
             permission = \"ask\"\nrequest_timeout_secs = 2\nconnect_timeout_secs = 300\n\
             client_name = \"n\"\nclient_version = \"1\"\nauthenticate = \"key\"\n\
             ext = [\"ws.toml\", \"/abs/x.toml\"]\n\
             [defaults.meta]\nk = 1\n[defaults.advertise]\n\"com.example/w\" = true\n",
        )
        .unwrap();
        let d = &config.defaults;
        assert_eq!(d.headers, ["X-A: b"]);
        assert_eq!(d.cacert, Some(PathBuf::from("ca.pem")));
        assert_eq!(d.permission, Some(PermissionName::Ask));
        assert_eq!(d.request_timeout, Some(Duration::from_secs(2)));
        assert_eq!(d.connect_timeout, Some(Duration::from_secs(300)));
        assert_eq!(d.meta["k"], 1);
        assert_eq!(d.advertise["com.example/w"], true);
        assert_eq!(d.client_name.as_deref(), Some("n"));
        assert_eq!(d.authenticate.as_deref(), Some("key"));
        // Relative manifest paths resolve against the file's directory.
        assert_eq!(
            d.ext,
            [PathBuf::from("/cfg/ws.toml"), PathBuf::from("/abs/x.toml")]
        );
    }

    #[test]
    fn higher_layers_win_per_setting_and_merge_maps_and_headers() {
        let defaults = parse(
            "version = 1\n[defaults]\nclient_name = \"a\"\nheaders = [\"X-Team: a\"]\n\
             request_timeout_secs = 5\n[defaults.advertise]\nx = 1\ny = 1\n",
        )
        .unwrap()
        .defaults;
        let agent = parse(
            "version = 1\n[agent.lab]\naddress = \"x\"\nclient_name = \"b\"\n\
             headers = [\"X-Env: dev\"]\n[agent.lab.advertise]\ny = 2\n",
        )
        .unwrap()
        .agents["lab"]
            .settings
            .clone();
        let merged = agent.over(&defaults);
        assert_eq!(merged.client_name.as_deref(), Some("b"));
        assert_eq!(merged.request_timeout, Some(Duration::from_secs(5)));
        assert_eq!(merged.headers, ["X-Team: a", "X-Env: dev"]);
        assert_eq!(merged.advertise["x"], 1);
        assert_eq!(merged.advertise["y"], 2);
    }

    #[test]
    fn config_dir_prefers_the_environment_variable() {
        // Not set here: the function only has to return a directory ending in qmacp, or the
        // variable's value; the variable itself is exercised by the binary tests.
        if std::env::var_os("QMACP_CONFIG_DIR").is_none()
            && let Some(dir) = config_dir()
        {
            assert!(dir.ends_with("qmacp"));
        }
    }

    #[test]
    fn explicit_missing_path_is_an_error_and_no_config_skips() {
        let missing = Path::new("/nonexistent/qmacp/missing.toml");
        let error = load(Some(missing), false).unwrap_err().to_string();
        assert!(error.contains("missing.toml"), "{error}");
        assert_eq!(load(Some(missing), true).unwrap(), None);
    }
}
