use crate::hooks::error::HookError;
use querymt_agent_services::process::{ProcessTree, push_command_line};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct CommandHookSpec {
    pub command: String,
    pub timeout: Duration,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// The program and leading argument that run a command line through the shell
/// of the platform: `cmd /C` on Windows, `sh -c` elsewhere. The command line
/// itself is passed as the next argument.
pub(crate) const fn shell_program_and_flag(windows: bool) -> (&'static str, &'static str) {
    if windows { ("cmd", "/C") } else { ("sh", "-c") }
}

/// A [`tokio::process::Command`] that runs `command_line` through the platform
/// shell. The caller sets the directory, environment and standard streams.
///
/// On Windows the line is passed to `cmd` verbatim, so a quoted path in it
/// survives (see [`push_command_line`]).
pub(crate) fn shell_command(command_line: &str) -> tokio::process::Command {
    let (program, flag) = shell_program_and_flag(cfg!(windows));
    let mut cmd = tokio::process::Command::new(program);
    cmd.arg(flag);
    push_command_line(&mut cmd, command_line);
    cmd
}

/// Everything `pipe` yields until end of stream; nothing without a pipe.
async fn read_all<R: tokio::io::AsyncRead + Unpin>(
    pipe: Option<&mut R>,
) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    if let Some(pipe) = pipe {
        pipe.read_to_end(&mut buf).await?;
    }
    Ok(buf)
}

