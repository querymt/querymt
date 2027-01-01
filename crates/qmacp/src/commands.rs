use std::io::{self, Read};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{Map, Value, json};

use qmacp::client::AcpClient;
use qmacp::error::{CliError, ExitCode};
use qmacp::output;
use qmacp::session::{
    self, Delivery, apply_config, cancel, choose_delivery, close, delivery_name, discard_queued,
    extension_payload, open_session, request_failure, require_observed_phase, runtime,
    stop_reason_name, submit_text,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ResolutionFilter {
    Any,
    Open,
    Resolved,
}

impl ResolutionFilter {
    fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Open => "open",
            Self::Resolved => "resolved",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ArchiveFilter {
    Any,
    Excluded,
    Only,
}

impl ArchiveFilter {
    fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Excluded => "excluded",
            Self::Only => "only",
        }
    }
}

#[derive(Clone, Copy)]
struct SessionFilterOptions {
    resolution: Option<ResolutionFilter>,
    archive: Option<ArchiveFilter>,
    pinned: Option<bool>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Protocol version, agent info, ACP session features, and QueryMT capabilities.
    Caps {
        /// Print the `initialize` result verbatim (no other request is sent).
        #[arg(long)]
        raw: bool,
    },
    /// List QueryMT profiles advertised by the server.
    Profiles,
    /// Discover mesh nodes and manage per-peer sharing.
    #[command(subcommand)]
    Mesh(crate::mesh::MeshCommand),
    /// Act as a scripted mock ACP agent (a fixture for testing ACP clients).
    Serve {
        /// TOML script: `version = 1`, optional `initialize`, and `[[rule]]` tables.
        #[arg(long, value_name = "FILE")]
        script: std::path::PathBuf,
        /// `-` (own stdin and stdout) or ws://HOST:PORT[/PATH].
        #[arg(long, value_name = "ADDR", default_value = "-")]
        listen: String,
        /// Allow a non-loopback `--listen` address.
        #[arg(long)]
        listen_public: bool,
    },
    /// Connect stdin and stdout to the agent: each stdin line that is one JSON object is sent as
    /// is, and each inbound frame is printed as one line. qmacp sends no `initialize` itself.
    Pipe {
        /// Stdin lines are `METHOD [PARAMS]` (PARAMS is inline JSON, default `{}`); qmacp assigns
        /// the ids, counting up from 1. A line that starts with `{` is sent as is.
        #[arg(long)]
        rpc: bool,
        /// Send `initialize` (and `--authenticate`) before reading stdin and print the responses.
        #[arg(long)]
        init: bool,
        /// After stdin ends, wait up to this many seconds for unanswered requests (0: do not
        /// wait). Exit 4 if some are still unanswered.
        #[arg(long, value_name = "SECS", default_value_t = 30)]
        linger: u64,
        /// Answer inbound requests with the permission policy and the responders; without it
        /// they are only printed.
        #[arg(long)]
        auto_reply: bool,
    },
    /// Forward frames verbatim between a client side and the agent; sends and answers nothing.
    Proxy {
        /// `-` (own stdin and stdout) or ws://HOST:PORT[/PATH]; each WebSocket client gets its
        /// own agent connection.
        #[arg(long, value_name = "ADDR", default_value = "-")]
        listen: String,
        /// Allow a non-loopback `--listen` address (the agent is exposed without authentication).
        #[arg(long)]
        listen_public: bool,
    },
    /// List models advertised by the server.
    Models {
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        provider: Option<String>,
        /// Add the usage behind the listed models: provider accounts, a mesh
        /// peer's host account and grant quotas. Sources a server or peer does
        /// not offer are listed in `usageUnavailable`.
        #[arg(long)]
        usage: bool,
    },
    /// Plan, usage limits and credits per provider, as each provider reports them.
    Account {
        /// Only this provider.
        #[arg(long)]
        provider: Option<String>,
        /// Ignore cached answers and ask the providers again.
        #[arg(long)]
        refresh: bool,
    },
    /// Create a session.
    New {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        profile: Option<String>,
        /// Create a child of this session; rejected unless the agent advertises explicit-parent support.
        #[arg(long, value_name = "session-id")]
        parent: Option<String>,
        #[arg(long)]
        mode: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        /// Emit an early creation receipt before configuration (NDJSON).
        #[arg(long)]
        stream: bool,
    },
    /// List sessions with ACP pagination and optional lifecycle or pin filters.
    Sessions {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        cursor: Option<String>,
        /// Follow nextCursor until exhausted or the page cap is reached.
        #[arg(long)]
        all: bool,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long, value_enum)]
        resolution: Option<ResolutionFilter>,
        #[arg(long, value_enum)]
        archive: Option<ArchiveFilter>,
        #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true, action = clap::ArgAction::Set)]
        pinned: Option<bool>,
    },
    /// Search sessions by title/id and optionally filter by phase, lifecycle, or pin.
    Find {
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        phase: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, value_enum)]
        resolution: Option<ResolutionFilter>,
        #[arg(long, value_enum)]
        archive: Option<ArchiveFilter>,
        #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true, action = clap::ArgAction::Set)]
        pinned: Option<bool>,
    },
    /// Read persisted lifecycle state for a session.
    GetLifecycle { session_id: String },
    /// Explicitly patch persisted lifecycle state for a session.
    SetLifecycle {
        session_id: String,
        #[arg(long, action = clap::ArgAction::Set)]
        resolved: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)]
        archived: Option<bool>,
    },
    /// Rename a local session or reset its title to the default.
    SetTitle {
        session_id: String,
        /// New session title.
        #[arg(required_unless_present = "reset")]
        title: Option<String>,
        /// Clear the saved title and use the default.
        #[arg(long, conflicts_with = "title")]
        reset: bool,
    },
    /// Pin a session.
    Pin { session_id: String },
    /// Unpin a session.
    Unpin { session_id: String },
    /// Compact session history from session/load.
    Inspect {
        session_id: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        full: bool,
        #[arg(long)]
        messages: Option<usize>,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        tools: bool,
    },
    /// Current mode/model/profile/effort for a session.
    Status {
        session_id: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// Set session mode (build|plan|review).
    SetMode { session_id: String, mode: String },
    /// Set session model id.
    SetModel { session_id: String, model: String },
    /// Set reasoning effort (auto|low|medium|high|max).
    SetEffort { session_id: String, effort: String },
    /// Send a prompt. `prompt --new TEXT` or `prompt SESSION_ID TEXT`.
    Prompt {
        /// Create a session, then prompt. Remaining args are the prompt text.
        #[arg(long)]
        new: bool,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        profile: Option<String>,
        /// Create a child of this session (only with --new); rejected unless the agent advertises explicit-parent support.
        #[arg(long, value_name = "session-id")]
        parent: Option<String>,
        #[arg(long)]
        mode: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        #[arg(long)]
        timeout: Option<u64>,
        /// How to send text to an existing session.
        #[arg(long, value_enum, default_value_t = Delivery::Auto)]
        delivery: Delivery,
        /// Wait for self-session idle, including queued turns, not child/process completion.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        until_idle: bool,
        /// `SESSION_ID TEXT` or, with --new, just `TEXT`. Use `-` to read stdin.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Current QueryMT runtime state for a session.
    Runtime { session_id: String },
    /// Stream compact session events until self-session idle, not task success.
    Follow {
        session_id: String,
        #[arg(long, default_value_t = 1)]
        interval: u64,
        #[arg(long, default_value_t = 120)]
        timeout: u64,
    },
    /// Poll runtime state until self-session idle or timeout, not child/process completion.
    Watch {
        session_id: String,
        #[arg(long, default_value_t = 1)]
        interval: u64,
        #[arg(long, default_value_t = 120)]
        timeout: u64,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        idle: bool,
    },
    /// Steer an in-flight turn.
    Steer {
        session_id: String,
        #[arg(long)]
        run_id: Option<String>,
        /// Text to submit; use `-` explicitly to read stdin.
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        text: Vec<String>,
    },
    /// Queue input for after the current turn.
    Queue {
        session_id: String,
        /// Text to submit; use `-` explicitly to read stdin.
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        text: Vec<String>,
    },
    /// Remove an input that has not started from the session queue.
    DiscardQueued {
        session_id: String,
        input_id: String,
    },
    /// Run multiple commands on one connection. Lines from stdin or remaining args.
    Exec {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        commands: Vec<String>,
        /// The lines were read from stdin by `preflight`.
        #[arg(skip)]
        from_stdin: bool,
    },
    /// Run a command from an extension manifest, or inspect manifests (`ext list`, `ext
    /// describe NAMESPACE NAME…`). The arguments are parsed against the loaded manifests; use
    /// `ext --help` and `ext NAMESPACE --help`.
    #[command(disable_help_flag = true)]
    Ext {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
        #[arg(skip)]
        parsed: Option<crate::ext::Parsed>,
    },
    /// Print the agent's inbound requests and notifications as NDJSON, verbatim.
    Listen {
        /// Only methods equal to this, or starting with it when it ends in `*`. Repeatable.
        #[arg(long = "method", value_name = "METHOD")]
        method: Vec<String>,
        /// Only frames whose value at a JSON pointer equals this: `POINTER=JSON`. Repeatable.
        #[arg(long = "match", value_name = "POINTER=JSON")]
        match_: Vec<String>,
        /// Exit 0 after this many matching messages.
        #[arg(long)]
        count: Option<u64>,
        /// Stop after this many seconds: exit 4 if `--count` was not reached, else 0.
        #[arg(long, value_name = "SECS")]
        timeout: Option<u64>,
        /// Open this session first (using only the open methods the agent advertises).
        #[arg(long, value_name = "SESSION_ID")]
        attach: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// Send any JSON-RPC request. METHOD is sent exactly as given; the result is printed verbatim.
    ///
    /// PARAMS is inline JSON, `@PATH` (a JSON file) or `-` (stdin); or use `--param KEY=VALUE`
    /// / `--param KEY:=JSON` (`a[b][c]` nests). The default is `{}`.
    Call {
        method: String,
        params: Option<String>,
        /// `KEY=VALUE` (string) or `KEY:=JSON` (typed); repeatable. Instead of PARAMS.
        #[arg(long = "param", value_name = "KEY=VALUE")]
        param: Vec<String>,
    },
    /// Send any JSON-RPC notification (no id). Reports that the frame was flushed, not handled.
    Notify {
        method: String,
        params: Option<String>,
        /// `KEY=VALUE` (string) or `KEY:=JSON` (typed); repeatable. Instead of PARAMS.
        #[arg(long = "param", value_name = "KEY=VALUE")]
        param: Vec<String>,
    },
    /// Send a cancellation request for the current turn; does not confirm termination.
    Cancel { session_id: String },
    /// Close a materialized session.
    Close { session_id: String },
    /// Fork a session at a cursor, or at its end without `--cursor`.
    ///
    /// Cursor ids are opaque: use one announced for SESSION_ID (the `cursor`
    /// events of `follow`, or `cursors` in `inspect`). Only cursors with
    /// `forkable: true` (after a user or agent message) can be forked.
    Fork {
        session_id: String,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
}

impl Command {
    fn reads_stdin(&self) -> bool {
        let text = match self {
            Self::Prompt { new, args, .. } => {
                let start = usize::from(!new);
                args.get(start..).unwrap_or_default()
            }
            Self::Queue { text, .. } | Self::Steer { text, .. } => text.as_slice(),
            Self::Call { params, param, .. } | Self::Notify { params, param, .. } => {
                return crate::raw::params_read_stdin(params.as_deref(), param);
            }
            Self::Ext { args, .. } => return crate::ext::reads_stdin(args),
            Self::Exec { commands, .. } => {
                return commands.is_empty()
                    || commands.iter().any(|line| {
                        parse_exec_line(line).is_ok_and(|command| command.reads_stdin())
                    });
            }
            _ => return false,
        };
        text.is_empty() || (text.len() == 1 && text[0] == "-")
    }
}

/// The namespaces of the `ext` commands in `command`, and of the `ext` lines of an `exec` batch.
/// Known before connecting, they decide which manifests' `[advertise]` and `[[reply]]` apply.
pub fn ext_namespaces(command: &Command) -> Result<Vec<String>, CliError> {
    let mut found = Vec::new();
    match command {
        Command::Ext { args, parsed } => {
            let parsed = match parsed {
                Some(parsed) => parsed.clone(),
                None => crate::ext::parse(args, &|| Ok("null".into()))?,
            };
            found.extend(crate::ext::namespace_of(&parsed).map(str::to_owned));
        }
        Command::Exec { commands, .. } => {
            for line in commands {
                found.extend(ext_namespaces(&parse_exec_line(line)?)?);
            }
        }
        _ => {}
    }
    Ok(found)
}

pub struct CommandOutcome {
    pub exit: ExitCode,
}

/// Checks that need no connection, run before one is made. A `call` or `notify` has its params
/// parsed now (reading a file or stdin) and replaced by their JSON text, so bad input sends
/// nothing.
pub fn preflight(command: &mut Command) -> Result<(), CliError> {
    if let Command::Ext { args, parsed } = command {
        *parsed = Some(crate::ext::parse(args, &crate::raw::read_stdin)?);
    }
    if let Command::Exec {
        commands,
        from_stdin,
    } = command
        && commands.is_empty()
    {
        // Read now, so the namespaces of `ext` lines are known before connecting.
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(CliError::rpc)?;
        *commands = buf
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_string)
            .collect();
        *from_stdin = true;
    }
    if let Command::Call { params, param, .. } | Command::Notify { params, param, .. } = command {
        let value = crate::raw::parse_params(params.as_deref(), param, crate::raw::read_stdin)?;
        *params = Some(value.to_string());
        param.clear();
    }
    Ok(())
}

fn raw_params(params: Option<String>, param: Vec<String>) -> Result<Value, CliError> {
    crate::raw::parse_params(params.as_deref(), &param, crate::raw::read_stdin)
}

pub async fn run(
    client: &AcpClient,
    command: Command,
    pretty: bool,
) -> Result<CommandOutcome, CliError> {
    match command {
        Command::Caps { raw: true } => {
            let result = client
                .initialize_raw()
                .await
                .map_err(CliError::from_request)?;
            output::write_json(&result, pretty).map_err(CliError::from_output)?;
            Ok(CommandOutcome { exit: ExitCode::Ok })
        }
        Command::Caps { raw: false } => write_ok(pretty, caps(client).await?),
        Command::Profiles => write_ok(pretty, profiles(client).await?),
        Command::Mesh(command) => write_ok(pretty, crate::mesh::run(client, command).await?),
        Command::Serve { .. } => Err(CliError::Usage("serve does not connect to an agent".into())),
        Command::Pipe { .. } | Command::Proxy { .. } => Err(CliError::Usage(
            "pipe and proxy run on a raw transport, not on a client".into(),
        )),
        Command::Listen {
            method,
            match_,
            count,
            timeout,
            attach,
            cwd,
        } => {
            let filter = ListenFilter::parse(&method, &match_)?;
            listen(client, filter, count, timeout, attach, cwd).await?;
            Ok(CommandOutcome { exit: ExitCode::Ok })
        }
        Command::Call {
            method,
            params,
            param,
        } => {
            let params = raw_params(params, param)?;
            let result = client
                .call_raw(&method, params)
                .await
                .map_err(CliError::from_request)?;
            output::write_json(&result, pretty).map_err(CliError::from_output)?;
            Ok(CommandOutcome { exit: ExitCode::Ok })
        }
        Command::Notify {
            method,
            params,
            param,
        } => {
            let params = raw_params(params, param)?;
            client
                .notify_raw(&method, params)
                .await
                .map_err(CliError::from_request)?;
            let receipt = json!({"ok": true, "method": method, "notificationState": "sent"});
            output::write_json(&receipt, pretty).map_err(CliError::from_output)?;
            Ok(CommandOutcome { exit: ExitCode::Ok })
        }
        Command::Models {
            refresh,
            query,
            provider,
            usage,
        } => {
            let listed = models(client, refresh, query, provider).await?;
            let listed = if usage {
                crate::models_usage::attach(client, listed).await
            } else {
                listed
            };
            write_ok(pretty, listed)
        }
        Command::Account { provider, refresh } => write_ok(
            pretty,
            session::provider_accounts(client, provider, refresh).await?,
        ),
        Command::New {
            cwd,
            profile,
            parent,
            mode,
            model,
            effort,
            stream,
        } => {
            let initialized = client.initialize().await.map_err(CliError::from_request)?;
            let meta =
                session::new_session_meta(&initialized, profile.as_deref(), parent.as_deref())?;
            write_ok(
                pretty,
                new_session(client, cwd, meta, mode, model, effort, stream).await?,
            )
        }
        Command::Sessions {
            cwd,
            cursor,
            all,
            limit,
            resolution,
            archive,
            pinned,
        } => write_ok(
            pretty,
            sessions(
                client,
                cwd,
                cursor,
                all,
                limit,
                SessionFilterOptions {
                    resolution,
                    archive,
                    pinned,
                },
            )
            .await?,
        ),
        Command::Find {
            cwd,
            query,
            phase,
            limit,
            resolution,
            archive,
            pinned,
        } => write_ok(
            pretty,
            find(
                client,
                cwd,
                query,
                phase,
                limit,
                SessionFilterOptions {
                    resolution,
                    archive,
                    pinned,
                },
            )
            .await?,
        ),
        Command::GetLifecycle { session_id } => {
            write_ok(pretty, get_lifecycle(client, session_id).await?)
        }
        Command::SetLifecycle {
            session_id,
            resolved,
            archived,
        } => write_ok(
            pretty,
            set_lifecycle(client, session_id, resolved, archived).await?,
        ),
        Command::SetTitle {
            session_id, title, ..
        } => write_ok(pretty, set_title(client, session_id, title).await?),
        Command::Pin { session_id } => {
            write_ok(pretty, set_pinned(client, session_id, true).await?)
        }
        Command::Unpin { session_id } => {
            write_ok(pretty, set_pinned(client, session_id, false).await?)
        }
        Command::Inspect {
            session_id,
            cwd,
            full,
            messages,
            tools,
        } => write_ok(
            pretty,
            inspect(client, session_id, cwd, full, messages, tools).await?,
        ),
        Command::Status { session_id, cwd } => {
            write_ok(pretty, status(client, session_id, cwd).await?)
        }
        Command::SetMode { session_id, mode } => {
            write_ok(pretty, set_mode(client, session_id, mode).await?)
        }
        Command::SetModel { session_id, model } => {
            write_ok(pretty, set_model(client, session_id, model).await?)
        }
        Command::SetEffort { session_id, effort } => {
            write_ok(pretty, set_effort(client, session_id, effort).await?)
        }
        Command::Prompt {
            new,
            cwd,
            profile,
            parent,
            mode,
            model,
            effort,
            timeout,
            delivery,
            until_idle,
            args,
        } => {
            prompt(
                client,
                PromptArgs {
                    new,
                    cwd,
                    profile,
                    parent,
                    mode,
                    model,
                    effort,
                    timeout,
                    delivery,
                    until_idle,
                    args,
                    pretty,
                },
            )
            .await
        }
        Command::Runtime { session_id } => write_ok(pretty, runtime(client, session_id).await?),
        Command::Follow {
            session_id,
            interval,
            timeout,
        } => follow(client, session_id, interval, timeout, pretty).await,
        Command::Watch {
            session_id,
            interval,
            timeout,
            idle,
        } => watch(client, session_id, interval, timeout, idle, pretty).await,
        Command::Steer {
            session_id,
            run_id,
            text,
        } => write_submission_ok(
            submit_input(client, "querymt/session/steer", session_id, run_id, text).await?,
            |value| output::write_json(value, pretty),
        ),
        Command::Queue { session_id, text } => write_submission_ok(
            submit_input(client, "querymt/session/queue", session_id, None, text).await?,
            |value| output::write_json(value, pretty),
        ),
        Command::DiscardQueued {
            session_id,
            input_id,
        } => write_ok(pretty, discard_queued(client, session_id, input_id).await?),
        Command::Exec {
            commands,
            from_stdin,
        } => exec(client, commands, from_stdin, pretty).await,
        Command::Ext { args, parsed } => {
            let parsed = match parsed {
                Some(parsed) => parsed,
                None => crate::ext::parse(&args, &crate::raw::read_stdin)?,
            };
            let exit = crate::ext::run(client, parsed, pretty).await?;
            Ok(CommandOutcome { exit })
        }
        Command::Cancel { session_id } => write_ok(pretty, cancel(client, session_id).await?),
        Command::Close { session_id } => write_ok(pretty, close(client, session_id).await?),
        Command::Fork {
            session_id,
            cursor,
            cwd,
        } => write_ok(pretty, fork(client, session_id, cursor, cwd).await?),
    }
}

async fn fork(
    client: &AcpClient,
    session_id: String,
    cursor: Option<String>,
    cwd: Option<PathBuf>,
) -> Result<Value, CliError> {
    let cwd = session::resolve_cwd(cwd).map_err(CliError::rpc)?;
    client.initialize().await.map_err(CliError::from_request)?;
    // The agent decides whether the cursor is valid; its error (for example
    // `-32602`) is reported with its code and exits as an RPC error.
    let forked = client
        .fork_session(session_id.clone(), cwd, cursor.clone())
        .await
        .map_err(CliError::from_request)?;
    Ok(json!({
        "sessionId": forked.session_id.to_string(),
        "forkedFrom": session_id,
        "cursorId": cursor,
    }))
}

fn write_ok(pretty: bool, value: Value) -> Result<CommandOutcome, CliError> {
    output::write_json(&output::ok(value), pretty).map_err(CliError::from_output)?;
    Ok(CommandOutcome { exit: ExitCode::Ok })
}

fn write_submission_ok(
    value: Value,
    write: impl FnOnce(&Value) -> Result<()>,
) -> Result<CommandOutcome, CliError> {
    let recovery = json!({
        "sessionId": value["sessionId"],
        "clientInputId": value["clientInputId"],
        "deliveryState": "accepted",
        "stage": "submit",
        "receipt": value,
    });
    write(&output::ok(value))
        .map_err(|error| CliError::from_output(error).with_recovery(recovery))?;
    Ok(CommandOutcome { exit: ExitCode::Ok })
}

async fn caps(client: &AcpClient) -> Result<Value, CliError> {
    let initialized = client.initialize().await.map_err(CliError::from_request)?;
    let mut querymt_error = None;
    let querymt = match client.extension("querymt/capabilities", json!({})).await {
        Ok(value) => extension_payload(&value),
        Err(error) => match qmacp::rpc::peer_error(&error) {
            // The agent does not implement the extension: not an error.
            Some(rpc_error) if rpc_error.get("code").and_then(Value::as_i64) == Some(-32601) => {
                Value::Null
            }
            Some(rpc_error) => {
                querymt_error = Some(rpc_error);
                Value::Null
            }
            // A lost connection or a deadline is a failure of the command.
            None => return Err(CliError::from_request(error)),
        },
    };
    let agent = initialized.agent_info.as_ref();
    let session = &initialized.agent_capabilities.session_capabilities;
    let mut result = json!({
        "protocolVersion": initialized.protocol_version,
        "agent": {
            "name": agent.map(|info| info.name.clone()),
            "title": agent.and_then(|info| info.title.clone()),
            "version": agent.map(|info| info.version.clone()),
        },
        "authMethods": initialized.auth_methods.iter().map(|method| method.id().to_string()).collect::<Vec<_>>(),
        "acp": {
            "loadSession": initialized.agent_capabilities.load_session,
            "list": session.list.is_some(),
            "resume": session.resume.is_some(),
            "close": session.close.is_some(),
            "delete": session.delete.is_some(),
        },
        "querymt": querymt,
    });
    if let Some(error) = querymt_error {
        result["querymtError"] = error;
    }
    Ok(result)
}

/// The `--method` and `--match` filters of `listen`.
struct ListenFilter {
    methods: Vec<qmacp::rules::Pattern>,
    matches: Map<String, Value>,
}

impl ListenFilter {
    fn parse(methods: &[String], matches: &[String]) -> Result<Self, CliError> {
        let methods = methods
            .iter()
            .map(|method| {
                qmacp::rules::Pattern::parse(method)
                    .map_err(|error| CliError::Usage(format!("--method `{method}`: {error}")))
            })
            .collect::<Result<_, _>>()?;
        let mut table = Map::new();
        for entry in matches {
            let (pointer, value) = entry
                .split_once('=')
                .filter(|(pointer, _)| pointer.is_empty() || pointer.starts_with('/'))
                .ok_or_else(|| {
                    CliError::Usage(format!("--match `{entry}` needs POINTER=JSON (RFC 6901)"))
                })?;
            let value = serde_json::from_str(value).map_err(|error| {
                CliError::Usage(format!("--match `{pointer}` value is not JSON: {error}"))
            })?;
            if table.insert(pointer.to_owned(), value).is_some() {
                return Err(CliError::Usage(format!("--match `{pointer}` given twice")));
            }
        }
        Ok(Self {
            methods,
            matches: table,
        })
    }

    fn fits(&self, frame: &Value) -> bool {
        let method = frame
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        (self.methods.is_empty() || self.methods.iter().any(|pattern| pattern.matches(method)))
            && qmacp::rules::match_fits(&self.matches, frame)
    }
}

/// Print matching inbound frames until the count, the timeout or the end of the connection.
async fn listen(
    client: &AcpClient,
    filter: ListenFilter,
    count: Option<u64>,
    timeout: Option<u64>,
    attach: Option<String>,
    cwd: Option<PathBuf>,
) -> Result<(), CliError> {
    // Subscribed before `initialize`, so early frames are not lost.
    let mut frames = client.subscribe();
    // `--timeout` bounds the whole command, setup included.
    let deadline = timeout.map(|secs| tokio::time::Instant::now() + Duration::from_secs(secs));
    let setup = async {
        client.initialize().await.map_err(CliError::from_request)?;
        if let Some(session_id) = attach {
            let cwd = session::existing_session_cwd(cwd).map_err(CliError::rpc)?;
            open_session(client, session_id, cwd).await?;
        }
        Ok::<_, CliError>(())
    };
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, setup)
            .await
            .map_err(|_| {
                CliError::Timeout(format!(
                    "timed out after {}s before listening started (initialize or --attach)",
                    timeout.unwrap_or_default(),
                ))
            })??,
        None => setup.await?,
    }
    let mut printed = 0u64;
    if count == Some(0) {
        return Ok(());
    }
    loop {
        let frame = tokio::select! {
            frame = frames.recv() => frame,
            () = async {
                match deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                return match count {
                    Some(count) => Err(CliError::Timeout(format!(
                        "timed out after {}s with {printed} of {count} messages",
                        timeout.unwrap_or_default(),
                    ))),
                    None => Ok(()),
                };
            }
            () = client.wait_output_closed() => return Err(CliError::OutputClosed),
        };
        let Some(frame) = frame else {
            // The connection ended after everything it sent was printed.
            let Some((error, clean)) = client.connection_end() else {
                return Ok(());
            };
            return match (clean, count) {
                (true, None) => Ok(()),
                (true, Some(count)) => Err(CliError::Connection(format!(
                    "the agent closed the connection after {printed} of {count} messages"
                ))),
                (false, _) => Err(CliError::from_request(anyhow::Error::new(error))),
            };
        };
        if !filter.fits(&frame) {
            continue;
        }
        output::write_event(&*frame).map_err(CliError::from_output)?;
        printed += 1;
        if Some(printed) == count {
            // The agent still gets its answer to a request that was just printed. The count is
            // reached either way: a flush fails only when the connection is already gone.
            let _ = client.flush().await;
            return Ok(());
        }
    }
}

