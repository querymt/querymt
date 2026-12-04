//! Extension manifests (D11): the model, the validating parser, the loader with its replacement
//! rule, the params template and the process-wide registry the CLI reads.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::error::CliError;
use crate::responder::Entry as ReplyEntry;

/// The embedded QueryMT manifest.
pub const EMBEDDED_QUERYMT: &str = include_str!("../ext/querymt.toml");
/// `source` of the embedded manifest.
pub const EMBEDDED: &str = "embedded";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Request,
    Notification,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Notification => "notification",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgType {
    String,
    Integer,
    Number,
    Boolean,
    Json,
}

impl ArgType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Json => "json",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Arg {
    pub name: String,
    pub ty: ArgType,
    pub positional: bool,
    pub required: bool,
    pub default: Option<Value>,
    pub help: String,
}

/// A gate (`command.requires`).
#[derive(Clone, Debug)]
pub enum Requires {
    /// The value at this pointer in the initialize result must be present and not false or null.
    Initialize(String),
    /// Calling `method` must return an array at `pointer` that contains `contains`.
    Method {
        method: String,
        pointer: String,
        contains: String,
    },
}

#[derive(Clone, Debug)]
pub struct Command {
    pub words: Vec<String>,
    pub method: String,
    pub kind: Kind,
    pub about: String,
    pub timeout_secs: Option<u64>,
    pub unwrap: Option<String>,
    pub args: Vec<Arg>,
    pub params: Value,
    pub requires: Option<Requires>,
}

impl Command {
    pub fn name(&self) -> String {
        self.words.join(" ")
    }
}

#[derive(Clone, Debug)]
pub struct Discovery {
    pub method: String,
    pub methods: String,
    pub notifications: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub namespace: String,
    pub description: String,
    pub source: String,
    pub advertise: Map<String, Value>,
    pub replies: Vec<ReplyEntry>,
    pub discovery: Option<Discovery>,
    pub commands: Vec<Command>,
}

