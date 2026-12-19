//! Helpers shared by everything that starts a child process: killing a
//! command's whole process tree, and passing a shell command line through.

/// SIGKILL every process in the process group `pgid` (Unix); no-op elsewhere.
///
/// The group must have been created with `process_group(0)` / `setsid`, and the
/// call must happen before the group leader is reaped: the unreaped leader keeps
/// `pgid` reserved, so the signal cannot reach an unrelated group that reused
/// the id.
pub fn kill_process_group(pgid: u32) {
    #[cfg(unix)]
    if let Ok(pgid) = libc::pid_t::try_from(pgid) {
        // SAFETY: plain syscall with no memory arguments.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pgid;
}

/// Kill the process tree rooted at `pid`: its process group on Unix, the whole
/// tree through `taskkill /T` on Windows.
fn kill_tree(pid: u32) {
    #[cfg(unix)]
    kill_process_group(pid);
    #[cfg(windows)]
    {
        use std::process::Stdio;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(any(unix, windows)))]
    let _ = pid;
}

/// Kills a command's whole process tree when dropped while armed, so a
/// timeout, a failure or a cancelled future never leaves its descendants
/// running.
///
/// On Unix the command must lead its own process group (`process_group(0)`).
/// Declare the guard after the `Child` so it drops first, and [`disarm`] it as
/// soon as the child has been reaped: from then on its pid may be reused.
///
/// [`disarm`]: ProcessTree::disarm
#[derive(Debug)]
pub struct ProcessTree {
    pid: Option<u32>,
}

impl ProcessTree {
    /// A guard for the tree led by `pid` (`Child::id`; `None` once reaped).
    pub fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }

    /// The child was reaped: nothing left to kill.
    pub fn disarm(&mut self) {
        self.pid = None;
    }

    /// Kill the tree now (at most once).
    pub fn kill(&mut self) {
        if let Some(pid) = self.pid.take() {
            kill_tree(pid);
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Append a shell command line as the last argument of `cmd`.
///
/// On Windows the line is passed verbatim (`raw_arg`): `cmd.exe` does not parse
/// the MSVC-style quoting `Command::arg` applies, so a command holding a quoted
/// path would reach it mangled. Elsewhere it is an ordinary argument.
pub fn push_command_line(cmd: &mut tokio::process::Command, command_line: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.as_std_mut().raw_arg(command_line);
    }
    #[cfg(not(windows))]
    {
        cmd.arg(command_line);
    }
}

/// The program and leading argument that run a command line through the shell
/// of the platform: `cmd /C` on Windows, `sh -c` elsewhere. The command line
/// itself is passed as the next argument.
pub const fn shell_program_and_flag(windows: bool) -> (&'static str, &'static str) {
    if windows { ("cmd", "/C") } else { ("sh", "-c") }
}

/// A [`tokio::process::Command`] that runs `command_line` through the platform
/// shell. The caller sets the directory, environment and standard streams.
///
/// On Windows the line is passed to `cmd` verbatim, so a quoted path in it
/// survives (see [`push_command_line`]).
pub fn shell_command(command_line: &str) -> tokio::process::Command {
    let (program, flag) = shell_program_and_flag(cfg!(windows));
    let mut cmd = tokio::process::Command::new(program);
    cmd.arg(flag);
    push_command_line(&mut cmd, command_line);
    cmd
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    fn alive(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks for existence.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[tokio::test]
    async fn dropping_an_armed_guard_kills_the_group() {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(Stdio::piped())
            .process_group(0);
        let mut child = cmd.spawn().unwrap();
        let tree = ProcessTree::new(child.id());
        let mut line = String::new();
        {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let mut out = BufReader::new(child.stdout.take().unwrap());
            out.read_line(&mut line).await.unwrap();
        }
        let sleeper: libc::pid_t = line.trim().parse().unwrap();
        assert!(alive(sleeper));
        drop(tree);
        let gone_by = Instant::now() + Duration::from_secs(2);
        // The background `sleep` is not a child of ours, so it is reaped by init
        // and only needs to stop existing as a runnable process.
        while alive(sleeper) && Instant::now() < gone_by {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = child.wait().await;
        assert!(!alive(sleeper), "background process survived the guard");
    }

    #[tokio::test]
    async fn a_disarmed_guard_signals_nothing() {
        let mut tree = ProcessTree::new(Some(u32::MAX));
        tree.disarm();
        drop(tree);
    }
}