async fn profiles(client: &AcpClient) -> Result<Value, CliError> {
    client.initialize().await.map_err(CliError::from_request)?;
    let response = client
        .extension("querymt/profiles", json!({}))
        .await
        .map_err(CliError::from_request)?;
    Ok(extension_payload(&response))
}

async fn models(
    client: &AcpClient,
    refresh: bool,
    query: Option<String>,
    provider: Option<String>,
) -> Result<Value, CliError> {
    client.initialize().await.map_err(CliError::from_request)?;
    let (method, params) = if refresh {
        (
            "querymt/refreshModels",
            json!({ "wait_for_completion": true }),
        )
    } else {
        ("querymt/models", json!({}))
    };
    let response = client
        .extension(method, params)
        .await
        .map_err(CliError::from_request)?;
    Ok(session::filter_models(
        extension_payload(&response),
        query.as_deref(),
        provider.as_deref(),
    ))
}

async fn new_session(
    client: &AcpClient,
    cwd: Option<PathBuf>,
    meta: Option<Map<String, Value>>,
    mode: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    stream: bool,
) -> Result<Value, CliError> {
    let cwd = session::resolve_cwd(cwd).map_err(CliError::rpc)?;
    let (created, _) = client
        .new_session_with_meta(cwd.clone(), meta)
        .await
        .map_err(|error| request_failure(error, json!({"stage": "create"})))?;
    let session_id = created.session_id.to_string();
    let recovery = json!({
        "sessionId": session_id,
        "creationState": "created",
        "deliveryState": "not_submitted",
        "stage": "configure",
    });
    if stream {
        output::write_event(&json!({
            "type": "session", "sessionId": session_id, "cwd": cwd,
            "creationState": "created",
        }))
        .map_err(|error| CliError::from_output(error).with_recovery(recovery.clone()))?;
    }
    apply_config(client, &session_id, mode, model, effort)
        .await
        .map_err(|error| error.with_recovery(recovery))?;
    let status = session::created_session_status(client, &session_id, cwd.clone()).await;
    let mut result = json!({
        "sessionId": session_id,
        "cwd": cwd,
        "creationState": "created",
        "status": status,
    });
    if stream {
        result["type"] = json!("done");
    }
    Ok(result)
}