// ---- parsing ----------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    #[allow(dead_code)]
    version: i64,
    namespace: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    advertise: toml::Table,
    #[serde(default, rename = "reply")]
    replies: Vec<RawReply>,
    discovery: Option<RawDiscovery>,
    #[serde(default, rename = "command")]
    commands: Vec<RawCommand>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReply {
    method: String,
    result: Option<toml::Value>,
    error: Option<RawReplyError>,
    exec: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReplyError {
    code: i64,
    message: String,
    data: Option<toml::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDiscovery {
    method: String,
    methods: String,
    notifications: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCommand {
    name: String,
    method: String,
    kind: Option<String>,
    #[serde(default)]
    about: String,
    timeout_secs: Option<i64>,
    unwrap: Option<String>,
    params: Option<toml::Value>,
    requires: Option<RawRequires>,
    #[serde(default, rename = "arg")]
    args: Vec<RawArg>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRequires {
    initialize: Option<String>,
    method: Option<String>,
    pointer: Option<String>,
    contains: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawArg {
    name: String,
    #[serde(rename = "type")]
    ty: Option<String>,
    #[serde(default)]
    positional: bool,
    #[serde(default)]
    required: bool,
    default: Option<toml::Value>,
    #[serde(default)]
    help: String,
}

fn word_ok(word: &str) -> bool {
    let mut chars = word.chars();
    matches!(chars.next(), Some('a'..='z'))
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn ident_ok(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('a'..='z' | '_'))
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn namespace_ok(name: &str) -> bool {
    let mut chars = name.chars();
    (1..=64).contains(&name.len())
        && matches!(chars.next(), Some('a'..='z' | '0'..='9'))
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
}

fn pointer_ok(pointer: &str) -> bool {
    pointer.is_empty() || pointer.starts_with('/')
}

fn to_json(value: &toml::Value) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn type_fits(ty: ArgType, value: &Value) -> bool {
    match ty {
        ArgType::String => value.is_string(),
        ArgType::Integer => value.is_i64() || value.is_u64(),
        ArgType::Number => value.is_number(),
        ArgType::Boolean => value.is_boolean(),
        ArgType::Json => true,
    }
}

/// Names that a string that is exactly `{NAME}` refers to.
fn placeholder(value: &str) -> Option<&str> {
    let inner = value.strip_prefix('{')?.strip_suffix('}')?;
    ident_ok(inner).then_some(inner)
}

fn check_placeholders(template: &Value, args: &[Arg]) -> Result<(), String> {
    match template {
        Value::String(text) => match placeholder(text) {
            Some(name) if !args.iter().any(|arg| arg.name == name) => Err(format!(
                "placeholder `{{{name}}}` names no declared argument"
            )),
            _ => Ok(()),
        },
        Value::Array(items) => items
            .iter()
            .try_for_each(|item| check_placeholders(item, args)),
        Value::Object(map) => map
            .values()
            .try_for_each(|item| check_placeholders(item, args)),
        _ => Ok(()),
    }
}

impl Manifest {
    /// Parse and validate manifest text. Errors name `source` and the key.
    pub fn parse(text: &str, source: &str) -> Result<Self, CliError> {
        let fail =
            |key: &str, problem: String| CliError::Usage(format!("{source}: `{key}` {problem}"));
        let table: toml::Table =
            toml::from_str(text).map_err(|error| CliError::Usage(format!("{source}: {error}")))?;
        match table.get("version") {
            Some(toml::Value::Integer(1)) => {}
            Some(toml::Value::Integer(other)) => {
                return Err(fail(
                    "version",
                    format!("is {other}; only version 1 is supported"),
                ));
            }
            Some(_) => return Err(fail("version", "must be an integer".into())),
            None => return Err(fail("version", "is required".into())),
        }
        let raw: RawManifest = table
            .try_into()
            .map_err(|error: toml::de::Error| CliError::Usage(format!("{source}: {error}")))?;
        if !namespace_ok(&raw.namespace)
            || matches!(raw.namespace.as_str(), "list" | "describe" | "help")
        {
            return Err(fail(
                "namespace",
                format!(
                    "`{}` is not valid: 1-64 characters matching [a-z0-9][a-z0-9.-]*, not list, describe or help",
                    raw.namespace
                ),
            ));
        }
        if raw.commands.is_empty() {
            return Err(fail(
                "command",
                "at least one [[command]] is required".into(),
            ));
        }
        let mut commands: Vec<Command> = Vec::new();
        for raw_command in raw.commands {
            let command = parse_command(raw_command, &fail)?;
            if commands.iter().any(|known| known.words == command.words) {
                return Err(fail(
                    "command.name",
                    format!("`{}` is declared twice", command.name()),
                ));
            }
            commands.push(command);
        }
        // A name that is a prefix of another would be both a command and a command group.
        for command in &commands {
            if let Some(other) = commands.iter().find(|other| {
                other.words.len() > command.words.len()
                    && other.words[..command.words.len()] == command.words[..]
            }) {
                return Err(fail(
                    "command.name",
                    format!(
                        "`{}` is also the start of `{}`; command names must not nest",
                        command.name(),
                        other.name()
                    ),
                ));
            }
        }
        let mut advertise = Map::new();
        for (key, value) in &raw.advertise {
            advertise.insert(key.clone(), to_json(value));
        }
        let mut replies = Vec::new();
        for reply in raw.replies {
            let outcomes = usize::from(reply.result.is_some())
                + usize::from(reply.error.is_some())
                + usize::from(reply.exec.is_some());
            if outcomes != 1 {
                return Err(fail(
                    "reply",
                    format!(
                        "`{}` needs exactly one of result, error or exec (found {outcomes})",
                        reply.method
                    ),
                ));
            }
            let entry = if let Some(result) = reply.result {
                ReplyEntry::result(&reply.method, to_json(&result))
            } else if let Some(error) = reply.error {
                ReplyEntry::error(
                    &reply.method,
                    error.code,
                    error.message,
                    error.data.map(|d| to_json(&d)),
                )
            } else {
                ReplyEntry::exec(&reply.method, reply.exec.as_deref().unwrap_or_default())
            }
            .map_err(|error| fail("reply", error))?;
            replies.push(entry);
        }
        let discovery = match raw.discovery {
            None => None,
            Some(discovery) => {
                if discovery.method.is_empty() {
                    return Err(fail("discovery.method", "must not be empty".into()));
                }
                for (key, pointer) in [
                    ("discovery.methods", Some(&discovery.methods)),
                    ("discovery.notifications", discovery.notifications.as_ref()),
                ] {
                    if let Some(pointer) = pointer
                        && !pointer_ok(pointer)
                    {
                        return Err(fail(key, "must be a JSON pointer".into()));
                    }
                }
                Some(Discovery {
                    method: discovery.method,
                    methods: discovery.methods,
                    notifications: discovery.notifications,
                })
            }
        };
        Ok(Self {
            namespace: raw.namespace,
            description: raw.description,
            source: source.to_owned(),
            advertise,
            replies,
            discovery,
            commands,
        })
    }
}

fn parse_command(
    raw: RawCommand,
    fail: &dyn Fn(&str, String) -> CliError,
) -> Result<Command, CliError> {
    let words: Vec<String> = raw.name.split(' ').map(str::to_owned).collect();
    if words.iter().any(|word| !word_ok(word)) {
        return Err(fail(
            "command.name",
            format!(
                "`{}` must be space-separated words matching [a-z][a-z0-9-]*",
                raw.name
            ),
        ));
    }
    if raw.method.is_empty() {
        return Err(fail("command.method", "must not be empty".into()));
    }
    let kind = match raw.kind.as_deref() {
        None | Some("request") => Kind::Request,
        Some("notification") => Kind::Notification,
        Some(other) => {
            return Err(fail(
                "command.kind",
                format!("`{other}` is not request or notification"),
            ));
        }
    };
    if kind == Kind::Notification {
        if raw.unwrap.is_some() {
            return Err(fail(
                "command.unwrap",
                "is not allowed on a notification command".into(),
            ));
        }
        if raw.timeout_secs.is_some() {
            return Err(fail(
                "command.timeout_secs",
                "is not allowed on a notification command".into(),
            ));
        }
    }
    let timeout_secs = match raw.timeout_secs {
        None => None,
        Some(seconds @ 1..=86400) => Some(seconds as u64),
        Some(other) => {
            return Err(fail(
                "command.timeout_secs",
                format!("is {other}; it must be from 1 to 86400"),
            ));
        }
    };
    if let Some(pointer) = &raw.unwrap
        && !pointer_ok(pointer)
    {
        return Err(fail(
            "command.unwrap",
            format!("`{pointer}` is not a JSON pointer"),
        ));
    }
    let mut args: Vec<Arg> = Vec::new();
    for raw_arg in raw.args {
        if !ident_ok(&raw_arg.name) || raw_arg.name == "help" {
            return Err(fail(
                "command.arg.name",
                format!(
                    "`{}` must match [a-z_][a-z0-9_]* and not be help",
                    raw_arg.name
                ),
            ));
        }
        if args.iter().any(|known| known.name == raw_arg.name) {
            return Err(fail(
                "command.arg.name",
                format!("`{}` is declared twice", raw_arg.name),
            ));
        }
        let ty = match raw_arg.ty.as_deref() {
            None | Some("string") => ArgType::String,
            Some("integer") => ArgType::Integer,
            Some("number") => ArgType::Number,
            Some("boolean") => ArgType::Boolean,
            Some("json") => ArgType::Json,
            Some(other) => {
                return Err(fail(
                    "command.arg.type",
                    format!("`{other}` (argument {}) is not a known type", raw_arg.name),
                ));
            }
        };
        let default = raw_arg.default.as_ref().map(to_json);
        if let Some(default) = &default
            && !type_fits(ty, default)
        {
            return Err(fail(
                "command.arg.default",
                format!(
                    "(argument {}) is not a value of type {}",
                    raw_arg.name,
                    ty.as_str()
                ),
            ));
        }
        args.push(Arg {
            name: raw_arg.name,
            ty,
            positional: raw_arg.positional,
            required: raw_arg.required,
            default,
            help: raw_arg.help,
        });
    }
    let mut seen_optional_positional = false;
    for arg in args.iter().filter(|arg| arg.positional) {
        if arg.required && seen_optional_positional {
            return Err(fail(
                "command.arg",
                format!(
                    "required positional `{}` comes after an optional positional",
                    arg.name
                ),
            ));
        }
        seen_optional_positional |= !arg.required;
    }
    let params = raw
        .params
        .as_ref()
        .map(to_json)
        .unwrap_or_else(|| Value::Object(Map::new()));
    check_placeholders(&params, &args).map_err(|problem| fail("command.params", problem))?;
    let requires = match raw.requires {
        None => None,
        Some(requires) => Some(match (requires.initialize, requires.method) {
            (Some(pointer), None) if requires.pointer.is_none() && requires.contains.is_none() => {
                if !pointer_ok(&pointer) {
                    return Err(fail(
                        "command.requires.initialize",
                        "must be a JSON pointer".into(),
                    ));
                }
                Requires::Initialize(pointer)
            }
            (None, Some(method)) => {
                let (Some(pointer), Some(contains)) = (requires.pointer, requires.contains) else {
                    return Err(fail(
                        "command.requires",
                        "`method` needs `pointer` and `contains`".into(),
                    ));
                };
                if !pointer_ok(&pointer) {
                    return Err(fail(
                        "command.requires.pointer",
                        "must be a JSON pointer".into(),
                    ));
                }
                Requires::Method {
                    method,
                    pointer,
                    contains,
                }
            }
            _ => {
                return Err(fail(
                    "command.requires",
                    "needs either `initialize`, or `method` with `pointer` and `contains`".into(),
                ));
            }
        }),
    };
    Ok(Command {
        words,
        method: raw.method,
        kind,
        about: raw.about,
        timeout_secs,
        unwrap: raw.unwrap,
        args,
        params,
        requires,
    })
}

// ---- params template --------------------------------------------------------------------------

/// Build request params from the template and the present argument values. A placeholder whose
/// argument is absent drops its object entry or array element; a template that is one absent
/// placeholder becomes `{}`.
pub fn build_params(template: &Value, values: &Map<String, Value>) -> Value {
    fn walk(value: &Value, values: &Map<String, Value>) -> Option<Value> {
        match value {
            Value::String(text) => match placeholder(text) {
                Some(name) => values.get(name).cloned(),
                None => Some(value.clone()),
            },
            Value::Array(items) => Some(Value::Array(
                items.iter().filter_map(|item| walk(item, values)).collect(),
            )),
            Value::Object(map) => Some(Value::Object(
                map.iter()
                    .filter_map(|(key, item)| walk(item, values).map(|v| (key.clone(), v)))
                    .collect(),
            )),
            _ => Some(value.clone()),
        }
    }
    walk(template, values).unwrap_or_else(|| Value::Object(Map::new()))
}

// ---- loading ----------------------------------------------------------------------------------

/// A manifest that was not loaded.
#[derive(Clone, Debug)]
pub struct Skipped {
    pub path: String,
    pub reason: String,
}

/// Where manifests come from, apart from the embedded one.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    /// `<config dir>/ext/`.
    pub installed: Option<PathBuf>,
    /// The config file's `ext` paths.
    pub config: Vec<PathBuf>,
    /// `QMACP_EXT_PATH` entries.
    pub env: Vec<PathBuf>,
    /// `--ext PATH`: strict.
    pub explicit: Vec<PathBuf>,
    /// `--no-ext`: skip every source except the embedded manifest and `--ext`.
    pub no_ext: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Registry {
    pub manifests: Vec<Manifest>,
    pub skipped: Vec<Skipped>,
    /// Diagnostics for replaced namespaces and skipped files, for stderr.
    pub notes: Vec<String>,
}

impl Registry {
    pub fn namespace(&self, name: &str) -> Option<&Manifest> {
        self.manifests.iter().find(|m| m.namespace == name)
    }

    /// Why a namespace is unknown, naming skipped files.
    pub fn unknown_namespace(&self, name: &str) -> CliError {
        let mut message = format!("unknown extension namespace `{name}`");
        if !self.skipped.is_empty() {
            let files: Vec<_> = self.skipped.iter().map(|s| s.path.as_str()).collect();
            message.push_str(&format!(" (skipped manifests: {})", files.join(", ")));
        }
        CliError::Usage(message)
    }

    fn add(&mut self, manifest: Manifest) {
        if let Some(index) = self
            .manifests
            .iter()
            .position(|known| known.namespace == manifest.namespace)
        {
            self.notes.push(format!(
                "manifest {} replaces namespace `{}` from {}",
                manifest.source, manifest.namespace, self.manifests[index].source
            ));
            self.manifests.remove(index);
        }
        self.manifests.push(manifest);
    }
}

fn toml_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "toml"))
        .collect();
    files.sort();
    Ok(files)
}

fn load_file(path: &Path) -> Result<Manifest, CliError> {
    let label = path.display().to_string();
    let text = std::fs::read_to_string(path)
        .map_err(|error| CliError::Usage(format!("{label}: {error}")))?;
    Manifest::parse(&text, &label)
}

/// Load the embedded manifest and every configured source in order (D11). A manifest named by
/// `--ext` that is missing or invalid is an error; elsewhere it is skipped with a note.
pub fn load(sources: &Sources) -> Result<Registry, CliError> {
    load_with(sources, EMBEDDED_QUERYMT)
}

pub fn load_with(sources: &Sources, embedded: &str) -> Result<Registry, CliError> {
    let mut registry = Registry::default();
    registry.add(Manifest::parse(embedded, EMBEDDED)?);
    let mut tiers: Vec<(bool, Vec<PathBuf>)> = Vec::new();
    if !sources.no_ext {
        tiers.push((false, sources.installed.iter().cloned().collect()));
        tiers.push((false, sources.config.clone()));
        tiers.push((false, sources.env.clone()));
    }
    tiers.push((true, sources.explicit.clone()));
    for (strict, paths) in tiers {
        for path in paths {
            let files = if path.is_dir() {
                match toml_files(&path) {
                    Ok(files) => files,
                    Err(error) => {
                        skip_or_fail(&mut registry, strict, &path, format!("{error}"))?;
                        continue;
                    }
                }
            } else if path.exists() {
                vec![path.clone()]
            } else if strict {
                return Err(CliError::Usage(format!(
                    "--ext {}: no such file or directory",
                    path.display()
                )));
            } else {
                // A configured location that does not exist yet is not an error.
                continue;
            };
            for file in files {
                match load_file(&file) {
                    Ok(manifest) => registry.add(manifest),
                    Err(error) => skip_or_fail(&mut registry, strict, &file, error.to_string())?,
                }
            }
        }
    }
    Ok(registry)
}

fn skip_or_fail(
    registry: &mut Registry,
    strict: bool,
    path: &Path,
    reason: String,
) -> Result<(), CliError> {
    if strict {
        return Err(CliError::Usage(reason));
    }
    registry
        .notes
        .push(format!("skipped manifest {}: {reason}", path.display()));
    registry.skipped.push(Skipped {
        path: path.display().to_string(),
        reason,
    });
    Ok(())
}

// ---- the process-wide registry ----------------------------------------------------------------

static REGISTRY: OnceLock<Registry> = OnceLock::new();

/// Make `registry` the one the command line reads. Set once, early in `main`.
pub fn install(registry: Registry) {
    let _ = REGISTRY.set(registry);
}

/// The installed registry, or an empty one when none was installed.
pub fn registry() -> &'static Registry {
    static EMPTY: OnceLock<Registry> = OnceLock::new();
    REGISTRY
        .get()
        .unwrap_or_else(|| EMPTY.get_or_init(Registry::default))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const GOOD: &str = r#"
version = 1
namespace = "acme"
description = "Acme"
[advertise]
"com.acme/workspace" = true
[discovery]
method = "_acme/capabilities"
methods = "/methods"
[[reply]]
method = "_acme/workspace/query"
result = { buffers = [] }
[[command]]
name = "session pin"
method = "_acme/session/pin"
about = "Pin"
timeout_secs = 10
unwrap = "/data"
params = { session_id = "{session_id}", pinned = true }
[command.requires]
method = "_acme/capabilities"
pointer = "/methods"
contains = "acme/session/pin"
[[command.arg]]
name = "session_id"
positional = true
required = true
help = "id"
[[command.arg]]
name = "limit"
type = "integer"
default = 5
"#;

    fn rejected(text: &str, key: &str) {
        let error = Manifest::parse(text, "m.toml").expect_err(text).to_string();
        assert!(error.contains("m.toml"), "{error}");
        assert!(error.contains(key), "{error}");
    }

    fn with_command(extra: &str) -> String {
        format!(
            "version = 1\nnamespace = \"x\"\n[[command]]\nname = \"a\"\nmethod = \"_x/a\"\n{extra}\n"
        )
    }

    /// Whether a params template has an exact `"{name}"` placeholder somewhere.
    fn template_uses(template: &Value, name: &str) -> bool {
        match template {
            Value::String(text) => placeholder(text) == Some(name),
            Value::Array(items) => items.iter().any(|item| template_uses(item, name)),
            Value::Object(map) => map.values().any(|item| template_uses(item, name)),
            _ => false,
        }
    }

    #[test]
    fn embedded_querymt_manifest_parses() {
        let m = Manifest::parse(EMBEDDED_QUERYMT, EMBEDDED).unwrap();
        assert_eq!(m.namespace, "querymt");
        let discovery = m.discovery.as_ref().expect("declares discovery");
        assert_eq!(discovery.method, "_querymt/capabilities");
        assert_eq!(discovery.methods, "/methods");
        assert!(m.commands.len() >= 40, "{}", m.commands.len());
        for command in &m.commands {
            // Every command is gated on the advertised method list and sent with `_`.
            assert!(
                command.method.starts_with("_querymt/"),
                "{}",
                command.method
            );
            match &command.requires {
                Some(Requires::Method { contains, .. }) => {
                    assert_eq!(format!("_{contains}"), command.method);
                }
                other => panic!("{} is not gated: {other:?}", command.name()),
            }
        }
        for name in [
            "worktree list",
            "schedules create",
            "mesh status",
            "session history",
        ] {
            assert!(m.commands.iter().any(|c| c.name() == name), "{name}");
        }
        // Only the declared complex payloads take one json argument as the whole params; every
        // other command has typed arguments, and each of them is used by the params template.
        const COMPLEX: [&str; 3] = [
            "agents add",
            "session set-delegate-model",
            "schedules create",
        ];
        for command in &m.commands {
            let whole = command.params.as_str().and_then(placeholder);
            let name = command.name();
            if COMPLEX.contains(&name.as_str()) {
                let arg = command
                    .args
                    .iter()
                    .find(|arg| Some(arg.name.as_str()) == whole);
                let arg = arg.unwrap_or_else(|| panic!("{name} has no whole-params json arg"));
                assert!(arg.ty == ArgType::Json && arg.required, "{name}");
                assert_eq!(command.args.len(), 1, "{name}");
                continue;
            }
            assert!(
                whole.is_none(),
                "{name} takes its whole params as one argument"
            );
            assert!(command.params.is_object(), "{name}");
            for arg in &command.args {
                assert!(
                    template_uses(&command.params, &arg.name),
                    "{name}: argument {} is not used",
                    arg.name
                );
            }
        }
        // Commands without a request struct take no arguments.
        for name in [
            "worktree list",
            "mesh status",
            "mesh list-invites",
            "update-plugins",
        ] {
            let command = m.commands.iter().find(|c| c.name() == name).unwrap();
            assert!(command.args.is_empty(), "{name}");
        }
        // Typed commands keep their own implementation.
        for typed in [
            "_querymt/session/setPinned",
            "_querymt/session/steer",
            "_querymt/models",
        ] {
            assert!(m.commands.iter().all(|c| c.method != typed), "{typed}");
        }
    }

    #[test]
    fn a_full_manifest_parses_with_defaults() {
        let m = Manifest::parse(GOOD, "m.toml").unwrap();
        assert_eq!(m.namespace, "acme");
        assert_eq!(m.advertise["com.acme/workspace"], json!(true));
        assert_eq!(m.replies.len(), 1);
        assert_eq!(m.discovery.as_ref().unwrap().methods, "/methods");
        let c = &m.commands[0];
        assert_eq!(c.words, ["session", "pin"]);
        assert_eq!(c.kind, Kind::Request);
        assert_eq!(c.timeout_secs, Some(10));
        assert_eq!(c.args[1].default, Some(json!(5)));
        assert!(matches!(c.requires, Some(Requires::Method { .. })));
        // Defaults of a minimal manifest.
        let minimal = Manifest::parse(&with_command(""), "m.toml").unwrap();
        assert_eq!(minimal.description, "");
        assert!(minimal.advertise.is_empty() && minimal.discovery.is_none());
        assert_eq!(minimal.commands[0].params, json!({}));
        assert_eq!(minimal.commands[0].about, "");
    }

    #[test]
    fn manifest_keys_reject_bad_values() {
        let base = "version = 1\nnamespace = \"x\"\n";
        rejected(
            "version = 2\nnamespace = \"x\"\n[[command]]\nname=\"a\"\nmethod=\"m\"\n",
            "version",
        );
        rejected("namespace = \"x\"\n", "version");
        rejected(
            &format!("{base}colour = 1\n[[command]]\nname=\"a\"\nmethod=\"m\"\n"),
            "colour",
        );
        for bad in ["help", "list", "describe", "-x", "X", "", "a_b"] {
            rejected(
                &format!(
                    "version = 1\nnamespace = \"{bad}\"\n[[command]]\nname=\"a\"\nmethod=\"m\"\n"
                ),
                "namespace",
            );
        }
        rejected(base, "command");
        rejected(&with_command("kind = \"signal\""), "command.kind");
        rejected(&with_command("colour = 1"), "colour");
        rejected(&with_command("timeout_secs = 0"), "command.timeout_secs");
        rejected(
            &with_command("timeout_secs = 86401"),
            "command.timeout_secs",
        );
        rejected(&with_command("unwrap = \"data\""), "command.unwrap");
        rejected(
            &with_command("kind = \"notification\"\nunwrap = \"/data\""),
            "command.unwrap",
        );
        rejected(
            &with_command("kind = \"notification\"\ntimeout_secs = 5"),
            "command.timeout_secs",
        );
        rejected(
            &with_command("params = { a = \"{nope}\" }"),
            "command.params",
        );
        rejected(
            "version = 1\nnamespace = \"x\"\n[[command]]\nname = \"Bad Name\"\nmethod = \"m\"\n",
            "command.name",
        );
        rejected(
            "version = 1\nnamespace = \"x\"\n[[command]]\nname = \"a\"\nmethod = \"\"\n",
            "command.method",
        );
    }

    #[test]
    fn command_names_are_unique_and_do_not_nest() {
        let two = "version = 1\nnamespace = \"x\"\n[[command]]\nname = \"session pin\"\nmethod = \"m\"\n[[command]]\nname = \"session pin\"\nmethod = \"n\"\n";
        rejected(two, "command.name");
        let nested = "version = 1\nnamespace = \"x\"\n[[command]]\nname = \"worktree\"\nmethod = \"m\"\n[[command]]\nname = \"worktree list\"\nmethod = \"n\"\n";
        rejected(nested, "command.name");
    }

    #[test]
    fn arguments_are_validated() {
        let arg = |body: &str| with_command(&format!("[[command.arg]]\n{body}"));
        rejected(&arg("name = \"help\""), "command.arg.name");
        rejected(&arg("name = \"Bad\""), "command.arg.name");
        rejected(&arg("name = \"a\"\ntype = \"date\""), "command.arg.type");
        rejected(
            &arg("name = \"a\"\ntype = \"integer\"\ndefault = \"x\""),
            "command.arg.default",
        );
        rejected(&arg("name = \"a\"\nbogus = 1"), "bogus");
        rejected(
            &with_command("[[command.arg]]\nname = \"a\"\n[[command.arg]]\nname = \"a\""),
            "command.arg.name",
        );
        let order = with_command(
            "[[command.arg]]\nname = \"a\"\npositional = true\n[[command.arg]]\nname = \"b\"\npositional = true\nrequired = true",
        );
        rejected(&order, "`b`");
        // A required positional first, then an optional one, is fine.
        let ok = with_command(
            "[[command.arg]]\nname = \"a\"\npositional = true\nrequired = true\n[[command.arg]]\nname = \"b\"\npositional = true",
        );
        Manifest::parse(&ok, "m.toml").unwrap();
    }

    #[test]
    fn replies_discovery_and_requires_are_validated() {
        let reply = |body: &str| {
            format!(
                "version = 1\nnamespace = \"x\"\n[[reply]]\nmethod = \"_x/q\"\n{body}\n[[command]]\nname = \"a\"\nmethod = \"m\"\n"
            )
        };
        rejected(
            &reply("result = 1\nerror = { code = 1, message = \"m\" }"),
            "reply",
        );
        rejected(&reply(""), "reply");
        rejected(&reply("exec = \"\""), "reply");
        Manifest::parse(&reply("exec = \"cat\""), "m.toml").unwrap();
        Manifest::parse(
            &reply("error = { code = -1, message = \"m\", data = [1] }"),
            "m.toml",
        )
        .unwrap();
        let disc = |body: &str| {
            format!(
                "version = 1\nnamespace = \"x\"\n[discovery]\n{body}\n[[command]]\nname = \"a\"\nmethod = \"m\"\n"
            )
        };
        rejected(
            &disc("method = \"_x/c\"\nmethods = \"methods\""),
            "discovery.methods",
        );
        rejected(&disc("method = \"_x/c\""), "methods");
        let gate = |body: &str| with_command(&format!("[command.requires]\n{body}"));
        rejected(&gate("method = \"m\""), "command.requires");
        rejected(
            &gate("initialize = \"/a\"\nmethod = \"m\""),
            "command.requires",
        );
        rejected(&gate("initialize = \"a\""), "command.requires.initialize");
        Manifest::parse(&gate("initialize = \"/a/b\""), "m.toml").unwrap();
    }

    #[test]
    fn templates_substitute_typed_values_and_drop_absent_ones() {
        let template = json!({"session_id": "{session_id}", "pinned": true, "note": "id-{session_id}", "limit": "{limit}", "ids": ["{first}", "{second}"]});
        let mut values = Map::new();
        values.insert("session_id".into(), json!("s1"));
        values.insert("first".into(), json!("a"));
        assert_eq!(
            build_params(&template, &values),
            json!({"session_id": "s1", "pinned": true, "note": "id-{session_id}", "ids": ["a"]})
        );
        assert_eq!(build_params(&json!("{spec}"), &Map::new()), json!({}));
        let mut values = Map::new();
        values.insert("spec".into(), json!({"cron": "* * * * *"}));
        assert_eq!(
            build_params(&json!("{spec}"), &values),
            json!({"cron": "* * * * *"})
        );
        let mut values = Map::new();
        values.insert("value".into(), Value::Null);
        assert_eq!(
            build_params(&json!({"value": "{value}"}), &values),
            json!({"value": null})
        );
    }

    fn write(dir: &Path, name: &str, namespace: &str, command: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!(
                "version = 1\nnamespace = \"{namespace}\"\n[[command]]\nname = \"{command}\"\nmethod = \"_x/{command}\"\n"
            ),
        )
        .unwrap();
        path
    }

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("qmacp-manifest-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const EMBEDDED_TEST: &str =
        "version = 1\nnamespace = \"querymt\"\n[[command]]\nname = \"emb\"\nmethod = \"_q/emb\"\n";

    #[test]
    fn later_sources_replace_a_namespace_and_notes_name_both() {
        let dir = temp("replace");
        let installed = dir.join("installed");
        std::fs::create_dir_all(&installed).unwrap();
        write(&installed, "acme.toml", "acme", "old");
        let dev = write(&dir, "dev.toml", "acme", "new");
        let registry = load_with(
            &Sources {
                installed: Some(installed.clone()),
                explicit: vec![dev.clone()],
                ..Default::default()
            },
            EMBEDDED_TEST,
        )
        .unwrap();
        let acme = registry.namespace("acme").unwrap();
        assert_eq!(acme.commands[0].name(), "new");
        assert_eq!(registry.manifests.len(), 2);
        let note = registry.notes.join("\n");
        assert!(
            note.contains("dev.toml") && note.contains("acme.toml"),
            "{note}"
        );
    }

    #[test]
    fn embedded_namespace_is_replaceable_and_no_ext_keeps_only_embedded_and_explicit() {
        let dir = temp("noext");
        let installed = dir.join("installed");
        std::fs::create_dir_all(&installed).unwrap();
        write(&installed, "acme.toml", "acme", "a");
        let own = write(&dir, "q.toml", "querymt", "foo");
        let registry = load_with(
            &Sources {
                installed: Some(installed.clone()),
                explicit: vec![own],
                no_ext: true,
                ..Default::default()
            },
            EMBEDDED_TEST,
        )
        .unwrap();
        assert!(registry.namespace("acme").is_none());
        let q = registry.namespace("querymt").unwrap();
        assert_eq!(q.commands.len(), 1);
        assert_eq!(q.commands[0].name(), "foo");
    }

    #[test]
    fn explicit_manifests_are_strict_and_others_are_skipped() {
        let dir = temp("strict");
        let installed = dir.join("installed");
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(installed.join("bad.toml"), "version = 1\ncolour = 1\n").unwrap();
        write(&installed, "good.toml", "good", "a");
        let registry = load_with(
            &Sources {
                installed: Some(installed),
                config: vec![dir.join("missing-ext-dir")],
                ..Default::default()
            },
            EMBEDDED_TEST,
        )
        .unwrap();
        assert!(registry.namespace("good").is_some());
        assert_eq!(registry.skipped.len(), 1);
        assert!(registry.skipped[0].path.ends_with("bad.toml"));
        assert!(registry.skipped[0].reason.contains("colour"));
        assert!(registry.notes[0].contains("bad.toml"));
        let error = load_with(
            &Sources {
                explicit: vec![dir.join("missing.toml")],
                ..Default::default()
            },
            EMBEDDED_TEST,
        )
        .unwrap_err();
        assert!(error.to_string().contains("missing.toml"));
        let error = load_with(
            &Sources {
                explicit: vec![installed_bad(&dir)],
                ..Default::default()
            },
            EMBEDDED_TEST,
        )
        .unwrap_err();
        assert!(error.to_string().contains("colour"));
        assert!(
            registry
                .unknown_namespace("zzz")
                .to_string()
                .contains("bad.toml")
        );
    }

    fn installed_bad(dir: &Path) -> PathBuf {
        dir.join("installed").join("bad.toml")
    }
}
