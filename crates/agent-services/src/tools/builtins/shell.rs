//! Shell tool implementation using ToolContext

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use querymt::chat::{FunctionTool, Tool, ToolResultPart};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::task::JoinHandle;

use crate::tools::{CapabilityRequirement, FileAccess, Tool as ToolTrait, ToolContext, ToolError};

pub struct ShellTool;

/// Record the executable name on the current tool span and rename it.
fn shell_executable(name: &str) {
    crate::tools::trace::with_tool_span(|span| {
        use tracing_opentelemetry::OpenTelemetrySpanExt;
        span.set_attribute("process.executable.name", name.to_owned());
        crate::tools::trace::rename_tool(span, format!("execute_tool shell {name}"));
    });
}

/// Record the process exit code on the current tool span.
fn shell_exit_code(code: Option<i32>) {
    if let Some(code) = code {
        crate::tools::trace::with_tool_span(|span| {
            use tracing_opentelemetry::OpenTelemetrySpanExt;
            span.set_attribute("process.exit.code", i64::from(code));
        });
    }
}

#[cfg(unix)]
fn detach_session() -> std::io::Result<()> {
    // SAFETY: `setsid` only changes process-local session state.
    if unsafe { libc::setsid() } == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// How long a call waits for its output streams to close after the command exited.
/// A detached descendant can hold them open for as long as it runs.
const OUTPUT_GRACE: Duration = Duration::from_secs(1);

/// Copies one output stream of the command into memory.
///
/// After [`PipeReader::take`] the task keeps reading and discards the data until
/// end of stream, so a process still holding the pipe does not get `SIGPIPE`.
struct PipeReader {
    buffer: Arc<Mutex<Option<Vec<u8>>>>,
    task: JoinHandle<()>,
}

impl PipeReader {
    fn spawn(pipe: Option<impl AsyncRead + Unpin + Send + 'static>) -> Self {
        let buffer = Arc::new(Mutex::new(Some(Vec::new())));
        let sink = Arc::clone(&buffer);
        let task = tokio::spawn(async move {
            let Some(mut pipe) = pipe else { return };
            let mut chunk = vec![0u8; 8192];
            while let Ok(read @ 1..) = pipe.read(&mut chunk).await {
                if let Some(buffer) = sink.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
                    buffer.extend_from_slice(&chunk[..read]);
                }
            }
        });
        Self { buffer, task }
    }

    /// The output read so far; later output is discarded.
    fn take(&self) -> Vec<u8> {
        self.buffer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_default()
    }
}

impl Drop for PipeReader {
    /// A reader dropped without [`PipeReader::take`] (the call was aborted while
    /// waiting for the streams) is not stopped: dropping a `JoinHandle` detaches
    /// its task, which stays alive while a background process holds the pipe.
    /// Taking the buffer here makes that task discard what it reads from then on
    /// instead of growing the buffer with no one left to read it.
    fn drop(&mut self) {
        drop(self.take());
    }
}

/// Wait up to [`OUTPUT_GRACE`] for both streams to end, then take what was read.
async fn collect_output(mut stdout: PipeReader, mut stderr: PipeReader) -> (Vec<u8>, Vec<u8>) {
    let _ = tokio::time::timeout(OUTPUT_GRACE, async {
        let _ = tokio::join!(&mut stdout.task, &mut stderr.task);
    })
    .await;
    (stdout.take(), stderr.take())
}

#[cfg(unix)]
struct KillProcessGroup(Option<u32>);

#[cfg(unix)]
impl Drop for KillProcessGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // `setsid` made the child the leader of this process group.
            crate::process::kill_process_group(pid);
        }
    }
}

impl Default for ShellTool {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl ToolTrait for ShellTool {
    fn name(&self) -> &str {
        "shell"
    }