async fn sessions(
    client: &AcpClient,
    cwd: Option<PathBuf>,
    cursor: Option<String>,
    all: bool,
    limit: Option<usize>,
    filter_options: SessionFilterOptions,
) -> Result<Value, CliError> {
    let SessionFilterOptions {
        resolution,
        archive,
        pinned,
    } = filter_options;
    client.initialize().await.map_err(CliError::from_request)?;
    let cwd = session::resolve_optional_cwd(cwd).map_err(CliError::rpc)?;
    let has_lifecycle_filters = resolution.is_some() || archive.is_some();
    let filters = session_filter_meta(resolution, archive, pinned);
    if has_lifecycle_filters {
        require_lifecycle_support(client, None).await?;
    }
    if pinned.is_some() {
        require_pin_support(client, None).await?;
    }
    let limit = limit.unwrap_or(if all { usize::MAX } else { 20 });
    let mut sessions = Vec::new();
    let mut next = cursor;
    let mut pages = 0usize;
    loop {
        pages += 1;
        if pages > session::find_page_cap() {
            return Ok(json!({
                "cwd": cwd,
                "sessions": sessions,
                "nextCursor": next,
                "truncated": true,
            }));
        }
        let page = client
            .list_sessions(cwd.clone(), next.clone(), filters.clone())
            .await
            .map_err(CliError::from_request)?;
        let (next_cursor, partial) = session::append_session_page(&mut sessions, page, limit);
        if partial || sessions.len() >= limit {
            return Ok(json!({
                "cwd": cwd,
                "sessions": sessions,
                "nextCursor": next_cursor,
                "truncated": partial || next_cursor.is_some(),
            }));
        }
        match next_cursor {
            Some(cursor) if all => next = Some(cursor),
            next_cursor => {
                return Ok(json!({
                    "cwd": cwd,
                    "sessions": sessions,
                    "nextCursor": next_cursor,
                    "truncated": false,
                }));
            }
        }
    }
}

