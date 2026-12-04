//! `qmacp ext`: the runtime command tree built from manifests (D11), its execution, and
//! `ext list` / `ext describe` (D12).

use std::collections::BTreeMap;

use clap::{Arg, ArgAction, Command as ClapCommand};
use serde_json::{Map, Value, json};

use qmacp::client::AcpClient;
use qmacp::error::{CliError, ExitCode};
use qmacp::manifest::{self, ArgType, Command, Kind, Manifest, Requires};
use qmacp::output;

/// A parsed `ext` invocation. Everything that can be checked without a connection has been.
#[derive(Clone, Debug)]
pub enum Parsed {
    /// Help text for some level of the tree; printed, exit 0.
    Help(String),
    List {
        offline: bool,
    },
    Describe {
        namespace: String,
        words: Vec<String>,
    },
    Run {
        force: bool,
        namespace: String,
        /// Index into the namespace's `commands`.
        command: usize,
        values: Map<String, Value>,
    },
}

/// The clap `Str` type needs `'static` names here; the process parses one command line.
fn leak(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

#[derive(Default)]
struct Node {
    children: BTreeMap<String, Node>,
    leaf: Option<usize>,
}

fn arg_spec(arg: &manifest::Arg) -> Arg {
    let mut spec = Arg::new(leak(&arg.name)).help(leak(&arg.help));
    if arg.positional {
        spec = spec.required(arg.required && arg.default.is_none());
    } else {
        spec = spec
            .long(leak(&arg.name.replace('_', "-")))
            .required(arg.required && arg.default.is_none());
    }
    spec = match arg.ty {
        ArgType::String => spec.value_parser(clap::value_parser!(String)),
        ArgType::Integer => spec
            .value_parser(clap::value_parser!(i64))
            .allow_negative_numbers(true),
        ArgType::Number => spec
            .value_parser(clap::value_parser!(f64))
            .allow_negative_numbers(true),
        ArgType::Boolean => {
            if arg.positional {
                spec.value_parser(clap::value_parser!(bool))
            } else {
                spec.value_parser(clap::value_parser!(bool))
                    .num_args(0..=1)
                    .require_equals(true)
                    .default_missing_value("true")
            }
        }
        ArgType::Json => spec
            .value_parser(clap::value_parser!(String))
            .allow_hyphen_values(true),
    };
    spec.action(ArgAction::Set)
}

fn build_node(name: &str, node: &Node, manifest: &Manifest) -> ClapCommand {
    let mut command = ClapCommand::new(leak(name));
    match node.leaf {
        Some(index) => {
            let leaf = &manifest.commands[index];
            command = command.about(leak(&leaf.about));
            for arg in &leaf.args {
                command = command.arg(arg_spec(arg));
            }
        }
        None => {
            command = command
                .subcommand_required(true)
                .arg_required_else_help(true);
            for (child, node) in &node.children {
                command = command.subcommand(build_node(child, node, manifest));
            }
        }
    }
    command
}

fn tree() -> ClapCommand {
    let registry = manifest::registry();
    let mut root = ClapCommand::new("ext")
        .about("Run a command from an extension manifest, or inspect manifests")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .arg(
            Arg::new("force")
                .long("force")
                .action(ArgAction::SetTrue)
                .help("Skip the command's `requires` gate"),
        )
        .subcommand(
            ClapCommand::new("list")
                .about("List manifest commands, advertised extensions and discovered methods")
                .arg(
                    Arg::new("offline")
                        .long("offline")
                        .action(ArgAction::SetTrue)
                        .help("Print commands and skipped manifests only; do not connect"),
                ),
        )
        .subcommand(
            ClapCommand::new("describe")
                .about("Print one command's definition")
                .arg(
                    Arg::new("words")
                        .num_args(1..)
                        .required(true)
                        .value_name("NAMESPACE NAME…"),
                ),
        );
    for manifest in &registry.manifests {
        let mut top = Node::default();
        for (index, command) in manifest.commands.iter().enumerate() {
            let mut node = &mut top;
            for word in &command.words {
                node = node.children.entry(word.clone()).or_default();
            }
            node.leaf = Some(index);
        }
        let mut namespace = build_node(&manifest.namespace, &top, manifest);
        if !manifest.description.is_empty() {
            namespace = namespace.about(leak(&manifest.description));
        }
        root = root.subcommand(namespace);
    }
    root
}

fn typed_value(
    arg: &manifest::Arg,
    matches: &clap::ArgMatches,
    read_stdin: &dyn Fn() -> Result<String, CliError>,
    stdin_used: &mut bool,
) -> Result<Option<Value>, CliError> {
    let name = arg.name.as_str();
    let value = match arg.ty {
        ArgType::String => matches
            .get_one::<String>(name)
            .map(|text| Value::String(text.clone())),
        ArgType::Integer => matches.get_one::<i64>(name).map(|n| json!(n)),
        ArgType::Number => matches
            .get_one::<f64>(name)
            .and_then(|n| serde_json::Number::from_f64(*n))
            .map(Value::Number),
        ArgType::Boolean => matches.get_one::<bool>(name).map(|b| json!(b)),
        ArgType::Json => match matches.get_one::<String>(name) {
            None => None,
            Some(text) => {
                if text == "-" {
                    if *stdin_used {
                        return Err(CliError::Usage(
                            "only one json argument can be read from stdin".into(),
                        ));
                    }
                    *stdin_used = true;
                }
                Some(
                    crate::raw::parse_params(Some(text), &[], read_stdin)
                        .map_err(|error| CliError::Usage(format!("argument {name}: {error}")))?,
                )
            }
        },
    };
    Ok(value.or_else(|| arg.default.clone()))
}

/// Parse the arguments after `ext`. `read_stdin` serves a json argument given as `-`.
pub fn parse(
    args: &[String],
    read_stdin: &dyn Fn() -> Result<String, CliError>,
) -> Result<Parsed, CliError> {
    let registry = manifest::registry();
    // An unknown namespace is a usage error that names skipped manifests (clap would not).
    if let Some(first) = args.iter().find(|arg| !arg.starts_with('-'))
        && !matches!(first.as_str(), "list" | "describe" | "help")
        && registry.namespace(first).is_none()
    {
        return Err(registry.unknown_namespace(first));
    }
    let mut argv = vec!["ext".to_owned()];
    argv.extend(args.iter().cloned());
    let matches = match tree().try_get_matches_from(argv) {
        Ok(matches) => matches,
        Err(error) => {
            return match error.kind() {
                clap::error::ErrorKind::DisplayHelp
                | clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                    Ok(Parsed::Help(error.to_string()))
                }
                _ => Err(CliError::Usage(error.to_string())),
            };
        }
    };
    let force = matches.get_flag("force");
    let Some((name, sub)) = matches.subcommand() else {
        return Err(CliError::Usage("ext needs a subcommand".into()));
    };
    match name {
        "list" => Ok(Parsed::List {
            offline: sub.get_flag("offline"),
        }),
        "describe" => {
            let mut words: Vec<String> = sub
                .get_many::<String>("words")
                .map(|words| words.cloned().collect())
                .unwrap_or_default();
            let namespace = words.remove(0);
            Ok(Parsed::Describe { namespace, words })
        }
        namespace => {
            let manifest = registry
                .namespace(namespace)
                .ok_or_else(|| registry.unknown_namespace(namespace))?;
            let mut words = Vec::new();
            let mut leaf = sub;
            while let Some((word, next)) = leaf.subcommand() {
                words.push(word.to_owned());
                leaf = next;
            }
            let index = manifest
                .commands
                .iter()
                .position(|command| command.words == words)
                .ok_or_else(|| {
                    CliError::Usage(format!("unknown command `{namespace} {}`", words.join(" ")))
                })?;
            let command = &manifest.commands[index];
            let mut values = Map::new();
            let mut stdin_used = false;
            for arg in &command.args {
                if let Some(value) = typed_value(arg, leaf, read_stdin, &mut stdin_used)? {
                    values.insert(arg.name.clone(), value);
                }
            }
            Ok(Parsed::Run {
                force,
                namespace: namespace.to_owned(),
                command: index,
                values,
            })
        }
    }
}

