mod ask;
mod bridge;
mod commands;
mod ext;
mod mesh;
mod models_usage;
mod raw;

use qmacp::{address, client, error, output, policy};

use anyhow::Result;
use clap::Parser;

use crate::address::{AddressInputs, AgentAddress, resolve};
use crate::client::AcpClient;
use crate::commands::Command;
use crate::error::{CliError, ExitCode};
use crate::policy::PermissionPolicy;
use qmacp::options::{ClientOptions, Events};
use qmacp::transport::stdio_child::{self, AgentStderr};

const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("QMACP_GIT_SHA"), ")");

#[derive(Clone, Copy, clap::ValueEnum)]
enum AgentStderrArg {
    /// Copy it to this process's stderr.
    Inherit,
    /// Discard it.
    Null,
}

impl From<AgentStderrArg> for AgentStderr {
    fn from(value: AgentStderrArg) -> Self {
        match value {
            AgentStderrArg::Inherit => Self::Inherit,
            AgentStderrArg::Null => Self::Null,
        }
    }
}

/// `--permission`: the library policies plus `ask`, which only the binary implements.
#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum PermissionArg {
    AllowOnce,
    RejectOnce,
    Cancel,
    /// Ask on the terminal for each request.
    Ask,
}

impl From<qmacp::config::PermissionName> for PermissionArg {
    fn from(value: qmacp::config::PermissionName) -> Self {
        use qmacp::config::PermissionName as Name;
        match value {
            Name::AllowOnce => Self::AllowOnce,
            Name::RejectOnce => Self::RejectOnce,
            Name::Cancel => Self::Cancel,
            Name::Ask => Self::Ask,
        }
    }
}

#[derive(Parser)]
#[command(name = "qmacp")]
#[command(
    about = "JSON CLI for any ACP agent: QueryMT, or any other agent over WebSocket or stdio"
)]
#[command(version = VERSION)]
struct Cli {
    /// Agent address: ws:// or wss:// URL, `stdio:PROGRAM ARGS`, HOST[:PORT][/PATH] shorthand
    /// (ws://, port 3030, path /acp/ws), or @NAME from the config file. Without a flag the
    /// address is QMACP_AGENT, then the config's default_agent, then 127.0.0.1.
    #[arg(short, long, value_name = "ADDR")]
    agent: Option<String>,

    /// WebSocket address only (same forms as --agent).
    #[arg(short, long, value_name = "ADDR")]
    url: Option<String>,

    /// Start `PROGRAM ARGS` as the agent; the same as --agent 'stdio:PROGRAM ARGS'.
    #[arg(long, value_name = "COMMAND")]
    spawn: Option<String>,

    /// Allow plaintext ws:// connections to non-loopback hosts.
    #[arg(long)]
    allow_insecure: bool,

    /// WebSocket connect timeout in seconds (1-300, default 10).
    #[arg(long, value_name = "SECS", value_parser = clap::value_parser!(u64).range(1..=300))]
    connect_timeout: Option<u64>,

    /// Extra WebSocket handshake header, `Name: value`. Repeatable.
    #[arg(short = 'H', long = "header", value_name = "HEADER")]
    headers: Vec<String>,

    /// PEM file with extra root certificates for wss://.
    #[arg(long, value_name = "PATH")]
    cacert: Option<std::path::PathBuf>,

    /// Pretty-print JSON instead of compact JSON / NDJSON.
    #[arg(long)]
    pretty: bool,

    /// How to answer session/request_permission while a prompt is running; `ask` asks on the
    /// terminal. Default: allow-once, or the config file's `permission`.
    #[arg(long, value_enum)]
    permission: Option<PermissionArg>,

    /// `METHOD=JSON|@PATH`: answer inbound requests for METHOD (exact name, or a prefix ending
    /// in `*`) with this result. `"{params:/ptr}"` and `"{id}"` are replaced. Repeatable.
    #[arg(long, value_name = "METHOD=JSON|@PATH")]
    reply: Vec<String>,

