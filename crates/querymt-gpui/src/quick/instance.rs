//! One running instance per user (design D9).
//!
//! The first instance listens on a local socket named for the user. A later
//! one connects, sends a [`Command`] (`--quick` sends [`Command::Quick`],
//! a plain start sends [`Command::Show`]) and exits. When the connection
//! fails, no instance is running and this one starts.

use std::io::{self, BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_channel::Sender;
use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{
    GenericFilePath, GenericNamespaced, ListenerOptions, Name, Stream,
};

use super::Signal;

/// What a second instance asks the running one for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    /// Toggle the quick panel (`--quick`).
    Quick,
    /// Bring the main window forward.
    Show,
    /// Open the Join dialog with this `qmt://` link (it never joins by
    /// itself). The text is whatever the OS handed over: the receiver decides
    /// whether it is an invite.
    Join(String),
}

impl Command {
    fn wire(&self) -> String {
        match self {
            Self::Quick => "quick\n".into(),
            Self::Show => "show\n".into(),
            // One line: a link never contains a newline.
            Self::Join(link) => format!("join {}\n", link.replace(['\n', '\r'], "")),
        }
    }

    fn parse(line: &str) -> Option<Self> {
        let line = line.trim();
        if let Some(link) = line.strip_prefix("join ") {
            return Some(Self::Join(link.trim().to_owned()));
        }
        match line {
            "quick" => Some(Self::Quick),
            "show" => Some(Self::Show),
            _ => None,
        }
    }

    fn signal(self) -> Signal {
        match self {
            Self::Quick => Signal::TogglePanel,
            Self::Show => Signal::OpenMain {
                activation_token: None,
            },
            Self::Join(link) => Signal::Join(link),
        }
    }
}

/// Where the instance socket lives.
#[derive(Clone, Debug)]
pub(crate) struct Endpoint {
    name: String,
    /// Directory of the socket file, where sockets are files (macOS).
    dir: PathBuf,
}

impl Endpoint {
    /// The socket of the current user.
    pub(crate) fn for_user() -> Self {
        let user: String = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "user".into())
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect();
        let dir = dirs::runtime_dir().unwrap_or_else(std::env::temp_dir);
        Self::named(format!("querymt-gpui-{user}"), dir)
    }

    pub(crate) fn named(name: String, dir: PathBuf) -> Self {
        Self { name, dir }
    }

    fn socket_path(&self) -> PathBuf {
        self.dir.join(format!("{}.sock", self.name))
    }

    /// Namespaced sockets (Linux, Windows pipes) where the platform has
    /// them, a socket file elsewhere.
    fn socket_name(&self) -> io::Result<Name<'static>> {
        if GenericNamespaced::is_supported() {
            self.name.clone().to_ns_name::<GenericNamespaced>()
        } else {
            self.socket_path().to_fs_name::<GenericFilePath>()
        }
    }

    /// A socket file nobody listens on any more.
    fn remove_stale_file(&self) {
        if !GenericNamespaced::is_supported() {
            let _ = std::fs::remove_file(self.socket_path());
        }
    }
}

/// Ask the running instance, if there is one, to do `command`. True when it
/// took the request, so this process should exit; false when no instance
/// answers and this one should start.
pub(crate) fn forward(endpoint: &Endpoint, command: Command) -> bool {
    let wire = command.wire();
    let Ok(name) = endpoint.socket_name() else {
        return false;
    };
    let Ok(mut stream) = Stream::connect(name) else {
        return false;
    };
    stream
        .write_all(wire.as_bytes())
        .and_then(|()| stream.flush())
        .is_ok()
}

/// The listening socket. Dropping it tells the thread to stop and returns at
/// once; [`Listening::release`] also waits until the name is free.
pub(crate) struct Listening {
    endpoint: Endpoint,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Listen for commands of later instances and send them as signals.
pub(crate) fn listen(endpoint: &Endpoint, signals: Sender<Signal>) -> io::Result<Listening> {
    listen_with(endpoint, move |command| {
        send(command, &signals, &super::links::LINKS);
    })
}

/// Hand `command` to the app.
fn send(command: Command, signals: &Sender<Signal>, links: &super::links::LinkQueue) {
    match command {
        // A link is kept when the queue is full, not dropped.
        Command::Join(link) => links.forward(signals, link),
        // A full queue already holds requests for the app.
        command => {
            let _ = signals.try_send(command.signal());
        }
    }
}

/// [`listen`], with what to do with a command.
fn listen_with(
    endpoint: &Endpoint,
    take: impl Fn(Command) + Send + 'static,
) -> io::Result<Listening> {
    // A file left by a crashed instance would make the bind fail.
    if Stream::connect(endpoint.socket_name()?).is_err() {
        endpoint.remove_stale_file();
    }
    let listener = ListenerOptions::new()
        .name(endpoint.socket_name()?)
        .create_sync()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let thread = std::thread::Builder::new()
        .name("quick-instance".into())
        .spawn(move || {
            for connection in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(connection) = connection else { continue };
                let mut line = String::new();
                if BufReader::new(connection).read_line(&mut line).is_err() {
                    continue;
                }
                if let Some(command) = Command::parse(&line) {
                    // A panic must not end the thread: the next start would
                    // find nobody and run beside this one.
                    let take = std::panic::AssertUnwindSafe(|| take(command));
                    let _ = std::panic::catch_unwind(take);
                }
            }
        })?;
    Ok(Listening {
        endpoint: endpoint.clone(),
        stop,
        thread: Some(thread),
    })
}