/// Whether a json argument of this invocation is `-` (stdin).
pub fn reads_stdin(args: &[String]) -> bool {
    let flag = std::cell::Cell::new(false);
    let reader = || {
        flag.set(true);
        Ok("null".to_owned())
    };
    parse(args, &reader).is_ok() && flag.get()
}

/// The namespace an invocation runs a command of, if it runs one.
pub fn namespace_of(parsed: &Parsed) -> Option<&str> {
    match parsed {
        Parsed::Run { namespace, .. } => Some(namespace),
        _ => None,
    }
}

fn command_summary(manifest: &Manifest, command: &Command) -> Value {
    json!({
        "namespace": manifest.namespace,
        "name": command.name(),
        "method": command.method,
        "kind": command.kind.as_str(),
        "source": manifest.source,
    })
}

fn offline_list() -> Map<String, Value> {
    let registry = manifest::registry();
    let commands: Vec<Value> = registry
        .manifests
        .iter()
        .flat_map(|m| m.commands.iter().map(move |c| command_summary(m, c)))
        .collect();
    let skipped: Vec<Value> = registry
        .skipped
        .iter()
        .map(|s| json!({"path": s.path, "reason": s.reason}))
        .collect();
    let mut out = Map::new();
    out.insert("commands".into(), Value::Array(commands));
    out.insert("skipped".into(), Value::Array(skipped));
    out
}

