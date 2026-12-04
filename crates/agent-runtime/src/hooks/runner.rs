use crate::hooks::error::HookError;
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
pub(crate) fn shell_command(command_line: &str) -> tokio::process::Command {
    let (program, flag) = shell_program_and_flag(cfg!(windows));
    let mut cmd = tokio::process::Command::new(program);
    cmd.arg(flag).arg(command_line);
    cmd
}

pub async fn run_command_hook(
    spec: &CommandHookSpec,
    cwd: &Path,
    stdin_json: &str,
) -> Result<CommandOutput, HookError> {
    let mut command = shell_command(&spec.command);

    command
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .envs(spec.env.clone());

    let mut child = command.spawn().map_err(HookError::Spawn)?;
    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        let result = async {
            stdin.write_all(stdin_json.as_bytes()).await?;
            stdin.shutdown().await
        }
        .await;
        // Hooks may produce a valid response without consuming their input.
        if let Err(err) = result
            && err.kind() != std::io::ErrorKind::BrokenPipe
        {
            return Err(HookError::Spawn(err));
        }
    }

    let output = tokio::time::timeout(spec.timeout, child.wait_with_output())
        .await
        .map_err(|_| HookError::Timeout {
            secs: spec.timeout.as_secs(),
        })?
        .map_err(HookError::Spawn)?;

    Ok(CommandOutput {
        exit_code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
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
}