impl Listening {
    /// Tell the thread to stop. Does nothing the second time, so a stopped
    /// listener never pokes a socket that a new process may own by then.
    fn signal_stop(&self) {
        if self.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        // Wake the thread out of `accept`; it sees the flag and ends.
        if let Ok(name) = self.endpoint.socket_name() {
            let _ = Stream::connect(name);
        }
    }

    /// Stop and wait until the name is free, so that a process started right
    /// after this (the new version, in an update) finds nobody listening
    /// instead of handing its request over to this one. The wait is bounded: a
    /// client that holds the thread in a read must not hang the app.
    ///
    /// Blocks for a few milliseconds in the normal case; use it on the restart
    /// path, not for toggling the quick panel (a plain drop is enough there).
    pub(crate) fn release(mut self) {
        self.signal_stop();
        if let Some(thread) = self.thread.take() {
            let give_up = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while !thread.is_finished() && std::time::Instant::now() < give_up {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.signal_stop();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    use async_channel::Receiver;

    use super::{Command, Endpoint, Signal, forward, listen, listen_with, send};

    fn endpoint() -> Endpoint {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Endpoint::named(
            format!("qmt-test-{}-{n}", std::process::id()),
            std::env::temp_dir(),
        )
    }

    fn next(requests: &Receiver<Signal>) -> Option<Signal> {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if let Ok(signal) = requests.try_recv() {
                return Some(signal);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    #[test]
    fn second_instance_forwards_quick_and_exits() {
        let endpoint = endpoint();
        // Nobody listens: the second instance starts as the first.
        assert!(!forward(&endpoint, Command::Quick));

        let (signals, requests) = async_channel::bounded(8);
        let listening = listen(&endpoint, signals).expect("listen");

        // `--quick` reaches the running instance, which toggles its panel,
        // and the second process has nothing left to do.
        assert!(forward(&endpoint, Command::Quick));
        assert!(matches!(next(&requests), Some(Signal::TogglePanel)));

        // A plain start asks for the main window.
        assert!(forward(&endpoint, Command::Show));
        assert!(matches!(
            next(&requests),
            Some(Signal::OpenMain {
                activation_token: None
            })
        ));

        // Once the first instance is gone, a new one starts again.
        drop(listening);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!forward(&endpoint, Command::Quick));
    }

    /// An update starts the new version right after the old one lets go of the
    /// socket; the new one must find nobody, with no sleep in between.
    #[test]
    fn release_frees_the_name_before_it_returns() {
        for _ in 0..20 {
            let endpoint = endpoint();
            let (signals, _requests) = async_channel::bounded(8);
            let listening = listen(&endpoint, signals.clone()).expect("listen");
            assert!(forward(&endpoint, Command::Show));

            listening.release();

            assert!(
                !forward(&endpoint, Command::Show),
                "the released instance still answered"
            );
            // And the next instance can take the name at once.
            let again = listen(&endpoint, signals).expect("listen again");
            assert!(forward(&endpoint, Command::Show));
            again.release();
        }
    }

    /// A crashed instance leaves its socket file behind.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_stale_socket_file_does_not_block_the_next_instance() {
        let endpoint = endpoint();
        drop(std::os::unix::net::UnixListener::bind(endpoint.socket_path()).unwrap());
        assert!(endpoint.socket_path().exists());
        let (signals, requests) = async_channel::bounded(8);
        let listening = listen(&endpoint, signals).expect("listen over a stale file");
        assert!(forward(&endpoint, Command::Quick));
        assert!(matches!(next(&requests), Some(Signal::TogglePanel)));
        drop(listening);
    }

    #[test]
    fn a_second_launch_forwards_the_link_and_exits() {
        let endpoint = endpoint();
        let link = "qmt://mesh/join/ABCDEFGH".to_string();
        // Nobody listens: this launch is the first and keeps its link.
        assert!(!forward(&endpoint, Command::Join(link.clone())));

        let (signals, requests) = async_channel::bounded(8);
        // Its own link queue: no other test shares what waits there.
        let links = Box::leak(Box::new(super::super::links::LinkQueue::new()));
        let take = move |command| send(command, &signals, links);
        let listening = listen_with(&endpoint, take).expect("listen");
        // The link reaches the running instance, which opens its dialog; the
        // second process has nothing left to do.
        assert!(forward(&endpoint, Command::Join(link.clone())));
        match next(&requests) {
            Some(Signal::Join(received)) => assert_eq!(received, link),
            other => panic!("a join signal, not {other:?}"),
        }
        drop(listening);
    }

    #[test]
    fn the_listener_survives_a_panic() {
        let endpoint = endpoint();
        let (signals, requests) = async_channel::bounded(8);
        let take = move |command| {
            assert_ne!(command, Command::Show, "a bad request");
            send(command, &signals, &super::super::links::LINKS);
        };
        let listening = listen_with(&endpoint, take).expect("listen");
        assert!(forward(&endpoint, Command::Show));
        std::thread::sleep(Duration::from_millis(100));
        assert!(forward(&endpoint, Command::Quick), "still listening");
        assert!(matches!(next(&requests), Some(Signal::TogglePanel)));
        drop(listening);
    }

    #[test]
    fn a_link_is_one_line_on_the_wire() {
        let command = Command::Join("qmt://mesh/join/A\nshow".into());
        assert_eq!(command.wire(), "join qmt://mesh/join/Ashow\n");
        assert_eq!(
            Command::parse("join qmt://mesh/join/ABC\n"),
            Some(Command::Join("qmt://mesh/join/ABC".into()))
        );
    }

    #[test]
    fn unknown_commands_are_ignored() {
        assert_eq!(Command::parse("quick\n"), Some(Command::Quick));
        assert_eq!(Command::parse(" show "), Some(Command::Show));
        assert_eq!(Command::parse("restart"), None);
    }
}