    /// `METHOD=CODE[:MESSAGE]`: answer inbound requests for METHOD with this JSON-RPC error.
    #[arg(long, value_name = "METHOD=CODE[:MESSAGE]")]
    reply_error: Vec<String>,

    /// `METHOD=PROGRAM`: run PROGRAM (no shell) per request with `{"method","params"}` on stdin;
    /// its one JSON value on stdout is the result. The agent controls the params.
    #[arg(long, value_name = "METHOD=PROGRAM")]
    reply_exec: Vec<String>,

    /// Seconds a `--reply-exec` program may run, 1-86400 (default 30).
    #[arg(long, value_name = "SECS")]
    reply_timeout: Option<String>,

    /// Read this config file instead of `<config dir>/config.toml`.
    #[arg(long, value_name = "PATH")]
    config: Option<std::path::PathBuf>,

    /// Do not read a config file.
    #[arg(long)]
    no_config: bool,

    /// What to do with a spawned agent's stderr. `--quiet` does not silence it.
    #[arg(long, value_enum, default_value_t = AgentStderrArg::Inherit)]
    agent_stderr: AgentStderrArg,

    /// JSON object (or `@PATH`) deep-merged into the `_meta` of every request and notification
    /// qmacp sends, `initialize` included. qmacp's own `_meta` values win.
    #[arg(long, value_name = "JSON|@PATH")]
    meta: Option<String>,

    /// Seconds to wait for each response, 1-86400 (default 30).
    #[arg(long, value_name = "SECS")]
    request_timeout: Option<String>,

    /// `protocolVersion` to request in `initialize`, 0-65535 (default 1).
    #[arg(long, value_name = "N")]
    protocol_version: Option<String>,

    /// JSON object (or `@PATH`) that replaces the advertised client capabilities.
    #[arg(long, value_name = "JSON|@PATH")]
    client_capabilities: Option<String>,

    /// `KEY=JSON`: set `clientCapabilities._meta[KEY]` in `initialize`. Repeatable.
    #[arg(long, value_name = "KEY=JSON")]
    advertise: Vec<String>,

    /// Override `clientInfo.name`.
    #[arg(long, value_name = "NAME")]
    client_name: Option<String>,

    /// Override `clientInfo.version`.
    #[arg(long, value_name = "VERSION")]
    client_version: Option<String>,

    /// Send ACP `authenticate` with this method id after `initialize`.
    #[arg(long, value_name = "METHOD_ID")]
    authenticate: Option<String>,

    /// Append one NDJSON record per frame sent or received to PATH (`-` is stderr). Never
    /// written to stdout.
    #[arg(long, value_name = "PATH|-")]
    trace: Option<String>,

    /// Also emit every inbound `_`-prefixed notification on the event stream as
    /// `{"type":"extension","method":…,"params":…}` (prompt, follow, exec).
    #[arg(long)]
    extension_events: bool,

    /// Load extension manifests from PATH (a file or a directory of `*.toml`). Repeatable.
    /// A missing or invalid manifest named here is an error.
    #[arg(long, value_name = "PATH")]
    ext: Vec<std::path::PathBuf>,

    /// Skip installed manifests (`<config dir>/ext/`, the config's `ext`, `QMACP_EXT_PATH`).
    /// The embedded manifest and `--ext` still load.
    #[arg(long)]
    no_ext: bool,

    /// Apply the `[advertise]` and `[[reply]]` tables of this manifest namespace to this
    /// command. Repeatable.
    #[arg(long, value_name = "NAMESPACE")]
    use_ext: Vec<String>,

    /// Do not print connection logs to stderr.
    #[arg(long)]
    quiet: bool,

