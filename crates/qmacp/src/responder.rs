//! Scripted responders built from `--reply`, `--reply-error` and `--reply-exec` (D5), on the
//! shared [`rules`](crate::rules) engine.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;

use crate::error::CliError;
use crate::rpc::{Answer, Answered, Diagnostics, Responder};
use crate::rules::{Pattern, substitute};

/// Default `--reply-timeout`, in seconds.
pub const DEFAULT_REPLY_TIMEOUT_SECS: u64 = 30;
/// Programs that may run at once.
pub const MAX_CONCURRENT_EXEC: usize = 8;

/// What one responder entry does.
#[derive(Clone, Debug)]
enum Action {
    Result(Value),
    Error {
        code: i64,
        message: String,
        data: Option<Value>,
    },
    Exec {
        argv: Vec<String>,
    },
}

/// One parsed responder entry.
#[derive(Clone, Debug)]
pub struct Entry {
    pattern: Pattern,
    action: Action,
}

impl Entry {
    /// A manifest `[[reply]]` with a result.
    pub fn result(method: &str, result: Value) -> Result<Self, String> {
        Ok(Self {
            pattern: Pattern::parse(method)?,
            action: Action::Result(result),
        })
    }

    /// A manifest `[[reply]]` with an error.
    pub fn error(
        method: &str,
        code: i64,
        message: String,
        data: Option<Value>,
    ) -> Result<Self, String> {
        Ok(Self {
            pattern: Pattern::parse(method)?,
            action: Action::Error {
                code,
                message,
                data,
            },
        })
    }

    /// A manifest `[[reply]]` with a program.
    pub fn exec(method: &str, program: &str) -> Result<Self, String> {
        let argv = crate::argv::split(program).map_err(|error| error.to_string())?;
        if argv.is_empty() {
            return Err("the program is empty".into());
        }
        Ok(Self {
            pattern: Pattern::parse(method)?,
            action: Action::Exec { argv },
        })
    }
}

/// The raw text of the responder flags, as the command line gave them.
#[derive(Clone, Debug, Default)]
pub struct Flags {
    pub reply: Vec<String>,
    pub reply_error: Vec<String>,
    pub reply_exec: Vec<String>,
    pub reply_timeout: Option<String>,
}

impl Flags {
    pub fn is_empty(&self) -> bool {
        self.reply.is_empty() && self.reply_error.is_empty() && self.reply_exec.is_empty()
    }
}

fn split_method(flag: &str, value: &str) -> Result<(Pattern, String), CliError> {
    let (method, rest) = value
        .split_once('=')
        .ok_or_else(|| CliError::Usage(format!("{flag} expects METHOD=VALUE, got `{value}`")))?;
    let pattern =
        Pattern::parse(method).map_err(|error| CliError::Usage(format!("{flag}: {error}")))?;
    Ok((pattern, rest.to_owned()))
}

/// Parse `--reply METHOD=JSON|@PATH`.
pub fn parse_reply(value: &str) -> Result<Entry, CliError> {
    let (pattern, rest) = split_method("--reply", value)?;
    let text = match rest.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(path)
            .map_err(|error| CliError::Usage(format!("--reply: cannot read {path}: {error}")))?,
        None => rest,
    };
    let result = serde_json::from_str(&text)
        .map_err(|error| CliError::Usage(format!("--reply: invalid JSON: {error}")))?;
    Ok(Entry {
        pattern,
        action: Action::Result(result),
    })
}

/// Parse `--reply-error METHOD=CODE[:MESSAGE]`.
pub fn parse_reply_error(value: &str) -> Result<Entry, CliError> {
    let (pattern, rest) = split_method("--reply-error", value)?;
    let (code, message) = match rest.split_once(':') {
        Some((code, message)) => (code, message.to_owned()),
        None => (rest.as_str(), "request refused".to_owned()),
    };
    let code = code.trim().parse::<i64>().map_err(|_| {
        CliError::Usage(format!(
            "--reply-error: `{code}` is not an integer error code"
        ))
    })?;
    Ok(Entry {
        pattern,
        action: Action::Error {
            code,
            message,
            data: None,
        },
    })
}