fn describe(namespace: &str, words: &[String]) -> Result<Value, CliError> {
    let registry = manifest::registry();
    let manifest = registry
        .namespace(namespace)
        .ok_or_else(|| registry.unknown_namespace(namespace))?;
    let command = manifest
        .commands
        .iter()
        .find(|command| command.words == words)
        .ok_or_else(|| {
            CliError::Usage(format!("unknown command `{namespace} {}`", words.join(" ")))
        })?;
    let requires = match &command.requires {
        None => Value::Null,
        Some(Requires::Initialize(pointer)) => json!({"initialize": pointer}),
        Some(Requires::Method {
            method,
            pointer,
            contains,
        }) => json!({"method": method, "pointer": pointer, "contains": contains}),
    };
    let args: Vec<Value> = command
        .args
        .iter()
        .map(|arg| {
            json!({
                "name": arg.name,
                "type": arg.ty.as_str(),
                "positional": arg.positional,
                "required": arg.required,
                "default": arg.default,
                "help": arg.help,
                "flag": (!arg.positional).then(|| format!("--{}", arg.name.replace('_', "-"))),
            })
        })
        .collect();
    Ok(json!({
        "namespace": manifest.namespace,
        "name": command.name(),
        "method": command.method,
        "kind": command.kind.as_str(),
        "about": command.about,
        "timeout_secs": command.timeout_secs,
        "unwrap": command.unwrap,
        "args": args,
        "params": command.params,
        "requires": requires,
        "source": manifest.source,
    }))
}

/// Run what needs no connection: `ext describe` and `ext list --offline`. `None` when the
/// invocation needs an agent.
pub fn run_offline(parsed: &Parsed, pretty: bool) -> Option<Result<ExitCode, CliError>> {
    let write = |value: &Value| {
        output::write_json(value, pretty)
            .map(|()| ExitCode::Ok)
            .map_err(CliError::from_output)
    };
    match parsed {
        Parsed::Help(text) => {
            print!("{text}");
            Some(Ok(ExitCode::Ok))
        }
        Parsed::Describe { namespace, words } => {
            Some(describe(namespace, words).and_then(|value| write(&value)))
        }
        Parsed::List { offline: true } => Some(write(&Value::Object(offline_list()))),
        _ => None,
    }
}

/// Every `_meta` key at any depth of `value`.
fn walk_advertised(value: &Value, pointer: &str, out: &mut Vec<Value>) {
    let escape = |key: &str| key.replace('~', "~0").replace('/', "~1");
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let child_pointer = format!("{pointer}/{}", escape(key));
                if key == "_meta"
                    && let Value::Object(meta) = child
                {
                    for (name, entry) in meta {
                        out.push(json!({
                            "key": name,
                            "pointer": format!("{child_pointer}/{}", escape(name)),
                            "value": entry,
                        }));
                    }
                }
                walk_advertised(child, &child_pointer, out);
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                walk_advertised(child, &format!("{pointer}/{index}"), out);
            }
        }
        _ => {}
    }
}

