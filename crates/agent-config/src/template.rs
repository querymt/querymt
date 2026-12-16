//! MiniJinja-based system prompt templating.
//!
//! Templates use `{{ var }}` / `{% if %}` syntax from Jinja2.  They are
//! **kept unresolved** in the stored config, then **resolved per-session** at
//! session creation time so that session-specific values (cwd, datetime, …)
//! are available.
//!
//! # Two-phase design
//!
//! 1. **Config load** — `validate_template` parses every system prompt string
//!    and errors if unknown variable names are referenced.  The template string
//!    itself is left unchanged in `LLMParams.system`.
//!
//! 2. **Session creation** — `SessionTemplateContext::builder()` collects the
//!    runtime values, and `resolve_params` renders all template strings before
//!    the resolved `LLMParams` is written to the DB.

use anyhow::{Result, anyhow};
use gix;
use minijinja::{Environment, context};
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::VarSource;
use querymt::LLMParams;
use querymt_agent_services::process::{ProcessTree, kill_process_group};

/// All template variable names that are allowed in system prompts.
///
/// Used for strict validation at config load time.  Any variable not in this
/// list causes `validate_template` to return an error.
pub const KNOWN_TEMPLATE_VARS: &[&str] = &[
    // Working directory & git
    "cwd",
    "is_git",
    "git_tree",
    // Time
    "date",
    "datetime",
    "timezone",
    // Machine identity
    "platform",
    "os_version",
    "arch",
    "hostname",
    "username",
    "shell",
    "home_dir",
    "locale",
    // Agent / LLM
    "provider",
    "model",
    "agent_id",
    // Mesh
    "has_mesh",
];

/// All template function names that are allowed in system prompts.
///
/// - `available_commands(["rg", ...])` returns the names that **are** found
///   on the shell's `PATH`.
/// - `missing_commands(["gh", ...])` returns the names that are **definitely
///   not** found.
///
/// If the probe itself fails (shell cannot be spawned, timeout), a name is in
/// neither list, so templates never claim a tool is absent without evidence.
pub const KNOWN_TEMPLATE_FUNCTIONS: &[&str] = &["available_commands", "missing_commands"];

/// Upper bound for one shell probe (a login shell may source slow rc files).
const COMMAND_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Validate that a template string only references known variables.
/// Known template functions are accepted as well, and so are the engine's
/// built-in global functions (`range`, `dict`, `namespace`, ...): the
/// variable check is a syntax-only pass that cannot tell them apart from
/// variables. Filters (`| join`, `| default(...)`) and tests (`is defined`)
/// are not variables and need no allowance.
///
/// `declared` are the names the agent declares in `[agent.vars]` (merged
/// with the delegate's own for a delegate). `vars.<name>` is accepted for
/// each of them, a bare `vars` (iteration) is accepted, any other `vars.*`
/// path is an error, and so is a subscript on `vars` (`vars["x"]`).
///
/// Called at config load time.  Does **not** resolve values — templates stay
/// as literal strings in `LLMParams`.
///
/// No-ops for strings without `{{` or `{%` — plain prompts pass through
/// instantly without parsing overhead.
pub fn validate_template(content: &str, declared: &[&str]) -> Result<()> {
    if !content.contains("{{") && !content.contains("{%") {
        return Ok(());
    }

    let env = Environment::new();
    let tmpl = env
        .template_from_str(content)
        .map_err(|e| anyhow!("Template syntax error in system prompt: {e}"))?;

    let builtin_globals: Vec<&str> = env.globals().map(|(name, _)| name).collect();
    let known: HashSet<&str> = KNOWN_TEMPLATE_VARS
        .iter()
        .chain(KNOWN_TEMPLATE_FUNCTIONS)
        .copied()
        .chain(builtin_globals.iter().copied())
        .chain([VARS_NAME])
        .collect();
    let mut unknown: Vec<String> = Vec::new();
    let mut undeclared_vars: Vec<String> = Vec::new();
    for path in tmpl.undeclared_variables(true) {
        if let Some(rest) = path.strip_prefix("vars.") {
            let name = rest.split('.').next().unwrap_or(rest);
            if !declared.contains(&name) {
                undeclared_vars.push(format!("vars.{name}"));
            }
        } else if !known.contains(path.as_str()) {
            unknown.push(path);
        }
    }

    if !unknown.is_empty() {
        unknown.sort();
        return Err(anyhow!(
            "Unknown template variable(s): {}. Known: {}. Known functions: {}",
            unknown
                .iter()
                .map(|v| format!("{{{{ {v} }}}}"))
                .collect::<Vec<_>>()
                .join(", "),
            KNOWN_TEMPLATE_VARS.join(", "),
            KNOWN_TEMPLATE_FUNCTIONS.join(", "),
        ));
    }

    if !undeclared_vars.is_empty() {
        undeclared_vars.sort();
        undeclared_vars.dedup();
        let mut declared_sorted: Vec<&str> = declared.to_vec();
        declared_sorted.sort_unstable();
        return Err(anyhow!(
            "Undeclared template variable(s): {}. Declared vars: {}",
            undeclared_vars
                .iter()
                .map(|v| format!("{{{{ {v} }}}}"))
                .collect::<Vec<_>>()
                .join(", "),
            if declared_sorted.is_empty() {
                "none (declare them in `[agent.vars]`)".to_string()
            } else {
                declared_sorted.join(", ")
            },
        ));
    }

    if has_vars_subscript(content) {
        return Err(anyhow!(
            "Subscript on `vars` is not supported in system prompts: write `vars.<name>` \
             (for example `{{{{ vars.team }}}}`) instead of `vars[...]`"
        ));
    }

    Ok(())
}

/// The reserved template variable that holds the user-declared vars.
const VARS_NAME: &str = "vars";

/// Whether the template subscripts `vars` (`vars[...]`).
///
/// MiniJinja's reference scan reports only the bare name `vars` for a
/// subscript, so this reads the token stream: an identifier `vars` that is
/// not an attribute (`x.vars`) and is directly followed by `[`.
fn has_vars_subscript(content: &str) -> bool {
    use minijinja::machinery::{Token, tokenize};
    let mut previous_is_dot = false;
    let mut pending_vars = false;
    for token in tokenize(content, false, minijinja::syntax::SyntaxConfig::default()) {
        let Ok((token, _span)) = token else {
            // The template parsed, so a lexer error cannot happen; stay quiet.
            return false;
        };
        if pending_vars && matches!(token, Token::BracketOpen) {
            return true;
        }
        pending_vars = matches!(token, Token::Ident(VARS_NAME)) && !previous_is_dot;
        previous_is_dot = matches!(token, Token::Dot);
    }
    false
}

// ============================================================================
// User-declared vars
// ============================================================================

/// Most bytes a `file` or `command` var may hold, measured before trimming.
pub const MAX_VAR_VALUE_BYTES: usize = 65_536;

/// Upper bound for opening and reading one `file` var.
const VAR_FILE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a `command` var waits for its output to end after the command has
/// exited: a background process it left behind can hold the pipe open.
const VAR_OUTPUT_GRACE: Duration = Duration::from_millis(500);

/// The user-declared template variables of one agent (`[agent.vars]`, merged
/// with the delegate's own for a delegate) and the folder of the config file
/// that declared them.
///
/// Declarations only: values are resolved per session by
/// [`resolve_template_vars`].
#[derive(Debug, Clone, Default)]
pub struct TemplateVars {
    vars: BTreeMap<String, VarSource>,
    profile_dir: Option<PathBuf>,
    /// How many leading system prompt parts may read vars; `None` means all.
    /// Parts appended after the configured ones (the `.agents`
    /// `system-prompt.md` / `agents.md` bodies, repository content) neither
    /// select vars nor see them.
    config_parts: Option<usize>,
}

impl TemplateVars {
    /// Checks the declarations again (names, `timeout_sec`) because the Rust
    /// builders can fill them without deserializing, and refuses a relative
    /// `file` path so a path never depends on the process's working directory.
    pub fn new(vars: BTreeMap<String, VarSource>, profile_dir: Option<PathBuf>) -> Result<Self> {
        crate::config::validate_vars(&vars)?;
        for (name, source) in &vars {
            if let VarSource::File { file } = source
                && !file.is_absolute()
            {
                return Err(anyhow!(
                    "var '{name}': `file` path '{}' must be absolute (a config file's relative paths \
                     are anchored when it is loaded)",
                    file.display()
                ));
            }
        }
        Ok(Self {
            vars,
            profile_dir,
            config_parts: None,
        })
    }

    /// Lets only the first `count` system prompt parts read vars. Called
    /// before repository-supplied parts are appended to an agent's prompt, so
    /// that text can neither trigger a source nor read a value.
    pub fn limit_to_parts(mut self, count: usize) -> Self {
        self.config_parts = Some(count);
        self
    }

    /// How many leading system prompt parts may read vars (`None`: all).
    pub fn config_parts(&self) -> Option<usize> {
        self.config_parts
    }

    /// Sets the config folder passed to commands as `QMT_PROFILE_DIR`.
    pub fn with_profile_dir(mut self, profile_dir: Option<PathBuf>) -> Self {
        self.profile_dir = profile_dir;
        self
    }

    pub fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }

    /// The declared names.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.vars.keys().map(String::as_str)
    }

    pub fn get(&self, name: &str) -> Option<&VarSource> {
        self.vars.get(name)
    }
}

/// The declared names a set of system prompts reference.
///
/// A `vars.<name>` path selects that name, a bare `vars` (iteration, alias)
/// selects every declared name, and a string that does not parse is skipped:
/// unvalidated prompts exist, and `render` reports their syntax error.
fn referenced_var_names(
    vars: &TemplateVars,
    system: &[querymt::params::SystemPrompt],
) -> Vec<String> {
    if vars.is_empty() {
        return Vec::new();
    }
    let env = Environment::new();
    let mut selected: BTreeSet<String> = BTreeSet::new();
    let readable = vars.config_parts.unwrap_or(system.len());
    for part in system.iter().take(readable) {
        let text = part.text();
        if !text.contains("{{") && !text.contains("{%") {
            continue;
        }
        let Ok(tmpl) = env.template_from_str(text) else {
            continue;
        };
        for path in tmpl.undeclared_variables(true) {
            if path == VARS_NAME {
                selected.extend(vars.names().map(str::to_string));
            } else if let Some(rest) = path.strip_prefix("vars.") {
                let name = rest.split('.').next().unwrap_or(rest);
                if vars.get(name).is_some() {
                    selected.insert(name.to_string());
                }
            }
        }
    }
    selected.into_iter().collect()
}

/// Resolves the vars the `system` prompts reference, once each and all
/// together, for a session in `cwd`.
///
/// A source that fails leaves its name out of the result and logs a warning
/// naming it. Must run before the blocking template build: it reads files and
/// runs commands asynchronously.
pub async fn resolve_template_vars(
    vars: &TemplateVars,
    system: &[querymt::params::SystemPrompt],
    cwd: Option<&Path>,
    agent_id: &str,
) -> BTreeMap<String, String> {
    let names = referenced_var_names(vars, system);
    let resolutions = names.iter().filter_map(|name| {
        let source = vars.get(name)?;
        Some(async move {
            (
                name,
                resolve_var_source(source, cwd, vars.profile_dir.as_deref()).await,
            )
        })
    });
    let mut resolved = BTreeMap::new();
    for (name, result) in futures_util::future::join_all(resolutions).await {
        match result {
            Ok(value) => {
                resolved.insert(name.clone(), value);
            }
            Err(error) => {
                tracing::warn!(
                    agent_id,
                    var = name.as_str(),
                    error = error.as_str(),
                    "template var could not be resolved; it stays undefined"
                );
            }
        }
    }
    resolved
}