    #[command(subcommand)]
    command: Command,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let pretty = cli.pretty;
    // Stream commands (listen, pipe, proxy, serve) report their errors on stderr.
    let stream_command = matches!(
        cli.command,
        Command::Serve { .. }
            | Command::Listen { .. }
            | Command::Pipe { .. }
            | Command::Proxy { .. }
    );
    if let Command::Serve {
        script,
        listen,
        listen_public,
    } = &cli.command
    {
        let trace = match cli.trace.as_deref().map(open_trace).transpose() {
            Ok(trace) => trace,
            Err(error) => {
                let _ = output::write_error(&error, pretty, output::error_stream(true, &error));
                std::process::exit(error.exit_code().as_i32());
            }
        };
        let status = match bridge::serve(script, listen, *listen_public, cli.quiet, trace).await {
            Ok(status) => status,
            Err(error) => {
                let _ = output::write_error(&error, pretty, output::error_stream(true, &error));
                error.exit_code().as_i32()
            }
        };
        // Exit explicitly: a stdin reader thread may still be blocked in a read.
        std::process::exit(status);
    }
    let status = match run(cli).await {
        Ok(code) => code.as_i32(),
        Err(error) => {
            let stream = output::error_stream(stream_command, &error);
            let _ = output::write_error(&error, pretty, stream);
            error.exit_code().as_i32()
        }
    };
    // Exit explicitly: a blocking read on the terminal (`--permission ask`) or on stdin may
    // still be running, and runtime shutdown would wait for it (D9).
    std::process::exit(status)
}