    fn definition(&self) -> Tool {
        Tool {
            tool_type: "function".to_string(),
            function: FunctionTool {
                name: self.name().to_string(),
                description: "Run a shell command and return stdout/stderr.".to_string(),
                parameters: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "command": {
                            "type": "string",
                            "description": "Command to run. If args is omitted, this is passed to the shell."
                        },
                        "args": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Arguments for the command."
                        },
                        "workdir": {
                            "type": "string",
                            "description": "Working directory."
                        }
                    },
                    "required": ["command"]
                }),
                strict: None,
            },
        }
    }

    fn required_capabilities(&self) -> &'static [CapabilityRequirement] {
        &[CapabilityRequirement::Filesystem]
    }

    fn file_access(&self, _args: &Value, _cwd: Option<&std::path::Path>) -> FileAccess {
        // A shell command may read or write anything; we do not parse it.
        FileAccess::Unknown
    }

    fn truncation_hint(&self) -> Option<&'static str> {
        Some(
            "TIP: Pipe command output through grep/head/tail to filter results, \
             or use search_text on the overflow file to find specific content.",
        )
    }

    async fn call(
        &self,
        args: Value,
        context: &dyn ToolContext,
    ) -> Result<Vec<ToolResultPart>, ToolError> {
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidRequest("command is required".to_string()))?;

        let workdir = args
            .get("workdir")
            .and_then(Value::as_str)
            .map(|s| context.resolve_path_arg("workdir", s))
            .transpose()?;

        let arg_list = args.get("args").and_then(Value::as_array);

        let mut cmd = if let Some(args) = arg_list {
            let mut cmd = Command::new(command);
            cmd.args(args.iter().filter_map(Value::as_str));
            cmd
        } else if cfg!(target_os = "windows") {
            let mut cmd = Command::new("cmd");
            cmd.arg("/C");
            // `cmd` does not parse the quoting `arg` would add.
            crate::process::push_command_line(&mut cmd, command);
            cmd
        } else {
            let mut cmd = Command::new("sh");
            cmd.args(["-lc", command]);
            cmd
        };

        let dir = workdir
            .or_else(|| context.cwd().map(|p| p.to_path_buf()))
            .ok_or_else(|| ToolError::InvalidRequest("No working directory available".into()))?;
        cmd.current_dir(dir);

        // Pipe stdout/stderr so they can be read while the command runs, and detach
        // stdin so commands that read from it receive EOF instead of the terminal.
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        cmd.stdin(std::process::Stdio::null());

        // Detach from the controlling tty. `setsid` also creates the process
        // group used for cancellation below.
        #[cfg(unix)]
        {
            // SAFETY: the callback only performs the async-signal-safe `setsid` syscall.
            unsafe { cmd.pre_exec(detach_session) };
        }

        // Safety net: if the tokio `Child` is dropped (e.g. task abort) send
        // SIGKILL to the direct child automatically.
        cmd.kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| ToolError::ProviderError(format!("command failed to spawn: {}", e)))?;

        // Read the streams separately from waiting on the child: a detached
        // descendant may hold them open long after the command exited.
        let stdout = PipeReader::spawn(child.stdout.take());
        let stderr = PipeReader::spawn(child.stderr.take());

        #[cfg(unix)]
        let mut group_guard = KillProcessGroup(child.id());

        // Resolve the spawned executable once, without delaying pipe draining or cancellation.
        #[cfg(target_os = "linux")]
        let pid = child.id();
        let executable = async {
            #[cfg(target_os = "linux")]
            if let Some(pid) = pid {
                return tokio::fs::read_link(format!("/proc/{pid}/exe")).await.ok();
            }
            None::<std::path::PathBuf>
        };
        let wait = child.wait();
        tokio::pin!(executable, wait);
        let mut identity_pending = cfg!(target_os = "linux");
        let cancel = context.cancellation_token();
        let status = loop {
            tokio::select! {
                executable = &mut executable, if identity_pending => {
                    identity_pending = false;
                    if let Some(executable) = executable
                        && let Some(name) = executable.file_name().and_then(|name| name.to_str())
                    {
                        shell_executable(name);
                    }
                }
                result = &mut wait => {
                    let status = result
                        .map_err(|e| ToolError::ProviderError(format!("command failed: {}", e)))?;
                    // Processes the command left running are not stopped by its exit.
                    #[cfg(unix)]
                    {
                        group_guard.0 = None;
                    }
                    break status;
                }
                _ = cancel.cancelled() => {
                    return Err(ToolError::ProviderError("Cancelled by user".to_string()));
                }
            }
        };

        let (stdout, stderr) = collect_output(stdout, stderr).await;

        shell_exit_code(status.code());
        let result = json!({
            "exit_code": status.code().unwrap_or(-1),
            "stdout": String::from_utf8_lossy(&stdout),
            "stderr": String::from_utf8_lossy(&stderr),
        });

        serde_json::to_string(&result)
            .map(|s| vec![ToolResultPart::text(s)])
            .map_err(|e| ToolError::ProviderError(format!("serialize failed: {}", e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_text_block(blocks: Vec<querymt::chat::ToolResultPart>) -> String {
        blocks
            .into_iter()
            .find_map(|b| match b {
                querymt::chat::ToolResultPart::Text { text } => Some(text),
                _ => None,
            })
            .unwrap_or_default()
    }
    use crate::tools::AgentToolContext;
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn file_access_is_unknown() {
        let tool = ShellTool::new();

        assert_eq!(
            tool.file_access(&json!({"command": "rm -rf x"}), None),
            FileAccess::Unknown
        );
        // Unknown access never counts as a declared write.
        assert!(!FileAccess::Unknown.has_writes());
    }

    #[tokio::test]
    async fn dropped_reader_discards_later_output() {
        use tokio::io::AsyncWriteExt;

        let (mut writer, reader) = tokio::io::duplex(64);
        let reader = PipeReader::spawn(Some(reader));
        let buffer = Arc::clone(&reader.buffer);

        writer.write_all(b"before").await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while buffer
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|read| read.is_empty())
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("reader did not read the data");

        // The call is gone, but the writer (a background process) is not.
        drop(reader);
        assert!(buffer.lock().unwrap().is_none(), "buffer is released");

        writer.write_all(b"after").await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            buffer.lock().unwrap().is_none(),
            "output after the drop is discarded, not buffered"
        );
    }

    #[cfg(unix)]
    async fn wait_for_pid(path: &std::path::Path) -> i32 {
        use std::time::Duration;

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(contents) = tokio::fs::read_to_string(path).await
                    && let Ok(pid) = contents.trim().parse::<i32>()
                {
                    return pid;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("process did not write its PID in time")
    }

    #[cfg(unix)]
    async fn assert_process_exits(pid: i32) {
        use std::time::Duration;

        tokio::time::timeout(Duration::from_secs(5), async {
            while unsafe { libc::kill(pid, 0) } == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("process {pid} did not exit"));
    }

    #[tokio::test]
    async fn test_shell_echo() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));
        let tool = ShellTool::new();

        let args = json!({
            "command": "echo hello"
        });

        let result = first_text_block(tool.call(args, &context).await.unwrap());
        let parsed: Value = serde_json::from_str(&result).unwrap();

        assert_eq!(parsed["exit_code"], 0);
        assert!(parsed["stdout"].as_str().unwrap().contains("hello"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_workdir_expands_a_leading_tilde() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));
        let tool = ShellTool::new();

        let result = first_text_block(
            tool.call(json!({"command": "pwd -P", "workdir": "~"}), &context)
                .await
                .unwrap(),
        );
        let parsed: Value = serde_json::from_str(&result).unwrap();

        assert_eq!(parsed["exit_code"], 0);
        let printed = std::path::PathBuf::from(parsed["stdout"].as_str().unwrap().trim());
        assert_eq!(printed, dunce::canonicalize(home).unwrap());
    }

    #[tokio::test]
    async fn test_shell_args() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));
        let tool = ShellTool::new();

        let args = json!({
            "command": "echo",
            "args": ["hello", "world"]
        });

        let result = first_text_block(tool.call(args, &context).await.unwrap());
        let parsed: Value = serde_json::from_str(&result).unwrap();

        assert_eq!(parsed["exit_code"], 0);
        assert!(parsed["stdout"].as_str().unwrap().contains("hello world"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_shell_stdin_defaults_to_eof() {
        use std::time::Duration;

        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));
        let tool = ShellTool::new();

        let args = json!({
            "command": "cat 2>&1 | tail -5"
        });

        let result = tokio::time::timeout(Duration::from_secs(2), tool.call(args, &context))
            .await
            .expect("stdin-reading command should complete with EOF")
            .unwrap();
        let parsed: Value = serde_json::from_str(&first_text_block(result)).unwrap();

        assert_eq!(parsed["exit_code"], 0);
        assert_eq!(parsed["stdout"], "");
        assert_eq!(parsed["stderr"], "");
    }

    /// Verify that cancelling a running shell command actually kills the
    /// spawned process (and its entire process group on Unix).
    #[cfg(unix)]
    #[tokio::test]
    async fn test_cancel_kills_process() {
        let temp_dir = TempDir::new().unwrap();
        let token = CancellationToken::new();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()))
                .with_cancellation_token(token.clone());

        let tool = ShellTool::new();

        // Write a marker PID file so we can verify the process is gone.
        // `sleep 300` will block for 5 minutes — long enough that it can
        // only finish if we kill it.
        let pid_file = temp_dir.path().join("shell.pid");
        let args = json!({
            "command": format!(
                "echo $$ > {} && exec sleep 300",
                pid_file.display()
            )
        });

        // Spawn the tool call in a task so we can cancel from outside.
        let handle = tokio::spawn({
            let context = context;
            async move { tool.call(args, &context).await }
        });

        let pid = wait_for_pid(&pid_file).await;

        // SAFETY: `getsid` only queries process metadata.
        assert_eq!(unsafe { libc::getsid(pid) }, pid);

        // Cancel the token — this should trigger kill.
        token.cancel();

        // The tool call should return an error.
        let result = handle.await.expect("task panicked");
        assert!(result.is_err(), "expected cancellation error");

        assert_process_exits(pid).await;
    }

    #[cfg(target_os = "linux")]
    fn shell_with_pending_identity(cancelled: bool) {
        use crate::tools::trace::tool_scope;
        use crate::tools::trace_support::genai_trace::{assert_private, attr, capture};
        use std::time::Duration;
        use tracing::Instrument;

        struct ReleaseWorker(std::sync::mpsc::Sender<()>);
        impl Drop for ReleaseWorker {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (release, blocked) = std::sync::mpsc::channel();
            let (started, ready) = tokio::sync::oneshot::channel();
            let worker = tokio::task::spawn_blocking(move || {
                let _ = started.send(());
                let _ = blocked.recv();
            });
            // Release even on panic, before the runtime waits for blocking tasks at shutdown.
            let release = ReleaseWorker(release);
            ready.await.unwrap();

            let dir = TempDir::new().unwrap();
            let token = CancellationToken::new();
            let context = AgentToolContext::basic("test".into(), Some(dir.path().to_owned()))
                .with_cancellation_token(token.clone());
            let command = if cancelled {
                "echo $$ > shell.pid; exec sleep 300"
            } else {
                // Gate the otherwise fast exit until the lookup has been polled and is pending.
                "echo $$ > shell.pid; while [ ! -f finish ]; do sleep 0.01; done; \
                 printf SECRET_RESPONSE; printf SECRET_ERROR >&2; exit 7"
            };
            let tool = ShellTool::new();
            let (pid, spans) = capture(async {
                let span = tracing::info_span!(
                    "tool",
                    otel.name = "execute_tool shell",
                    otel.kind = "internal",
                    gen_ai.operation.name = "execute_tool",
                    gen_ai.tool.name = "shell"
                );
                let mut future = Box::pin(
                    tool_scope(
                        span.clone(),
                        tool.call(json!({"command": "sh", "args": ["-c", command]}), &context),
                    )
                    .instrument(span),
                );
                assert!(futures_util::poll!(&mut future).is_pending());
                // Read readiness synchronously: Tokio fs would queue behind the blocked lookup.
                let pid = tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        if let Ok(contents) = std::fs::read_to_string(dir.path().join("shell.pid"))
                            && let Ok(pid) = contents.trim().parse::<i32>()
                        {
                            break pid;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("process did not write its PID in time");
                if cancelled {
                    token.cancel();
                } else {
                    std::fs::write(dir.path().join("finish"), "").unwrap();
                }
                let result = tokio::time::timeout(Duration::from_secs(5), &mut future)
                    .await
                    .expect("pending identity must not hold completion or cancellation");
                if cancelled {
                    assert!(matches!(result, Err(ToolError::ProviderError(message)) if message == "Cancelled by user"));
                } else {
                    let parsed: Value =
                        serde_json::from_str(&first_text_block(result.unwrap())).unwrap();
                    assert_eq!(parsed["exit_code"], 7);
                    assert_eq!(parsed["stdout"], "SECRET_RESPONSE");
                    assert_eq!(parsed["stderr"], "SECRET_ERROR");
                }
                pid
            })
            .await;
            assert_process_exits(pid).await;
            assert_eq!(spans.len(), 1);
            assert_eq!(spans[0].name, "execute_tool shell");
            assert!(attr(&spans[0], "process.executable.name").is_none());
            if cancelled {
                assert!(attr(&spans[0], "process.exit.code").is_none());
            } else {
                assert_eq!(attr(&spans[0], "process.exit.code").unwrap().to_string(), "7");
            }
            assert_private(&spans);
            assert!(!format!("{spans:?}").contains(dir.path().to_str().unwrap()));
            drop(release);
            worker.await.unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn genai_shell_completion_does_not_wait_for_pending_identity() {
        shell_with_pending_identity(false);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn genai_shell_cancellation_does_not_wait_for_pending_identity() {
        shell_with_pending_identity(true);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn genai_shell_cancel_and_drop_retain_identity_without_exit_or_scope_leaks() {
        use crate::tools::trace::tool_scope;
        use crate::tools::trace_support::genai_trace::{assert_private, attr, capture};
        use std::time::Duration;
        use tracing::Instrument;

        for dropped in [false, true] {
            let dir = TempDir::new().unwrap();
            let token = CancellationToken::new();
            let context = AgentToolContext::basic("test".into(), Some(dir.path().to_owned()))
                .with_cancellation_token(token.clone());
            let pid_file = dir.path().join("shell.pid");
            let args =
                json!({"command": format!("echo $$ > {}; sleep 300; wait", pid_file.display())});
            let tool = ShellTool::new();
            let (pid, spans) = capture(async {
                let span = tracing::info_span!(
                    "tool",
                    otel.name = "execute_tool shell",
                    otel.kind = "internal",
                    gen_ai.operation.name = "execute_tool",
                    gen_ai.tool.name = "shell"
                );
                let mut future =
                    Box::pin(tool_scope(span.clone(), tool.call(args, &context)).instrument(span));
                let pid = tokio::select! {
                    result = &mut future => panic!("shell finished prematurely: {result:?}"),
                    pid = wait_for_pid(&pid_file) => pid,
                };
                // Continue polling through the async /proc lookup before interrupting.
                tokio::select! {
                    result = &mut future => panic!("shell finished prematurely: {result:?}"),
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {},
                }
                if dropped {
                    drop(future);
                } else {
                    token.cancel();
                    assert!(future.await.is_err());
                }
                shell_executable("must-not-leak");
                shell_exit_code(Some(77));
                pid
            })
            .await;
            assert_process_exits(pid).await;
            assert_eq!(spans.len(), 1);
            let span = &spans[0];
            let name = attr(span, "process.executable.name").expect("running shell identity");
            assert_eq!(span.name, format!("execute_tool shell {name}"));
            assert!(attr(span, "process.exit.code").is_none());
            assert_private(&spans);
            assert!(!format!("{spans:?}").contains(dir.path().to_str().unwrap()));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_dropping_tool_future_kills_process_group() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));
        let pid_file = temp_dir.path().join("child.pid");
        let args = json!({
            "command": format!("sleep 300 & echo $! > {}; wait", pid_file.display())
        });

        let handle = tokio::spawn(async move { ShellTool::new().call(args, &context).await });
        let pid = wait_for_pid(&pid_file).await;

        handle.abort();
        let _ = handle.await;

        assert_process_exits(pid).await;
    }

    /// Stops a leftover process even when an assertion fails.
    #[cfg(unix)]
    struct KillOnDrop(i32);

    #[cfg(unix)]
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            // SAFETY: sends a signal to a process this test started.
            unsafe { libc::kill(self.0, libc::SIGKILL) };
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_leaving_a_detached_child_returns_when_it_exits() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));
        let pid_file = temp_dir.path().join("child.pid");
        let args = json!({
            "command": format!("sleep 300 & echo $! > {}; echo started", pid_file.display())
        });

        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            ShellTool::new().call(args, &context),
        )
        .await;
        let elapsed = started.elapsed();
        let leftover = KillOnDrop(wait_for_pid(&pid_file).await);

        let parsed: Value = serde_json::from_str(&first_text_block(
            result
                .expect("call must not wait for the detached child")
                .unwrap(),
        ))
        .unwrap();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "took {elapsed:?}"
        );
        assert_eq!(parsed["exit_code"], 0);
        assert_eq!(parsed["stdout"], "started\n");
        // SAFETY: `kill` with signal 0 only checks that the process exists.
        assert_eq!(
            unsafe { libc::kill(leftover.0, 0) },
            0,
            "the leftover process must keep running"
        );
    }

    #[tokio::test]
    async fn command_without_lingering_processes_returns_without_grace_delay() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));

        let started = std::time::Instant::now();
        let result = ShellTool::new()
            .call(json!({"command": "echo hello"}), &context)
            .await
            .unwrap();
        let elapsed = started.elapsed();
        let parsed: Value = serde_json::from_str(&first_text_block(result)).unwrap();

        assert_eq!(parsed["exit_code"], 0);
        assert_eq!(parsed["stdout"].as_str().unwrap().trim(), "hello");
        assert!(elapsed < OUTPUT_GRACE, "took {elapsed:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_written_just_before_exit_is_kept() {
        const MIB: usize = 1024 * 1024;
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));

        let result = ShellTool::new()
            .call(
                json!({"command": format!("head -c {MIB} /dev/zero | tr '\\0' x; echo done >&2")}),
                &context,
            )
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&first_text_block(result)).unwrap();

        assert_eq!(parsed["exit_code"], 0);
        let stdout = parsed["stdout"].as_str().unwrap();
        assert_eq!(stdout.len(), MIB);
        assert!(stdout.bytes().all(|byte| byte == b'x'));
        assert_eq!(parsed["stderr"], "done\n");
    }
}