async fn find(
    client: &AcpClient,
    cwd: Option<PathBuf>,
    query: Option<String>,
    phase: Option<String>,
    limit: usize,
    filter_options: SessionFilterOptions,
) -> Result<Value, CliError> {
    let SessionFilterOptions {
        resolution,
        archive,
        pinned,
    } = filter_options;
    client.initialize().await.map_err(CliError::from_request)?;
    let cwd = session::resolve_optional_cwd(cwd).map_err(CliError::rpc)?;
    let query = query.unwrap_or_default();
    let filters = session_filter_meta(resolution, archive, pinned);
    if resolution.is_some() || archive.is_some() {
        require_lifecycle_support(client, None).await?;
    }
    if pinned.is_some() {
        require_pin_support(client, None).await?;
    }
    let limit = limit.max(1);
    let mut matches = Vec::new();
    let mut next = None;
    let mut pages = 0usize;
    let (truncated, stop_reason) = 'pages: loop {
        let page = client
            .list_sessions(cwd.clone(), next.clone(), filters.clone())
            .await
            .map_err(CliError::from_request)?;
        pages += 1;
        let page_len = page.sessions.len();
        for (index, listed) in page.sessions.into_iter().enumerate() {
            let summary = session::session_summary(&listed);
            if session::matches_query_and_phase(&summary, &query, phase.as_deref()) {
                matches.push(summary);
                if matches.len() >= limit {
                    let more = index + 1 < page_len || page.next_cursor.is_some();
                    break 'pages (more, if more { "limit" } else { "exhausted" });
                }
            }
        }
        match page.next_cursor {
            Some(_) if pages >= session::find_page_cap() => break (true, "page_cap"),
            Some(cursor) => next = Some(cursor),
            None => break (false, "exhausted"),
        }
    };
    Ok(json!({
        "query": query,
        "phase": phase,
        "cwd": cwd,
        "sessions": matches,
        "pagesScanned": pages,
        "truncated": truncated,
        "pageCapReached": stop_reason == "page_cap",
        "stopReason": stop_reason,
    }))
}