fn names_at(result: &Value, pointer: &str) -> Vec<String> {
    result
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// `ext list` against a connected agent (D12).
pub async fn list_online(client: &AcpClient) -> Result<Value, CliError> {
    let registry = manifest::registry();
    let mut out = offline_list();
    let init = client
        .initialize_raw()
        .await
        .map_err(CliError::from_request)?;
    let mut advertised = Vec::new();
    walk_advertised(&init, "", &mut advertised);
    out.insert("advertised".into(), Value::Array(advertised));
    let strip = |name: &str| name.strip_prefix('_').unwrap_or(name).to_owned();
    let covered: std::collections::BTreeSet<String> = registry
        .manifests
        .iter()
        .flat_map(|m| m.commands.iter().map(|c| strip(&c.method)))
        .collect();
    let mut discovered = Map::new();
    for manifest in &registry.manifests {
        let Some(discovery) = &manifest.discovery else {
            continue;
        };
        let entry = match client.call_raw(&discovery.method, json!({})).await {
            Ok(result) => {
                let methods: Vec<Value> = names_at(&result, &discovery.methods)
                    .into_iter()
                    .map(|name| {
                        let is_covered = covered.contains(&strip(&name));
                        json!({"name": name, "covered": is_covered})
                    })
                    .collect();
                let notifications = discovery
                    .notifications
                    .as_deref()
                    .map(|pointer| names_at(&result, pointer))
                    .unwrap_or_default();
                json!({"method": discovery.method, "methods": methods, "notifications": notifications})
            }
            Err(error) => {
                let error = CliError::from_request(error);
                if error.kind() == "unsupported" {
                    Value::Null
                } else if let Some(rpc_error) = error.rpc_error() {
                    json!({"error": rpc_error})
                } else {
                    return Err(error);
                }
            }
        };
        discovered.insert(manifest.namespace.clone(), entry);
    }
    out.insert("discovered".into(), Value::Object(discovered));
    Ok(Value::Object(out))
}

async fn check_gate(client: &AcpClient, command: &Command) -> Result<(), CliError> {
    let Some(requires) = &command.requires else {
        return Ok(());
    };
    let unsupported = |message: String| CliError::Unsupported {
        message,
        error: None,
    };
    match requires {
        Requires::Initialize(pointer) => {
            let init = client
                .initialize_raw()
                .await
                .map_err(CliError::from_request)?;
            match init.pointer(pointer) {
                None | Some(Value::Null) | Some(Value::Bool(false)) => Err(unsupported(format!(
                    "the agent does not advertise `{pointer}` in its initialize result \
                     (`{}` was not sent; --force skips this check)",
                    command.method
                ))),
                Some(_) => Ok(()),
            }
        }
        Requires::Method {
            method,
            pointer,
            contains,
        } => {
            let result = client
                .call_raw_cached(method)
                .await
                .map_err(CliError::from_request)?;
            if names_at(&result, pointer)
                .iter()
                .any(|name| name == contains)
            {
                Ok(())
            } else {
                Err(unsupported(format!(
                    "{method} does not list `{contains}` at `{pointer}` \
                     (`{}` was not sent; --force skips this check)",
                    command.method
                )))
            }
        }
    }
}

/// Run a parsed invocation against a connected agent.
pub async fn run(client: &AcpClient, parsed: Parsed, pretty: bool) -> Result<ExitCode, CliError> {
    if let Some(result) = run_offline(&parsed, pretty) {
        return result;
    }
    let write = |value: &Value| {
        output::write_json(value, pretty)
            .map(|()| ExitCode::Ok)
            .map_err(CliError::from_output)
    };
    match parsed {
        Parsed::List { .. } => write(&list_online(client).await?),
        Parsed::Run {
            force,
            namespace,
            command,
            values,
        } => {
            let registry = manifest::registry();
            let command = registry
                .namespace(&namespace)
                .and_then(|m| m.commands.get(command))
                .ok_or_else(|| registry.unknown_namespace(&namespace))?;
            if !force {
                check_gate(client, command).await?;
            }
            let params = manifest::build_params(&command.params, &values);
            match command.kind {
                Kind::Notification => {
                    client
                        .notify_raw(&command.method, params)
                        .await
                        .map_err(CliError::from_request)?;
                    write(&json!({
                        "ok": true,
                        "method": command.method,
                        "notificationState": "sent",
                    }))
                }
                Kind::Request => {
                    let timeout = command
                        .timeout_secs
                        .map(std::time::Duration::from_secs)
                        .unwrap_or_else(|| client.request_timeout());
                    let result = client
                        .call_raw_with_timeout(&command.method, params, timeout)
                        .await
                        .map_err(CliError::from_request)?;
                    let shown = match &command.unwrap {
                        None => result.clone(),
                        Some(pointer) => match result.pointer(pointer) {
                            Some(part) => part.clone(),
                            None => {
                                return Err(CliError::Rpc(format!(
                                    "{} returned nothing at `{pointer}`",
                                    command.method
                                ))
                                .with_recovery(json!({"result": result})));
                            }
                        },
                    };
                    write(&shown)
                }
            }
        }
        Parsed::Help(_) | Parsed::Describe { .. } => unreachable!("handled offline"),
    }
}