async fn resolve_var_source(
    source: &VarSource,
    cwd: Option<&Path>,
    profile_dir: Option<&Path>,
) -> Result<String, String> {
    match source {
        VarSource::Literal(text) => Ok(text.clone()),
        VarSource::Env { env, default } => match std::env::var(env) {
            Ok(value) => Ok(value),
            Err(std::env::VarError::NotPresent) => default
                .clone()
                .ok_or_else(|| format!("environment variable {env} is not set")),
            Err(std::env::VarError::NotUnicode(_)) => {
                Err(format!("environment variable {env} is not valid UTF-8"))
            }
        },
        VarSource::File { file } => {
            let bytes = read_var_file(file).await?;
            finish_var_value(bytes)
        }
        VarSource::Command {
            command,
            timeout_sec,
        } => {
            let timeout = Duration::from_secs(VarSource::effective_timeout_sec(*timeout_sec));
            let bytes = run_var_command(command, timeout, cwd, profile_dir).await?;
            finish_var_value(bytes)
        }
    }
}

/// Checks the size cap (before trimming) and the encoding of a file or
/// command value, then removes its trailing whitespace.
fn finish_var_value(bytes: Vec<u8>) -> Result<String, String> {
    if bytes.len() > MAX_VAR_VALUE_BYTES {
        return Err(format!("value is longer than {MAX_VAR_VALUE_BYTES} bytes"));
    }
    let text = String::from_utf8(bytes).map_err(|_| "value is not valid UTF-8".to_string())?;
    Ok(text.trim_end().to_string())
}

/// Reads at most `MAX_VAR_VALUE_BYTES + 1` bytes of a regular file within
/// [`VAR_FILE_TIMEOUT`].
///
/// On Unix the file is opened non-blocking and its type is checked on the open
/// handle: a plain `open` of a FIFO with no writer blocks a thread of the
/// blocking pool for good, and a check before the open could be raced.
/// Symlinks to regular files are followed; the flag has no effect on them.
async fn read_var_file(path: &Path) -> Result<Vec<u8>, String> {
    use tokio::io::AsyncReadExt;
    let read = async {
        let mut options = tokio::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        options.custom_flags(libc::O_NONBLOCK);
        let file = options
            .open(path)
            .await
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        let metadata = file
            .metadata()
            .await
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if !metadata.is_file() {
            return Err(format!("{} is not a regular file", path.display()));
        }
        let mut buf = Vec::new();
        file.take(MAX_VAR_VALUE_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .await
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Ok(buf)
    };
    tokio::time::timeout(VAR_FILE_TIMEOUT, read)
        .await
        .map_err(|_| {
            format!(
                "reading {} took longer than {} s",
                path.display(),
                VAR_FILE_TIMEOUT.as_secs()
            )
        })?
}

/// Runs `command` through the platform shell and returns its standard output.
///
/// stdin and stderr are null. One timeout covers the read and the wait. On a
/// timeout, a read error, more than [`MAX_VAR_VALUE_BYTES`] of output, or the
/// call being dropped, the command's whole process tree is killed before the
/// shell is reaped (see [`ProcessTree`]). A command that exits is not killed,
/// so what it left in the background keeps running; once it has exited, output
/// still held open by such a process is waited for at most [`VAR_OUTPUT_GRACE`].
async fn run_var_command(
    command: &str,
    timeout: Duration,
    cwd: Option<&Path>,
    profile_dir: Option<&Path>,
) -> Result<Vec<u8>, String> {
    use tokio::io::AsyncReadExt;
    use tokio::time::Instant as TokioInstant;

    let mut cmd = querymt_agent_services::process::shell_command(command);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    if let Some(dir) = profile_dir {
        cmd.env("QMT_PROFILE_DIR", dir);
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start the command: {e}"))?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.start_kill();
        return Err("cannot capture the command's output".to_string());
    };
    // Declared after `child` so it drops first: dropping this future kills the
    // whole process group, not just the shell `kill_on_drop` reaches. The child
    // is only reaped by `wait`, after any kill: the unreaped shell keeps its
    // pid, the process group id, reserved. Disarmed once `wait` has reaped it.
    let mut tree = ProcessTree::new(child.id());

    enum Stopped {
        TooLarge,
        Failed(String),
    }
    let run = async {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut status = None;
        // Armed when the command exits: how long output that a leftover
        // background process keeps open is still waited for.
        let grace = tokio::time::sleep(timeout);
        tokio::pin!(grace);
        loop {
            tokio::select! {
                read = stdout.read(&mut chunk) => match read {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.len() > MAX_VAR_VALUE_BYTES {
                            return Err(Stopped::TooLarge);
                        }
                    }
                    Err(e) => {
                        return Err(Stopped::Failed(format!(
                            "cannot read the command's output: {e}"
                        )));
                    }
                },
                waited = child.wait(), if status.is_none() => {
                    // Reaped: the process group id is no longer reserved.
                    tree.disarm();
                    status = Some(waited.map_err(|e| {
                        Stopped::Failed(format!("cannot wait for the command: {e}"))
                    })?);
                    grace.as_mut().reset(TokioInstant::now() + VAR_OUTPUT_GRACE);
                }
                () = &mut grace, if status.is_some() => break,
            }
        }
        let status = match status {
            Some(status) => status,
            None => {
                let status = child
                    .wait()
                    .await
                    .map_err(|e| Stopped::Failed(format!("cannot wait for the command: {e}")))?;
                tree.disarm();
                status
            }
        };
        if status.success() {
            Ok(buf)
        } else {
            Err(Stopped::Failed(format!("the command failed: {status}")))
        }
    };
    let outcome = tokio::time::timeout(timeout, run).await;
    let failure = match outcome {
        Ok(Ok(buf)) => return Ok(buf),
        Ok(Err(Stopped::Failed(message))) => message,
        Ok(Err(Stopped::TooLarge)) => {
            format!("the command printed more than {MAX_VAR_VALUE_BYTES} bytes")
        }
        Err(_) => format!("the command did not finish within {} s", timeout.as_secs()),
    };
    // A no-op when the shell was already reaped; otherwise (timeout, oversize
    // output, a read error) the command and what it started must stop.
    tree.kill();
    let _ = child.start_kill();
    drop(stdout);
    let _ = child.wait().await;
    Err(failure)
}

// ============================================================================
// Session context
// ============================================================================

/// Session-scoped template context.
///
/// Built once per session creation via [`SessionTemplateContextBuilder`] and
/// used to render all system prompt template strings before writing the
/// resolved config to the database.
///
/// Construct with [`SessionTemplateContext::builder()`].
#[derive(Debug, Clone)]
pub struct SessionTemplateContext {
    // Working directory & git
    pub cwd: String,
    pub is_git: String,
    pub git_tree: String,
    // Time
    pub date: String,
    pub datetime: String,
    pub timezone: String,
    // Machine identity
    pub platform: String,
    pub os_version: String,
    pub arch: String,
    pub hostname: String,
    pub username: String,
    pub shell: String,
    pub home_dir: String,
    pub locale: String,
    // Agent / LLM
    pub provider: String,
    pub model: String,
    pub agent_id: String,
    // Mesh
    pub has_mesh: String,
    /// Resolved user-declared vars, read in templates as `vars.<name>`. Always
    /// passed to the renderer, even when empty, so an undefined name prints as
    /// empty text and works with `| default(...)`.
    vars: BTreeMap<String, String>,
    /// How many leading system parts [`resolve_params`](Self::resolve_params)
    /// renders with `vars`; later parts get an empty map. `None`: all parts.
    vars_parts: Option<usize>,
    /// Memoised `command -v` results (`Some(true)` = found, `Some(false)` =
    /// not found, `None` = probe failed), shared by `available_commands` /
    /// `missing_commands` so a session probes each tool name at most once —
    /// including when the probe fails or times out.
    ///
    /// Clones share the cache; results are scoped by `cwd`, so a clone with a
    /// different working directory probes independently.
    command_cache: CommandCache,
}

/// Command availability per working directory, then per command name.
type CommandCache = Arc<Mutex<HashMap<String, HashMap<String, Option<bool>>>>>;

impl SessionTemplateContext {
    /// Start building a [`SessionTemplateContext`].
    pub fn builder() -> SessionTemplateContextBuilder {
        SessionTemplateContextBuilder::default()
    }

    /// Pre-record command availability for this context's `cwd`, so the
    /// listed names are answered without probing the shell.
    ///
    /// Intended for tests that need deterministic `available_commands` /
    /// `missing_commands` output.
    #[doc(hidden)]
    pub fn with_command_availability<'a>(
        self,
        entries: impl IntoIterator<Item = (&'a str, Option<bool>)>,
    ) -> Self {
        {
            let mut cache = self.command_cache.lock();
            let scoped = cache.entry(self.cwd.clone()).or_default();
            for (name, state) in entries {
                scoped.insert(name.to_string(), state);
            }
        }
        self
    }

    /// Render a template string with the session context.
    ///
    /// Returns the original string unchanged if it contains no `{{` or `{%`
    /// (fast path for plain prompts — avoids a parse + render round-trip).
    pub fn render(&self, content: &str) -> Result<String> {
        self.render_with_vars(content, &self.vars)
    }

    fn render_with_vars(&self, content: &str, vars: &BTreeMap<String, String>) -> Result<String> {
        if !content.contains("{{") && !content.contains("{%") {
            return Ok(content.to_string());
        }

        let mut env = Environment::new();
        self.register_functions(&mut env);
        let tmpl = env.template_from_str(content)?;
        Ok(tmpl.render(context! {
            cwd        => &self.cwd,
            is_git     => &self.is_git,
            git_tree   => &self.git_tree,
            date       => &self.date,
            datetime   => &self.datetime,
            timezone   => &self.timezone,
            platform   => &self.platform,
            os_version => &self.os_version,
            arch       => &self.arch,
            hostname   => &self.hostname,
            username   => &self.username,
            shell      => &self.shell,
            home_dir   => &self.home_dir,
            locale     => &self.locale,
            provider   => &self.provider,
            model      => &self.model,
            agent_id   => &self.agent_id,
            has_mesh   => &self.has_mesh,
            vars       => vars,
        })?)
    }

    /// Register the template functions listed in [`KNOWN_TEMPLATE_FUNCTIONS`].
    ///
    /// Probing is lazy: the shell is only consulted when a template actually
    /// calls one of the functions.
    fn register_functions(&self, env: &mut Environment<'_>) {
        let probe = CommandProbe {
            cwd: self.cwd.clone(),
            cache: Arc::clone(&self.command_cache),
        };
        let available = probe.clone();
        env.add_function("available_commands", move |names: Vec<String>| {
            available.lookup(&names, true)
        });
        env.add_function("missing_commands", move |names: Vec<String>| {
            probe.lookup(&names, false)
        });
    }

    /// Clone an `LLMParams` with all system prompt strings rendered.
    ///
    /// Non-system fields are copied unchanged.
    pub fn resolve_params(&self, config: &LLMParams) -> Result<LLMParams> {
        let mut resolved = config.clone();
        let no_vars = BTreeMap::new();
        let readable = self.vars_parts.unwrap_or(config.system.len());
        let rendered: Result<Vec<querymt::params::SystemPrompt>> = config
            .system
            .iter()
            .enumerate()
            .map(|(index, s)| {
                let vars = if index < readable {
                    &self.vars
                } else {
                    &no_vars
                };
                Ok(querymt::params::SystemPrompt::Hinted {
                    text: self.render_with_vars(s.text(), vars)?,
                    cache: s.cache().cloned(),
                })
            })
            .collect();
        resolved.system = rendered?;
        Ok(resolved)
    }
}