fn session_filter_meta(
    resolution: Option<ResolutionFilter>,
    archive: Option<ArchiveFilter>,
    pinned: Option<bool>,
) -> Option<Map<String, Value>> {
    let mut filters = Map::new();
    if let Some(resolution) = resolution {
        filters.insert("resolution".to_string(), json!(resolution.as_str()));
    }
    if let Some(archive) = archive {
        filters.insert("archive".to_string(), json!(archive.as_str()));
    }
    if let Some(pinned) = pinned {
        filters.insert("pinned".to_string(), json!(pinned));
    }
    if filters.is_empty() {
        return None;
    }

    let mut querymt = Map::new();
    querymt.insert("sessionFilters".to_string(), Value::Object(filters));
    let mut meta = Map::new();
    meta.insert("querymt".to_string(), Value::Object(querymt));
    Some(meta)
}

async fn require_lifecycle_support(
    client: &AcpClient,
    method: Option<&str>,
) -> Result<(), CliError> {
    client.initialize().await.map_err(CliError::from_request)?;
    let response = client
        .extension("querymt/capabilities", json!({}))
        .await
        .map_err(|err| {
            CliError::from_request(err.context("cannot verify session lifecycle support"))
        })?;
    let capabilities = extension_payload(&response);
    validate_lifecycle_support(&capabilities, method)
}

fn validate_lifecycle_support(capabilities: &Value, method: Option<&str>) -> Result<(), CliError> {
    if supports_lifecycle(capabilities, method) {
        return Ok(());
    }
    let operation = method.unwrap_or("server-side lifecycle filtering");
    Err(CliError::rpc(format!(
        "server does not advertise support for {operation}"
    )))
}

fn supports_lifecycle(capabilities: &Value, method: Option<&str>) -> bool {
    let feature_supported = capabilities
        .get("features")
        .and_then(|features| features.get("session_lifecycle"))
        .and_then(Value::as_bool)
        == Some(true);
    let method_supported = method.is_none_or(|expected| {
        capabilities
            .get("methods")
            .and_then(Value::as_array)
            .is_some_and(|methods| methods.iter().any(|value| value.as_str() == Some(expected)))
    });
    feature_supported && method_supported
}

async fn require_pin_support(client: &AcpClient, method: Option<&str>) -> Result<(), CliError> {
    client.initialize().await.map_err(CliError::from_request)?;
    let response = client
        .extension("querymt/capabilities", json!({}))
        .await
        .map_err(|err| CliError::from_request(err.context("cannot verify session pin support")))?;
    let capabilities = extension_payload(&response);
    validate_pin_support(&capabilities, method)
}

fn validate_pin_support(capabilities: &Value, method: Option<&str>) -> Result<(), CliError> {
    if supports_pin(capabilities, method) {
        return Ok(());
    }
    let operation = method.unwrap_or("server-side pin filtering");
    Err(CliError::rpc(format!(
        "server does not advertise support for {operation}"
    )))
}

fn supports_pin(capabilities: &Value, method: Option<&str>) -> bool {
    let feature_supported = capabilities
        .get("features")
        .and_then(|features| features.get("session_pins"))
        .and_then(Value::as_bool)
        == Some(true);
    let method_supported = method.is_none_or(|expected| {
        capabilities
            .get("methods")
            .and_then(Value::as_array)
            .is_some_and(|methods| methods.iter().any(|value| value.as_str() == Some(expected)))
    });
    feature_supported && method_supported
}

async fn get_lifecycle(client: &AcpClient, session_id: String) -> Result<Value, CliError> {
    require_lifecycle_support(client, Some("querymt/session/getLifecycle")).await?;
    let response = client
        .extension(
            "querymt/session/getLifecycle",
            json!({ "session_id": session_id }),
        )
        .await
        .map_err(CliError::from_request)?;
    Ok(extension_payload(&response))
}

fn lifecycle_patch_params(
    session_id: &str,
    resolved: Option<bool>,
    archived: Option<bool>,
) -> Result<Value, CliError> {
    if resolved.is_none() && archived.is_none() {
        return Err(CliError::Usage(
            "set-lifecycle requires --resolved and/or --archived".to_string(),
        ));
    }
    let mut params = json!({ "session_id": session_id });
    if let Some(resolved) = resolved {
        params["resolved"] = json!(resolved);
    }
    if let Some(archived) = archived {
        params["archived"] = json!(archived);
    }
    Ok(params)
}

async fn set_lifecycle(
    client: &AcpClient,
    session_id: String,
    resolved: Option<bool>,
    archived: Option<bool>,
) -> Result<Value, CliError> {
    let params = lifecycle_patch_params(&session_id, resolved, archived)?;
    require_lifecycle_support(client, Some("querymt/session/setLifecycle")).await?;
    let response = client
        .extension("querymt/session/setLifecycle", params)
        .await
        .map_err(CliError::from_request)?;
    Ok(extension_payload(&response))
}

async fn set_title(
    client: &AcpClient,
    session_id: String,
    title: Option<String>,
) -> Result<Value, CliError> {
    const METHOD: &str = "querymt/session/setTitle";
    client.initialize().await.map_err(CliError::from_request)?;
    let capabilities = client
        .extension("querymt/capabilities", json!({}))
        .await
        .map_err(CliError::from_request)?;
    if !extension_payload(&capabilities)["methods"]
        .as_array()
        .is_some_and(|methods| methods.iter().any(|method| method == METHOD))
    {
        return Err(CliError::unsupported(format!(
            "server does not advertise support for {METHOD}"
        )));
    }
    let response = client
        .extension(METHOD, json!({"sessionId": session_id, "title": title}))
        .await
        .map_err(CliError::from_request)?;
    Ok(extension_payload(&response))
}

async fn set_pinned(
    client: &AcpClient,
    session_id: String,
    pinned: bool,
) -> Result<Value, CliError> {
    require_pin_support(client, Some("querymt/session/setPinned")).await?;
    let response = client
        .extension(
            "querymt/session/setPinned",
            json!({ "session_id": session_id, "pinned": pinned }),
        )
        .await
        .map_err(CliError::from_request)?;
    Ok(extension_payload(&response))
}

async fn inspect(
    client: &AcpClient,
    session_id: String,
    cwd: Option<PathBuf>,
    full: bool,
    messages: Option<usize>,
    tools: bool,
) -> Result<Value, CliError> {
    let initialized = client.initialize().await.map_err(CliError::from_request)?;
    if !initialized.agent_capabilities.load_session {
        return Err(CliError::rpc("agent does not support session/load"));
    }
    let cwd = session::resolve_optional_cwd(cwd).map_err(CliError::rpc)?;
    let (loaded, load_value) = client
        .load_session(session_id.clone(), cwd.clone().unwrap_or_default())
        .await
        .map_err(CliError::from_request)?;
    // The cursors the load replayed, for `fork --cursor`.
    let cursors = client.announced_cursors(&session_id).await;
    if full {
        return Ok(json!({
            "sessionId": session_id,
            "cwd": cwd,
            "status": session::config_status(
                &session_id,
                loaded.modes.as_ref(),
                &load_value,
            ),
            "cursors": cursors,
            "raw": load_value,
        }));
    }
    let mut compact = session::compact_inspect(
        &session_id,
        cwd.as_deref(),
        loaded.modes.as_ref(),
        &load_value,
        messages,
        tools,
    );
    compact["cursors"] = json!(cursors);
    Ok(compact)
}

async fn status(
    client: &AcpClient,
    session_id: String,
    cwd: Option<PathBuf>,
) -> Result<Value, CliError> {
    client.initialize().await.map_err(CliError::from_request)?;
    let cwd = session::existing_session_cwd(cwd).map_err(CliError::rpc)?;
    let opened = open_session(client, session_id.clone(), cwd).await?;
    Ok(opened.status)
}

