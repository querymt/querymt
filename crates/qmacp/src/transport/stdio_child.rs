//! A spawned agent: newline-delimited JSON-RPC over the child's stdin and stdout.
//!
//! The child's stderr is copied to qmacp's stderr (unless [`AgentStderr::Null`]) and its last
//! [`STDERR_TAIL`] bytes are kept for `agentExit.stderrTail`. A stdout line that is not JSON is
//! reported and skipped. When stdout ends, the exit status decides whether the end is clean.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use super::stdio::one_line;
use super::{FrameSink, FrameStream, Inbound, Transport};
use crate::rpc::RpcError;

/// How much of the agent's stderr is kept for `agentExit.stderrTail`.
pub const STDERR_TAIL: usize = 4096;

/// How long to wait for the exit status after stdout ended.
const EXIT_WAIT: Duration = Duration::from_secs(2);
/// How long to wait for the stderr copy to drain after the child ended.
const STDERR_DRAIN: Duration = Duration::from_secs(1);
/// How long a finished command waits for the agent to leave after its stdin closed.
const FINISH_WAIT: Duration = Duration::from_secs(5);
/// How long the agent's group gets to leave after SIGTERM before SIGKILL.
const TERMINATE_WAIT: Duration = Duration::from_secs(2);

/// What to do with the agent's stderr.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentStderr {
    /// Copy it to qmacp's stderr (even with `--quiet`).
    #[default]
    Inherit,
    /// Discard it. The tail is still kept.
    Null,
}

struct Shared {
    child: Mutex<Child>,
    tail: std::sync::Mutex<Vec<u8>>,
    /// The agent's pid, which is also its process group id (it leads its own group).
    pid: Option<u32>,
    /// This agent's own kill-on-close job object, closed when the agent is stopped. Each agent
    /// has its own, so stopping one (a `proxy` client leaving) does not kill the others.
    #[cfg(windows)]
    job: std::sync::Mutex<Option<windows_job::Job>>,
}

impl Shared {
    fn tail(&self) -> String {
        let tail = self.tail.lock().expect("stderr tail lock");
        String::from_utf8_lossy(&tail).into_owned()
    }
}

/// Keeps the agent process. Call [`ChildGuard::finish`] after the client is dropped, or
/// [`ChildGuard::stop_now`] from a signal handler.
#[derive(Clone)]
pub struct ChildGuard {
    shared: Arc<Shared>,
}

impl ChildGuard {
    /// The command finished and the client was dropped, which closed the agent's stdin. Wait up
    /// to 5 s for the agent to leave, then terminate it and everything it started, and kill
    /// what remains after 2 more seconds.
    pub async fn finish(self) {
        {
            let mut child = self.shared.child.lock().await;
            let _ = tokio::time::timeout(FINISH_WAIT, child.wait()).await;
        }
        self.terminate().await;
    }

    /// Whether both guards keep the same agent process.
    pub fn is_same(&self, other: &ChildGuard) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    /// Stop the agent the same way without the 5 s wait (for SIGINT, SIGTERM and SIGHUP).
    pub async fn stop_now(&self) {
        self.terminate().await;
    }

