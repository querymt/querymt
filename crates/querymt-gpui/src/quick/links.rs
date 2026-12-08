//! `qmt://` invite links that reach a running or starting app.
//!
//! A link comes from the OS (macOS hands URLs to the running process, other
//! systems start a second launch that forwards over the instance socket) and
//! ends in [`Signal::Join`], which opens the Join dialog filled in. Links
//! that arrive before the host exists wait here; none is ever joined by
//! itself, and none is logged beyond its scheme and path prefix. A link that
//! finds the signal queue full waits here too: the queue then holds signals,
//! and the host takes the waiting links with each one it handles.

use std::sync::{Mutex, OnceLock};

use async_channel::{Sender, TrySendError};

use super::Signal;

static SENDER: OnceLock<Sender<Signal>> = OnceLock::new();
static HELD: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Hand a link to the app: now when the host runs, else once it does.
pub(crate) fn submit(link: String) {
    // Checked under the lock `attach` takes: a link is never held after
    // the held ones were delivered.
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    match SENDER.get() {
        Some(signals) => send_or_hold(signals, link, &mut held),
        None => held.push(link),
    }
}

/// Hand a link that arrived over the instance socket to the app on
/// `signals`, without blocking: kept with the other waiting links when the
/// queue is full, so it is offered with the next signal instead of dropped.
pub(crate) fn forward(signals: &Sender<Signal>, link: String) {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    send_or_hold(signals, link, &mut held);
}

/// Send `link` without blocking, after the links already waiting in `held`
/// so they arrive in order; what the full queue does not take waits in
/// `held`. A closed queue means the app is quitting: the links go with it.
fn send_or_hold(signals: &Sender<Signal>, link: String, held: &mut Vec<String>) {
    held.push(link);
    deliver(signals, held);
}

/// Send the waiting links, oldest first, until the queue is full.
fn deliver(signals: &Sender<Signal>, held: &mut Vec<String>) {
    while !held.is_empty() {
        match signals.try_send(Signal::Join(held.remove(0))) {
            Ok(()) => {}
            Err(TrySendError::Full(Signal::Join(link))) => {
                held.insert(0, link);
                return;
            }
            Err(_) => {
                held.clear();
                return;
            }
        }
    }
}

/// The links that found the queue full, for the host to open now.
pub(crate) fn take_held() -> Vec<String> {
    if SENDER.get().is_none() {
        // Before `attach`: they are delivered by it.
        return Vec::new();
    }
    std::mem::take(&mut *HELD.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The host exists: deliver what waited.
pub(crate) fn attach(signals: Sender<Signal>) {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let _ = SENDER.set(signals.clone());
    deliver(&signals, &mut held);
}

/// `link` as it may be logged: scheme and path prefix, never the token.
pub(crate) fn redacted(link: &str) -> String {
    // A query or fragment may carry the token too: never log past them.
    let link = link.trim();
    let link = link.split(['?', '#']).next().unwrap_or("");
    match link.strip_prefix("qmt://") {
        Some(rest) => {
            let mut parts = rest.splitn(3, '/');
            let (host, action) = (parts.next().unwrap_or(""), parts.next());
            match action {
                Some(action) if !action.is_empty() => format!("qmt://{host}/{action}/…"),
                _ => format!("qmt://{host}"),
            }
        }
        None => "<not a qmt link>".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{HELD, Signal, forward, redacted, send_or_hold};

    #[test]
    fn a_link_forwarded_by_a_later_instance_to_a_full_queue_waits() {
        let (signals, requests) = async_channel::bounded(1);
        signals.try_send(Signal::TogglePanel).unwrap();
        forward(&signals, "qmt://mesh/join/A".into());
        let held = std::mem::take(&mut *HELD.lock().unwrap());
        assert_eq!(
            held,
            vec!["qmt://mesh/join/A".to_owned()],
            "kept, not dropped"
        );
        assert!(matches!(requests.try_recv(), Ok(Signal::TogglePanel)));
    }

    /// A link that arrives while older ones wait goes after them.
    #[test]
    fn waiting_links_keep_their_order() {
        let (signals, requests) = async_channel::bounded(1);
        signals.try_send(Signal::TogglePanel).unwrap();
        let mut held = Vec::new();
        send_or_hold(&signals, "qmt://mesh/join/A".into(), &mut held);
        assert!(matches!(requests.try_recv(), Ok(Signal::TogglePanel)));
        send_or_hold(&signals, "qmt://mesh/join/B".into(), &mut held);
        assert!(
            matches!(requests.try_recv(), Ok(Signal::Join(link)) if link == "qmt://mesh/join/A"),
            "the older link first"
        );
        assert_eq!(held, vec!["qmt://mesh/join/B".to_owned()]);
    }

    #[test]
    fn a_link_that_finds_the_queue_full_waits() {
        let (signals, requests) = async_channel::bounded(1);
        let mut held = Vec::new();
        send_or_hold(&signals, "qmt://mesh/join/A".into(), &mut held);
        send_or_hold(&signals, "qmt://mesh/join/B".into(), &mut held);
        assert_eq!(
            held,
            vec!["qmt://mesh/join/B".to_owned()],
            "kept, not dropped"
        );
        assert!(
            matches!(requests.try_recv(), Ok(Signal::Join(link)) if link == "qmt://mesh/join/A")
        );

        // A closed queue (the app quits) takes nothing more.
        drop(requests);
        send_or_hold(&signals, "qmt://mesh/join/C".into(), &mut held);
        assert!(held.is_empty());
    }

    #[test]
    fn logs_never_carry_the_token() {
        assert_eq!(
            redacted("qmt://mesh/join/SECRETTOKEN123"),
            "qmt://mesh/join/…"
        );
        assert_eq!(redacted("qmt://something/else"), "qmt://something/else/…");
        assert_eq!(redacted("https://example.com/x?t=1"), "<not a qmt link>");
        assert!(!redacted("qmt://mesh/join/SECRETTOKEN123").contains("SECRET"));
        assert!(!redacted("qmt://mesh/join?t=SECRETTOKEN123").contains("SECRET"));
        assert!(!redacted("qmt://mesh#SECRETTOKEN123").contains("SECRET"));
    }
}