async fn set_mode(client: &AcpClient, session_id: String, mode: String) -> Result<Value, CliError> {
    client.initialize().await.map_err(CliError::from_request)?;
    client
        .set_mode(session_id.clone(), mode.clone())
        .await
        .map_err(CliError::from_request)?;
    Ok(json!({
        "sessionId": session_id,
        "mode": mode,
    }))
}

async fn set_model(
    client: &AcpClient,
    session_id: String,
    model: String,
) -> Result<Value, CliError> {
    client.initialize().await.map_err(CliError::from_request)?;
    let (_, raw) = client
        .set_config(session_id.clone(), "model", &model)
        .await
        .map_err(CliError::from_request)?;
    Ok(json!({
        "sessionId": session_id,
        "model": session::config_values_from_raw(&raw)
            .get("model")
            .cloned()
            .unwrap_or(json!(model)),
        "config": session::config_values_from_raw(&raw),
    }))
}

async fn set_effort(
    client: &AcpClient,
    session_id: String,
    effort: String,
) -> Result<Value, CliError> {
    client.initialize().await.map_err(CliError::from_request)?;
    let (_, raw) = client
        .set_config(session_id.clone(), "reasoning_effort", &effort)
        .await
        .map_err(CliError::from_request)?;
    Ok(json!({
        "sessionId": session_id,
        "reasoningEffort": session::config_values_from_raw(&raw)
            .get("reasoning_effort")
            .cloned()
            .unwrap_or(json!(effort)),
        "config": session::config_values_from_raw(&raw),
    }))
}

struct PromptArgs {
    new: bool,
    cwd: Option<PathBuf>,
    profile: Option<String>,
    parent: Option<String>,
    mode: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    timeout: Option<u64>,
    delivery: Delivery,
    until_idle: bool,
    args: Vec<String>,
    pretty: bool,
}

async fn prompt(client: &AcpClient, args: PromptArgs) -> Result<CommandOutcome, CliError> {
    let PromptArgs {
        new,
        cwd,
        profile,
        parent,
        mode,
        model,
        effort,
        timeout,
        delivery,
        until_idle,
        args,
        pretty,
    } = args;
    let (session_id, text) = parse_prompt_args(new, args)?;
    let text = read_prompt_text(text)?;
    session::validate_prompt_with_parent(
        new,
        cwd.as_deref(),
        false,
        profile.as_deref(),
        parent.as_deref(),
        delivery,
    )
    .map_err(|error| CliError::Usage(error.into()))?;
    let cwd = if new {
        Some(session::resolve_cwd(cwd).map_err(CliError::rpc)?)
    } else {
        None
    };
    let initialized = client.initialize().await.map_err(CliError::from_request)?;
    let session_id = if new {
        let meta = session::new_session_meta(&initialized, profile.as_deref(), parent.as_deref())?;
        let (created, _) = client
            .new_session_with_meta(cwd.clone().unwrap_or_default(), meta)
            .await
            .map_err(|error| request_failure(error, json!({"stage": "create"})))?;
        created.session_id.to_string()
    } else {
        session_id.ok_or_else(|| CliError::Usage("prompt requires SESSION_ID or --new".into()))?
    };
    let mut recovery = json!({
        "sessionId": session_id,
        "stage": "configure",
        "deliveryState": "not_submitted",
    });
    if new {
        recovery["creationState"] = json!("created");
        output::write_event(&json!({
            "type": "session", "sessionId": session_id, "cwd": cwd,
            "creationState": "created",
        }))
        .map_err(|error| CliError::from_output(error).with_recovery(recovery.clone()))?;
    }
    let (chosen, run_id) = if new {
        (Delivery::Prompt, None)
    } else {
        choose_delivery(client, &session_id, delivery)
            .await
            .map_err(|error| error.with_recovery(recovery.clone()))?
    };
    // Queue/steer do not need replay or runtime restoration, even when waiting later.
    if !new && chosen == Delivery::Prompt {
        open_session(client, session_id.clone(), PathBuf::new())
            .await
            .map_err(|error| error.with_recovery(recovery.clone()))?;
    }
    apply_config(client, &session_id, mode, model, effort)
        .await
        .map_err(|error| error.with_recovery(recovery.clone()))?;
    recovery["delivery"] = json!(delivery_name(chosen));
    output::write_event(&json!({
        "type": "session", "sessionId": session_id, "cwd": cwd,
        "delivery": delivery_name(chosen),
    }))
    .map_err(|error| CliError::from_output(error).with_recovery(recovery.clone()))?;
    client.capture_assistant_text(Some(&session_id)).await;
    let timeout = timeout.map(Duration::from_secs);
    recovery["stage"] = json!("submit");
    let mut receipt = None;
    let mut usage = session::usage_summary(None);
    let stop_reason = match chosen {
        Delivery::Prompt => {
            let response = client
                .prompt(session_id.clone(), text, timeout)
                .await
                .map_err(|error| request_failure(error, recovery.clone()))?;
            usage = session::usage_summary(response.usage.as_ref());
            stop_reason_name(&response.stop_reason)
        }
        Delivery::Steer | Delivery::Queue => {
            let method = if chosen == Delivery::Steer {
                "querymt/session/steer"
            } else {
                "querymt/session/queue"
            };
            let submitted = submit_text(client, method, session_id.clone(), run_id, text, |_| {})
                .await
                .map_err(|error| error.with_recovery(recovery.clone()))?;
            recovery["clientInputId"] = submitted["clientInputId"].clone();
            recovery["receipt"] = submitted.clone();
            recovery["deliveryState"] = json!("accepted");
            output::write_event(&json!({
                "type": "submitted", "ok": true, "sessionId": session_id,
                "delivery": delivery_name(chosen), "deliveryState": "accepted",
                "clientInputId": submitted["clientInputId"], "receipt": submitted,
            }))
            .map_err(|error| CliError::from_output(error).with_recovery(recovery.clone()))?;
            let reason = session::submission_stop_reason(&submitted).to_owned();
            receipt = Some(submitted);
            reason
        }
        Delivery::Auto => unreachable!("auto is resolved before send"),
    };
    recovery["deliveryState"] = json!("accepted");
    recovery["stage"] = json!("observe");
    if chosen == Delivery::Prompt {
        recovery["stopReason"] = json!(stop_reason);
    }
    let observed = session::observe_prompt_completion(
        client,
        &session_id,
        until_idle,
        &stop_reason,
        timeout.unwrap_or(Duration::from_secs(120)),
    )
    .await
    .map_err(|error| error.with_recovery(recovery.clone()))?;
    let (text, truncated) = client.finish_assistant_text().await;
    let mut done = json!({
        "type": "done", "ok": true, "sessionId": session_id,
        "delivery": delivery_name(chosen), "deliveryState": "accepted",
        "observationState": if observed.is_some() { "idle" } else if chosen == Delivery::Prompt { "prompt_returned" } else { "not_waited" },
        "stopReason": stop_reason, "usage": usage, "text": text, "textTruncated": truncated,
        "loadSession": initialized.agent_capabilities.load_session,
    });
    if let Some(observed) = observed {
        done["runtime"] = observed["runtime"].clone();
    }
    if let Some(receipt) = receipt {
        done["clientInputId"] = receipt["clientInputId"].clone();
        done["receipt"] = receipt;
    }
    output::write_json(&done, pretty)
        .map_err(|error| CliError::from_output(error).with_recovery(recovery))?;
    Ok(CommandOutcome {
        exit: output::exit_for_stop_reason(&stop_reason),
    })
}

async fn follow(
    client: &AcpClient,
    session_id: String,
    interval: u64,
    timeout: u64,
    pretty: bool,
) -> Result<CommandOutcome, CliError> {
    let followed = session::follow(
        client,
        &session_id,
        PathBuf::new(),
        Duration::from_secs(timeout.max(1)),
        Duration::from_secs(interval.max(1)),
    )
    .await?;
    let done = json!({
        "type": "done",
        "ok": true,
        "sessionId": session_id,
        "stopReason": "idle",
        "observationState": "idle",
        "runtime": followed.runtime,
        "text": followed.text,
        "textTruncated": followed.truncated,
        "interval": interval,
    });
    if pretty {
        output::write_json(&done, true).map_err(CliError::from_output)?;
    } else {
        output::write_event(&done).map_err(CliError::from_output)?;
    }
    Ok(CommandOutcome { exit: ExitCode::Ok })
}