    /// Terminate the group, escalating to a kill after [`TERMINATE_WAIT`].
    async fn terminate(&self) {
        #[cfg(unix)]
        if let Some(pid) = self.shared.pid {
            if !group_alive(pid) {
                return;
            }
            signal_group(pid, libc::SIGTERM);
            let deadline = tokio::time::Instant::now() + TERMINATE_WAIT;
            while group_alive(pid) && tokio::time::Instant::now() < deadline {
                // A leader that exited is a zombie until it is reaped.
                if let Ok(mut child) = self.shared.child.try_lock() {
                    let _ = child.try_wait();
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            if group_alive(pid) {
                signal_group(pid, libc::SIGKILL);
            }
            // Reap the agent if it is still ours.
            let mut child = self.shared.child.lock().await;
            let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
        }
        #[cfg(not(unix))]
        {
            // The agent's job object kills it and its descendants when it closes.
            let mut child = self.shared.child.lock().await;
            let _ = child.start_kill();
            let _ = child.wait().await;
            #[cfg(windows)]
            drop(self.shared.job.lock().expect("job lock").take());
        }
    }
}

#[cfg(unix)]
fn signal_group(pgid: u32, signal: libc::c_int) {
    // SAFETY: `kill` with a negative pid signals a process group; a stale group is ESRCH.
    unsafe {
        libc::kill(-(pgid as libc::pid_t), signal);
    }
}

#[cfg(unix)]
fn group_alive(pgid: u32) -> bool {
    // SAFETY: signal 0 only checks that the group has a process.
    unsafe { libc::kill(-(pgid as libc::pid_t), 0) == 0 }
}

#[cfg(windows)]
mod windows_job {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    /// A kill-on-close job object: dropping it closes the handle, and the OS kills every
    /// process in it.
    pub(super) struct Job(HANDLE);
    // SAFETY: a job handle may be used from any thread.
    unsafe impl Send for Job {}

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle is valid and closed once, here.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn create() -> Result<Job, String> {
        // SAFETY: plain Win32 calls; `info` outlives the call that reads it.
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(format!(
                    "CreateJobObjectW: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if set == 0 {
                let error = std::io::Error::last_os_error();
                CloseHandle(handle);
                return Err(format!("SetInformationJobObject: {error}"));
            }
            Ok(Job(handle))
        }
    }

    /// Put the child in its own kill-on-close job object, which the caller keeps until the agent
    /// is stopped (qmacp's exit closes it too). A failure is reported, not fatal.
    pub(super) fn assign(child: &tokio::process::Child) -> Option<Job> {
        let handle = child.raw_handle()?;
        let job = match create() {
            Ok(job) => job,
            Err(error) => {
                eprintln!("agent process is not tied to qmacp's lifetime: {error}");
                return None;
            }
        };
        // SAFETY: both handles are valid; the child is not reaped yet.
        if unsafe { AssignProcessToJobObject(job.0, handle as HANDLE) } == 0 {
            eprintln!(
                "agent process is not tied to qmacp's lifetime: AssignProcessToJobObject: {}",
                std::io::Error::last_os_error()
            );
            return None;
        }
        Some(job)
    }
}

/// Start `program` with `args` (no shell) and connect its stdio.
pub fn spawn(
    program: &str,
    args: &[String],
    stderr: AgentStderr,
) -> std::io::Result<(Transport, ChildGuard)> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        // Its own process group, so one signal reaches the agent and what it started.
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    #[cfg(windows)]
    let job = windows_job::assign(&child);
    let pid = child.id();
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let child_stderr = child.stderr.take().expect("piped stderr");
    let shared = Arc::new(Shared {
        child: Mutex::new(child),
        tail: std::sync::Mutex::new(Vec::new()),
        pid,
        #[cfg(windows)]
        job: std::sync::Mutex::new(job),
    });
    let drained = Arc::new(tokio::sync::Notify::new());
    let drained_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    tokio::spawn(copy_stderr(
        child_stderr,
        shared.clone(),
        stderr,
        drained.clone(),
        drained_flag.clone(),
    ));
    let transport = Transport {
        name: "stdio",
        sink: Box::new(ChildSink(stdin)),
        stream: Box::new(ChildStream {
            stdout: BufReader::new(stdout),
            shared: shared.clone(),
            drained,
            drained_flag,
        }),
    };
    Ok((transport, ChildGuard { shared }))
}

async fn copy_stderr(
    mut stderr: ChildStderr,
    shared: Arc<Shared>,
    mode: AgentStderr,
    drained: Arc<tokio::sync::Notify>,
    flag: Arc<std::sync::atomic::AtomicBool>,
) {
    let mut buffer = [0u8; 1024];
    let mut out = tokio::io::stderr();
    loop {
        match stderr.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if mode == AgentStderr::Inherit {
                    let _ = out.write_all(&buffer[..n]).await;
                    let _ = out.flush().await;
                }
                let mut tail = shared.tail.lock().expect("stderr tail lock");
                tail.extend_from_slice(&buffer[..n]);
                if tail.len() > STDERR_TAIL {
                    let excess = tail.len() - STDERR_TAIL;
                    tail.drain(..excess);
                }
            }
        }
    }
    flag.store(true, std::sync::atomic::Ordering::SeqCst);
    drained.notify_waiters();
}

struct ChildSink(ChildStdin);

impl FrameSink for ChildSink {
    fn send(&mut self, text: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let line = one_line(text)?;
            self.0
                .write_all(line.as_bytes())
                .await
                .map_err(|error| format!("agent stdin write failed: {error}"))?;
            self.0
                .write_all(b"\n")
                .await
                .map_err(|error| format!("agent stdin write failed: {error}"))?;
            self.0
                .flush()
                .await
                .map_err(|error| format!("agent stdin write failed: {error}"))
        })
    }
}

struct ChildStream {
    stdout: BufReader<ChildStdout>,
    shared: Arc<Shared>,
    drained: Arc<tokio::sync::Notify>,
    drained_flag: Arc<std::sync::atomic::AtomicBool>,
}

impl ChildStream {
    /// Stdout ended: decide whether that is a clean end.
    async fn ended(&mut self) -> Result<Option<Inbound>, RpcError> {
        let status = {
            let mut child = self.shared.child.lock().await;
            tokio::time::timeout(EXIT_WAIT, child.wait()).await
        };
        // Let the stderr copy finish so the tail is complete.
        let notified = self.drained.notified();
        if !self.drained_flag.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = tokio::time::timeout(STDERR_DRAIN, notified).await;
        }
        match status {
            Ok(Ok(status)) if status.success() => Ok(None),
            Ok(Ok(status)) => {
                #[cfg(unix)]
                let signal = std::os::unix::process::ExitStatusExt::signal(&status);
                #[cfg(not(unix))]
                let signal = None;
                Err(RpcError::AgentExited {
                    status: status.code(),
                    signal,
                    stderr_tail: self.shared.tail(),
                })
            }
            Ok(Err(error)) => Err(RpcError::Transport(format!(
                "waiting for the agent failed: {error}"
            ))),
            Err(_) => Err(RpcError::Transport(
                "the agent closed its stdout but did not exit".into(),
            )),
        }
    }
}

impl FrameStream for ChildStream {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Inbound>, RpcError>> {
        Box::pin(async move {
            loop {
                let mut line = Vec::new();
                match self.stdout.read_until(b'\n', &mut line).await {
                    Ok(0) => return self.ended().await,
                    Ok(_) => {
                        let text = String::from_utf8_lossy(&line);
                        let text = text.trim();
                        if text.is_empty() {
                            continue;
                        }
                        return Ok(Some(Inbound::parse(text)));
                    }
                    Err(error) => {
                        return Err(RpcError::Transport(format!(
                            "reading the agent's stdout failed: {error}"
                        )));
                    }
                }
            }
        })
    }
}
