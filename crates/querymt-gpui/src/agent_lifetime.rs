//! Keeps local agent processes (`qmtcode --acp`) from outliving the app.
//!
//! A child process is not ended when its parent exits, on any OS; an agent
//! that does not stop by itself once its stdin closes would keep running (and
//! on Windows keep `qmtcode.exe` locked, which makes the next update fail).
//! So each agent is tied to the app in up to three ways:
//!
//! - **Windows:** the agent joins a job object that kills every process in it
//!   when the app's handle to the job closes, which happens however the app
//!   ends (crash included). Processes the agent starts (MCP servers, tools)
//!   join the job too, once the agent is in it. Known limitation: the agent
//!   joins in [`adopt`], after it was spawned, not at creation. A bundled
//!   `qmtcode` starts nothing before then (its stdin is written only after
//!   `adopt`), but a configured wrapper command that launches a descendant
//!   and exits in that window leaves the descendant outside the job.
//! - **Linux:** the kernel kills the agent when the app's main thread ends
//!   (`PR_SET_PDEATHSIG`).
//! - **Every OS:** [`kill_all`] ends every live agent when the app quits. On
//!   Unix each agent leads its own process group, and the whole group is
//!   killed, so what the agent started goes with it.

use std::process::{Child, Command};
use std::sync::{Arc, Mutex, PoisonError, Weak};

/// A child shared between the thread that owns its pipes and [`kill_all`].
pub(crate) type SharedChild = Arc<Mutex<Child>>;

/// Agents started by this app and not yet reaped.
static LIVE: Mutex<Vec<Weak<Mutex<Child>>>> = Mutex::new(Vec::new());

/// Set up `command` before it is spawned (process group, parent-death signal).
pub(crate) fn prepare(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Its own group, so that killing the group also ends what it started.
        command.process_group(0);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt as _;
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: only async-signal-safe calls (`prctl`, `getppid`) run
        // between fork and exec.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                // The app died before the signal was armed.
                if libc::getppid() != parent {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = command;
}

/// Track a spawned agent: tie it to the app's lifetime and list it for
/// [`kill_all`]. A failure to join the job object is logged, not fatal: the
/// agent still stops when its stdin closes, and on quit.
pub(crate) fn adopt(child: Child) -> SharedChild {
    #[cfg(windows)]
    if let Err(error) = job::assign(&child) {
        tracing::warn!(%error, "agent process not tied to the app's lifetime");
    }
    let shared = Arc::new(Mutex::new(child));
    let mut live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
    live.retain(|weak| weak.strong_count() > 0);
    live.push(Arc::downgrade(&shared));
    shared
}

/// Kill `child` and, on Unix, the process group it leads. Does not reap it.
pub(crate) fn kill(child: &mut Child) {
    // The group first, even when the agent itself has already exited: what
    // it started may still run. Only while the agent is not reaped: until
    // then its id, which names the group, cannot be reused.
    #[cfg(unix)]
    if let Ok(pid) = libc::pid_t::try_from(child.id())
        && !reaped(pid)
    {
        // SAFETY: plain syscall; the negative id names the group the child
        // leads (`prepare`).
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    // A child already reaped must not be signalled: its id may be reused.
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let _ = child.kill();
}

/// Whether the child `pid` has been reaped (or is no child of this process).
/// Leaves a child that has exited unreaped (`WNOWAIT`), so its id stays
/// taken. Unexpected errors count as reaped: nothing is signalled then.
#[cfg(unix)]
fn reaped(pid: libc::pid_t) -> bool {
    let Ok(id) = libc::id_t::try_from(pid) else {
        return true;
    };
    loop {
        // SAFETY: an all-zero `siginfo_t` is valid; `waitid` only writes it.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: plain syscall; `info` outlives it.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                id,
                &raw mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            return false;
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return true;
        }
    }
}

/// Kill every agent this app started that is still running. Called when the
/// app quits; it does not wait for them to be reaped.
pub(crate) fn kill_all() {
    let live = std::mem::take(&mut *LIVE.lock().unwrap_or_else(PoisonError::into_inner));
    for child in live.iter().filter_map(Weak::upgrade) {
        kill(&mut child.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

#[cfg(windows)]
mod job {
    use std::os::windows::io::AsRawHandle as _;
    use std::process::Child;
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    /// The job handle. Never closed by the app: the OS closes it when the
    /// process ends, and that kills the job's processes.
    struct Job(HANDLE);
    // SAFETY: a job handle may be used from any thread.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    static JOB: OnceLock<Result<Job, String>> = OnceLock::new();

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

    pub(super) fn assign(child: &Child) -> Result<(), String> {
        let job = JOB.get_or_init(create).as_ref().map_err(Clone::clone)?;
        // SAFETY: both handles are valid; the child is not reaped yet.
        let ok = unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) };
        if ok == 0 {
            return Err(format!(
                "AssignProcessToJobObject: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    fn alive(pid: u32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    /// Start `sh -c script` as an agent (prepared, not adopted); `script`
    /// writes the pid of a background `sleep 60` to `$PID_FILE`. Returns the
    /// agent and that pid (and the directory of the file, to keep it alive).
    fn spawn_agent_with_grandchild(script: &str) -> (Child, u32, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild");
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .env("PID_FILE", &pid_file)
            .stdin(Stdio::null());
        prepare(&mut command);
        let child = command.spawn().unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        let grandchild: u32 = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "the grandchild never started");
            std::thread::sleep(Duration::from_millis(10));
        };
        (child, grandchild, dir)
    }

    fn assert_gone(grandchild: u32) {
        // The grandchild is reparented and reaped by init; poll until gone.
        let deadline = Instant::now() + Duration::from_secs(10);
        while alive(grandchild) {
            assert!(
                Instant::now() < deadline,
                "the grandchild outlived its agent's group kill"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `kill_all` ends the agent and what it started (its process group).
    #[test]
    fn kill_all_ends_the_agent_and_its_children() {
        let (child, grandchild, _dir) =
            spawn_agent_with_grandchild(r#"sleep 60 & echo $! > "$PID_FILE"; wait"#);
        let shared = adopt(child);

        kill_all();
        let status = shared.lock().unwrap().wait().unwrap();
        assert!(!status.success());
        assert_gone(grandchild);
    }

    /// An agent that has exited (not yet reaped) can leave what it started
    /// running; `kill` still ends its process group. Not adopted, so the
    /// other test's `kill_all` leaves this agent alone.
    #[test]
    fn kill_ends_the_children_of_an_agent_that_exited() {
        let (mut child, grandchild, _dir) =
            spawn_agent_with_grandchild(r#"sleep 60 & echo $! > "$PID_FILE""#);
        let pid = libc::id_t::try_from(child.id()).unwrap();

        // Wait for the agent to exit, without reaping it.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            // SAFETY: an all-zero `siginfo_t` is valid; `waitid` only writes it.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            // SAFETY: plain syscall; `info` outlives it.
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid,
                    &raw mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            assert_eq!(result, 0, "{}", std::io::Error::last_os_error());
            if info.si_signo == libc::SIGCHLD {
                break;
            }
            assert!(Instant::now() < deadline, "the agent never exited");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(alive(grandchild), "the grandchild should outlive the agent");

        kill(&mut child);
        assert!(child.wait().unwrap().success());
        assert_gone(grandchild);
    }
}