async fn run(mut cli: Cli) -> Result<ExitCode, CliError> {
    let config = qmacp::config::load(cli.config.as_deref(), cli.no_config)?;
    let env_agent = std::env::var("QMACP_AGENT").ok();
    let resolved = resolve(
        AddressInputs {
            agent: cli.agent.as_deref(),
            url: cli.url.as_deref(),
            spawn: cli.spawn.as_deref(),
            env: env_agent.as_deref(),
            default_agent: config
                .as_ref()
                .and_then(|config| config.default_agent.as_deref()),
        },
        cli.allow_insecure,
    )?;
    let mut saved = config
        .as_ref()
        .map(|config| config.defaults.clone())
        .unwrap_or_default();
    let (address, endpoint) = match resolved.address {
        AgentAddress::Named(name) => {
            let entry = match &config {
                Some(config) => config.agent(&name)?,
                None => return Err(CliError::Usage(format!("unknown agent name {name}"))),
            };
            saved = entry.settings.over(&saved);
            let address = AgentAddress::parse(&entry.address, cli.allow_insecure)?;
            let endpoint = address.label();
            (address, endpoint)
        }
        address => {
            let endpoint = address.label();
            (address, endpoint)
        }
    };
    if matches!(address, AgentAddress::Stdio { .. })
        && (cli.allow_insecure || !cli.headers.is_empty() || cli.cacert.is_some())
    {
        return Err(CliError::Usage(
            "-H, --cacert and --allow-insecure do not apply to a stdio agent".into(),
        ));
    }
    let querymt_hint = resolved.is_default;
    // Manifests: embedded, installed, config, QMACP_EXT_PATH, --ext (D11). They are loaded after
    // the static parse, so `ext` and the flags are ordinary values.
    let registry = qmacp::manifest::load(&qmacp::manifest::Sources {
        installed: qmacp::config::config_dir().map(|dir| dir.join("ext")),
        config: saved.ext.clone(),
        env: std::env::var_os("QMACP_EXT_PATH")
            .map(|paths| std::env::split_paths(&paths).collect())
            .unwrap_or_default(),
        explicit: cli.ext.clone(),
        no_ext: cli.no_ext,
    })?;
    if !cli.quiet {
        for note in &registry.notes {
            eprintln!("{note}");
        }
    }
    qmacp::manifest::install(registry);
    let registry = qmacp::manifest::registry();
    for namespace in &cli.use_ext {
        if registry.namespace(namespace).is_none() {
            return Err(registry.unknown_namespace(namespace));
        }
    }
    commands::preflight(&mut cli.command)?;
    // The commands that need no agent run here, before anything connects.
    if let Command::Ext {
        parsed: Some(parsed),
        ..
    } = &cli.command
        && let Some(result) = ext::run_offline(parsed, cli.pretty)
    {
        return result;
    }
    let mut active: std::collections::BTreeSet<String> = cli.use_ext.iter().cloned().collect();
    active.extend(commands::ext_namespaces(&cli.command)?);
    let stream_events = matches!(
        cli.command,
        Command::Prompt { .. } | Command::Exec { .. } | Command::Follow { .. }
    );
    if !cli.quiet {
        eprintln!("connecting {endpoint}");
    }
    let mesh_watch = matches!(cli.command, Command::Mesh(mesh::MeshCommand::Watch { .. }));
    let (events, event_rx) = if mesh_watch {
        let (event_tx, event_rx) = tokio::sync::mpsc::channel(64);
        (Events::Channel(event_tx), Some(event_rx))
    } else if stream_events {
        (Events::Stdout, None)
    } else {
        (Events::Quiet, None)
    };
    let handshake = HandshakeFlags::parse(&cli)?;
    let trace = cli.trace.as_deref().map(open_trace).transpose()?;
    let flags = qmacp::config::SettingsLayer {
        headers: cli.headers.clone(),
        cacert: cli.cacert.clone(),
        connect_timeout: cli.connect_timeout.map(std::time::Duration::from_secs),
        request_timeout: handshake.request_timeout,
        meta: handshake.meta.clone(),
        advertise: handshake.advertise.clone(),
        client_name: cli.client_name.clone(),
        client_version: cli.client_version.clone(),
        authenticate: cli.authenticate.clone(),
        ..Default::default()
    };
    let settings = flags.over(&saved);
    let permission_choice = cli
        .permission
        .or(settings.permission.map(PermissionArg::from))
        .unwrap_or(PermissionArg::AllowOnce);
    let permission = match permission_choice {
        PermissionArg::AllowOnce | PermissionArg::Ask => PermissionPolicy::AllowOnce,
        PermissionArg::RejectOnce => PermissionPolicy::RejectOnce,
        PermissionArg::Cancel => PermissionPolicy::Cancel,
    };
    let diagnostics = if cli.quiet {
        qmacp::rpc::Diagnostics::Discard
    } else {
        qmacp::rpc::Diagnostics::Stderr
    };
    let reply_flags = qmacp::responder::Flags {
        reply: cli.reply.clone(),
        reply_error: cli.reply_error.clone(),
        reply_exec: cli.reply_exec.clone(),
        reply_timeout: cli.reply_timeout.clone(),
    };
    // Parsed before anything connects: a bad or duplicate responder is a usage error.
    let manifest_replies = active
        .iter()
        .filter_map(|namespace| registry.namespace(namespace))
        .flat_map(|manifest| manifest.replies.iter().cloned())
        .collect();
    let mut responders = qmacp::responder::build(&reply_flags, manifest_replies, diagnostics)?;
    // The terminal is opened before connecting, so a missing one is a usage error with nothing
    // sent. The `ask` responder sits below every scripted reply: an explicit `--reply*` for
    // `session/request_permission` still wins.
    if permission_choice == PermissionArg::Ask {
        responders.push(std::sync::Arc::new(ask::AskResponder::open_terminal()?));
    }
    let mut options = ClientOptions::default()
        .permission(permission)
        .events(events)
        .diagnostics(diagnostics);
    options.responders = responders;
    if matches!(address, AgentAddress::WebSocket { .. }) {
        let mut headers = Vec::new();
        for raw in &settings.headers {
            // A later header with the same name replaces an earlier one.
            let (name, value) =
                qmacp::transport::websocket::parse_header(raw).map_err(CliError::Usage)?;
            headers.retain(|(known, _): &(_, _)| *known != name);
            headers.push((name, value));
        }
        let extra_roots = match &settings.cacert {
            Some(path) => {
                qmacp::transport::websocket::load_cacert(path).map_err(CliError::Usage)?
            }
            None => Vec::new(),
        };
        options = options.headers(headers).extra_roots(extra_roots);
    }
    if let Some(timeout) = settings.connect_timeout {
        options = options.connect_timeout(timeout);
    }
    if let Some(timeout) = settings.request_timeout {
        options = options.request_timeout(timeout);
    }
    // Carried for the tasks that apply them (raw RPC and handshake overrides).
    if !settings.meta.is_empty() {
        options.meta = Some(settings.meta.clone());
    }
    options.advertise = settings.advertise.clone();
    // A manifest's advertisement applies while its namespace is active; a flag with the same
    // key wins.
    for manifest in active.iter().filter_map(|ns| registry.namespace(ns)) {
        for (key, value) in &manifest.advertise {
            options
                .advertise
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
    }
    if settings.client_name.is_some() || settings.client_version.is_some() {
        options.client_info = Some((
            settings
                .client_name
                .clone()
                .unwrap_or_else(|| "qmacp".to_owned()),
            settings
                .client_version
                .clone()
                .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned()),
        ));
    }
    options.authenticate = settings.authenticate.clone();
    options.extension_events = cli.extension_events;
    if let Some(sink) = &trace {
        options.trace = Some(sink.conn("agent", None));
    }
    options.protocol_version = handshake.protocol_version;
    options.client_capabilities = handshake.client_capabilities;
    if matches!(cli.command, Command::Pipe { .. } | Command::Proxy { .. }) {
        let target = bridge::AgentTarget {
            endpoint: endpoint.clone(),
            kind: match address {
                AgentAddress::WebSocket { url, .. } => bridge::TargetKind::WebSocket {
                    url,
                    options: qmacp::transport::websocket::WebSocketOptions {
                        connect_timeout: options.connect_timeout,
                        headers: options.headers.clone(),
                        extra_roots: options.extra_roots.clone(),
                    },
                },
                AgentAddress::Stdio { program, args } => bridge::TargetKind::Stdio {
                    program,
                    args,
                    stderr: cli.agent_stderr.into(),
                },
                AgentAddress::Named(_) => unreachable!("named agents are rejected above"),
            },
            querymt_hint,
            trace: trace.clone(),
        };
        // Installed for every address, as for a client: it also stops the agents that `proxy`
        // starts for its WebSocket clients.
        #[cfg(unix)]
        stop_on_signals(None);
        let result = match cli.command {
            Command::Pipe {
                rpc,
                init,
                linger,
                auto_reply,
            } => {
                let handshake = if init {
                    qmacp::client::handshake_requests(&options)
                        .map_err(|error| CliError::Usage(format!("{error:#}")))?
                } else {
                    Vec::new()
                };
                let config = bridge::PipeConfig {
                    rpc,
                    handshake,
                    meta: options.meta.clone(),
                    linger: std::time::Duration::from_secs(linger),
                    request_timeout: options.request_timeout,
                    auto_reply: auto_reply.then(|| bridge::AutoReply {
                        responders: std::mem::take(&mut options.responders),
                        permission,
                    }),
                    diagnostics,
                };
                bridge::run_pipe(&target, config).await
            }
            Command::Proxy {
                listen,
                listen_public,
            } => {
                bridge::proxy(
                    std::sync::Arc::new(target),
                    &listen,
                    listen_public,
                    cli.quiet,
                    diagnostics,
                    trace,
                )
                .await
            }
            _ => unreachable!("checked above"),
        };
        qmacp::responder::stop_running(std::time::Duration::from_secs(2)).await;
        #[cfg(unix)]
        if SIGNALLED.load(std::sync::atomic::Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        return result.map(|()| ExitCode::Ok);
    }
    let (client, guard) = match address {
        AgentAddress::WebSocket { url, .. } => (
            AcpClient::connect_ws(&url, &endpoint, options)
                .await
                .map_err(|err| CliError::connection_failed(&endpoint, querymt_hint, err))?,
            None,
        ),
        AgentAddress::Stdio { program, args } => {
            let (transport, guard) =
                stdio_child::spawn(&program, &args, cli.agent_stderr.into())
                    .map_err(|error| CliError::Connection(format!("start {endpoint}: {error}")))?;
            (AcpClient::connect_with(transport, options), Some(guard))
        }
        AgentAddress::Named(_) => unreachable!("named agents are rejected above"),
    };
    #[cfg(unix)]
    stop_on_signals(guard.clone());
    let result = run_command(&client, cli.command, cli.pretty, event_rx).await;
    // Dropping the client closes the agent's stdin; then stop the agent.
    drop(client);
    // `--reply-exec` programs the command did not wait for: `std::process::exit` runs no
    // destructor, so stop them here.
    qmacp::responder::stop_running(std::time::Duration::from_secs(2)).await;
    if let Some(guard) = guard {
        guard.finish().await;
    }
    // A signal is being handled: the agent's death may have ended the command first, but this
    // process must end by that signal, which the handler raises once the agent is stopped.
    #[cfg(unix)]
    if SIGNALLED.load(std::sync::atomic::Ordering::SeqCst) {
        std::future::pending::<()>().await;
    }
    result
}

fn open_trace(target: &str) -> Result<std::sync::Arc<qmacp::trace::TraceSink>, CliError> {
    qmacp::trace::TraceSink::open(target)
        .map_err(|error| CliError::Usage(format!("cannot open trace {target}: {error}")))
}

/// The handshake and meta flags, validated before anything connects.
struct HandshakeFlags {
    request_timeout: Option<std::time::Duration>,
    protocol_version: u16,
    meta: serde_json::Map<String, serde_json::Value>,
    client_capabilities: Option<serde_json::Value>,
    advertise: serde_json::Map<String, serde_json::Value>,
}

impl HandshakeFlags {
    fn parse(cli: &Cli) -> Result<Self, CliError> {
        let usage = |message: String| CliError::Usage(message);
        let request_timeout = cli
            .request_timeout
            .as_deref()
            .map(|text| match text.parse::<u64>() {
                Ok(secs) if (1..=86_400).contains(&secs) => {
                    Ok(std::time::Duration::from_secs(secs))
                }
                _ => Err(usage(format!(
                    "--request-timeout must be an integer from 1 to 86400, not `{text}`"
                ))),
            })
            .transpose()?;
        let protocol_version = match cli.protocol_version.as_deref() {
            None => 1,
            Some(text) => text.parse::<u16>().map_err(|_| {
                usage(format!(
                    "--protocol-version must be an integer from 0 to 65535, not `{text}`"
                ))
            })?,
        };
        let object = |flag: &str, text: &str| -> Result<serde_json::Value, CliError> {
            let text = match text.strip_prefix('@') {
                Some(path) => std::fs::read_to_string(path)
                    .map_err(|error| usage(format!("{flag}: cannot read {path}: {error}")))?,
                None => text.to_owned(),
            };
            let value: serde_json::Value = serde_json::from_str(&text)
                .map_err(|error| usage(format!("{flag} is not JSON: {error}")))?;
            if value.is_object() {
                Ok(value)
            } else {
                Err(usage(format!("{flag} must be a JSON object")))
            }
        };
        let meta = match cli.meta.as_deref() {
            Some(text) => match object("--meta", text)? {
                serde_json::Value::Object(map) => map,
                _ => unreachable!("checked to be an object"),
            },
            None => Default::default(),
        };
        let client_capabilities = cli
            .client_capabilities
            .as_deref()
            .map(|text| object("--client-capabilities", text))
            .transpose()?;
        let mut advertise = serde_json::Map::new();
        for entry in &cli.advertise {
            let (key, value) = entry
                .split_once('=')
                .filter(|(key, _)| !key.is_empty())
                .ok_or_else(|| usage(format!("--advertise `{entry}` needs KEY=JSON")))?;
            let value = serde_json::from_str(value).map_err(|error| {
                usage(format!("--advertise `{key}` value is not JSON: {error}"))
            })?;
            advertise.insert(key.to_owned(), value);
        }
        Ok(Self {
            request_timeout,
            protocol_version,
            meta,
            client_capabilities,
            advertise,
        })
    }
}

async fn run_command(
    client: &AcpClient,
    command: Command,
    pretty: bool,
    event_rx: Option<tokio::sync::mpsc::Receiver<serde_json::Value>>,
) -> Result<ExitCode, CliError> {
    if let (Command::Mesh(mesh::MeshCommand::Watch { peer_id, timeout }), Some(event_rx)) =
        (&command, event_rx)
    {
        let result = mesh::watch(
            client,
            event_rx,
            peer_id,
            std::time::Duration::from_secs(*timeout),
        )
        .await?;
        output::write_json(&output::ok(result), pretty).map_err(CliError::from_output)?;
        return Ok(ExitCode::Ok);
    }
    Ok(commands::run(client, command, pretty).await?.exit)
}

/// Set once a termination signal is received and the agent is being stopped.
#[cfg(unix)]
static SIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// On SIGINT, SIGTERM or SIGHUP: stop the spawned agent, if any (no 5 s wait), and the running
/// `--reply-exec` programs, restore the default disposition and raise the same signal, so the
/// parent sees the usual wait status. The child has its own process group, so the terminal's
/// Ctrl-C does not reach it; a signal sent to qmacp's pid alone reaches no reply program.
#[cfg(unix)]
fn stop_on_signals(guard: Option<stdio_child::ChildGuard>) {
    use tokio::signal::unix::{SignalKind, signal};
    let register = |kind| signal(kind).ok();
    let (Some(mut interrupt), Some(mut terminate), Some(mut hangup)) = (
        register(SignalKind::interrupt()),
        register(SignalKind::terminate()),
        register(SignalKind::hangup()),
    ) else {
        return;
    };
    tokio::spawn(async move {
        let raised = tokio::select! {
            _ = interrupt.recv() => libc::SIGINT,
            _ = terminate.recv() => libc::SIGTERM,
            _ = hangup.recv() => libc::SIGHUP,
        };
        SIGNALLED.store(true, std::sync::atomic::Ordering::SeqCst);
        let agent = async {
            if let Some(guard) = guard {
                guard.stop_now().await;
            }
            bridge::stop_agents().await;
        };
        tokio::join!(
            agent,
            qmacp::responder::stop_running(std::time::Duration::from_secs(2))
        );
        // SAFETY: restoring the default disposition and raising the signal we were sent.
        unsafe {
            libc::signal(raised, libc::SIG_DFL);
            libc::raise(raised);
        }
    });
}

#[cfg(test)]
mod docs_tests {
    use super::Cli;
    use clap::Parser;

    const README: &str = include_str!("../README.md");
    const CONNECTING: &str = include_str!("../../../skills/qmacp/connecting.md");

    /// The lines of the `## heading` section of a Markdown document.
    fn section<'a>(doc: &'a str, heading: &str) -> Vec<&'a str> {
        let marker = format!("## {heading}");
        doc.lines()
            .skip_while(|line| line.trim_end() != marker)
            .skip(1)
            .take_while(|line| !line.starts_with("## "))
            .collect()
    }

    /// The text of each fenced code block with the language `lang`.
    fn blocks(lines: &[&str], lang: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut current: Option<String> = None;
        for line in lines {
            match (&mut current, line.trim_start()) {
                (None, fence) if fence == format!("```{lang}") => current = Some(String::new()),
                (Some(_), "```") => found.extend(current.take()),
                (Some(text), _) => {
                    text.push_str(line);
                    text.push('\n');
                }
                _ => {}
            }
        }
        found
    }

    fn documented_commands(lines: &[&str]) -> Vec<String> {
        blocks(lines, "sh")
            .iter()
            .flat_map(|block| block.lines().map(str::to_owned).collect::<Vec<_>>())
            .filter(|line| line.starts_with("qmacp ") && !line.ends_with('\\'))
            .filter(|line| !line.contains("<<") && !line.contains('|'))
            .collect()
    }

    #[test]
    fn connecting_docs_examples_parse() {
        let mut count = 0;
        let readme: Vec<&str> = ["Connecting", "Mock agent"]
            .into_iter()
            .flat_map(|heading| section(README, heading))
            .collect();
        let connecting: Vec<&str> = CONNECTING.lines().collect();
        for (name, lines) in [("README.md", readme), ("connecting.md", connecting)] {
            for line in documented_commands(&lines) {
                let args = qmacp::argv::split(&line).expect("documented quoting");
                Cli::try_parse_from(&args)
                    .unwrap_or_else(|error| panic!("{name}: `{line}` does not parse: {error}"));
                count += 1;
            }
        }
        assert!(count >= 8, "found only {count} documented command lines");
    }

    #[test]
    fn raw_docs_examples_parse() {
        const RAW: &str = include_str!("../../../skills/qmacp/raw.md");
        let mut count = 0;
        for (name, lines) in [
            ("README.md", section(README, "Raw RPC")),
            ("raw.md", RAW.lines().collect()),
        ] {
            for line in documented_commands(&lines) {
                let args = qmacp::argv::split(&line).expect("documented quoting");
                Cli::try_parse_from(&args)
                    .unwrap_or_else(|error| panic!("{name}: `{line}` does not parse: {error}"));
                count += 1;
            }
        }
        assert!(count >= 14, "found only {count} documented command lines");
    }

    #[test]
    fn extensions_doc_example_manifest_loads() {
        const EXTENSIONS: &str = include_str!("../../../skills/qmacp/extensions.md");
        let toml_block = blocks(&EXTENSIONS.lines().collect::<Vec<_>>(), "toml")
            .into_iter()
            .next()
            .expect("a toml example");
        let manifest = qmacp::manifest::Manifest::parse(&toml_block, "extensions.md").unwrap();
        assert_eq!(manifest.namespace, "acme");
        assert_eq!(manifest.commands.len(), 2);
        assert!(manifest.discovery.is_some() && manifest.replies.len() == 1);
        assert!(!manifest.advertise.is_empty());
        let mut count = 0;
        for (name, lines) in [
            ("README.md", section(README, "Extensions")),
            ("extensions.md", EXTENSIONS.lines().collect()),
        ] {
            for line in documented_commands(&lines) {
                let args = qmacp::argv::split(&line).expect("documented quoting");
                Cli::try_parse_from(&args)
                    .unwrap_or_else(|error| panic!("{name}: `{line}` does not parse: {error}"));
                count += 1;
            }
        }
        assert!(count >= 12, "found only {count} documented command lines");
    }

    #[test]
    fn transports_docs_examples_parse() {
        const TRANSPORTS: &str = include_str!("../../../skills/qmacp/transports.md");
        let mut count = 0;
        for (name, lines) in [
            ("README.md", section(README, "Pipe and proxy")),
            ("transports.md", TRANSPORTS.lines().collect()),
        ] {
            for line in documented_commands(&lines) {
                let args = qmacp::argv::split(&line).expect("documented quoting");
                Cli::try_parse_from(&args)
                    .unwrap_or_else(|error| panic!("{name}: `{line}` does not parse: {error}"));
                count += 1;
            }
        }
        assert!(count >= 11, "found only {count} documented command lines");
    }

    #[test]
    fn inbound_docs_examples_parse() {
        const INBOUND: &str = include_str!("../../../skills/qmacp/inbound.md");
        let mut count = 0;
        for (name, lines) in [
            ("README.md", section(README, "Observe and respond")),
            ("inbound.md", INBOUND.lines().collect()),
        ] {
            for line in documented_commands(&lines) {
                let args = qmacp::argv::split(&line).expect("documented quoting");
                Cli::try_parse_from(&args)
                    .unwrap_or_else(|error| panic!("{name}: `{line}` does not parse: {error}"));
                count += 1;
            }
        }
        assert!(count >= 18, "found only {count} documented command lines");
    }

    #[test]
    fn docs_example_config_loads() {
        for (name, lines) in [
            ("README.md", section(README, "Connecting")),
            ("connecting.md", CONNECTING.lines().collect()),
        ] {
            let text = blocks(&lines, "toml")
                .into_iter()
                .next()
                .unwrap_or_else(|| panic!("{name}: no toml example"));
            let config = qmacp::config::ConfigFile::parse(&text, std::path::Path::new("c.toml"))
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(config.default_agent.is_some(), "{name}");
            assert!(!config.agents.is_empty(), "{name}");
        }
    }

    #[test]
    fn docs_example_serve_script_loads() {
        let text = blocks(&section(README, "Mock agent"), "toml")
            .into_iter()
            .next()
            .expect("a script example");
        let script = qmacp::serve::Script::parse(&text, "README.md").expect("the script is valid");
        assert_eq!(script.rules.len(), 3);
    }
}