/// Parse `--reply-exec METHOD=PROGRAM`. The program is split without a shell.
pub fn parse_reply_exec(value: &str) -> Result<Entry, CliError> {
    let (pattern, rest) = split_method("--reply-exec", value)?;
    let argv = crate::argv::split(&rest)
        .map_err(|error| CliError::Usage(format!("--reply-exec: {error}")))?;
    if argv.is_empty() {
        return Err(CliError::Usage("--reply-exec: the program is empty".into()));
    }
    Ok(Entry {
        pattern,
        action: Action::Exec { argv },
    })
}

/// `--reply-timeout`: an integer from 1 to 86400 seconds.
pub fn parse_reply_timeout(value: &str) -> Result<Duration, CliError> {
    match value.trim().parse::<u64>() {
        Ok(seconds @ 1..=86400) => Ok(Duration::from_secs(seconds)),
        _ => Err(CliError::Usage(format!(
            "--reply-timeout must be an integer from 1 to 86400, got `{value}`"
        ))),
    }
}

/// Parse every responder flag and build the table. A duplicate METHOD (across the three flags)
/// is a usage error. Within the table an exact name beats a prefix and a longer prefix beats a
/// shorter one.
///
/// `manifest` holds the `[[reply]]` entries of active manifests. They come after every command-line
/// responder, so a command-line responder that matches the same request wins; they are checked
/// for duplicates among themselves.
pub fn build(
    flags: &Flags,
    manifest: Vec<Entry>,
    diagnostics: Diagnostics,
) -> Result<Vec<Arc<dyn Responder>>, CliError> {
    let timeout = match &flags.reply_timeout {
        Some(value) => parse_reply_timeout(value)?,
        None => Duration::from_secs(DEFAULT_REPLY_TIMEOUT_SECS),
    };
    let mut entries = Vec::new();
    for value in &flags.reply {
        entries.push(parse_reply(value)?);
    }
    for value in &flags.reply_error {
        entries.push(parse_reply_error(value)?);
    }
    for value in &flags.reply_exec {
        entries.push(parse_reply_exec(value)?);
    }
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_EXEC));
    let mut responders = table(entries, timeout, diagnostics, &semaphore)?;
    responders.extend(table(manifest, timeout, diagnostics, &semaphore)?);
    Ok(responders)
}

/// Order entries by specificity. Fails on a duplicate pattern.
pub fn table(
    mut entries: Vec<Entry>,
    timeout: Duration,
    diagnostics: Diagnostics,
    semaphore: &Arc<Semaphore>,
) -> Result<Vec<Arc<dyn Responder>>, CliError> {
    for (index, entry) in entries.iter().enumerate() {
        if entries[..index]
            .iter()
            .any(|earlier| earlier.pattern == entry.pattern)
        {
            let name = match &entry.pattern {
                Pattern::Exact(name) => name.clone(),
                Pattern::Prefix(prefix) => format!("{prefix}*"),
            };
            return Err(CliError::Usage(format!(
                "more than one responder for `{name}`"
            )));
        }
    }
    // Stable: equal specificity cannot match the same method, so the order does not matter.
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.pattern.specificity()));
    Ok(entries
        .into_iter()
        .map(|entry| {
            Arc::new(Scripted {
                entry,
                timeout,
                diagnostics,
                semaphore: semaphore.clone(),
            }) as Arc<dyn Responder>
        })
        .collect())
}

struct Scripted {
    entry: Entry,
    timeout: Duration,
    diagnostics: Diagnostics,
    semaphore: Arc<Semaphore>,
}

impl Responder for Scripted {
    fn matches(&self, method: &str) -> bool {
        self.entry.pattern.matches(method)
    }