// ============================================================================
// Builder
// ============================================================================

/// Builder for [`SessionTemplateContext`].
///
/// Collects session-specific and machine-specific values, then calls
/// [`build`](SessionTemplateContextBuilder::build) to produce the context.
///
/// Machine-level values (hostname, arch, os version, timezone, …) are
/// collected automatically from the environment when `build()` is called.
/// Only session-specific values need to be supplied explicitly.
///
/// # Example
///
/// ```no_run
/// use querymt_agent_config::template::SessionTemplateContext;
///
/// let ctx = SessionTemplateContext::builder()
///     .cwd("/home/user/project")
///     .provider("anthropic")
///     .model("claude-opus-4-5")
///     .agent_id("coder")
///     .has_mesh(true)
///     .build();
/// ```
#[derive(Default)]
pub struct SessionTemplateContextBuilder {
    cwd: Option<PathBuf>,
    provider: Option<String>,
    model: Option<String>,
    agent_id: Option<String>,
    has_mesh: bool,
    vars: BTreeMap<String, String>,
    vars_parts: Option<usize>,
}

impl SessionTemplateContextBuilder {
    /// Set the working directory.
    ///
    /// Falls back to `std::env::current_dir()` then `"."` if not set.
    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Set the LLM provider name (e.g. `"anthropic"`).
    pub fn provider(mut self, p: impl Into<String>) -> Self {
        self.provider = Some(p.into());
        self
    }

    /// Set the model name (e.g. `"claude-opus-4-5"`).
    pub fn model(mut self, m: impl Into<String>) -> Self {
        self.model = Some(m.into());
        self
    }

    /// Set the agent identifier used for `{{ agent_id }}`.
    pub fn agent_id(mut self, id: impl Into<String>) -> Self {
        self.agent_id = Some(id.into());
        self
    }

    /// Indicate whether this node is part of a libp2p mesh.
    pub fn has_mesh(mut self, v: bool) -> Self {
        self.has_mesh = v;
        self
    }

    /// Set the resolved user-declared vars (see [`resolve_template_vars`]).
    pub fn vars(mut self, vars: BTreeMap<String, String>) -> Self {
        self.vars = vars;
        self
    }

    /// Let only the first `count` system parts read `vars` in
    /// [`SessionTemplateContext::resolve_params`] (`None`: all parts). See
    /// [`TemplateVars::config_parts`].
    pub fn vars_parts(mut self, count: Option<usize>) -> Self {
        self.vars_parts = count;
        self
    }

    /// Collect all values and produce a [`SessionTemplateContext`].
    ///
    /// Machine-level values (hostname, arch, os version, timezone, etc.) are
    /// read from the environment here. This involves a small number of
    /// subprocess calls (e.g. `sw_vers` on macOS) — expected overhead is
    /// under 50 ms total and happens once per session creation.
    pub fn build(self) -> SessionTemplateContext {
        // Covers the git walk and machine-identity subprocesses (`sw_vers`, ...),
        // so their cost can be told apart from the command probe's.
        let _span = tracing::info_span!("agent.session.template.context_build").entered();

        // ── CWD ──────────────────────────────────────────────────────────────
        let effective_cwd = self
            .cwd
            .as_deref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| ".".to_string())
            });

        // ── Git ───────────────────────────────────────────────────────────────
        let cwd_path = self.cwd.as_deref();
        let git_root = cwd_path.map(is_git_repo).unwrap_or(false);
        let git_tree = if git_root {
            cwd_path.map(|p| get_git_tree(p, 50)).unwrap_or_default()
        } else {
            String::new()
        };

        // ── Time ─────────────────────────────────────────────────────────────
        let now =
            time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());

        let date = format!(
            "{:04}-{:02}-{:02}",
            now.year(),
            now.month() as u8,
            now.day(),
        );
        let datetime = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            now.year(),
            now.month() as u8,
            now.day(),
            now.hour(),
            now.minute(),
            now.second(),
        );
        let timezone = iana_time_zone::get_timezone().unwrap_or_else(|_| {
            // Fall back to a numeric UTC offset string, e.g. "+02:00"
            let offset = now.offset();
            format!(
                "{:+03}:{:02}",
                offset.whole_hours(),
                offset.minutes_past_hour().unsigned_abs(),
            )
        });

        // ── Machine identity ─────────────────────────────────────────────────
        let platform = std::env::consts::OS.to_string();
        let os_version = get_os_version();
        let arch = std::env::consts::ARCH.to_string();
        let hostname = get_hostname();
        let username = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_default();
        let shell = std::env::var("SHELL").unwrap_or_default();
        let home_dir = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_default();
        let locale = std::env::var("LANG")
            .or_else(|_| std::env::var("LC_ALL"))
            .unwrap_or_default();

        SessionTemplateContext {
            cwd: effective_cwd,
            is_git: if git_root { "yes" } else { "no" }.to_string(),
            git_tree,
            date,
            datetime,
            timezone,
            platform,
            os_version,
            arch,
            hostname,
            username,
            shell,
            home_dir,
            locale,
            provider: self.provider.unwrap_or_else(|| "unknown".to_string()),
            model: self.model.unwrap_or_else(|| "unknown".to_string()),
            agent_id: self.agent_id.unwrap_or_else(|| "agent".to_string()),
            has_mesh: if self.has_mesh { "yes" } else { "no" }.to_string(),
            vars: self.vars,
            vars_parts: self.vars_parts,
            command_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

// ============================================================================
// System info helpers
// ============================================================================

/// Read the local hostname.
///
/// Checks `$HOSTNAME` first (cheap), then falls back to running the
/// `hostname` command (one subprocess).
fn get_hostname() -> String {
    if let Ok(h) = std::env::var("HOSTNAME")
        && !h.is_empty()
    {
        return h;
    }
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Return a human-readable OS version string.
///
/// - macOS: `"macOS 15.5"` via `sw_vers -productVersion`
/// - Linux: `PRETTY_NAME` from `/etc/os-release`
/// - Other: falls back to `std::env::consts::OS`
fn get_os_version() -> String {
    #[cfg(target_os = "macos")]
    {
        let version = std::process::Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        format!("macOS {version}")
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(contents) = std::fs::read_to_string("/etc/os-release") {
            for line in contents.lines() {
                if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
                    return rest.trim_matches('"').to_string();
                }
            }
        }
        "Linux".to_string()
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        std::env::consts::OS.to_string()
    }
}

// ============================================================================
// Command availability probe
// ============================================================================

/// Backs the `available_commands` / `missing_commands` template functions.
///
/// Availability is determined the same way the `shell` tool would run a
/// command (`sh -lc`), so the answer reflects what the agent can actually
/// execute — not just the `PATH` of the agent process.
#[derive(Clone)]
struct CommandProbe {
    cwd: String,
    cache: CommandCache,
}

impl CommandProbe {
    /// Return the entries of `names` whose cached availability equals
    /// `present`, probing the shell first for names not seen before.
    ///
    /// Invalid names (anything but `[A-Za-z0-9._+-]`, or a leading `-`) are
    /// never probed and appear in neither result. If the probe fails, the
    /// affected names are recorded as unknown (so they are not probed again)
    /// and appear in neither result.
    fn lookup(&self, names: &[String], present: bool) -> Vec<String> {
        let mut guard = self.cache.lock();
        let cache = guard.entry(self.cwd.clone()).or_default();

        let mut unknown: Vec<&str> = names
            .iter()
            .map(String::as_str)
            .filter(|n| is_valid_command_name(n) && !cache.contains_key(*n))
            .collect();
        unknown.sort_unstable();
        unknown.dedup();

        if !unknown.is_empty() {
            // Only cache misses are traced: they are the ones that spawn a
            // subprocess. Cache hits are a map lookup and add no span.
            let span = tracing::info_span!(
                "agent.session.template.command_probe",
                probe.method = PROBE_METHOD,
                probe.requested = names.len(),
                probe.probed = unknown.len(),
                probe.found = tracing::field::Empty,
                probe.outcome = tracing::field::Empty,
            );
            let found = span.in_scope(|| probe_commands(&unknown, &self.cwd));
            match &found {
                Ok(f) => {
                    span.record("probe.found", f.len());
                    span.record("probe.outcome", "ok");
                }
                Err(failure) => {
                    span.record("probe.outcome", failure.as_str());
                }
            }
            for name in unknown {
                let state = found.as_ref().ok().map(|f| f.contains(name));
                cache.insert(name.to_string(), state);
            }
        }

        names
            .iter()
            .filter(|n| cache.get(n.as_str()) == Some(&Some(present)))
            .cloned()
            .collect()
    }
}

/// Command names are passed to a shell, so only a conservative character set
/// is accepted.
fn is_valid_command_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
}

/// How the command probe resolves names, recorded on the probe span.
const PROBE_METHOD: &str = if cfg!(windows) { "where" } else { "sh -lc" };

/// Why a command probe produced no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeFailure {
    /// The probe process could not be started.
    SpawnFailed,
    /// The probe's stdout pipe could not be set up for non-blocking reads.
    PipeSetupFailed,
    /// The probe did not exit before the deadline (slow login shell, ...).
    Timeout,
    /// Waiting on the probe process failed.
    WaitFailed,
    /// The probe exited unsuccessfully.
    NonZeroExit,
    /// The probe exited, but a background process kept its stdout open past
    /// the grace period.
    PipeGraceExceeded,
    /// The probe wrote more stdout than any valid answer could need.
    OutputTooLarge,
    /// The probe exited without reporting completion (a login-shell rc file
    /// exited or `exec`ed another program before the lookup ran).
    Incomplete,
}

impl ProbeFailure {
    fn as_str(self) -> &'static str {
        match self {
            Self::SpawnFailed => "spawn_failed",
            Self::PipeSetupFailed => "pipe_setup_failed",
            Self::Timeout => "timeout",
            Self::WaitFailed => "wait_failed",
            Self::NonZeroExit => "nonzero_exit",
            Self::PipeGraceExceeded => "pipe_grace_exceeded",
            Self::OutputTooLarge => "output_too_large",
            Self::Incomplete => "incomplete",
        }
    }
}

/// Ask the shell which of `names` resolve to a command.
///
/// Returns an error when the probe could not be completed (spawn failure,
/// timeout, abnormal exit) so callers do not treat that as "not installed".
fn probe_commands(names: &[&str], cwd: &str) -> Result<HashSet<String>, ProbeFailure> {
    let in_cwd = |cmd: &mut Command| {
        if !cwd.is_empty() && Path::new(cwd).is_dir() {
            cmd.current_dir(cwd);
        }
    };

    if cfg!(windows) {
        // `cmd` has no `command -v`; `where` exits 0 when the name resolves.
        let mut found = HashSet::new();
        for name in names {
            let mut cmd = Command::new("where");
            cmd.arg(name);
            in_cwd(&mut cmd);
            let (ok, _) = run_probe(cmd, COMMAND_PROBE_TIMEOUT, PROBE_OUTPUT_SLACK)?;
            if ok {
                found.insert((*name).to_string());
            }
        }
        return Ok(found);
    }

    // Names are passed as positional parameters, never interpolated into the
    // script. A login shell (`-l`) matches how the `shell` tool starts.
    //
    // The login shell's rc files share stdout with the lookup, so every result
    // is framed with a per-probe token (`<token> found <name>`), and a final
    // `<token> done` record proves the lookup actually ran to completion. Each
    // record starts on a fresh line in case rc output lacks a trailing newline.
    let token = format!("qmt-probe-{}", uuid::Uuid::new_v4().simple());
    let mut cmd = Command::new("sh");
    cmd.args([
        "-lc",
        r#"t=$1; shift; for c in "$@"; do command -v "$c" >/dev/null 2>&1 && printf '\n%s found %s\n' "$t" "$c"; done; printf '\n%s done\n' "$t"; exit 0"#,
        "sh",
        token.as_str(),
    ]);
    cmd.args(names);
    in_cwd(&mut cmd);

    // Room for every requested name's record plus the completion record, plus
    // slack for whatever the login shell's rc files print.
    let record = token.len() + "\n found \n".len();
    let max_output =
        names.iter().map(|n| n.len() + record).sum::<usize>() + record + PROBE_OUTPUT_SLACK;
    let (ok, stdout) = run_probe(cmd, COMMAND_PROBE_TIMEOUT, max_output)?;
    if !ok {
        return Err(ProbeFailure::NonZeroExit);
    }
    parse_probe_output(&stdout, &token, names)
}

