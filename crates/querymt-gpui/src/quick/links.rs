//! `qmt://` invite links that reach a running or starting app.
//!
//! A link comes from the OS (macOS hands URLs to the running process, other
//! systems start a second launch that forwards over the instance socket) and
//! ends in [`Signal::Join`], which opens the Join dialog filled in. Links
//! that arrive before the host exists wait here; none is ever joined by
//! itself, and none is logged beyond its scheme and path prefix. A link that
//! finds the signal queue full waits here too: the queue then holds signals,
//! and each signal the host handles makes room for the oldest waiting link
//! ([`refill`]), so links reach the host in the order they arrived.

use std::sync::{Mutex, OnceLock};

use async_channel::{Sender, TrySendError};

use super::Signal;

/// The app's links. Tests make their own [`LinkQueue`], so they never share
/// what waits here.
pub(crate) static LINKS: LinkQueue = LinkQueue::new();

/// Hand a link to the app: now when the host runs, else once it does.
pub(crate) fn submit(link: String) {
    LINKS.submit(link);
}

/// Move waiting links into the signal queue, as room allows.
pub(crate) fn refill() {
    LINKS.refill();
}

/// The host exists: deliver what waited.
pub(crate) fn attach(signals: Sender<Signal>) {
    LINKS.attach(signals);
}

/// Links on their way to the host's signal queue, and those waiting for it
/// (before the host exists, or while its queue is full).
pub(crate) struct LinkQueue {
    sender: OnceLock<Sender<Signal>>,
    held: Mutex<Vec<String>>,
}

impl LinkQueue {
    pub(crate) const fn new() -> Self {
        Self {
            sender: OnceLock::new(),
            held: Mutex::new(Vec::new()),
        }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hand a link to the app: now when the host runs, else once it does.
    pub(crate) fn submit(&self, link: String) {
        // Checked under the lock `attach` takes: a link is never held after
        // the held ones were delivered.
        let mut held = self.held();
        match self.sender.get() {
            Some(signals) => send_or_hold(signals, link, &mut held),
            None => held.push(link),
        }
    }

    /// Hand a link that arrived over the instance socket to the app on
    /// `signals`, without blocking: kept with the other waiting links when
    /// the queue is full, so it is offered with the next signal instead of
    /// dropped.
    pub(crate) fn forward(&self, signals: &Sender<Signal>, link: String) {
        send_or_hold(signals, link, &mut self.held());
    }

    /// Move waiting links into the signal queue, oldest first, without
    /// blocking: the host calls it after each signal it takes, so the links
    /// go behind those already queued and keep their order. What the queue
    /// has no room for keeps waiting. Before `attach` it does nothing: the
    /// links are delivered by it.
    pub(crate) fn refill(&self) {
        let mut held = self.held();
        if let Some(signals) = self.sender.get() {
            deliver(signals, &mut held);
        }
    }

    /// The host exists: deliver what waited.
    pub(crate) fn attach(&self, signals: Sender<Signal>) {
        let mut held = self.held();
        let _ = self.sender.set(signals.clone());
        deliver(&signals, &mut held);
    }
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
    use super::{LinkQueue, Signal, redacted, send_or_hold};

    #[test]
    fn a_link_forwarded_by_a_later_instance_to_a_full_queue_waits() {
        let links = LinkQueue::new();
        let (signals, requests) = async_channel::bounded(1);
        signals.try_send(Signal::TogglePanel).unwrap();
        links.forward(&signals, "qmt://mesh/join/A".into());
        let held = std::mem::take(&mut *links.held());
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

    /// Links before the host wait, are delivered in order once it attaches,
    /// and one that then finds the queue full goes in with the next refill.
    #[test]
    fn links_wait_for_the_host_and_keep_their_order() {
        let links = LinkQueue::new();
        links.submit("qmt://mesh/join/A".into());
        links.submit("qmt://mesh/join/B".into());
        links.refill();
        assert_eq!(links.held().len(), 2, "delivered by attach");
        let (signals, requests) = async_channel::bounded(1);
        links.attach(signals);
        assert!(
            matches!(requests.try_recv(), Ok(Signal::Join(link)) if link == "qmt://mesh/join/A")
        );
        links.refill();
        assert!(
            matches!(requests.try_recv(), Ok(Signal::Join(link)) if link == "qmt://mesh/join/B")
        );
        assert!(links.held().is_empty());
    }

    /// A waiting link goes behind the links still queued: each signal the
    /// host takes makes room for it, and it is never opened before them.
    #[test]
    fn a_waiting_link_comes_after_the_queued_ones() {
        let links = LinkQueue::new();
        let (signals, requests) = async_channel::bounded(2);
        links.attach(signals.clone());
        signals.try_send(Signal::TogglePanel).unwrap();
        links.submit("qmt://mesh/join/A".into());
        links.submit("qmt://mesh/join/B".into());
        assert_eq!(links.held().clone(), vec!["qmt://mesh/join/B".to_owned()]);

        // The host takes a signal, then refills.
        assert!(matches!(requests.try_recv(), Ok(Signal::TogglePanel)));
        links.refill();
        assert!(
            matches!(requests.try_recv(), Ok(Signal::Join(link)) if link == "qmt://mesh/join/A"),
            "the queued link first"
        );
        links.refill();
        assert!(
            matches!(requests.try_recv(), Ok(Signal::Join(link)) if link == "qmt://mesh/join/B")
        );
        assert!(links.held().is_empty());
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