    fn answer<'a>(&'a self, frame: &'a Value) -> BoxFuture<'a, Answered> {
        Box::pin(async move {
            let params = frame.get("params").cloned().unwrap_or(Value::Null);
            let answer = match &self.entry.action {
                Action::Result(template) => Answer::Result(substitute(
                    template,
                    &params,
                    frame.get("id").unwrap_or(&Value::Null),
                )),
                Action::Error {
                    code,
                    message,
                    data,
                } => Answer::Error {
                    code: *code,
                    message: message.clone(),
                    data: data.clone(),
                },
                Action::Exec { argv } => {
                    let method = frame["method"].as_str().unwrap_or_default();
                    // Waiting for a free slot is part of the request, not of the program's run.
                    let _slot = self.semaphore.acquire().await;
                    match run_exec(argv, method, &params, self.timeout, self.diagnostics).await {
                        Ok(result) => Answer::Result(result),
                        Err(message) => {
                            self.diagnostics
                                .report(&format!("reply-exec {} for {method}: {message}", argv[0]));
                            Answer::Error {
                                code: -32603,
                                message: format!("internal error: {message}"),
                                data: None,
                            }
                        }
                    }
                }
            };
            answer.into()
        })
    }
}

/// Reply programs running in this process (`count`), and the signal that stops them all
/// (`stop`). `std::process::exit` runs no destructor, so `kill_on_drop` alone would leave a
/// program behind when the command ends first; [`stop_running`] ends them before exit.
struct Running {
    count: tokio::sync::watch::Sender<usize>,
    stop: tokio::sync::watch::Sender<bool>,
}

static RUNNING: std::sync::LazyLock<Running> = std::sync::LazyLock::new(|| Running {
    count: tokio::sync::watch::Sender::new(0),
    stop: tokio::sync::watch::Sender::new(false),
});

/// Counts one running program for as long as it lives.
struct RunningGuard;

impl RunningGuard {
    fn new() -> Self {
        RUNNING.count.send_modify(|count| *count += 1);
        Self
    }
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        RUNNING.count.send_modify(|count| *count -= 1);
    }
}

/// Stop every reply program that is still running and wait, up to `limit`, until each has
/// been killed. Programs started afterwards are stopped at once. Call before the process exits.
pub async fn stop_running(limit: Duration) {
    RUNNING.stop.send_replace(true);
    let mut count = RUNNING.count.subscribe();
    let _ = tokio::time::timeout(limit, count.wait_for(|count| *count == 0)).await;
}