/// Extract the names reported found from framed probe output.
///
/// Only records carrying `token` count; anything else a login shell prints
/// (rc-file banners, ...) is ignored. Without the completion record the
/// lookup did not run to the end, so nothing may be reported as missing.
fn parse_probe_output(
    stdout: &str,
    token: &str,
    names: &[&str],
) -> Result<HashSet<String>, ProbeFailure> {
    let wanted: HashSet<&str> = names.iter().copied().collect();
    let mut found = HashSet::new();
    let mut complete = false;
    for line in stdout.lines() {
        let Some(record) = line
            .trim_end()
            .strip_prefix(token)
            .and_then(|r| r.strip_prefix(' '))
        else {
            continue;
        };
        if record == "done" {
            complete = true;
        } else if let Some(name) = record.strip_prefix("found ")
            && wanted.contains(name)
        {
            found.insert(name.to_string());
        }
    }
    if complete {
        Ok(found)
    } else {
        Err(ProbeFailure::Incomplete)
    }
}

/// Run `cmd` with a deadline, returning `(exit_success, stdout)`.
///
/// Returns a [`ProbeFailure`] on spawn failure, timeout, or more than
/// `max_output` bytes of stdout (the child's process group is killed). stdout
/// is drained without blocking from the polling loop itself, so no reader
/// thread can outlive the deadline.
fn run_probe(
    mut cmd: Command,
    timeout: Duration,
    max_output: usize,
) -> Result<(bool, String), ProbeFailure> {
    cmd.stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own process group, so a timeout can also kill anything the shell's
        // rc files started in the background.
        cmd.stdout(Stdio::piped()).process_group(0);
    }
    #[cfg(not(unix))]
    cmd.stdout(Stdio::null());

    let mut child = cmd.spawn().map_err(|_| ProbeFailure::SpawnFailed)?;
    let mut stdout = match StdoutDrain::new(&mut child, max_output) {
        Some(drain) => drain,
        None => {
            kill_probe(&mut child);
            return Err(ProbeFailure::PipeSetupFailed);
        }
    };

    // The shell is never reaped before its process group has been killed:
    // while it is unreaped, its pid (= the group id) cannot be reused, so the
    // kill reaches only the probe's own processes.
    let deadline = Instant::now() + timeout;
    loop {
        if let Err(failure) = stdout.drain() {
            kill_probe(&mut child);
            return Err(failure);
        }
        match has_exited(&mut child) {
            Ok(true) => break,
            Ok(false) if Instant::now() < deadline => std::thread::sleep(PROBE_POLL_INTERVAL),
            Ok(false) => {
                kill_probe(&mut child);
                return Err(ProbeFailure::Timeout);
            }
            Err(_) => {
                kill_probe(&mut child);
                return Err(ProbeFailure::WaitFailed);
            }
        }
    }

    // A background process spawned by an rc file may keep the pipe open after
    // the shell exits; do not wait for it indefinitely.
    let grace = Instant::now() + Duration::from_millis(500);
    let drained = loop {
        if let Err(failure) = stdout.drain() {
            break Err(failure);
        }
        if stdout.eof {
            break Ok(());
        }
        if Instant::now() >= grace {
            break Err(ProbeFailure::PipeGraceExceeded);
        }
        std::thread::sleep(PROBE_POLL_INTERVAL);
    };

    // Whatever the outcome, leftover group members (rc-file background jobs,
    // including ones that closed stdout) must not outlive the probe. Killing
    // the group happens before the shell is reaped, per the note above.
    kill_process_group(child.id());
    let status = child.wait().map_err(|_| ProbeFailure::WaitFailed)?;
    drained?;
    Ok((
        status.success(),
        String::from_utf8_lossy(&stdout.buf).into_owned(),
    ))
}