pub async fn run_command_hook(
    spec: &CommandHookSpec,
    cwd: &Path,
    stdin_json: &str,
) -> Result<CommandOutput, HookError> {
    use tokio::io::AsyncWriteExt;

    let mut command = shell_command(&spec.command);

    command
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .envs(spec.env.clone())
        .kill_on_drop(true);
    // Its own process group, so a timeout reaches what the hook started too.
    #[cfg(unix)]
    command.process_group(0);

    let mut child = command.spawn().map_err(HookError::Spawn)?;
    // Declared after `child` so it drops first, while the child is unreaped
    // and its pid still reserves the process group id.
    let mut tree = ProcessTree::new(child.id());
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();

    // The input is written while the output is read, and all of it under the
    // timeout: a hook that never reads its input, or that fills its output
    // first, must neither stall the write nor outlive the deadline.
    let exchange = async {
        let write = async {
            if let Some(stdin) = stdin.as_mut() {
                stdin.write_all(stdin_json.as_bytes()).await?;
                stdin.shutdown().await?;
            }
            // Closing stdin is what lets a hook reading to EOF finish.
            drop(stdin.take());
            Ok::<_, std::io::Error>(())
        };
        let (written, out, err, status) = tokio::join!(
            write,
            read_all(stdout.as_mut()),
            read_all(stderr.as_mut()),
            child.wait(),
        );
        // Reaped: the process group id is no longer reserved.
        tree.disarm();
        // Hooks may produce a valid response without consuming their input.
        if let Err(err) = written
            && err.kind() != std::io::ErrorKind::BrokenPipe
        {
            return Err(HookError::Spawn(err));
        }
        let status = status.map_err(HookError::Spawn)?;
        Ok(CommandOutput {
            exit_code: status.code(),
            stdout: String::from_utf8_lossy(&out.map_err(HookError::Spawn)?).into_owned(),
            stderr: String::from_utf8_lossy(&err.map_err(HookError::Spawn)?).into_owned(),
        })
    };

    match tokio::time::timeout(spec.timeout, exchange).await {
        Ok(Ok(output)) => Ok(output),
        failed => {
            // Timed out or failed: stop the hook and everything it started,
            // then reap it. Nothing is left to kill if it was already reaped.
            tree.kill();
            let _ = child.start_kill();
            let _ = child.wait().await;
            match failed {
                Ok(Err(err)) => Err(err),
                _ => Err(HookError::Timeout {
                    secs: spec.timeout.as_secs(),
                }),
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn early_stdin_close_preserves_output_and_exit_status() {
        // Exceed the pipe capacity so the write cannot finish before stdin closes.
        let input = "x".repeat(4 * 1024 * 1024);
        let cwd = tempfile::tempdir().unwrap();
        for exit_code in [0, 2] {
            let spec = CommandHookSpec {
                command: format!(
                    "exec 0<&-; printf '%s' 'response'; printf '%s' 'diagnostic' >&2; exit {exit_code}"
                ),
                timeout: Duration::from_secs(5),
                env: BTreeMap::new(),
            };
            let output = tokio::time::timeout(
                Duration::from_secs(10),
                run_command_hook(&spec, cwd.path(), &input),
            )
            .await
            .expect("hook should finish after closing stdin")
            .unwrap();
            assert_eq!(output.exit_code, Some(exit_code));
            assert_eq!(output.stdout, "response");
            assert_eq!(output.stderr, "diagnostic");
        }
    }

    #[tokio::test]
    async fn hook_receives_complete_input_and_eof() {
        let spec = CommandHookSpec {
            command: "cat".into(),
            timeout: Duration::from_secs(5),
            env: BTreeMap::new(),
        };
        let cwd = tempfile::tempdir().unwrap();
        let input = r#"{"session_id":"test"}"#;
        let output = run_command_hook(&spec, cwd.path(), input).await.unwrap();
        assert_eq!(output.exit_code, Some(0));
        assert_eq!(output.stdout, input);
        assert!(output.stderr.is_empty());
    }

    fn read_pid(path: &Path) -> Option<libc::pid_t> {
        std::fs::read_to_string(path).ok()?.trim().parse().ok()
    }

    fn alive(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks for existence.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[tokio::test]
    async fn a_hook_that_ignores_its_input_times_out_and_is_killed() {
        // More than a pipe holds, to a hook that never reads it: the write
        // cannot finish, so only the timeout can end the call.
        let input = "x".repeat(4 * 1024 * 1024);
        let cwd = tempfile::tempdir().unwrap();
        let spec = CommandHookSpec {
            command: "sh -c 'echo $$ > hook.pid; exec sleep 30' & wait".into(),
            timeout: Duration::from_secs(1),
            env: BTreeMap::new(),
        };
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            run_command_hook(&spec, cwd.path(), &input),
        )
        .await
        .expect("the hook timeout must end the call");
        assert!(matches!(result, Err(HookError::Timeout { secs: 1 })));
        assert!(started.elapsed() < Duration::from_secs(5));

        // The background process of the hook's process group is killed too.
        let pid = read_pid(&cwd.path().join("hook.pid")).expect("hook wrote its pid");
        let gone_by = std::time::Instant::now() + Duration::from_secs(2);
        while alive(pid) && std::time::Instant::now() < gone_by {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!alive(pid), "hook process {pid} survived the timeout");
    }
}

#[cfg(test)]
mod shell_tests {
    use super::*;

    #[test]
    fn command_runs_on_windows_through_the_platform_shell() {
        assert_eq!(shell_program_and_flag(true), ("cmd", "/C"));
        assert_eq!(shell_program_and_flag(false), ("sh", "-c"));
        let command = shell_command("echo hi");
        let command = command.as_std();
        assert_eq!(
            command.get_program(),
            shell_program_and_flag(cfg!(windows)).0
        );
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, [shell_program_and_flag(cfg!(windows)).1, "echo hi"]);
    }

    /// `cmd` must receive the line as written: with MSVC-style quoting a
    /// quoted path inside it would arrive mangled and the program not be found.
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_command_with_a_quoted_path_reaches_cmd_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let spaced = dir.path().join("with space");
        std::fs::create_dir(&spaced).unwrap();
        let script = spaced.join("say.cmd");
        std::fs::write(&script, "@echo off\r\necho %1\r\n").unwrap();
        let spec = CommandHookSpec {
            command: format!("\"{}\" hello", script.display()),
            timeout: Duration::from_secs(10),
            env: BTreeMap::new(),
        };
        let output = run_command_hook(&spec, dir.path(), "{}").await.unwrap();
        assert_eq!(output.exit_code, Some(0), "{}", output.stderr);
        assert_eq!(output.stdout.trim(), "hello");
    }
}