async fn watch(
    client: &AcpClient,
    session_id: String,
    interval: u64,
    timeout: u64,
    wait_idle: bool,
    pretty: bool,
) -> Result<CommandOutcome, CliError> {
    let interval = Duration::from_secs(interval.max(1));
    let mut last_runtime = Value::Null;
    tokio::time::timeout(Duration::from_secs(timeout.max(1)), async {
        loop {
            let value = runtime(client, session_id.clone()).await
                .map_err(|error| error.with_recovery(json!({"runtime": last_runtime})))?;
            last_runtime = value["runtime"].clone();
            output::write_event(&json!({
                "type": "runtime",
                "sessionId": session_id,
                "phase": session::observed_phase(&last_runtime).unwrap_or("unknown"),
                "runtime": last_runtime,
            }))
            .map_err(CliError::from_output)?;
            let phase = require_observed_phase(&value)?;
            if !wait_idle || phase == "idle" {
                return write_ok(pretty, value);
            }
            tokio::time::sleep(interval).await;
        }
    }).await.map_err(|_| CliError::Timeout(format!(
        "watch timed out after {timeout}s waiting for session {session_id}; remote work was not cancelled"
    )).with_recovery(json!({
        "sessionId": session_id, "stage": "observe", "observationState": "unavailable",
        "runtime": last_runtime,
    })))?
}

async fn submit_input(
    client: &AcpClient,
    method: &str,
    session_id: String,
    run_id: Option<String>,
    text: Vec<String>,
) -> Result<Value, CliError> {
    let text = join_prompt_args(text)
        .ok_or_else(|| CliError::Usage("text is required (pass TEXT or - for stdin)".into()))?;
    let text = read_prompt_text(Some(text))?;
    submit_text(client, method, session_id, run_id, text, |_| {}).await
}

async fn exec(
    client: &AcpClient,
    commands: Vec<String>,
    from_stdin: bool,
    pretty: bool,
) -> Result<CommandOutcome, CliError> {
    let from_stdin = from_stdin || commands.is_empty();
    let lines = if commands.is_empty() {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(CliError::rpc)?;
        buf.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_string)
            .collect::<Vec<_>>()
    } else {
        commands
    };
    if lines.is_empty() {
        return Err(CliError::Usage(
            "exec requires commands on stdin or as arguments".into(),
        ));
    }
    let commands = lines
        .iter()
        .map(|line| parse_exec_line(line))
        .collect::<Result<Vec<_>, _>>()?;
    if from_stdin && commands.iter().any(Command::reads_stdin) {
        return Err(CliError::Usage(
            "stdin payloads cannot be read inside a stdin exec batch".into(),
        ));
    }
    for command in &commands {
        validate_batch_command(command)?;
    }
    let mut last = CommandOutcome { exit: ExitCode::Ok };
    for command in commands {
        if client.output_closed() {
            return Err(CliError::OutputClosed);
        }
        last = Box::pin(run(client, command, pretty)).await?;
        if client.output_closed() {
            return Err(CliError::OutputClosed);
        }
        if last.exit != ExitCode::Ok {
            return Ok(last);
        }
    }
    Ok(last)
}

fn validate_batch_command(command: &Command) -> Result<(), CliError> {
    let validation = match command {
        Command::Prompt {
            new,
            cwd,
            profile,
            parent,
            delivery,
            ..
        } => session::validate_prompt_with_parent(
            *new,
            cwd.as_deref(),
            false,
            profile.as_deref(),
            parent.as_deref(),
            *delivery,
        ),
        Command::New { cwd, .. }
        | Command::Sessions { cwd, .. }
        | Command::Find { cwd, .. }
        | Command::Inspect { cwd, .. }
        | Command::Fork { cwd, .. }
        | Command::Status { cwd, .. } => session::validate_cwd(cwd.as_deref(), false),
        Command::Mesh(crate::mesh::MeshCommand::Watch { .. }) => {
            return Err(CliError::Usage(
                "mesh watch must be run outside exec".into(),
            ));
        }
        Command::Serve { .. } => {
            return Err(CliError::Usage("serve must be run outside exec".into()));
        }
        Command::Listen { .. } => {
            return Err(CliError::Usage("listen must be run outside exec".into()));
        }
        Command::Pipe { .. } => {
            return Err(CliError::Usage("pipe must be run outside exec".into()));
        }
        Command::Proxy { .. } => {
            return Err(CliError::Usage("proxy must be run outside exec".into()));
        }
        Command::Call { params, param, .. } | Command::Notify { params, param, .. } => {
            // Validate everything that does not need stdin; `-` is read when the line runs.
            if !crate::raw::params_read_stdin(params.as_deref(), param) {
                crate::raw::parse_params(params.as_deref(), param, || Ok("{}".into()))?;
            }
            return Ok(());
        }
        Command::Ext { args, .. } => {
            // Everything that needs no stdin; a json argument `-` is read when the line runs.
            if !crate::ext::reads_stdin(args) {
                crate::ext::parse(args, &|| Ok("null".into()))?;
            }
            return Ok(());
        }
        Command::Exec { commands, .. } => {
            if commands.is_empty() {
                return Err(CliError::Usage(
                    "nested exec requires explicit commands for batch preflight".into(),
                ));
            }
            for line in commands {
                validate_batch_command(&parse_exec_line(line)?)?;
            }
            Ok(())
        }
        _ => Ok(()),
    };
    validation.map_err(|error| CliError::Usage(error.into()))
}

#[derive(Parser)]
#[command(name = "qmacp")]
struct ExecLine {
    #[command(subcommand)]
    command: Command,
}

fn parse_exec_line(line: &str) -> Result<Command, CliError> {
    let args = qmacp::argv::split(line)
        .map_err(|error| CliError::Usage(format!("invalid exec line `{line}`: {error}")))?;
    let mut argv = vec!["qmacp".to_string()];
    argv.extend(args);
    ExecLine::try_parse_from(&argv)
        .map(|cli| cli.command)
        .map_err(|err| CliError::Usage(err.to_string()))
}

fn parse_prompt_args(
    new: bool,
    args: Vec<String>,
) -> Result<(Option<String>, Option<String>), CliError> {
    if new {
        return Ok((None, join_prompt_args(args)));
    }
    let mut args = args.into_iter();
    let Some(session_id) = args.next() else {
        return Err(CliError::Usage(
            "prompt requires SESSION_ID TEXT, or --new TEXT".into(),
        ));
    };
    Ok((Some(session_id), join_prompt_args(args.collect())))
}

fn join_prompt_args(args: Vec<String>) -> Option<String> {
    if args.is_empty() {
        None
    } else {
        Some(args.join(" "))
    }
}

fn read_prompt_text(text: Option<String>) -> Result<String, CliError> {
    let explicit_stdin = text.as_deref() == Some("-");
    let text = match text {
        Some(text) if text != "-" => text,
        _ => {
            if !explicit_stdin && atty_stdin() {
                return Err(CliError::Usage(
                    "prompt text is required (pass TEXT or - for stdin)".into(),
                ));
            }
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .context("read stdin")
                .map_err(CliError::rpc)?;
            buf
        }
    };
    if text.trim().is_empty() {
        return Err(CliError::Usage("prompt text must not be empty".into()));
    }
    Ok(text)
}

fn atty_stdin() -> bool {
    std::io::IsTerminal::is_terminal(&io::stdin())
}

#[cfg(test)]
mod tests {
    use super::*;
    use qmacp::session::delivery_from_runtime;

    #[test]
    fn lifecycle_capabilities_require_feature_and_operation_method() {
        let capabilities = json!({
            "features": { "session_lifecycle": true },
            "methods": [
                "querymt/session/getLifecycle",
                "querymt/session/setLifecycle"
            ]
        });
        assert!(supports_lifecycle(
            &capabilities,
            Some("querymt/session/getLifecycle")
        ));
        assert!(!supports_lifecycle(
            &capabilities,
            Some("querymt/session/unknown")
        ));
        assert!(!supports_lifecycle(
            &json!({ "features": { "session_lifecycle": false } }),
            None
        ));
    }

    #[test]
    fn pin_capabilities_require_feature_and_operation_method() {
        let capabilities = json!({
            "features": { "session_pins": true },
            "methods": ["querymt/session/setPinned"]
        });
        assert!(supports_pin(
            &capabilities,
            Some("querymt/session/setPinned")
        ));
        assert!(supports_pin(&capabilities, None));
        assert!(!supports_pin(
            &json!({ "features": { "session_pins": true } }),
            Some("querymt/session/setPinned")
        ));
        assert!(!supports_pin(
            &json!({ "features": { "session_pins": false } }),
            None
        ));
    }