/// Whether the probe has exited, without reaping it on Unix.
///
/// The unreaped (zombie) shell keeps its pid, and with it the process group
/// id, reserved until [`std::process::Child::wait`] reaps it.
#[cfg(unix)]
fn has_exited(child: &mut std::process::Child) -> std::io::Result<bool> {
    let pid = libc::id_t::from(child.id());
    loop {
        // SAFETY: an all-zero `siginfo_t` is a valid value.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid, writable `siginfo_t` for the call.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            // With `WNOHANG`, a child that has not exited leaves `si_pid` zero.
            // SAFETY: `waitid` succeeded, so `info` holds child-status data.
            return Ok(unsafe { info.si_pid() } != 0);
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

#[cfg(not(unix))]
fn has_exited(child: &mut std::process::Child) -> std::io::Result<bool> {
    child.try_wait().map(|status| status.is_some())
}

const PROBE_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Extra stdout allowed beyond the requested names (rc-file banners, ...).
const PROBE_OUTPUT_SLACK: usize = 64 * 1024;

/// Most stdout bytes read in one drain pass, so a writer that never pauses
/// cannot keep the polling loop from checking the deadline.
#[cfg(unix)]
const PROBE_DRAIN_PASS_BYTES: usize = 64 * 1024;

/// Kill a probe child (and, on Unix, its whole process group) and reap it.
fn kill_probe(child: &mut std::process::Child) {
    // The child is not reaped yet, so its pid is still the id of the process
    // group it leads (`process_group(0)`).
    kill_process_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// Non-blocking reader for a probe's stdout, drained from the polling loop so
/// a chatty rc file can never fill the pipe and nothing outlives the probe.
struct StdoutDrain {
    #[cfg(unix)]
    pipe: std::process::ChildStdout,
    /// Most bytes `buf` may hold before the probe is abandoned.
    #[cfg(unix)]
    limit: usize,
    buf: Vec<u8>,
    eof: bool,
}

impl StdoutDrain {
    #[cfg(unix)]
    fn new(child: &mut std::process::Child, limit: usize) -> Option<Self> {
        use std::os::fd::AsRawFd;
        let pipe = child.stdout.take()?;
        let fd = pipe.as_raw_fd();
        // SAFETY: `fd` is an open descriptor owned by `pipe` for this scope.
        let ok = unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
        };
        ok.then(|| Self {
            pipe,
            limit,
            buf: Vec::new(),
            eof: false,
        })
    }

    /// stdout is discarded on non-Unix targets (`where` only reports via its
    /// exit code), so there is nothing to read.
    #[cfg(not(unix))]
    fn new(_child: &mut std::process::Child, _limit: usize) -> Option<Self> {
        Some(Self {
            buf: Vec::new(),
            eof: true,
        })
    }

    /// Read what is currently available without blocking, at most
    /// [`PROBE_DRAIN_PASS_BYTES`] per call. Fails once more than `limit`
    /// bytes have been read in total.
    #[cfg(unix)]
    fn drain(&mut self) -> Result<(), ProbeFailure> {
        use std::io::{ErrorKind, Read};
        let mut chunk = [0u8; 4096];
        let mut read = 0;
        while !self.eof && read < PROBE_DRAIN_PASS_BYTES {
            match self.pipe.read(&mut chunk) {
                Ok(0) => self.eof = true,
                Ok(n) => {
                    read += n;
                    self.buf.extend_from_slice(&chunk[..n]);
                    if self.buf.len() > self.limit {
                        return Err(ProbeFailure::OutputTooLarge);
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => self.eof = true,
            }
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn drain(&mut self) -> Result<(), ProbeFailure> {
        Ok(())
    }
}

// ============================================================================
// Git helpers
// ============================================================================

/// Walk up ancestor directories looking for a `.git` entry.
///
/// Returns `true` if `path` itself or any ancestor contains `.git`.
pub(crate) fn is_git_repo(path: &Path) -> bool {
    let mut current = path;
    loop {
        if current.join(".git").exists() {
            return true;
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => return false,
        }
    }
}

/// Walk the HEAD commit tree using the embedded `gix` client and return up to
/// `max_entries` file paths joined by `\n`.
///
/// Returns an empty string on any error (not a git repo, no commits, …).
pub(crate) fn get_git_tree(cwd: &Path, max_entries: usize) -> String {
    let mut files: Vec<String> = Vec::new();
    if collect_git_tree_files(cwd, max_entries, &mut files).is_err() {
        return String::new();
    }
    files.join("\n")
}

/// Inner fallible helper so the caller can stay infallible.
fn collect_git_tree_files(
    cwd: &Path,
    max_entries: usize,
    out: &mut Vec<String>,
) -> anyhow::Result<()> {
    let repo = gix::discover(cwd)?;
    let head_commit = repo.head_commit()?;
    let tree = head_commit.tree()?;
    collect_tree_recursive(&tree, "", max_entries, out);
    Ok(())
}

/// Recursively walk a `gix::Tree`, appending file paths (relative to the repo
/// root) to `out`.  Stops early once `max_entries` paths have been collected.
fn collect_tree_recursive(
    tree: &gix::Tree<'_>,
    prefix: &str,
    max_entries: usize,
    out: &mut Vec<String>,
) {
    for entry_result in tree.iter() {
        if out.len() >= max_entries {
            break;
        }
        let entry = match entry_result {
            Ok(e) => e,
            Err(_) => continue,
        };
        let name = match std::str::from_utf8(entry.filename().as_ref()) {
            Ok(n) => n,
            Err(_) => continue,
        };
        let full_path = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{}/{}", prefix, name)
        };

        if entry.mode().is_tree() {
            if let Ok(obj) = entry.object()
                && let Ok(sub_tree) = obj.try_into_tree()
            {
                collect_tree_recursive(&sub_tree, &full_path, max_entries, out);
            }
        } else if entry.mode().is_blob() || entry.mode().is_blob_or_symlink() {
            out.push(full_path);
        }
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    // -- validate_template ----------------------------------------------------

    #[test]
    fn test_validate_known_vars() {
        let tmpl = KNOWN_TEMPLATE_VARS
            .iter()
            .map(|v| format!("{{{{ {v} }}}}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            validate_template(&tmpl, &[]).is_ok(),
            "all known vars should pass"
        );
    }

    #[test]
    fn test_validate_unknown_var() {
        let err = validate_template("Hello {{ unknown_thing }}", &[]).unwrap_err();
        assert!(
            err.to_string().contains("unknown_thing"),
            "error should name the unknown variable: {err}"
        );
    }

    #[test]
    fn test_validate_syntax_error() {
        let err = validate_template("{{ unclosed", &[]).unwrap_err();
        assert!(
            err.to_string().to_lowercase().contains("syntax")
                || err.to_string().to_lowercase().contains("error")
                || err.to_string().to_lowercase().contains("template"),
            "should report a template error: {err}"
        );
    }

    #[test]
    fn test_validate_no_templates() {
        assert!(validate_template("Just a plain system prompt.", &[]).is_ok());
        assert!(validate_template("", &[]).is_ok());
    }

    #[test]
    fn test_validate_conditional() {
        let tmpl = r#"{% if is_git == "yes" %}git{% endif %}"#;
        assert!(validate_template(tmpl, &[]).is_ok());
    }

    #[test]
    fn test_validate_mixed_known_unknown() {
        let err = validate_template("{{ model }} {{ bad_var }}", &[]).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("bad_var"), "should mention bad_var: {msg}");
        assert!(
            !msg.contains("model") || msg.contains("Known:"),
            "should not flag known var"
        );
    }

    #[test]
    fn test_validate_accepts_builtin_filters_tests_and_globals() {
        for tmpl in [
            r#"{{ model | upper }} {{ available_commands(["rg"]) | join(", ") }}"#,
            r#"{{ locale | default("en_US", true) }}"#,
            r#"{% if shell is defined and shell | length > 0 %}{{ shell }}{% endif %}"#,
            r#"{% for i in range(3) %}{{ i }}{% endfor %}"#,
            r#"{% set ns = namespace(n=0) %}{{ dict(a=1).a }}{{ ns.n }}"#,
        ] {
            assert!(
                validate_template(tmpl, &[]).is_ok(),
                "{tmpl} should pass: {:?}",
                validate_template(tmpl, &[]).err()
            );
        }
    }

    #[test]
    fn test_validate_still_rejects_unknown_var_in_filter_args() {
        let err = validate_template(r#"{{ model | default(fallback) }}"#, &[]).unwrap_err();
        assert!(err.to_string().contains("fallback"), "{err}");
    }

    // -- builder --------------------------------------------------------------

    fn make_ctx() -> SessionTemplateContext {
        SessionTemplateContext::builder()
            .provider("anthropic")
            .model("claude-3-5-sonnet")
            .agent_id("planner")
            .build()
    }

    /// Cached availability of `name` for `ctx`'s working directory.
    fn cached(ctx: &SessionTemplateContext, name: &str) -> Option<Option<bool>> {
        ctx.command_cache
            .lock()
            .get(&ctx.cwd)
            .and_then(|scoped| scoped.get(name).copied())
    }

    /// Number of cached names across all working directories.
    fn cached_count(ctx: &SessionTemplateContext) -> usize {
        ctx.command_cache.lock().values().map(HashMap::len).sum()
    }

    #[test]
    fn test_builder_defaults() {
        let ctx = SessionTemplateContext::builder().build();
        assert_eq!(ctx.provider, "unknown");
        assert_eq!(ctx.model, "unknown");
        assert_eq!(ctx.agent_id, "agent");
        assert_eq!(ctx.has_mesh, "no");
    }

    #[test]
    fn test_builder_with_values() {
        let dir = TempDir::new().unwrap();
        let ctx = SessionTemplateContext::builder()
            .cwd(dir.path())
            .provider("openai")
            .model("gpt-4o")
            .agent_id("coder")
            .has_mesh(true)
            .build();
        assert_eq!(ctx.provider, "openai");
        assert_eq!(ctx.model, "gpt-4o");
        assert_eq!(ctx.agent_id, "coder");
        assert_eq!(ctx.cwd, dir.path().display().to_string());
        assert_eq!(ctx.has_mesh, "yes");
    }

    #[test]
    fn test_builder_machine_fields_non_empty() {
        let ctx = SessionTemplateContext::builder().build();
        assert!(!ctx.hostname.is_empty(), "hostname should be non-empty");
        assert!(!ctx.arch.is_empty(), "arch should be non-empty");
        assert!(!ctx.os_version.is_empty(), "os_version should be non-empty");
        assert!(!ctx.platform.is_empty(), "platform should be non-empty");
        assert!(!ctx.timezone.is_empty(), "timezone should be non-empty");
    }

    #[test]
    fn test_builder_platform_is_known() {
        let ctx = SessionTemplateContext::builder().build();
        assert!(
            ctx.platform == "linux" || ctx.platform == "macos" || ctx.platform == "windows",
            "unexpected platform: {}",
            ctx.platform
        );
    }

    #[test]
    fn test_builder_date_format() {
        let ctx = SessionTemplateContext::builder().build();
        let parts: Vec<&str> = ctx.date.split('-').collect();
        assert_eq!(parts.len(), 3, "date should be YYYY-MM-DD: {}", ctx.date);
        assert_eq!(parts[0].len(), 4);
        assert_eq!(parts[1].len(), 2);
        assert_eq!(parts[2].len(), 2);
    }

    #[test]
    fn test_builder_has_mesh_false_by_default() {
        let ctx = SessionTemplateContext::builder().build();
        assert_eq!(ctx.has_mesh, "no");
    }

    #[test]
    fn test_builder_has_mesh_true() {
        let ctx = SessionTemplateContext::builder().has_mesh(true).build();
        assert_eq!(ctx.has_mesh, "yes");
    }

    // -- render ---------------------------------------------------------------

    #[test]
    fn test_render_basic() {
        let ctx = make_ctx();
        let result = ctx.render("Model: {{ model }}").unwrap();
        assert_eq!(result, "Model: claude-3-5-sonnet");
    }

    #[test]
    fn test_render_all_new_vars_accessible() {
        let ctx = SessionTemplateContext::builder()
            .provider("anthropic")
            .model("claude-opus-4-5")
            .has_mesh(true)
            .build();
        // Render a template that references every new variable — must not error.
        let tmpl = "{{ hostname }} {{ arch }} {{ os_version }} {{ shell }} \
                    {{ username }} {{ home_dir }} {{ timezone }} {{ locale }} \
                    {{ has_mesh }}";
        let result = ctx.render(tmpl);
        assert!(
            result.is_ok(),
            "rendering new vars should not fail: {:?}",
            result
        );
        let rendered = result.unwrap();
        assert!(rendered.contains("yes"), "has_mesh should be 'yes'");
    }

    #[test]
    fn test_render_conditional_git_true() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        // Without commits git_tree is empty, but is_git should be "yes"
        let ctx = SessionTemplateContext::builder().cwd(dir.path()).build();
        let tmpl = r#"{% if is_git == "yes" %}git{% endif %}"#;
        let result = ctx.render(tmpl).unwrap();
        assert_eq!(result.trim(), "git");
    }

    #[test]
    fn test_render_conditional_git_false() {
        let ctx = make_ctx();
        let tmpl = r#"{% if is_git == "yes" %}git{% endif %}"#;
        let result = ctx.render(tmpl).unwrap();
        assert_eq!(result.trim(), "");
    }

    #[test]
    fn test_render_no_templates() {
        let ctx = make_ctx();
        let plain = "Just a plain string with no templates.";
        let result = ctx.render(plain).unwrap();
        assert_eq!(result, plain);
    }

    #[test]
    fn test_render_has_mesh_conditional() {
        let ctx_mesh = SessionTemplateContext::builder().has_mesh(true).build();
        let ctx_no_mesh = SessionTemplateContext::builder().has_mesh(false).build();
        let tmpl = r#"{% if has_mesh == "yes" %}connected{% else %}local{% endif %}"#;
        assert_eq!(ctx_mesh.render(tmpl).unwrap().trim(), "connected");
        assert_eq!(ctx_no_mesh.render(tmpl).unwrap().trim(), "local");
    }

    // -- command availability functions ---------------------------------------

    #[test]
    fn test_validate_accepts_command_functions() {
        let tmpl = r#"{% set t = ["rg", "gh"] %}{% set p = available_commands(t) %}{% if "rg" in p %}x{% endif %}{{ missing_commands(t) }}"#;
        assert!(validate_template(tmpl, &[]).is_ok());
    }

    #[test]
    fn test_validate_rejects_unknown_function() {
        let err = validate_template(r#"{{ run_anything("ls") }}"#, &[]).unwrap_err();
        assert!(
            err.to_string().contains("run_anything"),
            "error should name the unknown function: {err}"
        );
    }

    #[test]
    fn test_is_valid_command_name() {
        for ok in ["rg", "ast-grep", "python3.12", "g++", "cargo_nextest"] {
            assert!(is_valid_command_name(ok), "{ok} should be valid");
        }
        for bad in [
            "",
            "-rf",
            "a b",
            "a;b",
            "$(x)",
            "a/b",
            "a\nb",
            &"x".repeat(65),
        ] {
            assert!(!is_valid_command_name(bad), "{bad:?} should be invalid");
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_available_and_missing_commands() {
        let ctx = make_ctx();
        let out = ctx
            .render(
                r#"{% for c in available_commands(["sh", "qmt-no-such-cmd-xyz"]) %}A:{{ c }} {% endfor %}{% for c in missing_commands(["sh", "qmt-no-such-cmd-xyz"]) %}M:{{ c }} {% endfor %}"#,
            )
            .unwrap();
        assert_eq!(out.trim(), "A:sh M:qmt-no-such-cmd-xyz");
    }

    #[test]
    fn test_render_builtin_filters_and_globals() {
        let ctx = make_ctx();
        let out = ctx
            .render(
                r#"{{ provider | upper }}|{{ ["a", "b"] | join(", ") }}|{{ "" | default("none", true) }}|{% for i in range(2) %}{{ i }}{% endfor %}|{{ git_tree is defined }}"#,
            )
            .unwrap();
        // Booleans print Jinja2-style.
        assert_eq!(out, "ANTHROPIC|a, b|none|01|True");
    }

    #[cfg(unix)]
    #[test]
    fn test_command_list_joins_with_a_filter() {
        let ctx = make_ctx();
        let out = ctx
            .render(r#"{{ available_commands(["sh", "qmt-no-such-cmd-xyz"]) | join(", ") }}"#)
            .unwrap();
        assert_eq!(out, "sh");
    }

    #[cfg(unix)]
    #[test]
    fn test_command_functions_ignore_invalid_names() {
        let ctx = make_ctx();
        // Bound for the whole test: a deleted directory would make the
        // injected `touch` fail and the final assertion pass vacuously.
        let dir = TempDir::new().unwrap();
        let marker = dir.path().join("pwned");
        let evil = format!("a b; touch {}", marker.display());
        let tmpl = format!(
            r#"{{% for c in available_commands(["{evil}", "-x"]) %}}A{{% endfor %}}{{% for c in missing_commands(["{evil}", "-x"]) %}}M{{% endfor %}}"#
        );
        let rendered = ctx.render(&tmpl).unwrap();
        assert_eq!(rendered, "", "invalid names must be in neither list");
        assert_eq!(cached_count(&ctx), 0, "invalid names are never probed");
        assert!(dir.path().is_dir());
        assert!(!marker.exists(), "nothing may have been executed");
    }

    #[cfg(unix)]
    #[test]
    fn test_command_probe_is_cached_per_session() {
        let ctx = make_ctx();
        let tmpl = r#"{% for c in available_commands(["sh"]) %}{{ c }}{% endfor %}"#;
        assert_eq!(ctx.render(tmpl).unwrap(), "sh");
        assert_eq!(cached(&ctx, "sh"), Some(Some(true)));

        // Poison the cache: a second render must answer from it, not the shell.
        let ctx = ctx.with_command_availability([("sh", Some(false))]);
        assert_eq!(ctx.render(tmpl).unwrap(), "");
        // Clones share the cache.
        let clone = ctx.clone();
        assert_eq!(cached(&clone, "sh"), Some(Some(false)));
    }

    #[cfg(unix)]
    #[test]
    fn test_command_cache_is_scoped_to_cwd() {
        let tmpl = r#"{% for c in available_commands(["sh"]) %}{{ c }}{% endfor %}"#;
        let ctx = make_ctx().with_command_availability([("sh", Some(false))]);
        assert_eq!(ctx.render(tmpl).unwrap(), "");

        // A clone in another directory shares the cache but not the answers.
        let dir = TempDir::new().unwrap();
        let mut moved = ctx.clone();
        moved.cwd = dir.path().display().to_string();
        assert_eq!(moved.render(tmpl).unwrap(), "sh");
        assert_eq!(cached(&moved, "sh"), Some(Some(true)));

        // The original directory keeps its own answer.
        assert_eq!(ctx.render(tmpl).unwrap(), "");
        assert_eq!(cached(&ctx, "sh"), Some(Some(false)));
    }

    /// Records span names and string/u64 fields (at creation and via
    /// `Span::record`) so tests can assert on emitted spans.
    #[derive(Clone, Default)]
    struct SpanCapture(Arc<Mutex<Vec<CapturedSpan>>>);

    /// A span name and its recorded fields.
    type CapturedSpan = (String, HashMap<String, String>);

    struct FieldVisitor<'a>(&'a mut HashMap<String, String>);

    impl tracing::field::Visit for FieldVisitor<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0
                .insert(field.name().to_string(), format!("{value:?}"));
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.insert(field.name().to_string(), value.to_string());
        }
    }

    impl<S> tracing_subscriber::Layer<S> for SpanCapture
    where
        S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    {
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            id: &tracing::span::Id,
            ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = HashMap::new();
            attrs.record(&mut FieldVisitor(&mut fields));
            let mut spans = self.0.lock();
            spans.push((attrs.metadata().name().to_string(), fields));
            if let Some(span) = ctx.span(id) {
                span.extensions_mut().insert(spans.len() - 1);
            }
        }

        fn on_record(
            &self,
            id: &tracing::span::Id,
            values: &tracing::span::Record<'_>,
            ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let Some(idx) = ctx
                .span(id)
                .and_then(|s| s.extensions().get::<usize>().copied())
            else {
                return;
            };
            values.record(&mut FieldVisitor(&mut self.0.lock()[idx].1));
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_command_probe_span_emitted_once_per_session() {
        use tracing_subscriber::layer::SubscriberExt;

        let capture = SpanCapture::default();
        let subscriber = tracing_subscriber::registry().with(capture.clone());
        tracing::subscriber::with_default(subscriber, || {
            let ctx = SessionTemplateContext::builder().build();
            let tmpl = r#"{{ available_commands(["sh", "qmt-no-such-cmd-xyz"]) | join(",") }}|{{ missing_commands(["sh", "qmt-no-such-cmd-xyz"]) | join(",") }}"#;
            assert_eq!(ctx.render(tmpl).unwrap(), "sh|qmt-no-such-cmd-xyz");
        });

        let spans = capture.0.lock();
        let names: Vec<&str> = spans.iter().map(|(n, _)| n.as_str()).collect();
        assert!(
            names.contains(&"agent.session.template.context_build"),
            "{names:?}"
        );
        let probes: Vec<_> = spans
            .iter()
            .filter(|(n, _)| n == "agent.session.template.command_probe")
            .map(|(_, f)| f)
            .collect();
        // The second function call is answered from the cache: no second span.
        assert_eq!(probes.len(), 1, "{names:?}");
        let fields = probes[0];
        assert_eq!(
            fields.get("probe.method").map(String::as_str),
            Some("sh -lc")
        );
        assert_eq!(fields.get("probe.requested").map(String::as_str), Some("2"));
        assert_eq!(fields.get("probe.probed").map(String::as_str), Some("2"));
        assert_eq!(fields.get("probe.found").map(String::as_str), Some("1"));
        assert_eq!(fields.get("probe.outcome").map(String::as_str), Some("ok"));
    }

    #[test]
    fn test_failed_probe_is_cached_and_listed_nowhere() {
        let ctx = make_ctx();
        // A recorded failure must not trigger another probe from either function.
        let ctx = ctx.with_command_availability([("sh", None)]);
        let tmpl =
            r#"{{ available_commands(["sh"]) | length }}{{ missing_commands(["sh"]) | length }}"#;
        assert_eq!(ctx.render(tmpl).unwrap(), "00");
        assert_eq!(cached(&ctx, "sh"), Some(None));
    }

    #[test]
    fn test_command_functions_not_probed_unless_called() {
        let ctx = make_ctx();
        ctx.render("{{ model }}").unwrap();
        assert_eq!(cached_count(&ctx), 0);
    }

    #[cfg(unix)]
    #[test]
    fn test_probe_commands_reports_found_and_tolerates_missing_cwd() {
        let found =
            probe_commands(&["sh", "qmt-no-such-cmd-xyz"], "/definitely/not/a/dir").unwrap();
        assert!(found.contains("sh"));
        assert!(!found.contains("qmt-no-such-cmd-xyz"));
    }

    #[cfg(unix)]
    #[test]
    fn test_run_probe_times_out_and_kills_child() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30"]);
        let started = Instant::now();
        assert_eq!(
            run_probe(cmd, Duration::from_millis(100), PROBE_OUTPUT_SLACK),
            Err(ProbeFailure::Timeout)
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn test_run_probe_timeout_kills_background_pipe_holders() {
        // The background `sleep` inherits stdout; killing only `sh` would leave
        // the pipe open. The whole process group must go on timeout.
        let dir = TempDir::new().unwrap();
        let pid_file = dir.path().join("bg.pid");
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(r#"sleep 30 & echo $! > "$1"; sleep 30"#)
            .arg("sh")
            .arg(&pid_file);
        let started = Instant::now();
        assert_eq!(
            run_probe(cmd, Duration::from_millis(200), PROBE_OUTPUT_SLACK),
            Err(ProbeFailure::Timeout)
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_background_pid_gone(&pid_file);
    }

    /// Wait briefly for the pid recorded in `pid_file` to disappear.
    #[cfg(unix)]
    fn assert_background_pid_gone(pid_file: &Path) {
        let pid: libc::pid_t = std::fs::read_to_string(pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // The orphan is reaped asynchronously by whatever adopted it, which may
        // never happen (e.g. a non-reaping PID 1 in a container), so a zombie
        // counts as gone; only a live process fails the test.
        let gone_by = Instant::now() + Duration::from_secs(2);
        while is_live_process(pid) {
            assert!(
                Instant::now() < gone_by,
                "background process {pid} survived the probe"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether `pid` exists and is not a zombie.
    #[cfg(unix)]
    fn is_live_process(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks for existence.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return false;
        }
        let state = Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .expect("ps must run");
        let state = String::from_utf8_lossy(&state.stdout);
        let state = state.trim();
        !state.is_empty() && !state.starts_with('Z')
    }

    #[cfg(unix)]
    #[test]
    fn test_run_probe_success_kills_leftover_group_members() {
        // A background job that does not hold stdout lets the probe succeed,
        // but must still not outlive it.
        let dir = TempDir::new().unwrap();
        let pid_file = dir.path().join("bg.pid");
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(r#"sleep 30 >/dev/null 2>&1 & echo $! > "$1"; echo hi"#)
            .arg("sh")
            .arg(&pid_file);
        let (ok, out) = run_probe(cmd, Duration::from_secs(5), PROBE_OUTPUT_SLACK).unwrap();
        assert!(ok);
        assert_eq!(out, "hi\n");
        assert_background_pid_gone(&pid_file);
    }

    #[test]
    fn test_parse_probe_output_ignores_unframed_lines() {
        let out = "rg\nbanner\nTOK found fd\nTOK found nope\nxTOK found jq\nTOK done\n";
        let found = parse_probe_output(out, "TOK", &["rg", "fd", "jq"]).unwrap();
        // `rg` printed by an rc file and `jq` behind a foreign prefix do not count.
        assert_eq!(found, HashSet::from(["fd".to_string()]));
    }

    #[test]
    fn test_parse_probe_output_requires_completion_record() {
        assert_eq!(
            parse_probe_output("TOK found fd\n", "TOK", &["fd", "rg"]),
            Err(ProbeFailure::Incomplete)
        );
        assert_eq!(
            parse_probe_output("", "TOK", &["fd"]),
            Err(ProbeFailure::Incomplete)
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_run_probe_framed_record_survives_unterminated_rc_output() {
        // rc output without a trailing newline must not swallow the first record.
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            r#"printf banner; printf '\n%s found sh\n\n%s done\n' T T"#,
        ]);
        let (ok, out) = run_probe(cmd, Duration::from_secs(5), PROBE_OUTPUT_SLACK).unwrap();
        assert!(ok);
        let found = parse_probe_output(&out, "T", &["sh"]).unwrap();
        assert!(found.contains("sh"));
    }

    #[cfg(unix)]
    #[test]
    fn test_run_probe_does_not_wait_for_background_pipe_holder() {
        // The shell exits, but a background child keeps stdout open: give up
        // after the grace period rather than blocking, and kill the holder.
        let dir = TempDir::new().unwrap();
        let pid_file = dir.path().join("bg.pid");
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(r#"sleep 30 & echo $! > "$1"; echo hi"#)
            .arg("sh")
            .arg(&pid_file);
        let started = Instant::now();
        assert_eq!(
            run_probe(cmd, Duration::from_secs(5), PROBE_OUTPUT_SLACK),
            Err(ProbeFailure::PipeGraceExceeded)
        );
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_background_pid_gone(&pid_file);
    }

    #[cfg(unix)]
    #[test]
    fn test_run_probe_output_limit_kills_endless_writer() {
        // A writer that never pauses must neither grow the buffer unbounded
        // nor keep the drain loop from returning.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "yes"]);
        let started = Instant::now();
        assert_eq!(
            run_probe(cmd, Duration::from_secs(5), 1024),
            Err(ProbeFailure::OutputTooLarge)
        );
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn test_run_probe_output_within_limit_is_kept() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf 'git\\ncargo\\n'"]);
        let (ok, out) = run_probe(cmd, Duration::from_secs(5), 10).unwrap();
        assert!(ok);
        assert_eq!(out, "git\ncargo\n");
    }

    #[cfg(unix)]
    #[test]
    fn test_run_probe_failed_exit_is_reported() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo hi; exit 3"]);
        let (ok, out) = run_probe(cmd, Duration::from_secs(5), PROBE_OUTPUT_SLACK).unwrap();
        assert!(!ok);
        assert_eq!(out.trim(), "hi");
    }

    // -- resolve_params -------------------------------------------------------

    #[test]
    fn resolve_params_preserves_cache_metadata() {
        let ctx = make_ctx();
        let hint = querymt::chat::CacheHint::Ephemeral {
            ttl_seconds: Some(1800),
        };
        let params = LLMParams::default().system(querymt::params::SystemPrompt::with_cache(
            "Stable {{ model }}",
            hint.clone(),
        ));
        let resolved = ctx.resolve_params(&params).unwrap();
        assert!(resolved.system[0].text().contains("claude-3-5-sonnet"));
        assert_eq!(resolved.system[0].cache(), Some(&hint));
        let persisted = serde_json::to_value(&resolved).unwrap();
        assert_eq!(
            serde_json::from_value::<LLMParams>(persisted)
                .unwrap()
                .system,
            resolved.system
        );
    }

    #[test]
    fn test_resolve_params_replaces_system() {
        let ctx = make_ctx();
        let params = LLMParams::default()
            .provider("anthropic")
            .model("claude-3-5-sonnet")
            .system("Hello from {{ provider }}/{{ model }}");

        let resolved = ctx.resolve_params(&params).unwrap();
        assert_eq!(
            resolved.system,
            vec!["Hello from anthropic/claude-3-5-sonnet"]
        );
    }

    #[test]
    fn test_resolve_params_non_system_unchanged() {
        let ctx = make_ctx();
        let params = LLMParams::default()
            .provider("anthropic")
            .model("claude-3-5-sonnet")
            .system("{{ model }}");

        let resolved = ctx.resolve_params(&params).unwrap();
        assert_eq!(resolved.provider.as_deref(), Some("anthropic"));
        assert_eq!(resolved.model.as_deref(), Some("claude-3-5-sonnet"));
    }

    // -- get_os_version -------------------------------------------------------

    #[test]
    fn test_get_os_version_non_empty() {
        let v = get_os_version();
        assert!(!v.is_empty(), "os_version should always be non-empty");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_get_os_version_macos_prefix() {
        let v = get_os_version();
        assert!(
            v.starts_with("macOS"),
            "macOS version should start with 'macOS': {v}"
        );
    }

    // -- get_hostname ---------------------------------------------------------

    #[test]
    fn test_get_hostname_non_empty() {
        let h = get_hostname();
        assert!(!h.is_empty(), "hostname should always be non-empty");
    }

    // -- is_git_repo ----------------------------------------------------------

    #[test]
    fn test_is_git_repo_finds_git_dir() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        assert!(is_git_repo(dir.path()));
    }

    #[test]
    fn test_is_git_repo_walks_ancestors() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let sub = dir.path().join("a").join("b");
        std::fs::create_dir_all(&sub).unwrap();
        assert!(is_git_repo(&sub), ".git in ancestor should return true");
    }

    // -- get_git_tree ---------------------------------------------------------

    #[test]
    fn test_get_git_tree_no_git() {
        let dir = TempDir::new().unwrap();
        let result = get_git_tree(dir.path(), 50);
        assert_eq!(result, "", "non-repo dir should return empty string");
    }
}

#[cfg(test)]
mod vars_tests {
    use super::*;
    use querymt_agent_services::test_helpers::warn_capture::WarnEvents;
    use tempfile::TempDir;

    fn lit(text: &str) -> VarSource {
        VarSource::Literal(text.to_string())
    }

    fn env(name: &str, default: Option<&str>) -> VarSource {
        VarSource::Env {
            env: name.to_string(),
            default: default.map(str::to_string),
        }
    }

    fn file(path: &Path) -> VarSource {
        VarSource::File {
            file: path.to_path_buf(),
        }
    }

    fn command(command: &str, timeout_sec: Option<u64>) -> VarSource {
        VarSource::Command {
            command: command.to_string(),
            timeout_sec,
        }
    }

    fn declare(entries: Vec<(&str, VarSource)>) -> TemplateVars {
        TemplateVars::new(
            entries
                .into_iter()
                .map(|(name, source)| (name.to_string(), source))
                .collect(),
            None,
        )
        .unwrap()
    }

    fn prompts(texts: &[&str]) -> Vec<querymt::params::SystemPrompt> {
        texts.iter().map(|t| (*t).to_string().into()).collect()
    }

    /// Resolves the vars `templates` reference, then renders the first one
    /// through a `SessionTemplateContext`, the way session creation does.
    async fn render(vars: &TemplateVars, templates: &[&str], cwd: Option<&Path>) -> String {
        let system = prompts(templates);
        let resolved = resolve_template_vars(vars, &system, cwd, "test").await;
        let mut builder = SessionTemplateContext::builder().vars(resolved);
        if let Some(cwd) = cwd {
            builder = builder.cwd(cwd);
        }
        builder.build().render(templates[0]).unwrap()
    }

    // -- validation -----------------------------------------------------------

    #[test]
    fn subscript_check_ignores_other_names() {
        assert!(validate_template("{% set xs = [1] %}{{ xs[0] }}", &[]).is_ok());
        assert!(
            validate_template(
                r#"{{ model | default("x") }}{{ available_commands(["a"])[0] }}"#,
                &[]
            )
            .is_ok()
        );
        // `vars` as an attribute of something else is not the `vars` variable.
        assert!(validate_template("{% set o = namespace(vars=[1]) %}{{ o.vars[0] }}", &[]).is_ok());
        // `vars` followed by something other than `[` is fine.
        assert!(
            validate_template("{% for k, v in vars | items %}{{ k }}{% endfor %}", &[]).is_ok()
        );
        assert!(validate_template(r#"{{ vars["a"] }}"#, &["a"]).is_err());
    }

    #[test]
    fn vars_alias_is_accepted_as_bare_vars() {
        // The documented gap: an alias reports a bare `vars` and is not typo-checked.
        assert!(validate_template(r#"{% set v = vars %}{{ v["teem"] }}"#, &["team"]).is_ok());
    }

    #[test]
    fn vars_paths_are_checked_against_the_declared_names() {
        assert!(validate_template("{{ vars.team }} {{ vars.team.x }}", &["team"]).is_ok());
        let err = validate_template("{{ vars.teem }}", &["team"]).unwrap_err();
        assert!(err.to_string().contains("vars.teem"), "{err}");
        let err = validate_template("{{ vars.team }}", &[]).unwrap_err();
        assert!(err.to_string().contains("vars.team"), "{err}");
    }

    // -- TemplateVars -----------------------------------------------------------

    #[test]
    fn template_vars_refuse_a_relative_file_path() {
        let vars = BTreeMap::from([("c".to_string(), file(Path::new("prompts/c.md")))]);
        let err = TemplateVars::new(vars, None).unwrap_err().to_string();
        assert!(err.contains("'c'") && err.contains("absolute"), "{err}");
    }

    #[test]
    fn template_vars_recheck_names_and_timeouts() {
        let bad_name = BTreeMap::from([("my-team".to_string(), lit("x"))]);
        assert!(
            TemplateVars::new(bad_name, None)
                .unwrap_err()
                .to_string()
                .contains("my-team")
        );
        for timeout in [0, 61] {
            let vars = BTreeMap::from([("x".to_string(), command("true", Some(timeout)))]);
            let err = TemplateVars::new(vars, None).unwrap_err().to_string();
            assert!(err.contains("'x'") && err.contains("timeout_sec"), "{err}");
        }
    }

    // -- env ----------------------------------------------------------------------

    #[tokio::test]
    async fn unset_env_var_uses_its_default() {
        let vars = declare(vec![(
            "jira",
            env("QMT_TEST_VARS_UNSET_DEFAULT", Some("PLAT")),
        )]);
        assert_eq!(render(&vars, &["{{ vars.jira }}"], None).await, "PLAT");
    }

    #[tokio::test]
    async fn unset_env_var_without_a_default_leaves_the_var_undefined() {
        let warnings = WarnEvents::default();
        let _guard = warnings.install();
        let vars = declare(vec![("jira", env("QMT_TEST_VARS_UNSET_NO_DEFAULT", None))]);
        let out = render(&vars, &[r#"{{ vars.jira | default("none") }}"#], None).await;
        assert_eq!(out, "none");
        assert!(warnings.warned_about_var("jira"), "{:?}", warnings.events());
        // Without a default filter an undefined var prints as empty text.
        assert_eq!(render(&vars, &["[{{ vars.jira }}]"], None).await, "[]");
    }

    #[tokio::test]
    async fn env_var_is_read_when_resolved() {
        // A variable every process has, so the test never mutates the shared
        // process environment (`set_var` races with concurrent readers).
        let present = std::env::var("PATH").expect("PATH is set");
        let vars = declare(vec![("jira", env("PATH", Some("PLAT")))]);
        assert_eq!(render(&vars, &["{{ vars.jira }}"], None).await, present);
    }

    // -- files --------------------------------------------------------------------

    #[tokio::test]
    async fn missing_file_leaves_the_var_undefined() {
        let warnings = WarnEvents::default();
        let _guard = warnings.install();
        let dir = TempDir::new().unwrap();
        let vars = declare(vec![("conventions", file(&dir.path().join("missing.md")))]);
        let out = render(
            &vars,
            &[r#"{{ vars.conventions | default("none") }}"#],
            None,
        )
        .await;
        assert_eq!(out, "none");
        assert!(warnings.warned_about_var("conventions"));
    }

    #[tokio::test]
    async fn non_regular_file_leaves_the_var_undefined() {
        let warnings = WarnEvents::default();
        let _guard = warnings.install();
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("prompts")).unwrap();
        let vars = declare(vec![("conventions", file(&dir.path().join("prompts")))]);
        let out = render(
            &vars,
            &[r#"{{ vars.conventions | default("none") }}"#],
            None,
        )
        .await;
        assert_eq!(out, "none");
        assert!(warnings.warned_about_var("conventions"));
    }

    /// A FIFO with no writer: a blocking `open` would never return.
    #[cfg(unix)]
    #[tokio::test]
    async fn fifo_leaves_the_var_undefined_without_blocking() {
        let dir = TempDir::new().unwrap();
        let fifo = dir.path().join("pipe");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("mkfifo must run")
                .success()
        );
        let vars = declare(vec![("conventions", file(&fifo))]);
        let started = Instant::now();
        let out = render(
            &vars,
            &[r#"{{ vars.conventions | default("none") }}"#],
            None,
        )
        .await;
        // Undefined (so the default applies), and well before the 5 s file
        // timeout: the open itself must not block.
        assert_eq!(out, "none");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_to_a_regular_file_is_read() {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("real.md"), "linked\n").unwrap();
        std::os::unix::fs::symlink(dir.path().join("real.md"), dir.path().join("link.md")).unwrap();
        let vars = declare(vec![("c", file(&dir.path().join("link.md")))]);
        assert_eq!(render(&vars, &["{{ vars.c }}"], None).await, "linked");
    }

    #[tokio::test]
    async fn var_file_content_is_not_interpolated() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("c.md");
        std::fs::write(&path, "home=${HOME}\n").unwrap();
        let vars = declare(vec![("c", file(&path))]);
        assert_eq!(render(&vars, &["{{ vars.c }}"], None).await, "home=${HOME}");
    }

    #[tokio::test]
    async fn template_syntax_in_a_value_is_not_evaluated() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("c.md");
        std::fs::write(&path, "{{ cwd }}").unwrap();
        let vars = declare(vec![("c", file(&path))]);
        assert_eq!(render(&vars, &["{{ vars.c }}"], None).await, "{{ cwd }}");
    }

    #[tokio::test]
    async fn oversized_value_is_a_failure() {
        let warnings = WarnEvents::default();
        let _guard = warnings.install();
        let dir = TempDir::new().unwrap();
        let big = dir.path().join("big.txt");
        std::fs::write(&big, "a".repeat(MAX_VAR_VALUE_BYTES + 1)).unwrap();
        // The cap is measured before trimming: the cap plus a newline fails.
        let newline = dir.path().join("newline.txt");
        std::fs::write(&newline, format!("{}\n", "a".repeat(MAX_VAR_VALUE_BYTES))).unwrap();
        let exact = dir.path().join("exact.txt");
        std::fs::write(&exact, "a".repeat(MAX_VAR_VALUE_BYTES)).unwrap();
        let vars = declare(vec![
            ("big", file(&big)),
            ("newline", file(&newline)),
            ("exact", file(&exact)),
        ]);
        let out = render(
            &vars,
            &[r#"{{ vars.big | default("-") }}{{ vars.newline | default("-") }}{{ vars.exact | length }}"#],
            None,
        )
        .await;
        assert_eq!(out, format!("--{MAX_VAR_VALUE_BYTES}"));
        assert!(warnings.warned_about_var("big") && warnings.warned_about_var("newline"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn oversized_command_output_is_a_failure() {
        let warnings = WarnEvents::default();
        let _guard = warnings.install();
        let vars = declare(vec![(
            "big",
            command("head -c 70000 /dev/zero | tr '\\0' a", None),
        )]);
        let out = render(&vars, &[r#"{{ vars.big | default("none") }}"#], None).await;
        assert_eq!(out, "none");
        assert!(warnings.warned_about_var("big"));
    }

    // -- commands -------------------------------------------------------------------

    #[cfg(unix)]
    #[tokio::test]
    async fn trailing_newline_is_trimmed() {
        let vars = declare(vec![("branch", command("printf 'main\\n\\n'", None))]);
        assert_eq!(
            render(&vars, &["[{{ vars.branch }}]"], None).await,
            "[main]"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_utf8_command_output_is_a_failure() {
        let warnings = WarnEvents::default();
        let _guard = warnings.install();
        let vars = declare(vec![("raw", command("printf '\\377'", None))]);
        let out = render(&vars, &[r#"{{ vars.raw | default("none") }}"#], None).await;
        assert_eq!(out, "none");
        assert!(warnings.warned_about_var("raw"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failing_command_leaves_the_var_undefined() {
        let warnings = WarnEvents::default();
        let _guard = warnings.install();
        let vars = declare(vec![("branch", command("echo partial; exit 3", None))]);
        let out = render(&vars, &[r#"{{ vars.branch | default("none") }}"#], None).await;
        assert_eq!(out, "none");
        assert!(
            warnings.warned_about_var("branch"),
            "{:?}",
            warnings.events()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_sees_the_session_directory() {
        let dir = TempDir::new().unwrap();
        let vars = declare(vec![("here", command("pwd", None))]);
        let out = render(&vars, &["{{ vars.here }}"], Some(dir.path())).await;
        assert_eq!(
            std::fs::canonicalize(out).unwrap(),
            std::fs::canonicalize(dir.path()).unwrap()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_without_a_session_directory_runs_in_the_process_directory() {
        let vars = declare(vec![("here", command("pwd", None))]);
        let out = render(&vars, &["{{ vars.here }}"], None).await;
        assert_eq!(
            std::fs::canonicalize(out).unwrap(),
            std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_sees_the_profile_folder() {
        let vars = TemplateVars::new(
            BTreeMap::from([(
                "dir".to_string(),
                command("printf %s \"$QMT_PROFILE_DIR\"", None),
            )]),
            Some(PathBuf::from("/p")),
        )
        .unwrap();
        assert_eq!(render(&vars, &["{{ vars.dir }}"], None).await, "/p");
    }

    // -- the reference scan ---------------------------------------------------------

    #[cfg(unix)]
    #[tokio::test]
    async fn unreferenced_command_var_never_runs() {
        let dir = TempDir::new().unwrap();
        let vars = declare(vec![
            ("slow", command("touch marker", None)),
            ("team", lit("platform")),
        ]);
        let out = render(&vars, &["{{ vars.team }}"], Some(dir.path())).await;
        assert_eq!(out, "platform");
        assert!(!dir.path().join("marker").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn iterating_all_vars_resolves_all_of_them() {
        let vars = declare(vec![
            ("a", lit("1")),
            ("b", command("echo 2", None)),
            ("c", env("QMT_TEST_VARS_ITER_UNSET", Some("3"))),
        ]);
        let out = render(
            &vars,
            &["{% for k, v in vars | items %}{{ k }}={{ v }};{% endfor %}"],
            None,
        )
        .await;
        assert_eq!(out, "a=1;b=2;c=3;");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn var_referenced_twice_is_resolved_once() {
        let dir = TempDir::new().unwrap();
        let vars = declare(vec![("count", command("echo x >> runs.log", None))]);
        let system = prompts(&["one {{ vars.count }}", "two {{ vars.count }}"]);
        let resolved = resolve_template_vars(&vars, &system, Some(dir.path()), "test").await;
        assert_eq!(resolved.get("count").map(String::as_str), Some(""));
        let log = std::fs::read_to_string(dir.path().join("runs.log")).unwrap();
        assert_eq!(log.lines().count(), 1, "{log:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unparsable_prompt_is_skipped_by_the_reference_scan() {
        let dir = TempDir::new().unwrap();
        let vars = declare(vec![("x", command("echo ok", None))]);
        let system = prompts(&["{{ unclosed {{ vars.y", "{{ vars.x }}"]);
        let resolved = resolve_template_vars(&vars, &system, Some(dir.path()), "test").await;
        assert_eq!(resolved.get("x").map(String::as_str), Some("ok"));
        assert_eq!(resolved.len(), 1);
    }

    #[tokio::test]
    async fn vars_is_an_empty_map_when_nothing_is_declared() {
        let vars = TemplateVars::default();
        assert_eq!(render(&vars, &["[{{ vars.x }}]"], None).await, "[]");
        assert_eq!(
            render(&vars, &[r#"[{{ vars.x | default("d") }}]"#], None).await,
            "[d]"
        );
    }

    /// Parts appended after the configured ones (`.agents` `system-prompt.md`
    /// and `agents.md`, repository content) neither select a var nor read one,
    /// even a var a configured part resolved.
    #[cfg(unix)]
    #[tokio::test]
    async fn repository_prompt_parts_cannot_read_vars() {
        let dir = TempDir::new().unwrap();
        let vars = declare(vec![
            ("team", lit("platform")),
            ("slow", command("touch marker", None)),
        ])
        .limit_to_parts(1);
        let system = prompts(&[
            "Team: {{ vars.team }}",
            "Repo: [{{ vars.team }}][{{ vars.slow }}]{% for k, v in vars | items %}{{ k }}{% endfor %}",
        ]);
        let resolved = resolve_template_vars(&vars, &system, Some(dir.path()), "test").await;
        assert_eq!(resolved.keys().collect::<Vec<_>>(), ["team"]);
        assert!(!dir.path().join("marker").exists());

        let params = LLMParams {
            system,
            ..Default::default()
        };
        let rendered = SessionTemplateContext::builder()
            .cwd(dir.path())
            .vars(resolved)
            .vars_parts(vars.config_parts())
            .build()
            .resolve_params(&params)
            .unwrap();
        let texts: Vec<&str> = rendered.system.iter().map(|s| s.text()).collect();
        assert_eq!(texts, ["Team: platform", "Repo: [][]"]);
    }

    // -- killing a stopped command ----------------------------------------------------

    /// Waits for `path` to hold a pid (the command writes it as it starts).
    #[cfg(unix)]
    async fn read_pid(path: &Path) -> libc::pid_t {
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(path)
                && let Ok(pid) = text.trim().parse()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{} never got a pid", path.display());
    }

    #[cfg(unix)]
    fn assert_pid_gone(pid: libc::pid_t) {
        let gone_by = Instant::now() + Duration::from_secs(2);
        loop {
            // SAFETY: signal 0 only checks for existence.
            let exists = unsafe { libc::kill(pid, 0) } == 0;
            let live = exists && {
                let state = Command::new("ps")
                    .args(["-o", "stat=", "-p", &pid.to_string()])
                    .output()
                    .expect("ps must run");
                let state = String::from_utf8_lossy(&state.stdout);
                let state = state.trim();
                !state.is_empty() && !state.starts_with('Z')
            };
            if !live {
                return;
            }
            assert!(
                Instant::now() < gone_by,
                "process {pid} survived the command"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timed_out_commands_processes_are_killed() {
        // Run inside the temp dir with fixed relative names, so no path is
        // spliced into the shell text.
        let dir = TempDir::new().unwrap();
        let (a, b) = (dir.path().join("sleep.pid"), dir.path().join("cat.pid"));
        let line =
            "sh -c 'echo $$ > sleep.pid; exec sleep 30' | sh -c 'echo $$ > cat.pid; exec cat'";
        let vars = declare(vec![("slow", command(line, Some(1)))]);
        let started = Instant::now();
        let out = render(
            &vars,
            &[r#"{{ vars.slow | default("none") }}"#],
            Some(dir.path()),
        )
        .await;
        assert_eq!(out, "none");
        assert!(started.elapsed() < Duration::from_secs(5));
        let (sleep_pid, cat_pid) = (read_pid(&a).await, read_pid(&b).await);
        assert_pid_gone(sleep_pid);
        assert_pid_gone(cat_pid);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn endless_output_stops_the_command() {
        let dir = TempDir::new().unwrap();
        let pid_file = dir.path().join("yes.pid");
        let vars = declare(vec![(
            "noisy",
            command("echo $$ > yes.pid; exec yes", Some(30)),
        )]);
        let started = Instant::now();
        let out = render(
            &vars,
            &[r#"{{ vars.noisy | default("none") }}"#],
            Some(dir.path()),
        )
        .await;
        assert_eq!(out, "none");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_pid_gone(read_pid(&pid_file).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_exits_zero_is_not_killed() {
        let dir = TempDir::new().unwrap();
        let pid_file = dir.path().join("bg.pid");
        let line = "sleep 3 >/dev/null 2>&1 & echo $! > bg.pid; echo done";
        let vars = declare(vec![("x", command(line, None))]);
        assert_eq!(
            render(&vars, &["{{ vars.x }}"], Some(dir.path())).await,
            "done"
        );
        let pid = read_pid(&pid_file).await;
        // SAFETY: signal 0 only checks for existence; then clean up.
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            0,
            "background process was killed"
        );
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_the_call_kills_the_whole_process_group() {
        let dir = TempDir::new().unwrap();
        let line =
            "sh -c 'echo $$ > sleep.pid; exec sleep 30' | sh -c 'echo $$ > cat.pid; exec cat'";
        // The future is dropped by the outer timeout, as when session creation
        // is cancelled; `kill_on_drop` alone would reach the shell only.
        let dropped = tokio::time::timeout(
            Duration::from_millis(700),
            run_var_command(line, Duration::from_secs(30), Some(dir.path()), None),
        )
        .await;
        assert!(dropped.is_err(), "the command should still be running");
        assert_pid_gone(read_pid(&dir.path().join("sleep.pid")).await);
        assert_pid_gone(read_pid(&dir.path().join("cat.pid")).await);
    }

    /// A zero-exit command whose background job still holds stdout must not
    /// stall until the timeout: output ends a short grace after the exit.
    #[cfg(unix)]
    #[tokio::test]
    async fn background_job_holding_stdout_does_not_stall_a_finished_command() {
        let dir = TempDir::new().unwrap();
        let line = "sleep 5 & echo $! > bg.pid; echo done";
        let vars = declare(vec![("x", command(line, Some(30)))]);
        let started = Instant::now();
        let out = render(&vars, &["{{ vars.x }}"], Some(dir.path())).await;
        assert_eq!(out, "done");
        assert!(started.elapsed() < Duration::from_secs(3));
        let pid = read_pid(&dir.path().join("bg.pid")).await;
        // SAFETY: clean up the job the command left running.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }

    /// `cmd` must get the line verbatim: with MSVC-style quoting the quoted
    /// path would arrive mangled and the script would not be found.
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_command_with_a_quoted_path_resolves() {
        let dir = TempDir::new().unwrap();
        let spaced = dir.path().join("with space");
        std::fs::create_dir(&spaced).unwrap();
        let script = spaced.join("say.cmd");
        std::fs::write(&script, "@echo off\r\necho %1\r\n").unwrap();
        let line = format!("\"{}\" hello", script.display());
        let vars = declare(vec![("x", command(&line, None))]);
        assert_eq!(render(&vars, &["{{ vars.x }}"], None).await, "hello");
    }
}