async fn run_exec(
    argv: &[String],
    method: &str,
    params: &Value,
    timeout: Duration,
    diagnostics: Diagnostics,
) -> Result<Value, String> {
    // Declared before `run`, so it is dropped after the child (and its kill).
    let _running = RunningGuard::new();
    let mut stop = RUNNING.stop.subscribe();
    let run = async {
        let mut child = tokio::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", argv[0]))?;
        let input = json!({"method": method, "params": params}).to_string();
        let stdin = child.stdin.take();
        let write = async move {
            if let Some(mut stdin) = stdin {
                // A program that does not read its input is fine.
                let _ = stdin.write_all(input.as_bytes()).await;
                let _ = stdin.shutdown().await;
            }
        };
        let (_, output) = tokio::join!(write, child.wait_with_output());
        output.map_err(|error| format!("{}: {error}", argv[0]))
    };
    let output = tokio::select! {
        // The child is dropped with the future, and `kill_on_drop` ends it.
        _ = stop.wait_for(|stop| *stop) => {
            return Err("qmacp is exiting".to_owned());
        }
        output = tokio::time::timeout(timeout, run) => match output {
            Err(_) => {
                return Err(format!(
                    "no answer within {} s (--reply-timeout)",
                    timeout.as_secs()
                ));
            }
            Ok(output) => output?,
        },
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        diagnostics.report(&format!("reply-exec {}: {}", argv[0], stderr.trim_end()));
    }
    if !output.status.success() {
        return Err(format!("{} exited with {}", argv[0], output.status));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("{} did not print one JSON value: {error}", argv[0]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(reply: &[&str], error: &[&str], exec: &[&str]) -> Flags {
        Flags {
            reply: reply.iter().map(|s| s.to_string()).collect(),
            reply_error: error.iter().map(|s| s.to_string()).collect(),
            reply_exec: exec.iter().map(|s| s.to_string()).collect(),
            reply_timeout: None,
        }
    }

    async fn answer_of(table: &[Arc<dyn Responder>], method: &str, params: Value) -> Answer {
        let frame = json!({"jsonrpc": "2.0", "id": 5, "method": method, "params": params});
        let responder = table
            .iter()
            .find(|responder| responder.matches(method))
            .expect("a responder matches");
        responder.answer(&frame).await.answer
    }

    #[tokio::test]
    async fn responder_table_prefers_exact_and_longer_prefixes() {
        let table = build(
            &flags(
                &["fs/*={\"content\":\"\"}", "fs/read*={\"read\":true}"],
                &["fs/write_text_file=-32000:read only"],
                &[],
            ),
            Vec::new(),
            Diagnostics::Discard,
        )
        .unwrap();
        assert_eq!(
            answer_of(&table, "fs/write_text_file", json!({})).await,
            Answer::Error {
                code: -32000,
                message: "read only".into(),
                data: None
            }
        );
        assert_eq!(
            answer_of(&table, "fs/read_text_file", json!({})).await,
            Answer::Result(json!({"read": true}))
        );
        assert_eq!(
            answer_of(&table, "fs/other", json!({})).await,
            Answer::Result(json!({"content": ""}))
        );
    }

    #[test]
    fn duplicate_responder_methods_are_usage_errors_across_flags() {
        let error = build(
            &flags(&["_x/m=1"], &["_x/m=-1"], &[]),
            Vec::new(),
            Diagnostics::Discard,
        )
        .err()
        .expect("duplicate");
        assert!(matches!(error, CliError::Usage(_)), "{error:?}");
        assert!(
            build(
                &flags(&["_x/*=1", "_x/*=2"], &[], &[]),
                Vec::new(),
                Diagnostics::Discard
            )
            .is_err()
        );
    }

    #[test]
    fn responder_flags_reject_bad_values() {
        assert!(parse_reply("no-equals").is_err());
        assert!(parse_reply("_x/m={bad").is_err());
        assert!(parse_reply("_x/m=@/definitely/missing.json").is_err());
        assert!(parse_reply("a*b=1").is_err());
        assert!(parse_reply_error("_x/m=abc").is_err());
        assert!(parse_reply_exec("_x/m=\"unterminated").is_err());
        assert!(parse_reply_exec("_x/m=").is_err());
        assert!(parse_reply_timeout("0").is_err());
        assert!(parse_reply_timeout("86401").is_err());
        assert_eq!(parse_reply_timeout("1").unwrap(), Duration::from_secs(1));
        assert!(matches!(
            parse_reply_error("_x/m=-32000").unwrap().action,
            Action::Error { code: -32000, .. }
        ));
    }

    #[tokio::test]
    async fn reply_substitutes_request_fields() {
        let table = build(
            &flags(
                &["_x/ask={\"echo\":\"{params:/q}\",\"note\":\"q={params:/q}\",\"id\":\"{id}\"}"],
                &[],
                &[],
            ),
            Vec::new(),
            Diagnostics::Discard,
        )
        .unwrap();
        assert_eq!(
            answer_of(&table, "_x/ask", json!({"q": 7})).await,
            Answer::Result(json!({"echo": 7, "note": "q={params:/q}", "id": 5}))
        );
    }

    #[tokio::test]
    async fn manifest_reply_error_keeps_its_data() {
        let entry = Entry::error(
            "_acme/locked",
            -32000,
            "locked".into(),
            Some(json!({"by": "me"})),
        )
        .unwrap();
        let table = build(&Flags::default(), vec![entry], Diagnostics::Discard).unwrap();
        assert_eq!(
            answer_of(&table, "_acme/locked", json!({})).await,
            Answer::Error {
                code: -32000,
                message: "locked".into(),
                data: Some(json!({"by": "me"}))
            }
        );
    }
}