    #[test]
    fn unsupported_lifecycle_capabilities_are_rejected_explicitly() {
        assert!(matches!(
            validate_lifecycle_support(
                &json!({ "features": { "session_lifecycle": false } }),
                None
            ),
            Err(CliError::Rpc(message))
                if message == "server does not advertise support for server-side lifecycle filtering"
        ));
        assert!(matches!(
            validate_lifecycle_support(
                &json!({
                    "features": { "session_lifecycle": true },
                    "methods": ["querymt/session/getLifecycle"]
                }),
                Some("querymt/session/setLifecycle")
            ),
            Err(CliError::Rpc(message))
                if message == "server does not advertise support for querymt/session/setLifecycle"
        ));
    }

    #[test]
    fn lifecycle_patch_preserves_explicit_false_and_rejects_empty_patch() {
        assert_eq!(
            lifecycle_patch_params("session-1", Some(false), None).unwrap(),
            json!({ "session_id": "session-1", "resolved": false })
        );
        assert!(matches!(
            lifecycle_patch_params("session-1", None, None),
            Err(CliError::Usage(_))
        ));
    }

    #[test]
    fn set_title_requires_exactly_one_of_title_or_reset() {
        assert!(matches!(
            parse_exec_line("set-title s1 'Build investigation'").unwrap(),
            Command::SetTitle { session_id, title: Some(title), reset: false }
                if session_id == "s1" && title == "Build investigation"
        ));
        assert!(matches!(
            parse_exec_line("set-title s1 --reset").unwrap(),
            Command::SetTitle { session_id, title: None, reset: true } if session_id == "s1"
        ));
        assert!(parse_exec_line("set-title s1").is_err());
        assert!(parse_exec_line("set-title s1 Draft --reset").is_err());
    }

    #[test]
    fn exec_line_parses_lifecycle_commands_and_explicit_false() {
        assert!(matches!(
            parse_exec_line("get-lifecycle session-1").unwrap(),
            Command::GetLifecycle { session_id } if session_id == "session-1"
        ));
        assert!(matches!(
            parse_exec_line("set-lifecycle session-1 --resolved false").unwrap(),
            Command::SetLifecycle { session_id, resolved: Some(false), archived: None }
                if session_id == "session-1"
        ));
        assert!(matches!(
            parse_exec_line("pin session-1").unwrap(),
            Command::Pin { session_id } if session_id == "session-1"
        ));
        assert!(matches!(
            parse_exec_line("unpin session-1").unwrap(),
            Command::Unpin { session_id } if session_id == "session-1"
        ));
        assert!(matches!(
            parse_exec_line("sessions --pinned").unwrap(),
            Command::Sessions {
                pinned: Some(true),
                ..
            }
        ));
        assert!(matches!(
            parse_exec_line("find --pinned=false").unwrap(),
            Command::Find {
                pinned: Some(false),
                ..
            }
        ));
        assert!(matches!(
            parse_exec_line("find --resolution open --archive excluded").unwrap(),
            Command::Find {
                resolution: Some(ResolutionFilter::Open),
                archive: Some(ArchiveFilter::Excluded),
                ..
            }
        ));
    }

    #[test]
    fn session_filters_omit_metadata_when_unspecified_and_preserve_pin_boolean() {
        assert!(session_filter_meta(None, None, None).is_none());
        let filters = session_filter_meta(Some(ResolutionFilter::Any), None, Some(false)).unwrap();
        assert_eq!(filters["querymt"]["sessionFilters"]["resolution"], "any");
        assert_eq!(filters["querymt"]["sessionFilters"]["pinned"], false);
        let pinned = session_filter_meta(None, None, Some(true)).unwrap();
        assert_eq!(pinned["querymt"]["sessionFilters"]["pinned"], true);
    }

    #[test]
    fn prompt_new_uses_remaining_args_as_text() {
        let (session_id, text) =
            parse_prompt_args(true, vec!["fix".into(), "the".into(), "build".into()]).unwrap();
        assert!(session_id.is_none());
        assert_eq!(text.as_deref(), Some("fix the build"));
    }

    #[test]
    fn prompt_existing_takes_session_then_text() {
        let (session_id, text) =
            parse_prompt_args(false, vec!["sess-1".into(), "continue".into()]).unwrap();
        assert_eq!(session_id.as_deref(), Some("sess-1"));
        assert_eq!(text.as_deref(), Some("continue"));
    }

    #[test]
    fn submission_output_failure_preserves_the_accepted_receipt() {
        let receipt = json!({
            "sessionId": "session-1", "clientInputId": "input-1",
            "deliveryState": "accepted", "result": {"input_id": "input-1"},
        });
        let error = write_submission_ok(receipt.clone(), |value| {
            assert_eq!(value, &output::ok(receipt.clone()));
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed output").into())
        })
        .err()
        .expect("output failure must remain an error");
        assert_eq!(error.exit_code(), ExitCode::Rpc);
        let recovery = error.recovery().unwrap();
        assert_eq!(recovery["sessionId"], "session-1");
        assert_eq!(recovery["clientInputId"], "input-1");
        assert_eq!(recovery["deliveryState"], "accepted");
        assert_eq!(recovery["stage"], "submit");
        assert_eq!(recovery["receipt"], receipt);
    }

    #[test]
    fn prompt_without_session_is_usage_error() {
        assert!(matches!(
            parse_prompt_args(false, Vec::new()),
            Err(CliError::Usage(_))
        ));
    }

    #[test]
    fn exec_line_parses_nested_command() {
        let command = parse_exec_line("sessions --cwd /tmp --limit 5").unwrap();
        match command {
            Command::Sessions { limit, .. } => assert_eq!(limit, Some(5)),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn exec_line_parses_discard_queued_command() {
        let command = parse_exec_line("discard-queued session-1 input-1").unwrap();
        assert!(matches!(
            command,
            Command::DiscardQueued { session_id, input_id }
                if session_id == "session-1" && input_id == "input-1"
        ));
    }

    #[test]
    fn exec_keeps_unquoted_windows_paths() {
        let Command::Status { cwd, .. } =
            parse_exec_line(r"status SESSION --cwd C:\work\repo").unwrap()
        else {
            panic!("not a status command");
        };
        assert_eq!(cwd, Some(PathBuf::from(r"C:\work\repo")));
    }

    #[test]
    fn auto_delivery_is_prompt_when_idle() {
        assert!(matches!(
            delivery_from_runtime("idle", false),
            Delivery::Prompt
        ));
    }

    #[test]
    fn auto_delivery_steers_when_steerable() {
        assert!(matches!(
            delivery_from_runtime("tools", true),
            Delivery::Steer
        ));
    }

    #[test]
    fn auto_delivery_queues_when_busy_and_not_steerable() {
        assert!(matches!(
            delivery_from_runtime("closing", false),
            Delivery::Queue
        ));
    }

    /// Every `exec` line shown in the docs: heredoc bodies of `... exec <<EOF` and the quoted
    /// arguments of `qmacp exec 'LINE' 'LINE'`.
    fn documented_exec_lines(doc: &str) -> Vec<String> {
        let mut lines = Vec::new();
        let mut in_heredoc = false;
        for line in doc.lines() {
            let trimmed = line.trim();
            if in_heredoc {
                if trimmed == "EOF" {
                    in_heredoc = false;
                } else if !trimmed.is_empty() && !trimmed.starts_with('#') {
                    lines.push(trimmed.to_owned());
                }
            } else if trimmed.contains(" exec <<") {
                in_heredoc = true;
            } else if let Some(rest) = trimmed.strip_prefix("qmacp exec ") {
                lines.extend(qmacp::argv::split(rest).expect("documented quoting"));
            }
        }
        lines
    }

    #[test]
    fn cli_docs_exec_examples_parse() {
        let mut count = 0;
        for (name, doc) in [
            ("README.md", include_str!("../README.md")),
            (
                "skills/qmacp/cli.md",
                include_str!("../../../skills/qmacp/cli.md"),
            ),
        ] {
            for line in documented_exec_lines(doc) {
                parse_exec_line(&line)
                    .unwrap_or_else(|error| panic!("{name}: exec line `{line}`: {error}"));
                count += 1;
            }
        }
        assert!(count >= 8, "found only {count} documented exec lines");
    }
}
